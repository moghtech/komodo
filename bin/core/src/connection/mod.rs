use std::{
  str::FromStr as _,
  sync::{
    Arc, OnceLock,
    atomic::{self, AtomicBool},
  },
  time::Duration,
};

use anyhow::{Context as _, anyhow};

use database::mungos::{
  by_id::update_one_by_id,
  mongodb::bson::{Document, doc, oid::ObjectId},
};
use encoding::{
  CastBytes as _, Decode as _, Encode as _, EncodedJsonMessage,
  EncodedResponse, WithChannel,
};
use komodo_client::entities::{
  builder::{AwsBuilderConfig, UrlBuilderConfig},
  optional_str,
  server::{Server, ServerInfo, ServerListItem},
  user::User,
};
use mogh_cache::CloneCache;
use mogh_error::{Serror, serror_into_anyhow_error};
use mogh_pki::{
  SpkiPublicKey,
  pq::{HybridPublicKey, PqFingerprint},
};
use periphery_client::transport::{
  EncodedTransportMessage, ResponseMessage, TransportMessage,
};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use transport::{
  auth::{
    ConnectionIdentifiers, LoginFlow, LoginFlowArgs,
    PublicKeyValidator,
  },
  channel::{
    BufferedReceiver, Sender, TrySendError, UndeliveredMessage,
    buffered_channel,
  },
  websocket::{
    Websocket, WebsocketReceiver as _, WebsocketReceiverExt,
    WebsocketSender as _, session::SessionWebsocket,
  },
};
use uuid::Uuid;

use crate::{
  config::{core_keys, periphery_public_keys},
  resource::{
    PeripheryKey, key_pin_lock, may_name_server, server_with_key,
  },
  state::{db_client, periphery_connections},
};

pub mod client;
pub mod server;

/// How long closing the socket of a connection which ended may take.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct PeripheryConnections {
  connections: CloneCache<String, Arc<PeripheryConnection>>,
  /// Serializes `insert`, which is a remove + rebuild + insert
  /// sequence, so two concurrent inserts for the same server
  /// cannot leave a connection running uncancelled.
  insert_lock: tokio::sync::Mutex<()>,
}

impl PeripheryConnections {
  /// Insert a recreated connection.
  /// Ensures the fields which must be persisted between
  /// connection recreation are carried over.
  pub async fn insert(
    &self,
    server_id: String,
    args: PeripheryConnectionArgs<'_>,
  ) -> (
    Arc<PeripheryConnection>,
    BufferedReceiver<EncodedTransportMessage>,
  ) {
    let _lock = self.insert_lock.lock().await;

    let (connection, receiver) = if let Some(existing_connection) =
      self.connections.remove(&server_id).await
    {
      existing_connection.with_new_args(args)
    } else {
      PeripheryConnection::new(args)
    };

    if let Some(displaced) =
      self.connections.insert(server_id, connection.clone()).await
    {
      // Should not happen under the insert lock,
      // but never leave a displaced connection running.
      displaced.cancel();
    }

    (connection, receiver)
  }

  pub async fn get(
    &self,
    server_id: &String,
  ) -> Option<Arc<PeripheryConnection>> {
    self.connections.get(server_id).await
  }

  /// Remove and cancel connection
  pub async fn remove(
    &self,
    server_id: &String,
  ) -> Option<Arc<PeripheryConnection>> {
    self
      .connections
      .remove(server_id)
      .await
      .inspect(|connection| connection.cancel())
  }
}

/// The configurable args of a connection
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeripheryConnectionArgs<'a> {
  /// Usually the server id
  pub id: &'a str,
  /// Whether these are the args of a Server (`id`), whose Periphery
  /// is its identity: the key of its first login is pinned on it.
  /// A Builder's connection pins nothing.
  of_server: bool,
  pub address: Option<&'a str>,
  /// Skip the TLS certificate check of an outbound (`wss`) connection.
  /// Compared like the address: a change replaces the connection loop,
  /// which takes it once when spawned. Always false for an inbound
  /// connection, which has no TLS of its own to check.
  insecure_tls: bool,
  /// The X25519 public key Periphery is expected to have.
  ///
  /// For a Server these four are the keys stored on it when the args
  /// were made: they tell whether a connection is still the Server's
  /// ([PeripheryConnection::logged_in_key_still_accepted]). A login
  /// is checked against the keys stored at that moment
  /// ([ServerKeys]).
  periphery_public_key: Option<&'a str>,
  /// The fingerprint of the post-quantum key pinned with
  /// `periphery_public_key`, which Periphery has to prove too: the
  /// one stored on the Server, or given with the key in a Builder's
  /// config (`<public key>.<fingerprint>`).
  periphery_post_quantum: Option<&'a str>,
  /// The next key of a Server key rotation in progress, accepted
  /// too (see [crate::resource::rotate_server_keys]).
  pending_public_key: Option<&'a str>,
  /// The fingerprint of the post-quantum key pinned with
  /// `pending_public_key`.
  pending_post_quantum: Option<&'a str>,
}

/// The key a Periphery logged in with ([PeripheryConnectionArgs]
/// validated it).
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedInKey {
  /// The key Periphery proved to hold: its X25519 key, with the
  /// fingerprint of its post-quantum key when it proved one.
  pub public_key: HybridPublicKey,
  /// It is the next key of the Server's key rotation: Periphery
  /// switched to it, so it becomes the Server's key.
  pub pending: bool,
}

/// What the validation of a Server's login reads and writes: the
/// database ([ServerKeys]), or a test's.
pub(crate) trait LoginKeyStore {
  /// The keys the Server `id` accepts, as stored now. None when no
  /// such Server exists.
  fn stored(
    &self,
    id: &str,
  ) -> impl Future<Output = anyhow::Result<Option<ServerInfo>>> + Send;
  /// The id of a Server other than `id` which has `public_key`
  /// ([crate::resource::server_with_key]).
  fn holder(
    &self,
    public_key: &str,
    id: &str,
  ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;
  /// Pins `key` on the Server `id` while it has no key: the key of
  /// its first login, with the post-quantum key it proved. Whether
  /// it did (not when the Server got a key meanwhile).
  fn pin(
    &self,
    id: &str,
    key: PeripheryKey<'_>,
    outbound: bool,
  ) -> impl Future<Output = anyhow::Result<bool>> + Send;
  /// Pins the post-quantum key of `key` on the Server `id` while it
  /// has `key.public_key` (as its key, or with `pending` as the next
  /// key of its rotation) with none pinned. Whether it did (not when
  /// the Server's keys changed meanwhile).
  fn pin_post_quantum(
    &self,
    id: &str,
    key: PeripheryKey<'_>,
    pending: bool,
  ) -> impl Future<Output = anyhow::Result<bool>> + Send;
  /// Records the key a refused login proved as the Server's
  /// `attempted_public_key`, for an admin to accept by hand.
  fn attempted(&self, id: &str, public_key: String);
}

/// [LoginKeyStore] over Core's database.
pub(crate) struct ServerKeys;

impl LoginKeyStore for ServerKeys {
  async fn stored(
    &self,
    id: &str,
  ) -> anyhow::Result<Option<ServerInfo>> {
    let id = ObjectId::from_str(id).context("Invalid Server id")?;
    let server = db_client()
      .servers
      .find_one(doc! { "_id": id })
      .await
      .context("Failed to query the database for the Server")?;
    Ok(server.map(|server| server.info))
  }

  async fn holder(
    &self,
    public_key: &str,
    id: &str,
  ) -> anyhow::Result<Option<String>> {
    Ok(
      server_with_key(public_key, Some(id))
        .await?
        .map(|holder| holder.id),
    )
  }

  async fn pin(
    &self,
    id: &str,
    key: PeripheryKey<'_>,
    outbound: bool,
  ) -> anyhow::Result<bool> {
    let object_id =
      ObjectId::from_str(id).context("Invalid Server id")?;
    let (filter, update) = pin_public_key_update(object_id, key);
    let pinned = db_client()
      .servers
      .update_one(filter, update)
      .await
      .context(
        "Failed to pin the Periphery public key of the Server",
      )?
      .modified_count
      > 0;
    if pinned && outbound {
      info!(
        "Server {id} logged in for the first time, pinned the key of the Periphery at its address as its Periphery public key: {}",
        key.shown()
      )
    } else if pinned {
      info!(
        "Server {id} logged in with a key of 'periphery_public_keys', pinned it as its Periphery public key: {}",
        key.shown()
      )
    }
    Ok(pinned)
  }

  async fn pin_post_quantum(
    &self,
    id: &str,
    key: PeripheryKey<'_>,
    pending: bool,
  ) -> anyhow::Result<bool> {
    let object_id =
      ObjectId::from_str(id).context("Invalid Server id")?;
    let (filter, update) =
      pin_post_quantum_update(object_id, key, pending);
    let pinned = db_client()
      .servers
      .update_one(filter, update)
      .await
      .context(
        "Failed to pin the post-quantum key of the Server's Periphery",
      )?
      .modified_count
      > 0;
    if pinned {
      info!(
        "Periphery of Server {id} proved a post-quantum key with its public key, pinned it: {}. Its logins have to prove both from now on",
        key.shown()
      );
    }
    Ok(pinned)
  }

  fn attempted(&self, id: &str, public_key: String) {
    spawn_update_attempted_public_key(
      id.to_string(),
      Some(public_key),
    );
  }
}

impl PublicKeyValidator for PeripheryConnectionArgs<'_> {
  type ValidationResult = LoggedInKey;

  /// Core's first look at the key of the Periphery it connects to,
  /// before it sends its own: nothing is refused here. Core's public
  /// key is no secret, and going on gets the Periphery's proof of
  /// its post-quantum key. So the verdict ([Self::check]) is on all
  /// the Periphery proved, and a key it refuses is recorded as the
  /// Server's `attempted_public_key` with its post-quantum key: an
  /// admin who accepts it pins both.
  async fn validate_classical(
    &self,
    _: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  /// [Self::check] over Core's database.
  #[instrument(
    "ValidatePeripheryPublicKey",
    skip_all,
    fields(id = self.id, public_key = %public_key)
  )]
  async fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> anyhow::Result<Self::ValidationResult> {
    self.check(&ServerKeys, public_key).await
  }
}

/// How often the validation of a login is decided again because the
/// Server's keys changed while it pinned one.
const KEY_DECISIONS: usize = 3;

/// What one pass over a login's key came to ([PeripheryConnectionArgs::decide]).
enum KeyDecision {
  Accepted(LoggedInKey),
  /// The Server's keys changed while the login pinned one: decided
  /// again, against the keys it has now.
  Again,
}

impl<'b> PeripheryConnectionArgs<'b> {
  /// These args with the keys the Server accepts as stored now
  /// (`stored`), in place of the ones it had when the connection was
  /// made: a key pinned, set by hand or rotated since counts at once.
  /// A Builder's args (nothing stored) are checked as they are.
  fn with_stored_keys(
    self,
    stored: Option<&'b ServerInfo>,
  ) -> PeripheryConnectionArgs<'b> {
    match stored {
      Some(info) => PeripheryConnectionArgs {
        periphery_public_key: optional_str(&info.public_key),
        periphery_post_quantum: optional_str(
          &info.public_key_post_quantum,
        ),
        pending_public_key: optional_str(&info.pending_public_key),
        pending_post_quantum: optional_str(
          &info.pending_public_key_post_quantum,
        ),
        ..self
      },
      None => self,
    }
  }
}

impl PeripheryConnectionArgs<'_> {
  /// The keys of the Server these args are of, as stored now. None
  /// for a Builder's. A Server which is gone is an error: nothing
  /// logs in as it.
  async fn stored_keys(
    &self,
    store: &impl LoginKeyStore,
  ) -> anyhow::Result<Option<ServerInfo>> {
    if !self.of_server {
      return Ok(None);
    }
    store
      .stored(self.id)
      .await
      .context("Core failed to validate Periphery public key")?
      .map(Some)
      .ok_or_else(|| {
        anyhow!("Server {} doesn't exist anymore", self.id)
          .context("Core failed to validate Periphery public key")
      })
  }

  /// The verdict on the key Periphery proved to hold in a login:
  /// [key_verdict] on its X25519 key, then the post-quantum key
  /// which goes with it ([PostQuantumPins]), with their side
  /// effects.
  ///
  /// A Server's login is checked against the keys stored on it now,
  /// not the ones its connection was made with. A refused key is
  /// recorded as the Server's `attempted_public_key` as it was
  /// proved (with the post-quantum key, unless the Periphery proved
  /// none), for an admin to accept by hand, in both connection
  /// directions. A key pinned is pinned here, once Periphery
  /// proved it holds it, under [key_pin_lock] with the check that no
  /// other Server has it. So is the post-quantum key a Periphery
  /// proves the first time: from then on it has to prove both.
  pub(crate) async fn check(
    &self,
    store: &impl LoginKeyStore,
    proved: HybridPublicKey,
  ) -> anyhow::Result<LoggedInKey> {
    self
      .check_listed(store, proved, periphery_public_keys())
      .await
  }

  /// [Self::check] with the Core config's `periphery_public_keys`
  /// given (`listed`).
  pub(crate) async fn check_listed(
    &self,
    store: &impl LoginKeyStore,
    proved: HybridPublicKey,
    listed: Option<&[HybridPublicKey]>,
  ) -> anyhow::Result<LoggedInKey> {
    for _ in 0..KEY_DECISIONS {
      match self.decide(store, &proved, listed).await? {
        KeyDecision::Accepted(logged_in) => return Ok(logged_in),
        KeyDecision::Again => continue,
      }
    }
    Err(
      anyhow!(
        "The Periphery public key of Server {} keeps changing during the login: try again",
        self.id
      )
      .context("Core failed to validate Periphery public key"),
    )
  }

  /// One pass of [Self::check].
  async fn decide(
    &self,
    store: &impl LoginKeyStore,
    proved: &HybridPublicKey,
    listed_keys: Option<&[HybridPublicKey]>,
  ) -> anyhow::Result<KeyDecision> {
    let stored = self.stored_keys(store).await?;
    let args = self.with_stored_keys(stored.as_ref());
    let public_key = proved.public_key.as_str();
    // The X25519 keys of 'periphery_public_keys', for [key_verdict].
    let listed = listed_keys.map(|keys| {
      keys
        .iter()
        .map(|key| key.public_key.as_str())
        .collect::<Vec<_>>()
    });
    // Only a login which would pin looks for a Server with the key:
    // Servers which share a pinned key already keep logging in, and a
    // refused key needs no lookup.
    let would_pin =
      key_verdict(args, public_key, listed.as_deref(), false)
        == KeyVerdict::AcceptAndPin;
    let (_pin, holder) = if would_pin {
      let pin = key_pin_lock().lock().await;
      let holder = store
        .holder(public_key, self.id)
        .await
        .context("Core failed to validate Periphery public key")?;
      (Some(pin), holder)
    } else {
      (None, None)
    };
    let verdict = key_verdict(
      args,
      public_key,
      listed.as_deref(),
      holder.is_some(),
    );
    match verdict {
      KeyVerdict::Accept | KeyVerdict::AcceptAndPin => {}
      KeyVerdict::Refuse => {
        store.attempted(self.id, proved.to_string());
        return Err(refused_key_error(proved));
      }
      KeyVerdict::RefuseTaken => {
        if let Some(holder) = holder {
          key_holders().insert(self.id.to_string(), holder).await;
        }
        store.attempted(self.id, proved.to_string());
        return Err(key_taken_login_error(public_key));
      }
    }

    // The post-quantum key which goes with the key.
    let pending = args.pending_public_key == Some(public_key)
      && args.periphery_public_key != Some(public_key);
    let pins = PostQuantumPins::of(args, public_key, listed_keys);
    let unpinned = pins.own.is_none();
    let proved_key = PeripheryKey {
      public_key,
      post_quantum: proved
        .post_quantum
        .as_ref()
        .map(|fingerprint| fingerprint.as_str())
        .unwrap_or_default(),
    };
    if let Some(required) =
      pins.required_of(proved.post_quantum.as_ref())
    {
      store.attempted(self.id, proved.to_string());
      return Err(post_quantum_key_not_proved(proved, &required));
    }
    // The first time the Periphery of a Server proves one (also one
    // given in 'periphery_public_keys'): pinned with the Server's
    // key, as the key itself was at its first login. Its logins have
    // to prove both from then on. A key pinned right below takes it
    // along.
    if self.of_server
      && verdict == KeyVerdict::Accept
      && unpinned
      && proved.is_post_quantum()
      && !store
        .pin_post_quantum(self.id, proved_key, pending)
        .await
        .context("Core failed to validate Periphery public key")?
    {
      // The Server's keys changed meanwhile (set by hand, a
      // rotation, another login): this one is checked against them.
      return Ok(KeyDecision::Again);
    }

    if verdict == KeyVerdict::AcceptAndPin
      && !store
        .pin(self.id, proved_key, self.address.is_some())
        .await
        .context("Core failed to validate Periphery public key")?
    {
      // The Server got a key meanwhile (set by hand, or another
      // login): this one is checked against it.
      return Ok(KeyDecision::Again);
    }
    key_holders().remove(&self.id.to_string()).await;
    Ok(KeyDecision::Accepted(LoggedInKey {
      public_key: proved.clone(),
      pending,
    }))
  }
}

