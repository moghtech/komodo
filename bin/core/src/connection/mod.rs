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
  server::{Server, ServerListItem},
  user::User,
};
use mogh_cache::CloneCache;
use mogh_error::{Serror, serror_into_anyhow_error};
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
    WebsocketSender as _,
  },
};
use uuid::Uuid;

use crate::{
  config::{core_keys, periphery_public_keys},
  resource::{key_pin_lock, may_name_server, server_with_key},
  state::db_client,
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
  periphery_public_key: Option<&'a str>,
  /// The next key of a Server key rotation in progress, accepted
  /// too (see [crate::resource::rotate_server_keys]).
  pending_public_key: Option<&'a str>,
}

impl PublicKeyValidator for PeripheryConnectionArgs<'_> {
  type ValidationResult = String;
  /// [key_verdict], with its side effects. A refused key is recorded
  /// as the Server's `attempted_public_key`, for an admin to accept by
  /// hand. A key pinned is pinned here, once Periphery proved it holds
  /// it (the handshake read: Periphery's `m2` / `m3`), under
  /// [key_pin_lock] with the check that no other Server has it.
  #[instrument("ValidatePeripheryPublicKey", skip(self))]
  async fn validate(
    &self,
    public_key: String,
  ) -> anyhow::Result<Self::ValidationResult> {
    let listed = periphery_public_keys().map(|keys| {
      keys.iter().map(|key| key.as_str()).collect::<Vec<_>>()
    });
    // Only a login which would pin looks for a Server with the key:
    // Servers which share a pinned key already keep logging in, and a
    // refused key needs no lookup.
    let would_pin =
      key_verdict(*self, &public_key, listed.as_deref(), false)
        == KeyVerdict::AcceptAndPin;
    let (_pin, holder) = if would_pin {
      let pin = key_pin_lock().lock().await;
      let holder = server_with_key(&public_key, Some(self.id))
        .await
        .context("Core failed to validate Periphery public key")?;
      (Some(pin), holder.map(|holder| holder.id))
    } else {
      (None, None)
    };
    match key_verdict(
      *self,
      &public_key,
      listed.as_deref(),
      holder.is_some(),
    ) {
      KeyVerdict::Accept => {
        key_holders().remove(&self.id.to_string()).await;
        Ok(public_key)
      }
      KeyVerdict::AcceptAndPin => {
        key_holders().remove(&self.id.to_string()).await;
        pin_public_key(self.id, &public_key, self.address.is_some())
          .await;
        Ok(public_key)
      }
      KeyVerdict::Refuse => {
        spawn_update_attempted_public_key(
          self.id.to_string(),
          Some(public_key.clone()),
        );
        Err(
          anyhow!("{public_key} is invalid")
            .context(
              "Ensure public key matches configured Periphery Public Key",
            )
            .context("Core failed to validate Periphery public key"),
        )
      }
      KeyVerdict::RefuseTaken => {
        if let Some(holder) = holder {
          key_holders().insert(self.id.to_string(), holder).await;
        }
        spawn_update_attempted_public_key(
          self.id.to_string(),
          Some(public_key.clone()),
        );
        Err(key_taken_login_error(&public_key))
      }
    }
  }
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
      pending_public_key: optional_str(
        &server.info.pending_public_key,
      ),
    }
  }

  pub fn from_url_builder(
    id: &'a str,
    config: &'a UrlBuilderConfig,
  ) -> Self {
    let address = optional_str(&config.address);
    Self {
      id,
      of_server: false,
      address,
      insecure_tls: address.is_some() && config.insecure_tls,
      periphery_public_key: optional_str(
        &config.periphery_public_key,
      ),
      pending_public_key: None,
    }
  }

  pub fn from_aws_builder(
    id: &'a str,
    address: &'a str,
    config: &'a AwsBuilderConfig,
  ) -> Self {
    Self {
      id,
      of_server: false,
      address: Some(address),
      insecure_tls: config.insecure_tls,
      periphery_public_key: optional_str(
        &config.periphery_public_key,
      ),
      pending_public_key: None,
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
      pending_public_key: self.pending_public_key.map(str::to_string),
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
  /// The next key of a Server key rotation in progress, accepted too.
  pub pending_public_key: Option<String>,
}

impl OwnedPeripheryConnectionArgs {
  pub fn borrow(&self) -> PeripheryConnectionArgs<'_> {
    PeripheryConnectionArgs {
      id: &self.id,
      of_server: self.of_server,
      address: self.address.as_deref(),
      insecure_tls: self.insecure_tls,
      periphery_public_key: self.periphery_public_key.as_deref(),
      pending_public_key: self.pending_public_key.as_deref(),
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
  /// The Periphery public key the connection logged in with.
  logged_in_key: std::sync::RwLock<Option<String>>,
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
    socket: &mut W,
    identifiers: ConnectionIdentifiers<'_>,
    should_close: bool,
  ) -> anyhow::Result<()> {
    let public_key = L::login(LoginFlowArgs {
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
    if self.args.pending_public_key.as_deref()
      == Some(public_key.as_str())
    {
      spawn_promote_pending_public_key(
        self.args.id.clone(),
        public_key.clone(),
      );
    }
    *self
      .logged_in_key
      .write()
      .unwrap_or_else(|e| e.into_inner()) = Some(public_key);
    Ok(())
  }

  /// The Periphery public key the connection logged in with: the
  /// key Periphery proved it holds in the handshake. None before the
  /// login.
  pub fn logged_in_key(&self) -> Option<String> {
    self
      .logged_in_key
      .read()
      .unwrap_or_else(|e| e.into_inner())
      .clone()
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
  pub fn logged_in_key_still_accepted(
    &self,
    args: PeripheryConnectionArgs<'_>,
  ) -> bool {
    let logged_in = self.logged_in_key();
    let Some(logged_in) = logged_in.as_deref() else {
      return false;
    };
    (args.periphery_public_key == Some(logged_in)
      || args.pending_public_key == Some(logged_in))
      && without_keys(args).matches(without_keys(self.args.borrow()))
  }

  /// Runs the connection over the socket until either half fails,
  /// or the connection is cancelled.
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
    socket: W,
    receiver: &mut BufferedReceiver<EncodedTransportMessage>,
  ) {
    let cancel = self.cancel.child_token();

    self.set_connected(true);
    self.clear_error().await;

    let (mut ws_write, mut ws_read) = socket.split();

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

/// `args` without the Periphery public keys they accept, to compare
/// the rest.
fn without_keys(
  args: PeripheryConnectionArgs<'_>,
) -> PeripheryConnectionArgs<'_> {
  PeripheryConnectionArgs {
    periphery_public_key: None,
    pending_public_key: None,
    ..args
  }
}

/// The update pinning `public_key` on the Server `id`, only while
/// it has none: a key set meanwhile (by hand, or a concurrent
/// login) is kept.
fn pin_public_key_update(
  id: ObjectId,
  public_key: &str,
) -> (Document, Document) {
  (
    doc! {
      "_id": id,
      "info.public_key": { "$in": ["", null] },
    },
    doc! { "$set": { "info.public_key": public_key } },
  )
}

/// Pins the Periphery public key a Server without one logged in with
/// ([pin_public_key_update]): its first `outbound` login, or an
/// inbound one with a key of 'periphery_public_keys'. Called under
/// [key_pin_lock], after the check that no other Server has the key.
/// A failed write is logged, the login goes on (and the next one pins
/// the key).
async fn pin_public_key(id: &str, public_key: &str, outbound: bool) {
  let Ok(object_id) = ObjectId::from_str(id) else {
    return;
  };
  let (filter, update) = pin_public_key_update(object_id, public_key);
  match db_client().servers.update_one(filter, update).await {
    Ok(res) if res.modified_count > 0 => {
      if outbound {
        info!(
          "Server {id} logged in for the first time, pinned the key of the Periphery at its address as its Periphery public key"
        )
      } else {
        info!(
          "Server {id} logged in with a key of 'periphery_public_keys', pinned it as its Periphery public key"
        )
      }
    }
    Ok(_) => {}
    Err(e) => warn!(
      "Failed to pin the Periphery public key of Server {id} | {e:#}"
    ),
  }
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
      pending_public_key: None,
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
      VanishedPeer {
        fail_after: Duration::from_millis(100),
      },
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
    let (filter, update) = pin_public_key_update(id, "MCow...");
    assert_eq!(
      filter,
      doc! { "_id": id, "info.public_key": { "$in": ["", null] } }
    );
    assert_eq!(
      update,
      doc! { "$set": { "info.public_key": "MCow..." } }
    );
  }

  #[test]
  fn a_key_pinned_since_login_needs_no_reconnect() {
    let (connection, _receiver) = test_connection();
    *connection.logged_in_key.write().unwrap() =
      Some(String::from("logged-in-key"));
    let args = |key| PeripheryConnectionArgs {
      id: "server-id",
      of_server: true,
      address: None,
      insecure_tls: false,
      periphery_public_key: key,
      pending_public_key: None,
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
    *connection.logged_in_key.write().unwrap() =
      Some(String::from("key"));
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
      pending_public_key: pending,
    };
    let connection = |args: PeripheryConnectionArgs<'_>,
                      key: &str| {
      let (connection, receiver) = PeripheryConnection::new(args);
      *connection.logged_in_key.write().unwrap() =
        Some(key.to_string());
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
      pending_public_key: pending,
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
  /// before Core hears back.
  #[tokio::test]
  async fn the_next_key_of_a_rotation_is_accepted() {
    for address in [None, Some("wss://periphery:8120")] {
      let args = PeripheryConnectionArgs {
        id: &ObjectId::new().to_hex(),
        of_server: true,
        address,
        insecure_tls: false,
        periphery_public_key: Some("current"),
        pending_public_key: Some("next"),
      };
      assert!(args.validate(String::from("current")).await.is_ok());
      assert!(args.validate(String::from("next")).await.is_ok());
      let without = PeripheryConnectionArgs {
        pending_public_key: None,
        ..args
      };
      assert!(
        without.validate(String::from("current")).await.is_ok()
      );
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