/// The fingerprint of the post-quantum key which `args` pin with the
/// Periphery `public_key` a login was accepted with, if they do: on
/// the Server, with its key or with the next key of its rotation; in
/// a Builder's config, given with its `periphery_public_key`. The
/// Periphery has to prove it too.
fn own_post_quantum_pin(
  args: PeripheryConnectionArgs<'_>,
  public_key: &str,
) -> Option<PqFingerprint> {
  let fingerprint = if args.periphery_public_key == Some(public_key) {
    args.periphery_post_quantum
  } else if args.pending_public_key == Some(public_key) {
    args.pending_post_quantum
  } else {
    None
  }?;
  // One which doesn't read as a fingerprint (the database edited by
  // hand) is one nothing proves: it stays required.
  Some(
    PqFingerprint::parse(fingerprint)
      .unwrap_or_else(|_| unprovable_fingerprint()),
  )
}

/// The fingerprints given with `public_key` in the Core config's
/// `periphery_public_keys` (`listed`): every entry of the key which
/// has one. Where there is one, a Periphery which logs in with the
/// key has to prove one of them ([PostQuantumPins]); an entry of the
/// key without a fingerprint takes nothing off that.
fn listed_post_quantum_pins(
  listed: Option<&[HybridPublicKey]>,
  public_key: &str,
) -> Vec<PqFingerprint> {
  listed
    .unwrap_or_default()
    .iter()
    .filter(|key| key.public_key.as_str() == public_key)
    .filter_map(|key| key.post_quantum.clone())
    .collect()
}

/// The post-quantum keys a Periphery which logged in with a public
/// key is held to, by their fingerprints.
///
/// The ones given with the key in the Core config's
/// `periphery_public_keys` are the operator's word: where there are
/// any, the Periphery has to prove one of them, and for a Server
/// they go before the one Core saved on it (which is kept as it is).
/// A Builder's own one is given too, in its config: it holds beside
/// them.
#[derive(Debug, Clone, PartialEq)]
struct PostQuantumPins {
  /// Pinned with the key on the Server (or with the next key of its
  /// rotation), or given with it in a Builder's config
  /// ([own_post_quantum_pin]).
  own: Option<PqFingerprint>,
  /// Given with the key in `periphery_public_keys`
  /// ([listed_post_quantum_pins]).
  listed: Vec<PqFingerprint>,
  /// A Server's, rather than a Builder's.
  of_server: bool,
  /// The key is the next key of the Server's key rotation, stored
  /// without a post-quantum key, while the Server's key has one
  /// pinned. A login with it would take the post-quantum key off
  /// the Server (the next key becomes its key), so none is accepted
  /// on Core's own word. A rotation stores no such next key: one
  /// begun before post-quantum keys were pinned left it.
  next_key_without: bool,
}

/// The post-quantum key a login had to prove and didn't
/// ([PostQuantumPins::required_of]), and where it is pinned.
#[derive(Debug, Clone, PartialEq)]
enum RequiredPostQuantum {
  /// Saved on the Server, with its key or the next key of its
  /// rotation.
  Server(PqFingerprint),
  /// Given with the key in the Builder's config.
  Builder(PqFingerprint),
  /// Given with the key in the Core config's
  /// `periphery_public_keys`: one of these.
  Listed(Vec<PqFingerprint>),
  /// None it could prove: the key is the next key of the Server's
  /// rotation, stored without one beside a key which has one
  /// ([PostQuantumPins::next_key_without]).
  WithNextKey,
}

impl PostQuantumPins {
  /// The pins for the Periphery `public_key` a login with `args` was
  /// accepted with. `listed` is the Core config's
  /// `periphery_public_keys`, if set.
  fn of(
    args: PeripheryConnectionArgs<'_>,
    public_key: &str,
    listed: Option<&[HybridPublicKey]>,
  ) -> PostQuantumPins {
    let own = own_post_quantum_pin(args, public_key);
    let next_key = args.pending_public_key == Some(public_key)
      && args.periphery_public_key != Some(public_key);
    PostQuantumPins {
      next_key_without: next_key
        && own.is_none()
        && args.periphery_post_quantum.is_some(),
      own,
      listed: listed_post_quantum_pins(listed, public_key),
      of_server: args.of_server,
    }
  }

  /// What a Periphery which proved the post-quantum key `proved`
  /// (None: it proved none) had to prove instead. None when it
  /// proved what the pins require, or they require nothing.
  fn required_of(
    &self,
    proved: Option<&PqFingerprint>,
  ) -> Option<RequiredPostQuantum> {
    if !self.listed.is_empty() {
      if !proved.is_some_and(|proved| self.listed.contains(proved)) {
        return Some(RequiredPostQuantum::Listed(
          self.listed.clone(),
        ));
      }
      if self.of_server {
        return None;
      }
    }
    if self.next_key_without {
      return Some(RequiredPostQuantum::WithNextKey);
    }
    match &self.own {
      Some(own) if proved != Some(own) => Some(if self.of_server {
        RequiredPostQuantum::Server(own.clone())
      } else {
        RequiredPostQuantum::Builder(own.clone())
      }),
      _ => None,
    }
  }
}

/// Refuses a Periphery public key which is to be saved on a Server
/// with a fingerprint the Core config contradicts: its
/// `periphery_public_keys` (`listed`) give the key with fingerprints,
/// and this is none of them. A login is held to the ones given there
/// ([PostQuantumPins]), so this pair would never be accepted.
pub fn check_listed_post_quantum(
  listed: Option<&[HybridPublicKey]>,
  key: PeripheryKey<'_>,
) -> anyhow::Result<()> {
  if key.post_quantum.is_empty() {
    return Ok(());
  }
  let listed = listed_post_quantum_pins(listed, key.public_key);
  if listed.is_empty()
    || listed
      .iter()
      .any(|listed| listed.as_str() == key.post_quantum)
  {
    return Ok(());
  }
  Err(anyhow!(
    "The Core config's 'periphery_public_keys' gives the public key {} with another post-quantum key ({}) than {}, and a login with this key has to prove the one given there. If this is the right one, change the fingerprint in 'periphery_public_keys' (KOMODO_PERIPHERY_PUBLIC_KEYS) and restart Core",
    key.public_key,
    shown_fingerprints(&listed),
    key.post_quantum
  ))
}

/// Fingerprints as an error names them: `a`, or `a or b`.
fn shown_fingerprints(fingerprints: &[PqFingerprint]) -> String {
  fingerprints
    .iter()
    .map(PqFingerprint::as_str)
    .collect::<Vec<_>>()
    .join(" or ")
}

/// A fingerprint no post-quantum key has (32 zero bytes): the pin in
/// place of a fingerprint which doesn't read as one, stored with a
/// key or given with it in the Core config.
pub(crate) fn unprovable_fingerprint() -> PqFingerprint {
  PqFingerprint::parse("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
    .expect("32 zero bytes in base64")
}

/// The error of a login refused for its key (`Refuse`).
fn refused_key_error(
  public_key: impl std::fmt::Display,
) -> anyhow::Error {
  anyhow!("{public_key} is invalid")
    .context(
      "Ensure public key matches configured Periphery Public Key",
    )
    .context("Core failed to validate Periphery public key")
}

/// The error of a login which proved a key Core accepts without the
/// post-quantum key pinned with it (`required`). It says what was
/// proved, where the pin comes from, and how to accept this
/// Periphery when it is the right one: Periphery is sent it, and the
/// Server shows it.
fn post_quantum_key_not_proved(
  proved: &HybridPublicKey,
  required: &RequiredPostQuantum,
) -> anyhow::Error {
  let got = match &proved.post_quantum {
    Some(other) => format!("it proved another one ({other})"),
    None => String::from(
      "it proved none (a Periphery before v2.4, or one whose private key lost its post-quantum key)",
    ),
  };
  let (pinned, fix) = match required {
    RequiredPostQuantum::WithNextKey => {
      return anyhow!(
        "Periphery proved the public key {}, the next key of the Server's key rotation, which Core stored without a post-quantum key while the Server's key has one pinned: no login with the next key is accepted, as it would take the post-quantum key off the Server",
        proved.public_key
      )
      .context("If this is the Server's Periphery, which switched to its next key, accept the key it logged in with on the Server's page in Komodo, after comparing it with the key the Periphery logs at startup (`Public Key: ...`). If it still has its previous key, rotate the Server's key again: the next key is then stored with its post-quantum key")
      .context("Core failed to validate Periphery public key");
    }
    RequiredPostQuantum::Server(pinned) => (
      format!("({pinned})"),
      "If this is the Server's Periphery, accept the key it logged in with on the Server's page in Komodo, after comparing it with the key the Periphery logs at startup (`Public Key: ...`). With the API: UpdateServerPublicKey, with 'remove_post_quantum' if it proved none",
    ),
    RequiredPostQuantum::Builder(pinned) => (
      format!("({pinned})"),
      "If this is the Builder's Periphery, fix the fingerprint given with the key in the Builder's config",
    ),
    RequiredPostQuantum::Listed(listed) => (
      format!(
        "in the Core config's 'periphery_public_keys' ({})",
        shown_fingerprints(listed)
      ),
      "The fingerprint comes from 'periphery_public_keys' in the Core config (KOMODO_PERIPHERY_PUBLIC_KEYS), which goes before the one saved on a Server: if this is the right Periphery, change the fingerprint given with its key there and restart Core",
    ),
  };
  anyhow!(
    "Periphery proved the public key {}, which Core accepts, but not the post-quantum key pinned with it {pinned}: {got}",
    proved.public_key
  )
  .context(fix)
  .context("Core failed to validate Periphery public key")
}

/// What Core's login gate does with the Periphery public key a
/// connection logs in with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyVerdict {
  Accept,
  /// Accepted, and pinned on the Server ([pins_logged_in_key]).
  AcceptAndPin,
  Refuse,
  /// Refused: it would be pinned, but another Server has the key. A
  /// Periphery is the identity of one Server.
  RefuseTaken,
}

/// The verdict on the Periphery `public_key` a connection with `args`
/// logs in with. `listed` is the Core config's
/// `periphery_public_keys`, if set. `taken`: whether another Server
/// has the key, looked up only for a login which pins
/// ([pins_logged_in_key]).
pub fn key_verdict(
  args: PeripheryConnectionArgs<'_>,
  public_key: &str,
  listed: Option<&[&str]>,
  taken: bool,
) -> KeyVerdict {
  let core_to_periphery = args.address.is_some();
  let accepted = match (args.periphery_public_key, core_to_periphery)
  {
    // The key matches expected.
    (Some(expected), _) if public_key == expected => true,
    // The next key of a key rotation in progress: Periphery
    // switched to it, and the rotation didn't hear back.
    _ if args.pending_public_key == Some(public_key) => true,
    // Explicit auth failed.
    (Some(_), _) => false,
    // Core -> Periphery connections with no explicit Periphery
    // public key trust the key of their first login (a Server pins
    // it).
    (None, true) => true,
    // Periphery -> Core connections with no explicit Periphery
    // public key can fall back to Core config
    // `periphery_public_keys` if defined. The key it logs in with
    // is then pinned on the Server.
    (None, false) => {
      listed.is_some_and(|listed| listed.contains(&public_key))
    }
  };
  if !accepted {
    KeyVerdict::Refuse
  } else if !pins_logged_in_key(args) {
    KeyVerdict::Accept
  } else if taken {
    KeyVerdict::RefuseTaken
  } else {
    KeyVerdict::AcceptAndPin
  }
}

/// Whether a login with `args` pins the key it logged in with: a
/// Server without a key of its own. Outbound, its first login is
/// trusted (the Periphery answering at its address); inbound, a key
/// of the Core config's `periphery_public_keys` let it in. From then
/// on the Server accepts only that key.
fn pins_logged_in_key(args: PeripheryConnectionArgs<'_>) -> bool {
  args.of_server && args.periphery_public_key.is_none()
}

/// The part of the error of a login refused as another Server has
/// the key ([key_taken_login_error]) which [name_key_holders] names
/// that Server in.
const KEY_TAKEN_BY: &str = "which another Server has already";

/// The error of a login refused as another Server has the key
/// (`RefuseTaken`). It names no Server: every reader of the refused
/// Server reads it, and Periphery is sent it.
fn key_taken_login_error(public_key: &str) -> anyhow::Error {
  anyhow!(
    "Periphery logged in with the public key {public_key}, {KEY_TAKEN_BY}. A Periphery is the identity of one Server, so it can't log in as this one too. If it is another host, give its Periphery a key of its own (move its key file away and restart it to generate a new one). If it is the same Periphery, use the Server which has its key."
  )
  .context("Core failed to validate Periphery public key")
}

/// The Servers whose last login was refused as another Server has the
/// key it logged in with (`RefuseTaken`): Server id -> the id of the
/// Server with the key. Read by [name_key_holders].
fn key_holders() -> &'static CloneCache<String, String> {
  static KEY_HOLDERS: OnceLock<CloneCache<String, String>> =
    OnceLock::new();
  KEY_HOLDERS.get_or_init(Default::default)
}

/// Names the Server which has the key in the error of each listed
/// Server whose login was refused for it, for a `user` who can read
/// that Server ([may_name_server]). The stored error names none, as
/// every reader of the refused Server sees it.
pub async fn name_key_holders(
  servers: &mut [ServerListItem],
  user: &User,
) {
  for server in servers {
    let Some(err) = server.info.err.as_mut() else {
      continue;
    };
    if !mentions_key_holder(err) {
      continue;
    }
    let Some(holder) = key_holders().get(&server.id).await else {
      continue;
    };
    if !may_name_server(user, &holder).await {
      continue;
    }
    if let Ok(holder) = crate::resource::get::<Server>(&holder).await
    {
      name_key_holder(err, &holder.name);
    }
  }
}

fn mentions_key_holder(err: &Serror) -> bool {
  err.error.contains(KEY_TAKEN_BY)
    || err.trace.iter().any(|line| line.contains(KEY_TAKEN_BY))
}

/// Names the Server `name` in the error of a login refused as it has
/// the key ([KEY_TAKEN_BY]).
fn name_key_holder(err: &mut Serror, name: &str) {
  let named = format!("which the Server '{name}' has already");
  for line in std::iter::once(&mut err.error).chain(&mut err.trace) {
    if line.contains(KEY_TAKEN_BY) {
      *line = line.replacen(KEY_TAKEN_BY, &named, 1);
    }
  }
}

impl<'a> PeripheryConnectionArgs<'a> {
  pub fn from_server(server: &'a Server) -> Self {
    let address = optional_str(&server.config.address);
    Self {
      id: &server.id,
      of_server: true,
      address,
      insecure_tls: address.is_some() && server.config.insecure_tls,
      periphery_public_key: optional_str(&server.info.public_key),
      periphery_post_quantum: optional_str(
        &server.info.public_key_post_quantum,
      ),
      pending_public_key: optional_str(
        &server.info.pending_public_key,
      ),
      pending_post_quantum: optional_str(
        &server.info.pending_public_key_post_quantum,
      ),
    }
  }

  pub fn from_url_builder(
    id: &'a str,
    config: &'a UrlBuilderConfig,
  ) -> Self {
    let address = optional_str(&config.address);
    let key = PeripheryKey::split(&config.periphery_public_key);
    Self {
      id,
      of_server: false,
      address,
      insecure_tls: address.is_some() && config.insecure_tls,
      periphery_public_key: optional_str(key.public_key),
      periphery_post_quantum: optional_str(key.post_quantum),
      pending_public_key: None,
      pending_post_quantum: None,
    }
  }

  pub fn from_aws_builder(
    id: &'a str,
    address: &'a str,
    config: &'a AwsBuilderConfig,
  ) -> Self {
    let key = PeripheryKey::split(&config.periphery_public_key);
    Self {
      id,
      of_server: false,
      address: Some(address),
      insecure_tls: config.insecure_tls,
      periphery_public_key: optional_str(key.public_key),
      periphery_post_quantum: optional_str(key.post_quantum),
      pending_public_key: None,
      pending_post_quantum: None,
    }
  }

  pub fn insecure_tls(&self) -> bool {
    self.insecure_tls
  }

  pub fn to_owned(self) -> OwnedPeripheryConnectionArgs {
    OwnedPeripheryConnectionArgs {
      id: self.id.to_string(),
      of_server: self.of_server,
      address: self.address.map(str::to_string),
      insecure_tls: self.insecure_tls,
      periphery_public_key: self
        .periphery_public_key
        .map(str::to_string),
      periphery_post_quantum: self
        .periphery_post_quantum
        .map(str::to_string),
      pending_public_key: self.pending_public_key.map(str::to_string),
      pending_post_quantum: self
        .pending_post_quantum
        .map(str::to_string),
    }
  }

  pub fn matches<'b>(
    self,
    args: impl Into<PeripheryConnectionArgs<'b>>,
  ) -> bool {
    self == args.into()
  }
}

#[derive(Debug, Clone)]
pub struct OwnedPeripheryConnectionArgs {
  /// Usually the Server id.
  pub id: String,
  /// Whether these are a Server's args, see
  /// [PeripheryConnectionArgs].
  of_server: bool,
  /// Specify outbound connection address.
  /// Inbound connections have this as None
  pub address: Option<String>,
  /// Skip the TLS certificate check of the outbound connection.
  pub insecure_tls: bool,
  /// The public key to expect Periphery to have.
  /// If None, must have 'periphery_public_keys' set
  /// in Core config, or will error
  pub periphery_public_key: Option<String>,
  /// The fingerprint of the post-quantum key pinned with
  /// `periphery_public_key`.
  periphery_post_quantum: Option<String>,
  /// The next key of a Server key rotation in progress, accepted too.
  pub pending_public_key: Option<String>,
  /// The fingerprint of the post-quantum key pinned with
  /// `pending_public_key`.
  pending_post_quantum: Option<String>,
}

impl OwnedPeripheryConnectionArgs {
  pub fn borrow(&self) -> PeripheryConnectionArgs<'_> {
    PeripheryConnectionArgs {
      id: &self.id,
      of_server: self.of_server,
      address: self.address.as_deref(),
      insecure_tls: self.insecure_tls,
      periphery_public_key: self.periphery_public_key.as_deref(),
      periphery_post_quantum: self.periphery_post_quantum.as_deref(),
      pending_public_key: self.pending_public_key.as_deref(),
      pending_post_quantum: self.pending_post_quantum.as_deref(),
    }
  }
}

impl From<PeripheryConnectionArgs<'_>>
  for OwnedPeripheryConnectionArgs
{
  fn from(value: PeripheryConnectionArgs<'_>) -> Self {
    value.to_owned()
  }
}

impl<'a> From<&'a OwnedPeripheryConnectionArgs>
  for PeripheryConnectionArgs<'a>
{
  fn from(value: &'a OwnedPeripheryConnectionArgs) -> Self {
    value.borrow()
  }
}

/// Sends None as InProgress ping.
pub type ResponseChannels =
  CloneCache<Uuid, Sender<EncodedResponse<EncodedJsonMessage>>>;

pub type TerminalChannels =
  CloneCache<Uuid, Sender<anyhow::Result<Vec<u8>>>>;

#[derive(Debug)]
pub struct PeripheryConnection {
  /// The connection args
  pub args: OwnedPeripheryConnectionArgs,
  /// Send and receive bytes over the connection socket.
  pub sender: Sender<EncodedTransportMessage>,
  /// Cancel the connection
  pub cancel: CancellationToken,
  /// Whether Periphery is currently connected.
  pub connected: AtomicBool,
  // These fields must be maintained if new connection replaces old
  // at the same server id.
  /// Stores latest connection error
  pub error: Arc<RwLock<Option<mogh_error::Serror>>>,
  /// Forward bytes from Periphery to response channel handlers.
  pub responses: Arc<ResponseChannels>,
  /// Forward bytes from Periphery to terminal channel handlers.
  pub terminals: Arc<TerminalChannels>,
  /// The Periphery public key the connection logged in with: the
  /// X25519 key, with the fingerprint of the post-quantum key
  /// Periphery proved.
  logged_in_key: std::sync::RwLock<Option<HybridPublicKey>>,
}

impl PeripheryConnection {
  pub fn new(
    args: impl Into<OwnedPeripheryConnectionArgs>,
  ) -> (
    Arc<PeripheryConnection>,
    BufferedReceiver<EncodedTransportMessage>,
  ) {
    let (sender, receiever) = buffered_channel();
    (
      PeripheryConnection {
        sender,
        args: args.into(),
        cancel: CancellationToken::new(),
        connected: AtomicBool::new(false),
        error: Default::default(),
        responses: Default::default(),
        terminals: Default::default(),
        logged_in_key: Default::default(),
      }
      .into(),
      receiever,
    )
  }

  pub fn with_new_args(
    &self,
    args: impl Into<OwnedPeripheryConnectionArgs>,
  ) -> (
    Arc<PeripheryConnection>,
    BufferedReceiver<EncodedTransportMessage>,
  ) {
    // Ensure this connection is cancelled.
    self.cancel();
    let (sender, receiever) = buffered_channel();
    (
      PeripheryConnection {
        sender,
        args: args.into(),
        cancel: CancellationToken::new(),
        connected: AtomicBool::new(false),
        error: self.error.clone(),
        responses: self.responses.clone(),
        terminals: self.terminals.clone(),
        logged_in_key: Default::default(),
      }
      .into(),
      receiever,
    )
  }

  #[instrument(
    "StandardPeripheryLoginFlow",
    skip(self, socket, identifiers),
    fields(expected_public_key = self.args.periphery_public_key)
  )]
  pub async fn handle_login<W: Websocket, L: LoginFlow>(
    &self,
    socket: &mut SessionWebsocket<W>,
    identifiers: ConnectionIdentifiers<'_>,
    should_close: bool,
  ) -> anyhow::Result<()> {
    let LoggedInKey {
      public_key,
      pending,
    } = L::login(LoginFlowArgs {
      socket,
      identifiers,
      private_key: core_keys().load().private.as_str(),
      public_key_validator: self.args.borrow(),
      should_close,
    })
    .await?;
    // Clear attempted public key after successful login
    spawn_update_attempted_public_key(self.args.id.clone(), None);
    // A Server without a key of its own pinned the key it logged in
    // with, while validating it (see the validator).
    // Logged in with the next key of a key rotation: Periphery
    // switched to it, so it is the Server's key from now on, and the
    // previous one is no longer accepted.
    if pending {
      spawn_promote_pending_public_key(
        self.args.id.clone(),
        public_key.to_string(),
      );
    }
    *self
      .logged_in_key
      .write()
      .unwrap_or_else(|e| e.into_inner()) = Some(public_key);
    Ok(())
  }

  /// The Periphery public key the connection logged in with, as it
  /// is shown and stored ([PeripheryKey]'s string form): the X25519
  /// key Periphery proved it holds in the handshake, followed by the
  /// fingerprint of the post-quantum key it proved with it, when it
  /// proved one. None before the login.
  pub fn proved_key(&self) -> Option<String> {
    self
      .logged_in_key
      .read()
      .unwrap_or_else(|e| e.into_inner())
      .as_ref()
      .map(|key| key.to_string())
  }

  /// Whether `args` differ from the connection's only in the
  /// Periphery public keys they accept, and accept the key the
  /// connection logged in with: then it is that Periphery's
  /// connection already, and needs no reconnect. Eg. the key pinned
  /// since the connection logged in with it (see
  /// [PeripheryConnection::handle_login]), the next key of a key
  /// rotation stored (still accepting the current one), or made the
  /// key once Periphery logged in with it. A connection which logged
  /// in with a key no longer accepted (a rotation which completed)
  /// is replaced, which has Periphery log in with its new key.
  ///
  /// A key pinned with a post-quantum key accepts the connection
  /// which proved that one: the one pinned at its login needs no
  /// reconnect, while a fingerprint set by hand which the connection
  /// didn't prove (another one, or none: a Periphery before v2.4)
  /// has Periphery log in again, against it.
  ///
  /// The post-quantum key is judged as at a login
  /// ([PostQuantumPins]): the fingerprints given with the key in the
  /// Core config's `periphery_public_keys` count here too.
  pub fn logged_in_key_still_accepted(
    &self,
    args: PeripheryConnectionArgs<'_>,
  ) -> bool {
    self.still_accepted(args, periphery_public_keys())
  }

  /// Whether this is a connection for `args` as it is: made with
  /// them, or by a Periphery which logged in with a key they accept
  /// ([Self::logged_in_key_still_accepted]). Any other is replaced.
  pub fn serves(&self, args: PeripheryConnectionArgs<'_>) -> bool {
    args.matches(&self.args)
      || self.logged_in_key_still_accepted(args)
  }

  /// [Self::logged_in_key_still_accepted] with the Core config's
  /// `periphery_public_keys` given (`listed`).
  fn still_accepted(
    &self,
    args: PeripheryConnectionArgs<'_>,
    listed: Option<&[HybridPublicKey]>,
  ) -> bool {
    let logged_in =
      self.logged_in_key.read().unwrap_or_else(|e| e.into_inner());
    let Some(logged_in) = logged_in.as_ref() else {
      return false;
    };
    let public_key = Some(logged_in.public_key.as_str());
    (args.periphery_public_key == public_key
      || args.pending_public_key == public_key)
      && PostQuantumPins::of(
        args,
        logged_in.public_key.as_str(),
        listed,
      )
      .required_of(logged_in.post_quantum.as_ref())
      .is_none()
      && without_keys(args).matches(without_keys(self.args.borrow()))
  }

  /// Runs the connection over the socket Periphery logged in on
  /// until either half fails, or the connection is cancelled. Every
  /// message goes through the session of the login from here on too.
  ///
  /// The writes are raced against the cancel: the read half notices
  /// a peer which vanished without closing (no ping for 10 s) and
  /// cancels, while a send to it can wait for the kernel's TCP
  /// retransmission timeout (~15 min). The connection counts as
  /// disconnected as soon as either half fails, so requests fail fast
  /// and an inbound Periphery reconnecting is accepted (a connected
  /// Server refuses another login).
  pub async fn handle_socket<W: Websocket>(
    &self,
    socket: SessionWebsocket<W>,
    receiver: &mut BufferedReceiver<EncodedTransportMessage>,
  ) {
    let legacy = socket.legacy();
    let (mut ws_write, mut ws_read) = match socket.into_connection() {
      Ok(halves) => halves,
      Err(e) => {
        self.set_error(e).await;
        return;
      }
    };
    if legacy {
      warn!(
        "The Periphery of Server {} runs a version before v2.4, which doesn't encrypt the connection with the keys of the login: it is protected by TLS alone. Update Periphery to v2.4 or newer.",
        self.args.id
      );
    }

    let cancel = self.cancel.child_token();

    self.set_connected(true);
    self.clear_error().await;

    ws_read.set_cancel(cancel.clone());
    receiver.set_cancel(cancel.clone());

    let forward_writes = async {
      // A resend cut off by the last connection closing.
      if let Some(message) = receiver.take_undelivered() {
        self.answer_undelivered(message).await;
      }
      loop {
        let message = match tokio::time::timeout(
          Duration::from_secs(5),
          receiver.recv(),
        )
        .await
        {
          Ok(Ok(message)) => message,
          Ok(Err(_)) => break,
          // Handle sending Ping
          Err(_) => {
            let ping = tokio::select! {
              res = ws_write.ping() => res,
              _ = cancel.cancelled() => break,
            };
            if let Err(e) = ping {
              self.set_error(e).await;
              break;
            }
            continue;
          }
        };
        let sent = tokio::select! {
          res = ws_write.send(message.into_bytes()) => Some(res),
          // The read half failed, and set the error.
          _ = cancel.cancelled() => None,
        };
        match sent {
          Some(Ok(_)) => receiver.clear_buffer(),
          failed => {
            if let Some(Err(e)) = failed {
              self.set_error(e).await;
            }
            if let Some(message) = receiver.take_undelivered() {
              self.answer_undelivered(message).await;
            }
            break;
          }
        }
      }
      self.set_connected(false);
      // Cancel again if not already
      cancel.cancel();
      // A close to a peer which vanished waits like a send.
      let _ =
        tokio::time::timeout(CLOSE_TIMEOUT, ws_write.close()).await;
    };

    let handle_reads = async {
      loop {
        match ws_read.recv_message().await {
          Ok(message) => self.handle_incoming_message(message).await,
          Err(e) => {
            self.set_error(e).await;
            break;
          }
        }
      }
      self.set_connected(false);
      // Cancel again if not already
      cancel.cancel();
    };

    tokio::join!(forward_writes, handle_reads);

    self.set_connected(false);
  }

  /// Answers the channel of a message which failed to send also
  /// after reconnecting: the request or terminal waiting on it gets
  /// an error, rather than waiting until it times out.
  async fn answer_undelivered(
    &self,
    message: EncodedTransportMessage,
  ) {
    warn!(
      "Dropped a message to Server {} which failed to send, also after reconnecting",
      self.args.id
    );
    let Some(undelivered) = UndeliveredMessage::of(message) else {
      return;
    };
    // Not waiting for space, the connection loop must go on.
    match undelivered {
      UndeliveredMessage::Request(channel) => {
        if let Some(response) = self.responses.get(&channel).await {
          let _ = response.try_send((&undelivered.error()).encode());
        }
      }
      UndeliveredMessage::Terminal(channel) => {
        if let Some(terminal) = self.terminals.get(&channel).await {
          let _ = terminal.try_send(Err(undelivered.error()));
        }
      }
      // Only Periphery sends responses.
      UndeliveredMessage::Response(_) => {}
    }
  }

  pub async fn handle_incoming_message(
    &self,
    message: TransportMessage,
  ) {
    match message {
      TransportMessage::Response(data) => {
        match data.decode().map(ResponseMessage::into_inner) {
          Ok(WithChannel { channel, data }) => {
            self.forward_response(channel, data).await
          }
          Err(e) => {
            warn!("Failed to read Response message | {e:#}");
          }
        }
      }
      TransportMessage::Terminal(data) => match data.decode() {
        Ok(WithChannel { channel, data }) => {
          self.forward_terminal(channel, data).await
        }
        Err(e) => {
          warn!("Failed to read Terminal message | {e:#}");
        }
      },
      //
      other => {
        warn!("Received unexpected transport message | {other:?}");
      }
    }
  }

  /// Hands a response message to the request waiting on its channel.
  /// Never waits for room in the channel: the read loop serves every
  /// channel of the connection, and waiting on one would hold up all
  /// the others.
  async fn forward_response(
    &self,
    channel: Uuid,
    data: EncodedResponse<EncodedJsonMessage>,
  ) {
    // Expected after a request stopped waiting (timed out, or
    // its future was dropped): Periphery still answers it.
    let Some(response_channel) = self.responses.get(&channel).await
    else {
      debug!(
        "Failed to forward Response message | No response channel found at {channel}"
      );
      return;
    };
    match response_channel.try_send(data) {
      Ok(()) => {}
      // The request's future was dropped without removing its
      // channel. Removed here, as Periphery always follows up a
      // request with a ping or its response.
      Err(TrySendError::Closed) => {
        debug!(
          "Removing response channel {channel} | its request is gone"
        );
        self.responses.remove(&channel).await;
      }
      // A request reads its channel as the messages come (a ping
      // every 4 s, then the response), so it stopped reading.
      Err(TrySendError::Full) => warn!(
        "Dropped a Response message at {channel} | its request isn't reading its channel"
      ),
    }
  }

  /// Hands terminal data to the terminal's channel. Never waits for
  /// room in the channel, which would hold up every other channel of
  /// the connection (and with them the Server's requests) behind one
  /// terminal client which stops reading. A terminal whose client
  /// doesn't keep up (its channel is full), or is gone, is dropped:
  /// its channel removed, and Periphery told to stop forwarding it.
  async fn forward_terminal(
    &self,
    channel: Uuid,
    data: anyhow::Result<Vec<u8>>,
  ) {
    // Expected for the data Periphery still sends
    // after the terminal was dropped.
    let Some(terminal) = self.terminals.get(&channel).await else {
      debug!(
        "Failed to forward Terminal message | No terminal channel found at {channel}"
      );
      return;
    };
    match terminal.try_send(data) {
      Ok(()) => return,
      Err(TrySendError::Closed) => debug!(
        "Dropping terminal channel {channel} | its receiver is gone"
      ),
      Err(TrySendError::Full) => warn!(
        "Dropping terminal channel {channel} on Server {} | its client doesn't keep up with the output",
        self.args.id
      ),
    }
    self.terminals.remove(&channel).await;
    // Periphery stops forwarding a terminal on an error from Core,
    // as when its client disconnects. Spawned: the send waits for
    // room in the connection's send buffer.
    let sender = self.sender.clone();
    tokio::spawn(async move {
      let _ = sender
        .send_terminal(channel, Err(anyhow!("Client disconnected")))
        .await;
    });
  }

  pub fn set_connected(&self, connected: bool) {
    self.connected.store(connected, atomic::Ordering::Relaxed);
  }

  pub fn connected(&self) -> bool {
    self.connected.load(atomic::Ordering::Relaxed)
  }

  /// Polls connected 3 times (500ms in between) before bailing.
  pub async fn bail_if_not_connected(&self) -> anyhow::Result<()> {
    const POLL_TIMES: usize = 3;
    for i in 0..POLL_TIMES {
      if self.connected() {
        return Ok(());
      }
      if i < POLL_TIMES - 1 {
        tokio::time::sleep(Duration::from_millis(500)).await;
      }
    }
    if let Some(e) = self.error().await {
      Err(serror_into_anyhow_error(e))
    } else {
      Err(anyhow!("Server is not currently connected"))
    }
  }

  pub async fn error(&self) -> Option<mogh_error::Serror> {
    self.error.read().await.clone()
  }

  pub async fn set_error(&self, e: anyhow::Error) {
    let mut error = self.error.write().await;
    *error = Some(e.into());
  }

  pub async fn clear_error(&self) {
    let mut error = self.error.write().await;
    *error = None;
  }

  pub fn cancel(&self) {
    self.cancel.cancel();
  }
}

/// Ends the connection of `server` now when it is no connection of
/// the Server as it is saved ([PeripheryConnection::serves]), eg. its
/// Periphery logged in with a key which was replaced by hand since.
/// What a request to the Server does before it goes out
/// ([crate::periphery::PeripheryClient::new]), done at once: Core
/// connects again to a Server it connects to, and a Periphery which
/// connects to Core is dropped and logs in again, against the keys
/// saved now. Whether the connection was ended.
pub async fn replace_stale_connection(server: &Server) -> bool {
  let connections = periphery_connections();
  let Some(connection) = connections.get(&server.id).await else {
    return false;
  };
  let args = PeripheryConnectionArgs::from_server(server);
  if connection.serves(args) {
    return false;
  }
  let reconnecting = server.config.enabled
    && args.address.is_some()
    && args
      .spawn_client_connection(server.id.clone())
      .await
      .is_ok();
  if !reconnecting {
    connections.remove(&server.id).await;
  }
  true
}

/// `args` without the Periphery public keys they accept, to compare
/// the rest.
fn without_keys(
  args: PeripheryConnectionArgs<'_>,
) -> PeripheryConnectionArgs<'_> {
  PeripheryConnectionArgs {
    periphery_public_key: None,
    periphery_post_quantum: None,
    pending_public_key: None,
    pending_post_quantum: None,
    ..args
  }
}

/// The update pinning `key` on the Server `id`, only while it has
/// none: a key set meanwhile (by hand, or a concurrent login) is
/// kept. The key a Server without one logged in with: its first
/// outbound login, or an inbound one with a key of
/// 'periphery_public_keys', with the post-quantum key it proved.
/// Written under [key_pin_lock], after the check that no other Server
/// has the key.
fn pin_public_key_update(
  id: ObjectId,
  key: PeripheryKey<'_>,
) -> (Document, Document) {
  (
    doc! {
      "_id": id,
      "info.public_key": { "$in": ["", null] },
    },
    doc! { "$set": {
      "info.public_key": key.public_key,
      "info.public_key_post_quantum": key.post_quantum,
    } },
  )
}

/// The update pinning the post-quantum key of `key` on the Server
/// `id`, only while it has `key.public_key` (as its key, or with
/// `pending` as the next key of its rotation) with none pinned: one
/// pinned meanwhile is kept, and nothing is pinned for a key the
/// Server no longer has.
fn pin_post_quantum_update(
  id: ObjectId,
  key: PeripheryKey<'_>,
  pending: bool,
) -> (Document, Document) {
  let (public_key, post_quantum) = if pending {
    (
      "info.pending_public_key",
      "info.pending_public_key_post_quantum",
    )
  } else {
    ("info.public_key", "info.public_key_post_quantum")
  };
  let mut filter = doc! { "_id": id };
  filter.insert(public_key, key.public_key);
  filter.insert(post_quantum, doc! { "$in": ["", null] });
  let mut set = Document::new();
  set.insert(post_quantum, key.post_quantum);
  (filter, doc! { "$set": set })
}

/// Spawns the task making the next key of a key rotation, which an
/// inbound or outbound connection logged in with, the Server's key
/// ([crate::resource::promote_pending_public_key]).
fn spawn_promote_pending_public_key(id: String, public_key: String) {
  tokio::spawn(async move {
    match crate::resource::promote_pending_public_key(
      &id,
      &public_key,
    )
    .await
    {
      Ok(true) => info!(
        "Server {id} logged in with the next key of its key rotation, which is its Periphery public key from now on"
      ),
      Ok(false) => {}
      Err(e) => warn!(
        "Failed to store the rotated Periphery public key of Server {id} | {e:#}"
      ),
    }
  });
}

/// Spawn task to set the 'attempted_public_key'
/// for easy manual connection acceptance later on.
fn spawn_update_attempted_public_key(
  id: String,
  public_key: impl Into<Option<String>>,
) {
  let public_key = public_key.into();
  tokio::spawn(async move {
    if let Err(e) = update_one_by_id(
      &db_client().servers,
      &id,
      doc! {
        "$set": {
          "info.attempted_public_key": &public_key.as_deref().unwrap_or_default(),
        }
      },
      None,
    )
    .await
    {
      warn!(
        "Failed to update attempted public_key for Server {id} | {e:?}"
      );
    };
  });
}

#[cfg(test)]
mod tests {
  use encoding::Response;

  use super::*;

  /// The fingerprint of a post-quantum key (of no real one: 32
  /// times `byte`).
  pub fn fingerprint(byte: u8) -> String {
    data_encoding::BASE64.encode(&[byte; 32])
  }

  /// A public key as it is, unchecked: no login of these tests runs
  /// a handshake.
  fn spki(key: &str) -> SpkiPublicKey {
    SpkiPublicKey::from(key.to_string())
  }

  /// The key a login proved, from its string form
  /// (`<key>` or `<key>.<fingerprint>`).
  fn proved(key: &str) -> HybridPublicKey {
    let key = PeripheryKey::split(key);
    HybridPublicKey {
      public_key: spki(key.public_key),
      post_quantum: optional_str(key.post_quantum).map(
        |fingerprint| {
          mogh_pki::pq::PqFingerprint::parse(fingerprint).unwrap()
        },
      ),
    }
  }

  /// The args of the Server `server-id` with these keys (no
  /// post-quantum keys), inbound without an `address`.
  fn server_args<'a>(
    address: Option<&'a str>,
    key: Option<&'a str>,
    pending: Option<&'a str>,
  ) -> PeripheryConnectionArgs<'a> {
    PeripheryConnectionArgs {
      id: "server-id",
      of_server: true,
      address,
      insecure_tls: false,
      periphery_public_key: key,
      periphery_post_quantum: None,
      pending_public_key: pending,
      pending_post_quantum: None,
    }
  }

  /// A Server's keys in memory, read and written as [ServerKeys]
  /// does on the database ([pin_public_key_update],
  /// [pin_post_quantum_update]).
  #[derive(Default)]
  struct FakeKeys {
    /// The Server's keys. None: no such Server.
    info: std::sync::Mutex<Option<ServerInfo>>,
    /// Another Server which has every key.
    holder: Option<String>,
    /// The Server's keys change to these right before the next
    /// write, as by somebody else in between.
    change: std::sync::Mutex<Option<ServerInfo>>,
    writes: std::sync::Mutex<Vec<String>>,
    attempted: std::sync::Mutex<Vec<String>>,
  }

  impl FakeKeys {
    fn of(info: ServerInfo) -> FakeKeys {
      FakeKeys {
        info: std::sync::Mutex::new(Some(info)),
        ..Default::default()
      }
    }
    fn info(&self) -> ServerInfo {
      self.info.lock().unwrap().clone().expect("no Server")
    }
    fn writes(&self) -> Vec<String> {
      self.writes.lock().unwrap().clone()
    }
    fn attempted(&self) -> Vec<String> {
      self.attempted.lock().unwrap().clone()
    }
    fn change_before_write(&self, info: ServerInfo) {
      *self.change.lock().unwrap() = Some(info);
    }
    /// The Server to write to, after the change waiting for it.
    fn written(
      &self,
    ) -> std::sync::MutexGuard<'_, Option<ServerInfo>> {
      let mut info = self.info.lock().unwrap();
      if let Some(change) = self.change.lock().unwrap().take() {
        *info = Some(change);
      }
      info
    }
  }

  impl LoginKeyStore for FakeKeys {
    async fn stored(
      &self,
      _id: &str,
    ) -> anyhow::Result<Option<ServerInfo>> {
      Ok(self.info.lock().unwrap().clone())
    }

    async fn holder(
      &self,
      _public_key: &str,
      _id: &str,
    ) -> anyhow::Result<Option<String>> {
      Ok(self.holder.clone())
    }

    async fn pin(
      &self,
      _id: &str,
      key: PeripheryKey<'_>,
      _outbound: bool,
    ) -> anyhow::Result<bool> {
      let mut info = self.written();
      let Some(info) = info.as_mut() else {
        return Ok(false);
      };
      if !info.public_key.is_empty() {
        return Ok(false);
      }
      info.public_key = key.public_key.to_string();
      info.public_key_post_quantum = key.post_quantum.to_string();
      self
        .writes
        .lock()
        .unwrap()
        .push(format!("pin {}", key.shown()));
      Ok(true)
    }

    async fn pin_post_quantum(
      &self,
      _id: &str,
      key: PeripheryKey<'_>,
      pending: bool,
    ) -> anyhow::Result<bool> {
      let mut info = self.written();
      let Some(info) = info.as_mut() else {
        return Ok(false);
      };
      let (public_key, post_quantum) = if pending {
        (
          &info.pending_public_key,
          &mut info.pending_public_key_post_quantum,
        )
      } else {
        (&info.public_key, &mut info.public_key_post_quantum)
      };
      if public_key != key.public_key || !post_quantum.is_empty() {
        return Ok(false);
      }
      *post_quantum = key.post_quantum.to_string();
      self.writes.lock().unwrap().push(format!(
        "pin_post_quantum {}{}",
        key.shown(),
        if pending { " pending" } else { "" }
      ));
      Ok(true)
    }

    fn attempted(&self, _id: &str, public_key: String) {
      self.attempted.lock().unwrap().push(public_key);
    }
  }

  pub fn test_connection() -> (
    Arc<PeripheryConnection>,
    BufferedReceiver<EncodedTransportMessage>,
  ) {
    PeripheryConnection::new(OwnedPeripheryConnectionArgs {
      id: String::from("server-id"),
      of_server: true,
      address: None,
      insecure_tls: false,
      periphery_public_key: None,
      periphery_post_quantum: None,
      pending_public_key: None,
      pending_post_quantum: None,
    })
  }

  pub fn response_message(channel: Uuid) -> TransportMessage {
    ResponseMessage::new(
      channel,
      Response::Ok(EncodedJsonMessage::from_vec(b"{}".to_vec()))
        .encode(),
    )
    .encode()
    .decode()
    .unwrap()
  }

  pub fn terminal_message(channel: Uuid) -> TransportMessage {
    periphery_client::transport::TerminalMessage::new(
      channel,
      Ok(b"output".to_vec()),
    )
    .encode()
    .decode()
    .unwrap()
  }

  #[tokio::test]
  async fn channels_whose_receiver_is_gone_are_removed() {
    let (connection, _receiver) = test_connection();

    let channel = Uuid::new_v4();
    let (sender, receiver) = transport::channel::channel();
    connection.responses.insert(channel, sender).await;
    drop(receiver);
    connection
      .handle_incoming_message(response_message(channel))
      .await;
    assert!(connection.responses.get(&channel).await.is_none());

    let channel = Uuid::new_v4();
    let (sender, receiver) = transport::channel::channel();
    connection.terminals.insert(channel, sender).await;
    drop(receiver);
    connection
      .handle_incoming_message(terminal_message(channel))
      .await;
    assert!(connection.terminals.get(&channel).await.is_none());
  }

  #[tokio::test]
  async fn a_terminal_which_does_not_keep_up_is_dropped() {
    let (connection, mut to_periphery) = test_connection();
    let channel = Uuid::new_v4();
    // Never read.
    let (sender, _receiver) = transport::channel::channel();
    connection.terminals.insert(channel, sender).await;
    // Fills the channel, then one more: none of it waits.
    let fill = async {
      for _ in 0..=1_024 {
        connection
          .handle_incoming_message(terminal_message(channel))
          .await;
      }
    };
    tokio::time::timeout(Duration::from_secs(5), fill)
      .await
      .expect("the read loop waited on the terminal");
    assert!(connection.terminals.get(&channel).await.is_none());

    // And Periphery is told to stop forwarding it.
    let message = tokio::time::timeout(
      Duration::from_secs(5),
      to_periphery.recv(),
    )
    .await
    .unwrap()
    .unwrap();
    let TransportMessage::Terminal(message) =
      message.decode().unwrap()
    else {
      panic!("expected terminal data");
    };
    let WithChannel {
      channel: stopped,
      data,
    } = message.decode().unwrap();
    assert_eq!(stopped, channel);
    assert!(data.is_err());
  }

  #[tokio::test]
  async fn a_full_response_channel_does_not_hold_up_the_read_loop() {
    let (connection, _receiver) = test_connection();
    let channel = Uuid::new_v4();
    let (sender, _receiver) = transport::channel::channel();
    connection.responses.insert(channel, sender).await;
    let fill = async {
      for _ in 0..=1_024 {
        connection
          .handle_incoming_message(response_message(channel))
          .await;
      }
    };
    tokio::time::timeout(Duration::from_secs(5), fill)
      .await
      .expect("the read loop waited on the response channel");
    // Kept: its request may still read it.
    assert!(connection.responses.get(&channel).await.is_some());
  }

  /// A socket to a peer which vanished: its sends and close wait
  /// forever, and its reads fail after `fail_after`.
  struct VanishedPeer {
    fail_after: Duration,
  }

  struct StalledWrites;

  struct FailingReads {
    fail_after: Duration,
  }

  impl Websocket for VanishedPeer {
    fn split(
      self,
    ) -> (
      impl transport::websocket::WebsocketSender,
      impl transport::websocket::WebsocketReceiver,
    ) {
      (
        StalledWrites,
        FailingReads {
          fail_after: self.fail_after,
        },
      )
    }

    async fn send(&mut self, _: bytes::Bytes) -> anyhow::Result<()> {
      std::future::pending().await
    }

    async fn close(&mut self) -> anyhow::Result<()> {
      std::future::pending().await
    }

    fn recv_inner(
      &mut self,
    ) -> transport::timeout::MaybeWithTimeout<
      impl Future<
        Output = anyhow::Result<
          transport::websocket::WebsocketMessage,
        >,
      > + Send,
    > {
      transport::timeout::MaybeWithTimeout::new(std::future::pending())
    }
  }

  impl transport::websocket::WebsocketSender for StalledWrites {
    async fn ping(&mut self) -> anyhow::Result<()> {
      std::future::pending().await
    }

    async fn send(&mut self, _: bytes::Bytes) -> anyhow::Result<()> {
      std::future::pending().await
    }

    async fn close(&mut self) -> anyhow::Result<()> {
      std::future::pending().await
    }
  }

  impl transport::websocket::WebsocketReceiver for FailingReads {
    type CloseFrame = ();

    fn set_cancel(&mut self, _: CancellationToken) {}

    async fn recv(
      &mut self,
    ) -> anyhow::Result<transport::websocket::WebsocketMessage> {
      tokio::time::sleep(self.fail_after).await;
      Err(anyhow!("Timed out waiting for Ping"))
    }
  }

  #[tokio::test]
  async fn a_vanished_peer_ends_the_connection_promptly() {
    let (connection, mut receiver) = test_connection();
    // A request waiting to go out, which the stalled send holds.
    connection
      .sender
      .send_request(Uuid::new_v4(), &"GetHealth")
      .await
      .unwrap();
    let started = std::time::Instant::now();
    let handle = connection.handle_socket(
      transport::websocket::session::test_session(VanishedPeer {
        fail_after: Duration::from_millis(100),
      }),
      &mut receiver,
    );
    let marked = async {
      // Marked disconnected once the read half fails,
      // while the close still waits.
      tokio::time::sleep(Duration::from_millis(50)).await;
      assert!(connection.connected());
      tokio::time::sleep(Duration::from_millis(500)).await;
      assert!(!connection.connected());
    };
    tokio::time::timeout(
      CLOSE_TIMEOUT + Duration::from_secs(2),
      async { tokio::join!(handle, marked) },
    )
    .await
    .expect("the stalled send held the connection");
    assert!(
      started.elapsed() < CLOSE_TIMEOUT + Duration::from_secs(1)
    );
    assert!(!connection.connected());
    // The read half's error is the one kept.
    let error = connection.error().await.unwrap();
    assert!(error.error.contains("Ping"), "{error:?}");
  }

  #[test]
  fn the_key_is_pinned_only_on_a_server_without_one() {
    let id = ObjectId::new();
    let fp = fingerprint(1);
    for post_quantum in ["", fp.as_str()] {
      let (filter, update) = pin_public_key_update(
        id,
        PeripheryKey {
          public_key: "MCow...",
          post_quantum,
        },
      );
      assert_eq!(
        filter,
        doc! { "_id": id, "info.public_key": { "$in": ["", null] } }
      );
      // With the post-quantum key the login proved, or none.
      assert_eq!(
        update,
        doc! { "$set": {
          "info.public_key": "MCow...",
          "info.public_key_post_quantum": post_quantum,
        } }
      );
    }
  }

  /// The post-quantum key a Periphery proves the first time is
  /// pinned only where the Server still has that key with none
  /// pinned: with its key, or with the next key of its rotation.
  #[test]
  fn the_post_quantum_key_is_pinned_only_where_none_is() {
    let id = ObjectId::new();
    let fp = fingerprint(1);
    let key = PeripheryKey {
      public_key: "MCow...",
      post_quantum: &fp,
    };
    let (filter, update) = pin_post_quantum_update(id, key, false);
    assert_eq!(
      filter,
      doc! {
        "_id": id,
        "info.public_key": "MCow...",
        "info.public_key_post_quantum": { "$in": ["", null] },
      }
    );
    assert_eq!(
      update,
      doc! { "$set": { "info.public_key_post_quantum": &fp } }
    );
    let (filter, update) = pin_post_quantum_update(id, key, true);
    assert_eq!(
      filter,
      doc! {
        "_id": id,
        "info.pending_public_key": "MCow...",
        "info.pending_public_key_post_quantum": { "$in": ["", null] },
      }
    );
    assert_eq!(
      update,
      doc! { "$set": { "info.pending_public_key_post_quantum": &fp } }
    );
  }

  #[test]
  fn a_key_pinned_since_login_needs_no_reconnect() {
    let (connection, _receiver) = test_connection();
    *connection.logged_in_key.write().unwrap() =
      Some(proved("logged-in-key"));
    let args = |key| PeripheryConnectionArgs {
      id: "server-id",
      of_server: true,
      address: None,
      insecure_tls: false,
      periphery_public_key: key,
      periphery_post_quantum: None,
      pending_public_key: None,
      pending_post_quantum: None,
    };
    assert!(
      connection
        .logged_in_key_still_accepted(args(Some("logged-in-key")))
    );
    // Another key: the args changed for real.
    assert!(
      !connection
        .logged_in_key_still_accepted(args(Some("other-key")))
    );
    assert!(!connection.logged_in_key_still_accepted(args(None)));
    // Anything else changed too.
    let moved = PeripheryConnectionArgs {
      address: Some("wss://periphery:8120"),
      ..args(Some("logged-in-key"))
    };
    assert!(!connection.logged_in_key_still_accepted(moved));
  }

  /// K4-5: `insecure_tls` is compared like the address, so turning
  /// it on or off replaces the outbound connection loop, which takes
  /// it once when spawned. Inbound Servers have no TLS of their own:
  /// the flag never changes their args.
  #[test]
  fn insecure_tls_changes_replace_the_outbound_connection() {
    let mut server = Server {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    server.config.address = String::from("https://periphery:8120");
    server.config.insecure_tls = true;
    let insecure = PeripheryConnectionArgs::from_server(&server);
    assert!(insecure.insecure_tls());
    let mut secure_server = server.clone();
    secure_server.config.insecure_tls = false;
    let secure = PeripheryConnectionArgs::from_server(&secure_server);
    assert!(!secure.insecure_tls());
    assert!(!secure.matches(insecure));
    assert!(insecure.matches(insecure.to_owned().borrow()));

    // Logged in with a key both accept: still a change to replace.
    let (connection, _receiver) = PeripheryConnection::new(insecure);
    *connection.logged_in_key.write().unwrap() = Some(proved("key"));
    fn with_key(
      args: PeripheryConnectionArgs<'_>,
    ) -> PeripheryConnectionArgs<'_> {
      PeripheryConnectionArgs {
        periphery_public_key: Some("key"),
        ..args
      }
    }
    assert!(
      !connection.logged_in_key_still_accepted(with_key(secure))
    );
    assert!(
      connection.logged_in_key_still_accepted(with_key(insecure))
    );

    // Inbound: no address, the flag is ignored.
    let mut inbound = server.clone();
    inbound.config.address = String::new();
    let inbound_insecure =
      PeripheryConnectionArgs::from_server(&inbound);
    let mut inbound_secure = inbound.clone();
    inbound_secure.config.insecure_tls = false;
    assert!(!inbound_insecure.insecure_tls());
    assert!(
      PeripheryConnectionArgs::from_server(&inbound_secure)
        .matches(inbound_insecure)
    );
  }

  /// A key rotation's steps: storing the next key keeps the
  /// connection, which logged in with the current one, and so does
  /// making the next key the key when the connection logged in with
  /// it. Completed while the connection runs on the previous key, the
  /// connection is replaced: Periphery logs in with its new key.
  #[test]
  fn a_key_rotation_keeps_the_connections_it_still_accepts() {
    let args = |key, pending| PeripheryConnectionArgs {
      id: "server-id",
      of_server: true,
      address: Some("wss://periphery:8120"),
      insecure_tls: false,
      periphery_public_key: key,
      periphery_post_quantum: None,
      pending_public_key: pending,
      pending_post_quantum: None,
    };
    let connection = |args: PeripheryConnectionArgs<'_>,
                      key: &str| {
      let (connection, receiver) = PeripheryConnection::new(args);
      *connection.logged_in_key.write().unwrap() = Some(proved(key));
      (connection, receiver)
    };
    let (on_current, _receiver) =
      connection(args(Some("current"), None), "current");
    assert!(on_current.logged_in_key_still_accepted(args(
      Some("current"),
      Some("next")
    )));
    let (rotating, _receiver) =
      connection(args(Some("current"), Some("next")), "current");
    assert!(
      !rotating
        .logged_in_key_still_accepted(args(Some("next"), None))
    );
    let (switched, _receiver) =
      connection(args(Some("current"), Some("next")), "next");
    assert!(
      switched.logged_in_key_still_accepted(args(Some("next"), None))
    );
  }

  /// K4-12, D-K7: Core's Periphery key gate over its whole table, in
  /// both connection directions.
  #[test]
  fn the_key_gate_refuses_every_key_it_does_not_know() {
    use KeyVerdict::*;
    let args = |address, key, pending| PeripheryConnectionArgs {
      id: "server-id",
      of_server: true,
      address,
      insecure_tls: false,
      periphery_public_key: key,
      periphery_post_quantum: None,
      pending_public_key: pending,
      pending_post_quantum: None,
    };
    let listed: &[&str] = &["listed-1", "listed-2"];
    for address in [None, Some("wss://periphery:8120")] {
      let pinned = args(address, Some("pinned"), None);
      let rotating = args(address, Some("pinned"), Some("next"));
      for list in [None, Some(listed)] {
        // Whether another Server has the key too doesn't matter to a
        // Server which has it: Servers sharing a pinned key (from
        // before the check) keep logging in.
        for taken in [false, true] {
          // Matching key, the pending key of a rotation.
          assert_eq!(
            key_verdict(pinned, "pinned", list, taken),
            Accept
          );
          assert_eq!(
            key_verdict(rotating, "pinned", list, taken),
            Accept
          );
          assert_eq!(
            key_verdict(rotating, "next", list, taken),
            Accept
          );
          // Any other key, also one of the list or a stale pending
          // one, is refused while the Server has a key.
          for wrong in ["other", "listed-1", "next"] {
            assert_eq!(
              key_verdict(pinned, wrong, list, taken),
              Refuse,
              "{wrong}"
            );
          }
          assert_eq!(
            key_verdict(rotating, "other", list, taken),
            Refuse
          );
          assert_eq!(
            key_verdict(rotating, "listed-2", list, taken),
            Refuse
          );
        }
      }
    }
    // Unpinned outbound: the first login is trusted, and its key
    // pinned (D-K7), unless another Server has the key.
    let outbound = args(Some("wss://periphery:8120"), None, None);
    for list in [None, Some(listed)] {
      assert_eq!(
        key_verdict(outbound, "anything", list, false),
        AcceptAndPin
      );
      assert_eq!(
        key_verdict(outbound, "anything", list, true),
        RefuseTaken
      );
    }
    // Unpinned inbound: only a listed key, pinned at login, unless
    // another Server has it.
    let inbound = args(None, None, None);
    for taken in [false, true] {
      assert_eq!(
        key_verdict(inbound, "anything", None, taken),
        Refuse
      );
      assert_eq!(
        key_verdict(inbound, "listed-1", None, taken),
        Refuse
      );
      assert_eq!(
        key_verdict(inbound, "other", Some(listed), taken),
        Refuse
      );
      assert_eq!(
        key_verdict(inbound, "anything", Some(&[]), taken),
        Refuse
      );
    }
    assert_eq!(
      key_verdict(inbound, "listed-2", Some(listed), false),
      AcceptAndPin
    );
    assert_eq!(
      key_verdict(inbound, "listed-2", Some(listed), true),
      RefuseTaken
    );
    // A Builder's connection pins nothing (its id is no Server's).
    let builder = PeripheryConnectionArgs {
      of_server: false,
      ..outbound
    };
    for taken in [false, true] {
      assert_eq!(
        key_verdict(builder, "anything", None, taken),
        Accept
      );
    }
  }

  /// D-K7: a Server pointed at the address of a Periphery another
  /// Server has, its own key cleared, can't take that Periphery over:
  /// its first login, with that Periphery's key, is refused (and
  /// nothing pinned), while the Server with the key logs in as
  /// before. A Periphery with a key of its own at that address is
  /// pinned.
  #[test]
  fn a_retargeted_server_cannot_take_over_a_pinned_periphery() {
    let mut prod = Server {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    prod.config.address = String::from("https://10.0.0.5:8120");
    prod.info.public_key = String::from("prod-key");
    let mut mine = prod.clone();
    mine.id = ObjectId::new().to_hex();
    mine.info.public_key = String::new();

    let prod_args = PeripheryConnectionArgs::from_server(&prod);
    let mine_args = PeripheryConnectionArgs::from_server(&mine);
    // `taken` as the validator looks it up: prod has "prod-key".
    assert_eq!(
      key_verdict(prod_args, "prod-key", None, false),
      KeyVerdict::Accept
    );
    assert_eq!(
      key_verdict(mine_args, "prod-key", None, true),
      KeyVerdict::RefuseTaken
    );
    assert_eq!(
      key_verdict(mine_args, "own-key", None, false),
      KeyVerdict::AcceptAndPin
    );
  }

  /// D-K7: the error of a login refused as another Server has the
  /// key names no Server; it is named in it for a user who can read
  /// that Server.
  #[test]
  fn a_taken_key_error_names_the_server_only_when_asked() {
    let e = key_taken_login_error("MCowBQ...");
    let mut err = Serror::from(&e);
    let text = format!("{err:?}");
    assert!(text.contains("MCowBQ..."), "{text}");
    assert!(text.contains("another Server has already"), "{text}");
    assert!(mentions_key_holder(&err));
    let other = Serror::from(&anyhow!("Connection refused"));
    assert!(!mentions_key_holder(&other));

    name_key_holder(&mut err, "prod-db");
    let named = format!("{err:?}");
    assert!(
      named.contains(
        "MCowBQ..., which the Server 'prod-db' has already."
      ),
      "{named}"
    );
    assert!(!mentions_key_holder(&err));
    // The rest is kept.
    assert_eq!(
      err.error,
      "Core failed to validate Periphery public key"
    );
  }

  /// The next key of a rotation is accepted as well as the Server's
  /// key, in both connection directions: Periphery switches to it
  /// before Core hears back. Each with the post-quantum key pinned
  /// with it (the rotation stored the one Periphery told for its
  /// next key).
  #[tokio::test]
  async fn the_next_key_of_a_rotation_is_accepted() {
    let (current_fp, next_fp, other_fp) =
      (fingerprint(1), fingerprint(2), fingerprint(3));
    let current = format!("current.{current_fp}");
    let next = format!("next.{next_fp}");
    for address in [None, Some("wss://periphery:8120")] {
      let args = server_args(address, Some("current"), Some("next"));
      let keys = FakeKeys::of(ServerInfo {
        public_key: "current".into(),
        public_key_post_quantum: current_fp.clone(),
        pending_public_key: "next".into(),
        pending_public_key_post_quantum: next_fp.clone(),
        ..Default::default()
      });
      let logged_in =
        args.check(&keys, proved(&current)).await.unwrap();
      assert_eq!(logged_in.public_key, proved(&current));
      assert!(!logged_in.pending);
      let logged_in = args.check(&keys, proved(&next)).await.unwrap();
      assert_eq!(logged_in.public_key, proved(&next));
      // The next key: it becomes the Server's key.
      assert!(logged_in.pending);
      // Neither without the post-quantum key pinned with it.
      for wrong in [
        String::from("current"),
        String::from("next"),
        format!("current.{next_fp}"),
        format!("next.{other_fp}"),
      ] {
        let e = args.check(&keys, proved(&wrong)).await.unwrap_err();
        assert!(
          format!("{e:#}")
            .contains("post-quantum key pinned with it"),
          "{wrong}: {e:#}"
        );
      }
      assert!(keys.writes().is_empty());
      // Without a rotation the next key is no key of the Server.
      let keys = FakeKeys::of(ServerInfo {
        public_key: "current".into(),
        public_key_post_quantum: current_fp.clone(),
        ..Default::default()
      });
      assert!(args.check(&keys, proved(&current)).await.is_ok());
      assert!(args.check(&keys, proved(&next)).await.is_err());
      assert_eq!(keys.attempted(), std::slice::from_ref(&next));
    }

    // A next key stored without a post-quantum key (told by a
    // Periphery which had none): the one the login with it proves
    // is pinned with it, and comes along when it becomes the key.
    let args = server_args(None, Some("current"), Some("next"));
    let keys = FakeKeys::of(ServerInfo {
      public_key: "current".into(),
      pending_public_key: "next".into(),
      ..Default::default()
    });
    let logged_in = args.check(&keys, proved(&next)).await.unwrap();
    assert!(logged_in.pending);
    assert_eq!(logged_in.public_key.to_string(), next);
    assert_eq!(
      keys.writes(),
      [format!("pin_post_quantum {next} pending")]
    );
    let info = keys.info();
    assert_eq!(info.pending_public_key_post_quantum, next_fp);
    assert_eq!(info.public_key_post_quantum, "");

    // Stored without one beside a key which has one pinned (a
    // rotation begun before post-quantum keys were pinned): no login
    // with the next key is accepted on Core's word, whatever it
    // proves, as the next key would become the Server's key and
    // take the post-quantum key off it. What it proved is kept for
    // an admin to accept.
    for address in [None, Some("wss://periphery:8120")] {
      let args = server_args(address, Some("current"), Some("next"));
      let keys = FakeKeys::of(ServerInfo {
        public_key: "current".into(),
        public_key_post_quantum: current_fp.clone(),
        pending_public_key: "next".into(),
        ..Default::default()
      });
      let attempts = [String::from("next"), next.clone()];
      for attempt in &attempts {
        let e = args.check(&keys, proved(attempt)).await.unwrap_err();
        let e = format!("{e:#}");
        assert!(
          e.contains(
            "Periphery proved the public key next, the next key of the Server's key rotation, which Core stored without a post-quantum key while the Server's key has one pinned"
          ),
          "{e}"
        );
        assert!(
          e.contains("accept the key it logged in with"),
          "{e}"
        );
        assert!(e.contains("rotate the Server's key again"), "{e}");
      }
      assert_eq!(keys.attempted(), attempts);
      assert!(keys.writes().is_empty());
      // The Server's key logs in as before.
      assert!(args.check(&keys, proved(&current)).await.is_ok());
      // Given with the next key in the Core config, the fingerprint
      // is the operator's word: accepted, and pinned with it.
      let listed = [proved(&next)];
      let logged_in = args
        .check_listed(&keys, proved(&next), Some(&listed))
        .await
        .unwrap();
      assert!(logged_in.pending);
      assert_eq!(
        keys.writes(),
        [format!("pin_post_quantum {next} pending")]
      );
    }
  }

  /// A Periphery is held to the post-quantum key it proved first:
  /// pinned with the Server's key at that login, it has to be proved
  /// at every login after it. Whoever holds the X25519 key alone
  /// (one who broke it, a copy of the key from before v2.4) is
  /// refused, and what they proved is kept for an admin to see.
  #[tokio::test]
  async fn a_periphery_is_held_to_the_post_quantum_key_it_proved() {
    let (fp, other) = (fingerprint(1), fingerprint(2));
    let hybrid = format!("key.{fp}");
    for address in [None, Some("wss://periphery:8120")] {
      let args = server_args(address, Some("key"), None);
      let keys = FakeKeys::of(ServerInfo {
        public_key: "key".into(),
        ..Default::default()
      });
      // Without a post-quantum key (a Periphery before v2.4): the
      // X25519 key alone is accepted, as before, and nothing pinned.
      for _ in 0..2 {
        let logged_in =
          args.check(&keys, proved("key")).await.unwrap();
        assert_eq!(logged_in.public_key, proved("key"));
        assert!(!logged_in.pending);
      }
      assert!(keys.writes().is_empty());
      // The first login which proves one pins it.
      let logged_in =
        args.check(&keys, proved(&hybrid)).await.unwrap();
      assert_eq!(logged_in.public_key, proved(&hybrid));
      assert_eq!(
        keys.writes(),
        [format!("pin_post_quantum {hybrid}")]
      );
      assert_eq!(keys.info().public_key_post_quantum, fp);
      // From then on both are required, and nothing is written.
      assert!(args.check(&keys, proved(&hybrid)).await.is_ok());
      let none = args.check(&keys, proved("key")).await.unwrap_err();
      let none = format!("{none:#}");
      assert!(none.contains("it proved none"), "{none}");
      assert!(none.contains(&fp), "{none}");
      assert!(
        none.contains("accept the key it logged in with"),
        "{none}"
      );
      let another = format!("key.{other}");
      let e = args.check(&keys, proved(&another)).await.unwrap_err();
      let e = format!("{e:#}");
      assert!(e.contains("it proved another one"), "{e}");
      assert!(e.contains(&other), "{e}");
      assert_eq!(keys.writes().len(), 1);
      assert_eq!(keys.info().public_key_post_quantum, fp);
      // What the refused logins proved, for the Server's page.
      assert_eq!(keys.attempted(), [String::from("key"), another]);
    }
  }

  /// The key of a Server's first login is pinned with the
  /// post-quantum key that login proved: outbound the key of the
  /// Periphery at its address, inbound a key of
  /// 'periphery_public_keys'.
  #[tokio::test]
  async fn the_first_login_pins_both_keys() {
    let fp = fingerprint(1);
    let hybrid = format!("key.{fp}");
    let args = server_args(Some("wss://periphery:8120"), None, None);
    for first in ["key", hybrid.as_str()] {
      let keys = FakeKeys::of(ServerInfo::default());
      let logged_in = args.check(&keys, proved(first)).await.unwrap();
      assert_eq!(logged_in.public_key, proved(first));
      assert!(!logged_in.pending);
      assert_eq!(keys.writes(), [format!("pin {first}")]);
      let info = keys.info();
      assert_eq!(info.public_key, "key");
      assert_eq!(
        info.public_key_post_quantum,
        PeripheryKey::split(first).post_quantum
      );
      // The same connection args (the outbound loop keeps them):
      // the next login is checked against what is stored now.
      let e = args.check(&keys, proved("other")).await.unwrap_err();
      assert!(format!("{e:#}").contains("other is invalid"), "{e:#}");
      assert!(args.check(&keys, proved(first)).await.is_ok());
      assert_eq!(keys.writes().len(), 1);
    }
    // A key another Server has is not pinned (D-K7), also with a
    // post-quantum key of its own.
    let keys = FakeKeys {
      holder: Some(String::from("other-server")),
      ..FakeKeys::of(ServerInfo::default())
    };
    let e = args.check(&keys, proved(&hybrid)).await.unwrap_err();
    assert!(format!("{e:#}").contains(KEY_TAKEN_BY), "{e:#}");
    assert!(keys.writes().is_empty());
    assert_eq!(keys.attempted(), std::slice::from_ref(&hybrid));
  }

  /// A login is checked against the keys stored on the Server at
  /// that moment, whatever its connection was made with: an outbound
  /// connection keeps its args for every reconnect.
  #[tokio::test]
  async fn a_login_is_checked_against_the_keys_stored_now() {
    let address = Some("wss://periphery:8120");
    // Made before the Server had a key: it pins no second one.
    let unpinned = server_args(address, None, None);
    let keys = FakeKeys::of(ServerInfo {
      public_key: "pinned".into(),
      ..Default::default()
    });
    assert!(unpinned.check(&keys, proved("pinned")).await.is_ok());
    assert!(unpinned.check(&keys, proved("other")).await.is_err());
    assert!(keys.writes().is_empty());
    assert_eq!(keys.info().public_key, "pinned");
    assert_eq!(keys.attempted(), [String::from("other")]);
    // Made with a key which was replaced since.
    let stale = server_args(address, Some("old"), None);
    assert!(stale.check(&keys, proved("pinned")).await.is_ok());
    assert!(stale.check(&keys, proved("old")).await.is_err());
    // Made before the post-quantum key was set by hand.
    let fp = fingerprint(1);
    let keys = FakeKeys::of(ServerInfo {
      public_key: "pinned".into(),
      public_key_post_quantum: fp.clone(),
      ..Default::default()
    });
    assert!(stale.check(&keys, proved("pinned")).await.is_err());
    assert!(
      stale
        .check(&keys, proved(&format!("pinned.{fp}")))
        .await
        .is_ok()
    );
    // A Server which is gone: nothing logs in as it.
    let gone = FakeKeys::default();
    let e = stale.check(&gone, proved("pinned")).await.unwrap_err();
    assert!(
      format!("{e:#}").contains("doesn't exist anymore"),
      "{e:#}"
    );
  }

  /// The key a Server refuses is recorded as its attempted key the
  /// way it was proved, also for a Server Core connects to: with the
  /// post-quantum key, so an admin who accepts it pins both. Core's
  /// first look, at the X25519 key alone, refuses nothing: the
  /// verdict waits for the proof. A Periphery before v2.4 proves
  /// none, and is recorded with its X25519 key alone.
  #[tokio::test]
  async fn a_refused_key_is_recorded_with_its_post_quantum_key() {
    let (fp, other_fp) = (fingerprint(1), fingerprint(2));
    let other = format!("other.{other_fp}");
    for address in [None, Some("wss://periphery:8120")] {
      for stored in [
        ServerInfo {
          public_key: "key".into(),
          ..Default::default()
        },
        ServerInfo {
          public_key: "key".into(),
          public_key_post_quantum: fp.clone(),
          ..Default::default()
        },
      ] {
        let args = server_args(address, Some("key"), None);
        let keys = FakeKeys::of(stored);
        // The first look: every key goes on to its proof, and
        // nothing is recorded yet.
        for key in ["key", "other"] {
          args.validate_classical(&spki(key)).await.unwrap();
        }
        assert!(keys.attempted().is_empty());
        // Another key, proved with a post-quantum key (v2.4 on),
        // and without one (the handshake of a version before).
        for refused in [other.as_str(), "other"] {
          let e =
            args.check(&keys, proved(refused)).await.unwrap_err();
          assert!(
            format!("{e:#}")
              .contains(&format!("{refused} is invalid")),
            "{e:#}"
          );
        }
        assert_eq!(
          keys.attempted(),
          [other.clone(), String::from("other")]
        );
        assert!(keys.writes().is_empty());
      }
    }
  }

  /// The key set on a Server by hand decides the post-quantum key
  /// too: set alone it pins none (the next one proved is pinned),
  /// set with a fingerprint it requires that one.
  #[tokio::test]
  async fn a_key_set_by_hand_names_the_post_quantum_key_or_none() {
    let (fp, new_fp) = (fingerprint(1), fingerprint(2));
    let args = server_args(None, Some("key"), None);
    // `UpdateServerPublicKey` with the key alone, after the
    // Periphery lost its post-quantum key and made a new one.
    let keys = FakeKeys::of(ServerInfo {
      public_key: "key".into(),
      public_key_post_quantum: String::new(),
      ..Default::default()
    });
    let hybrid = format!("key.{new_fp}");
    assert!(args.check(&keys, proved(&hybrid)).await.is_ok());
    assert_eq!(keys.info().public_key_post_quantum, new_fp);
    // With the fingerprint: required from the first login on.
    let keys = FakeKeys::of(ServerInfo {
      public_key: "key".into(),
      public_key_post_quantum: fp.clone(),
      ..Default::default()
    });
    assert!(args.check(&keys, proved(&hybrid)).await.is_err());
    assert!(args.check(&keys, proved("key")).await.is_err());
    assert!(
      args
        .check(&keys, proved(&format!("key.{fp}")))
        .await
        .is_ok()
    );
    assert!(keys.writes().is_empty());
    // A stored fingerprint which reads as none (the database edited
    // by hand) is one nothing proves: required all the same.
    let keys = FakeKeys::of(ServerInfo {
      public_key: "key".into(),
      public_key_post_quantum: "not-a-fingerprint".into(),
      ..Default::default()
    });
    for key in ["key", hybrid.as_str()] {
      assert!(args.check(&keys, proved(key)).await.is_err(), "{key}");
    }
    assert!(keys.writes().is_empty());
  }

  /// Pinning is check then write, and the write only takes on the
  /// Server as it was checked: when its keys changed in between
  /// (set by hand, another login), the login is decided again,
  /// against what is stored then.
  #[tokio::test]
  async fn a_pin_which_lost_a_race_is_decided_again() {
    let (fp, other_fp) = (fingerprint(1), fingerprint(2));
    let hybrid = format!("key.{fp}");
    let outbound =
      server_args(Some("wss://periphery:8120"), None, None);
    // The first login, while another key is set by hand.
    let keys = FakeKeys::of(ServerInfo::default());
    keys.change_before_write(ServerInfo {
      public_key: "other".into(),
      ..Default::default()
    });
    let e = outbound.check(&keys, proved(&hybrid)).await.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    assert!(keys.writes().is_empty());
    assert_eq!(keys.info().public_key, "other");
    // The first login, while the same key is pinned by another
    // login: accepted against it.
    let keys = FakeKeys::of(ServerInfo::default());
    keys.change_before_write(ServerInfo {
      public_key: "key".into(),
      public_key_post_quantum: fp.clone(),
      ..Default::default()
    });
    assert!(outbound.check(&keys, proved(&hybrid)).await.is_ok());
    assert!(keys.writes().is_empty());
    // The first post-quantum key, while another one is pinned.
    let pinned = server_args(None, Some("key"), None);
    let keys = FakeKeys::of(ServerInfo {
      public_key: "key".into(),
      ..Default::default()
    });
    keys.change_before_write(ServerInfo {
      public_key: "key".into(),
      public_key_post_quantum: other_fp.clone(),
      ..Default::default()
    });
    let e = pinned.check(&keys, proved(&hybrid)).await.unwrap_err();
    assert!(
      format!("{e:#}").contains("it proved another one"),
      "{e:#}"
    );
    assert!(keys.writes().is_empty());
    assert_eq!(keys.info().public_key_post_quantum, other_fp);
  }

  /// Where the post-quantum key of a Periphery is pinned: on its
  /// Server (or in its Builder's config), and with the key in
  /// 'periphery_public_keys', by every entry of the key which has a
  /// fingerprint.
  #[test]
  fn the_post_quantum_pin_of_a_key() {
    let (fp, listed_fp) = (fingerprint(1), fingerprint(2));
    let parsed =
      |fp: &str| mogh_pki::pq::PqFingerprint::parse(fp).unwrap();
    let args = PeripheryConnectionArgs {
      periphery_post_quantum: Some(&fp),
      pending_post_quantum: Some(&listed_fp),
      ..server_args(None, Some("key"), Some("next"))
    };
    assert_eq!(own_post_quantum_pin(args, "key"), Some(parsed(&fp)));
    assert_eq!(
      own_post_quantum_pin(args, "next"),
      Some(parsed(&listed_fp))
    );
    assert_eq!(own_post_quantum_pin(args, "other"), None);
    let unpinned = server_args(None, Some("key"), Some("next"));
    assert_eq!(own_post_quantum_pin(unpinned, "key"), None);
    assert_eq!(own_post_quantum_pin(unpinned, "next"), None);
    // What reads as no fingerprint is one nothing proves.
    let broken = PeripheryConnectionArgs {
      periphery_post_quantum: Some("x"),
      ..unpinned
    };
    assert_eq!(
      own_post_quantum_pin(broken, "key"),
      Some(unprovable_fingerprint())
    );

    let listed = [
      proved("key"),
      proved(&format!("key.{listed_fp}")),
      proved("plain"),
      proved(&format!("key.{fp}")),
    ];
    assert_eq!(
      listed_post_quantum_pins(Some(&listed), "key"),
      [parsed(&listed_fp), parsed(&fp)]
    );
    assert!(
      listed_post_quantum_pins(Some(&listed), "plain").is_empty()
    );
    assert!(
      listed_post_quantum_pins(Some(&listed), "other").is_empty()
    );
    assert!(listed_post_quantum_pins(None, "key").is_empty());
  }

  /// The error of a login refused for a fingerprint of
  /// 'periphery_public_keys' says where the fingerprint comes from,
  /// and not to accept the key on the Server: that is refused too.
  fn refused_by_the_core_config(e: anyhow::Error) -> String {
    let e = format!("{e:#}");
    assert!(
      e.contains(
        "which Core accepts, but not the post-quantum key pinned with it in the Core config's 'periphery_public_keys'"
      ),
      "{e}"
    );
    assert!(
      e.contains(
        "The fingerprint comes from 'periphery_public_keys' in the Core config"
      ),
      "{e}"
    );
    assert!(!e.contains("accept the key it logged in with"), "{e}");
    e
  }

  /// The fingerprints given with a key in the Core config's
  /// 'periphery_public_keys' are required of the Periphery which
  /// logs in with that key: one of them, also where the key is
  /// listed without one as well.
  #[tokio::test]
  async fn a_listed_key_is_held_to_the_fingerprints_listed_for_it() {
    let (fp1, fp2, fp3) =
      (fingerprint(1), fingerprint(2), fingerprint(3));
    let key = |fp: &str| format!("key.{fp}");
    // An inbound Server without a key: a listed key lets it in, and
    // is pinned.
    let args = server_args(None, None, None);

    // `[K, K.F]`: the entry without a fingerprint loosens nothing.
    let listed = [proved("key"), proved(&key(&fp1))];
    for refused in [String::from("key"), key(&fp2)] {
      let keys = FakeKeys::of(ServerInfo::default());
      let e = args
        .check_listed(&keys, proved(&refused), Some(&listed))
        .await
        .unwrap_err();
      let e = refused_by_the_core_config(e);
      assert!(e.contains(&format!("({fp1})")), "{e}");
      assert!(keys.writes().is_empty(), "{refused}");
      assert_eq!(keys.attempted(), [refused]);
    }
    let keys = FakeKeys::of(ServerInfo::default());
    let logged_in = args
      .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
      .await
      .unwrap();
    assert_eq!(logged_in.public_key, proved(&key(&fp1)));
    assert_eq!(keys.writes(), [format!("pin {}", key(&fp1))]);

    // `[K.F1, K.F2]`: either one, and no other.
    let listed = [proved(&key(&fp1)), proved(&key(&fp2))];
    for accepted in [key(&fp1), key(&fp2)] {
      let keys = FakeKeys::of(ServerInfo::default());
      args
        .check_listed(&keys, proved(&accepted), Some(&listed))
        .await
        .unwrap();
      assert_eq!(keys.writes(), [format!("pin {accepted}")]);
    }
    for refused in [String::from("key"), key(&fp3)] {
      let keys = FakeKeys::of(ServerInfo::default());
      let e = args
        .check_listed(&keys, proved(&refused), Some(&listed))
        .await
        .unwrap_err();
      let e = refused_by_the_core_config(e);
      assert!(e.contains(&format!("({fp1} or {fp2})")), "{e}");
      assert!(keys.writes().is_empty(), "{refused}");
    }

    // Listed without a fingerprint only: the X25519 key alone, and
    // the post-quantum key it proves is pinned with it, as before.
    let listed = [proved("key"), proved(&format!("other.{fp1}"))];
    for first in [String::from("key"), key(&fp2)] {
      let keys = FakeKeys::of(ServerInfo::default());
      args
        .check_listed(&keys, proved(&first), Some(&listed))
        .await
        .unwrap();
      assert_eq!(keys.writes(), [format!("pin {first}")]);
    }
  }

  /// A fingerprint given with a key in 'periphery_public_keys' goes
  /// before the one saved on a Server with that key, in both
  /// connection directions: the listed pair is accepted, the saved
  /// one alone is refused, and what is saved stays as it is. A
  /// Builder's own fingerprint is given too, and holds beside the
  /// listed ones.
  #[tokio::test]
  async fn a_listed_fingerprint_goes_before_the_saved_one() {
    let (fp1, fp2, fp3) =
      (fingerprint(1), fingerprint(2), fingerprint(3));
    let key = |fp: &str| format!("key.{fp}");
    let listed = [proved(&key(&fp1))];
    for address in [None, Some("wss://periphery:8120")] {
      let args = server_args(address, Some("key"), None);
      let saved = || {
        FakeKeys::of(ServerInfo {
          public_key: "key".into(),
          public_key_post_quantum: fp3.clone(),
          ..Default::default()
        })
      };
      // The listed pair, which the Server saved another one for.
      let keys = saved();
      args
        .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
        .await
        .unwrap();
      assert!(keys.writes().is_empty());
      assert_eq!(keys.info().public_key_post_quantum, fp3);
      assert!(keys.attempted().is_empty());
      // The saved pair, which the list doesn't give.
      for refused in [key(&fp3), String::from("key")] {
        let keys = saved();
        let e = args
          .check_listed(&keys, proved(&refused), Some(&listed))
          .await
          .unwrap_err();
        refused_by_the_core_config(e);
        assert!(keys.writes().is_empty());
        assert_eq!(keys.info().public_key_post_quantum, fp3);
        assert_eq!(keys.attempted(), [refused]);
      }
      // Without a fingerprint listed for the key (no list, the key
      // listed alone, or another key listed): the saved one decides.
      let unrelated =
        [proved("key"), proved(&format!("other.{fp1}"))];
      for listed in [None, Some(unrelated.as_slice())] {
        let keys = saved();
        args
          .check_listed(&keys, proved(&key(&fp3)), listed)
          .await
          .unwrap();
        let e = args
          .check_listed(&keys, proved(&key(&fp1)), listed)
          .await
          .unwrap_err();
        let e = format!("{e:#}");
        assert!(
          e.contains("accept the key it logged in with"),
          "{e}"
        );
        assert!(!e.contains("periphery_public_keys"), "{e}");
      }
      // Nothing saved yet: only a listed one is taken, and pinned.
      let keys = FakeKeys::of(ServerInfo {
        public_key: "key".into(),
        ..Default::default()
      });
      let e = args
        .check_listed(&keys, proved(&key(&fp2)), Some(&listed))
        .await
        .unwrap_err();
      refused_by_the_core_config(e);
      assert!(keys.writes().is_empty());
      args
        .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
        .await
        .unwrap();
      assert_eq!(
        keys.writes(),
        [format!("pin_post_quantum {}", key(&fp1))]
      );
    }

    // The next key of a rotation is held to the list as well.
    let args = server_args(None, Some("current"), Some("key"));
    let rotating = || {
      FakeKeys::of(ServerInfo {
        public_key: "current".into(),
        pending_public_key: "key".into(),
        pending_public_key_post_quantum: fp3.clone(),
        ..Default::default()
      })
    };
    let keys = rotating();
    let logged_in = args
      .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
      .await
      .unwrap();
    assert!(logged_in.pending);
    let e = args
      .check_listed(&rotating(), proved(&key(&fp3)), Some(&listed))
      .await
      .unwrap_err();
    refused_by_the_core_config(e);

    // A Builder whose config gives the key with a fingerprint: that
    // one, and one of the listed ones.
    let keys = FakeKeys::default();
    let builder = |post_quantum| PeripheryConnectionArgs {
      id: "builder-id",
      of_server: false,
      periphery_post_quantum: post_quantum,
      ..server_args(Some("wss://periphery:8120"), Some("key"), None)
    };
    builder(Some(&fp1))
      .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
      .await
      .unwrap();
    builder(None)
      .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
      .await
      .unwrap();
    let e = builder(None)
      .check_listed(&keys, proved(&key(&fp3)), Some(&listed))
      .await
      .unwrap_err();
    refused_by_the_core_config(e);
    // Its own one and the listed one differ: nothing proves both.
    let e = builder(Some(&fp3))
      .check_listed(&keys, proved(&key(&fp3)), Some(&listed))
      .await
      .unwrap_err();
    refused_by_the_core_config(e);
    let e = builder(Some(&fp3))
      .check_listed(&keys, proved(&key(&fp1)), Some(&listed))
      .await
      .unwrap_err();
    let e = format!("{e:#}");
    assert!(
      e.contains("fix the fingerprint given with the key in the Builder's config"),
      "{e}"
    );
    assert!(keys.writes().is_empty());
    assert!(keys.attempted().len() == 3, "{:?}", keys.attempted());
  }

  /// A key saved on a Server by hand agrees with the Core config: a
  /// fingerprint which is none of those 'periphery_public_keys' give
  /// for the key is refused, as no login could prove both.
  #[test]
  fn a_key_saved_by_hand_agrees_with_the_core_config() {
    let (fp1, fp2, fp3) =
      (fingerprint(1), fingerprint(2), fingerprint(3));
    let listed = [
      proved("key"),
      proved(&format!("key.{fp1}")),
      proved(&format!("key.{fp2}")),
      proved("plain"),
    ];
    let check = |listed: Option<&[HybridPublicKey]>, key: &str| {
      check_listed_post_quantum(listed, PeripheryKey::split(key))
    };
    for agrees in [
      format!("key.{fp1}"),
      format!("key.{fp2}"),
      // Without a fingerprint: the list decides at the login.
      String::from("key"),
      // A key listed without a fingerprint, or not at all.
      String::from("plain"),
      format!("plain.{fp3}"),
      format!("other.{fp3}"),
      String::new(),
    ] {
      check(Some(&listed), &agrees).unwrap();
    }
    check(None, &format!("key.{fp3}")).unwrap();
    let e = check(Some(&listed), &format!("key.{fp3}"))
      .unwrap_err()
      .to_string();
    assert_eq!(
      e,
      format!(
        "The Core config's 'periphery_public_keys' gives the public key key with another post-quantum key ({fp1} or {fp2}) than {fp3}, and a login with this key has to prove the one given there. If this is the right one, change the fingerprint in 'periphery_public_keys' (KOMODO_PERIPHERY_PUBLIC_KEYS) and restart Core"
      )
    );
  }

  /// A Builder's Periphery is held to the fingerprint given with the
  /// key in its config, and nothing is pinned for it: without one,
  /// the X25519 key alone decides.
  #[tokio::test]
  async fn a_builder_pins_only_the_post_quantum_key_it_is_given() {
    let (fp, other) = (fingerprint(1), fingerprint(2));
    let keys = FakeKeys::default();
    let builder = PeripheryConnectionArgs {
      id: "builder-id",
      of_server: false,
      ..server_args(Some("wss://periphery:8120"), Some("key"), None)
    };
    for key in [
      String::from("key"),
      format!("key.{fp}"),
      format!("key.{other}"),
    ] {
      assert!(
        builder.check(&keys, proved(&key)).await.is_ok(),
        "{key}"
      );
    }
    assert!(builder.check(&keys, proved("other")).await.is_err());
    let pinned = PeripheryConnectionArgs {
      periphery_post_quantum: Some(&fp),
      ..builder
    };
    assert!(
      pinned
        .check(&keys, proved(&format!("key.{fp}")))
        .await
        .is_ok()
    );
    for key in [String::from("key"), format!("key.{other}")] {
      assert!(
        pinned.check(&keys, proved(&key)).await.is_err(),
        "{key}"
      );
    }
    // Without a key: the Periphery at its address, as before.
    let unpinned = PeripheryConnectionArgs {
      periphery_public_key: None,
      ..builder
    };
    assert!(
      unpinned
        .check(&keys, proved(&format!("any.{fp}")))
        .await
        .is_ok()
    );
    assert!(keys.writes().is_empty());
  }

  /// A connection whose Periphery logged in with a key the Server
  /// no longer accepts ends as soon as it is looked at
  /// ([replace_stale_connection], which a key saved by hand calls):
  /// its Periphery logs in again, against the keys saved now. A
  /// connection the saved keys still accept stays.
  #[tokio::test]
  async fn a_connection_the_saved_key_no_longer_accepts_is_ended() {
    let (fp, other) = (fingerprint(1), fingerprint(2));
    let server = |id: &str, key: &str, post_quantum: &str| {
      let mut server = Server {
        id: id.to_string(),
        ..Default::default()
      };
      server.config.enabled = true;
      server.info.public_key = key.to_string();
      server.info.public_key_post_quantum = post_quantum.to_string();
      server
    };
    // The connection of the Server as it is, by a Periphery which
    // proved `key.<fp>`.
    let connect = async |server: &Server| {
      let (connection, _receiver) = periphery_connections()
        .insert(
          server.id.clone(),
          PeripheryConnectionArgs::from_server(server),
        )
        .await;
      *connection.logged_in_key.write().unwrap() =
        Some(proved(&format!("key.{fp}")));
      connection
    };
    let connected = async |id: &str| {
      periphery_connections().get(&id.to_string()).await.is_some()
    };

    // No connection: nothing to end.
    let id = "stale-connection-1";
    assert!(!replace_stale_connection(&server(id, "key", "")).await);

    // Saved since with what the connection proved (the key as it
    // was, the post-quantum key pinned at the login, or the pin
    // removed): it stays.
    let connection = connect(&server(id, "key", "")).await;
    for saved in [
      server(id, "key", ""),
      server(id, "key", &fp),
      server(id, "key", ""),
    ] {
      assert!(!replace_stale_connection(&saved).await);
    }
    assert!(connected(id).await);
    assert!(!connection.cancel.is_cancelled());

    // Another post-quantum key, another key, or none saved: ended.
    for (n, saved) in [
      server(id, "key", &other),
      server(id, "other", ""),
      server(id, "", ""),
    ]
    .into_iter()
    .enumerate()
    {
      let connection = connect(&server(id, "key", &fp)).await;
      assert!(replace_stale_connection(&saved).await, "{n}");
      assert!(!connected(id).await, "{n}");
      assert!(connection.cancel.is_cancelled(), "{n}");
    }

    // A disabled Server which Core connects to: ended, and Core
    // doesn't connect again.
    let id = "stale-connection-2";
    let outbound = |key: &str| {
      let mut server = server(id, key, "");
      server.config.enabled = false;
      server.config.address = String::from("wss://periphery:8120");
      server
    };
    let connection = connect(&outbound("key")).await;
    assert!(!replace_stale_connection(&outbound("key")).await);
    assert!(replace_stale_connection(&outbound("other")).await);
    assert!(!connected(id).await);
    assert!(connection.cancel.is_cancelled());
  }

  /// A connection which proved the post-quantum key pinned since
  /// (at its own login, or by hand) is still the Server's; one which
  /// didn't prove the one set by hand logs in again.
  #[test]
  fn a_post_quantum_key_pinned_since_login_needs_no_reconnect() {
    let (fp, other) = (fingerprint(1), fingerprint(2));
    let with = |key, post_quantum| PeripheryConnectionArgs {
      periphery_post_quantum: post_quantum,
      ..server_args(None, key, None)
    };
    let (connection, _receiver) =
      PeripheryConnection::new(with(Some("key"), None));
    *connection.logged_in_key.write().unwrap() =
      Some(proved(&format!("key.{fp}")));
    assert!(
      connection
        .logged_in_key_still_accepted(with(Some("key"), None))
    );
    assert!(
      connection
        .logged_in_key_still_accepted(with(Some("key"), Some(&fp)))
    );
    assert!(
      !connection.logged_in_key_still_accepted(with(
        Some("key"),
        Some(&other)
      ))
    );
    // Logged in with the X25519 key alone (a Periphery before v2.4).
    *connection.logged_in_key.write().unwrap() = Some(proved("key"));
    assert!(
      connection
        .logged_in_key_still_accepted(with(Some("key"), None))
    );
    assert!(
      !connection
        .logged_in_key_still_accepted(with(Some("key"), Some(&fp)))
    );
    // A fingerprint given with the key in 'periphery_public_keys'
    // goes before the saved one here too, as at a login.
    let listed = [proved(&format!("key.{fp}"))];
    for (logged_in, saved, accepted) in [
      (Some(&fp), Some(&other), true),
      (Some(&fp), None, true),
      (Some(&other), Some(&other), false),
      (None, None, false),
    ] {
      *connection.logged_in_key.write().unwrap() =
        Some(proved(&match logged_in {
          Some(fp) => format!("key.{fp}"),
          None => String::from("key"),
        }));
      assert_eq!(
        connection.still_accepted(
          with(Some("key"), saved.map(String::as_str)),
          Some(&listed)
        ),
        accepted,
        "{logged_in:?} {saved:?}"
      );
    }
    // The next key of a rotation, with its own.
    let rotating = PeripheryConnectionArgs {
      pending_public_key: Some("next"),
      pending_post_quantum: Some(&other),
      ..with(Some("key"), Some(&fp))
    };
    *connection.logged_in_key.write().unwrap() =
      Some(proved(&format!("next.{other}")));
    assert!(connection.logged_in_key_still_accepted(rotating));
    *connection.logged_in_key.write().unwrap() =
      Some(proved(&format!("next.{fp}")));
    assert!(!connection.logged_in_key_still_accepted(rotating));
    // A next key stored without one: accepted beside a key which
    // has none either, and not beside one which has, as at a login.
    for (key_fp, accepted) in
      [(None, true), (Some(fp.as_str()), false)]
    {
      let stored_without = PeripheryConnectionArgs {
        pending_public_key: Some("next"),
        ..with(Some("key"), key_fp)
      };
      for logged_in in [String::from("next"), format!("next.{other}")]
      {
        *connection.logged_in_key.write().unwrap() =
          Some(proved(&logged_in));
        assert_eq!(
          connection.logged_in_key_still_accepted(stored_without),
          accepted,
          "{logged_in} {key_fp:?}"
        );
      }
    }
  }

  #[tokio::test]
  async fn live_channels_get_their_messages() {
    let (connection, _receiver) = test_connection();
    let channel = Uuid::new_v4();
    let (sender, mut receiver) = transport::channel::channel();
    connection.responses.insert(channel, sender).await;
    connection
      .handle_incoming_message(response_message(channel))
      .await;
    assert!(receiver.recv().await.is_ok());
    assert!(connection.responses.get(&channel).await.is_some());
  }
}
