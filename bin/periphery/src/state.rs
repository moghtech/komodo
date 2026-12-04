use std::{
  collections::HashMap,
  path::{Path, PathBuf},
  sync::{Arc, OnceLock},
};

use anyhow::{Context, anyhow};
use arc_swap::ArcSwap;
use komodo_client::entities::{
  config::periphery::PeripheryConfig,
  docker::container::ContainerStats, terminal::TerminalStdinMessage,
};
use mogh_cache::{CloneCache, CloneVecCache};
use mogh_pki::{
  EncodedKeyPair, PkiKind, RotatableKeyPair, SpkiPublicKey,
  pq::{HybridPublicKey, PinVerdict, PqFingerprint},
};
use periphery_client::transport::EncodedTransportMessage;
use tokio::sync::{Mutex, OnceCell, RwLock, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use transport::channel::BufferedChannel;
use uuid::Uuid;

use crate::{
  config::periphery_config, docker::DockerClient,
  helpers::resolve_host_public_ip, stats::StatsClient,
  terminal::PeripheryTerminal,
};

/// Should call in startup to ensure Periphery errors without valid private key.
pub fn periphery_keys() -> &'static RotatableKeyPair {
  static PERIPHERY_KEYS: OnceLock<RotatableKeyPair> = OnceLock::new();
  PERIPHERY_KEYS.get_or_init(|| {
    let config = periphery_config();
    if let Some(private_key_spec) = config.private_key.as_deref() {
      RotatableKeyPair::from_private_key_spec(
        PkiKind::Mutual,
        private_key_spec,
      )
    } else {
      RotatableKeyPair::from_private_key_spec(
        PkiKind::Mutual,
        &format!(
          "file:{}",
          config
            .root_directory
            .join("keys/periphery.key")
            .to_str()
            .expect("Invalid root directory")
        ),
      )
    }
    .unwrap()
  })
}

/// The public key of a Periphery key pair as Core pins it: the
/// X25519 key, with the fingerprint of the ML-DSA-65 key behind it
/// when the private key carries one (`<public key>.<fingerprint>`).
pub fn hybrid_public_key(
  keys: &EncodedKeyPair,
) -> anyhow::Result<HybridPublicKey> {
  keys
    .hybrid_public_key(PkiKind::Mutual)
    .context("Failed to load the post-quantum key of the private key")
}

/// Gives the private key file of this Periphery a post-quantum
/// (ML-DSA-65) key when it has none: a key file from before v2.4.
/// Its public key stays the same, so Core still accepts it, and pins
/// the post-quantum key at the next login. Done at startup, before
/// any connection.
///
/// A failure is logged: Periphery keeps its key, and its logins
/// prove the X25519 key alone (eg. a key file it can't write, like a
/// read-only secret mount). So is a key given inline, which is left
/// as it is.
pub fn add_post_quantum_key(keys: &RotatableKeyPair) {
  match keys.add_post_quantum_key() {
    Ok(true) => info!(
      "Added a post-quantum (ML-DSA-65) key to the private key file{}: logins prove it too from now on, and Core pins it at the next one. A Periphery before v2.4 can't read the file anymore (see the v2.4 release notes on downgrading)",
      keys
        .path()
        .map(|path| format!(" {path:?}"))
        .unwrap_or_default()
    ),
    Ok(false) => {}
    Err(e) => warn!(
      "Failed to add a post-quantum key to the private key: logins prove the X25519 key alone until it has one | {e:#}"
    ),
  }
  let post_quantum = hybrid_public_key(&keys.load())
    .is_ok_and(|public_key| public_key.is_post_quantum());
  if !post_quantum && keys.path().is_none() {
    info!(
      "The private key given inline has no post-quantum key, so logins prove the X25519 key alone. Replace it by a new one (`periphery key gen`), or use a key file, to prove both"
    );
  }
}

pub fn core_public_keys() -> &'static CorePublicKeys {
  static CORE_PUBLIC_KEYS: OnceLock<CorePublicKeys> = OnceLock::new();
  CORE_PUBLIC_KEYS.get_or_init(CorePublicKeys::default)
}

pub struct CorePublicKeys {
  /// The config whose `core_public_keys` these are.
  config: &'static PeripheryConfig,
  /// The pinned Core keys: their X25519 keys. The ML-DSA-65 key
  /// pinned for one is in `post_quantum`.
  keys: ArcSwap<Vec<SpkiPublicKey>>,
  /// The next keys of the Core key rotations in progress, each with
  /// its pin file ([candidate_keys]): accepted as well as `keys`.
  candidates: ArcSwap<Vec<(PathBuf, SpkiPublicKey)>>,
  /// The pin files which don't hold a key yet: the key of the
  /// next Core which connects is written there (pinned).
  to_write: ArcSwap<Vec<PathBuf>>,
  /// The ML-DSA-65 keys pinned for the Core keys: a Core has to
  /// prove the one of its key too.
  post_quantum: PostQuantumPins,
  /// Pinning is check then write: two Cores connecting at
  /// once must not both be accepted, the second one's key
  /// replacing the first.
  pin_lock: Mutex<()>,
}

impl Default for CorePublicKeys {
  fn default() -> Self {
    CorePublicKeys::new(periphery_config())
  }
}

/// What the key a Core proved to hold in a login is to this
/// Periphery ([CorePublicKeys::check]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreKeyVerdict {
  /// A pinned key, with the ML-DSA-65 key pinned for it when there
  /// is one.
  Accepted,
  /// No key this Periphery pins.
  Unknown,
  /// The X25519 key of a pin, without the ML-DSA-65 key pinned for
  /// it (`pinned`): Core proved none, or another one. What somebody
  /// looks like who got the X25519 private key from its public key,
  /// and a Core whose key lost its ML-DSA-65 key (its key file
  /// replaced, or a version before v2.4).
  PostQuantumRequired { pinned: PostQuantumPin },
  /// A pinned key which this Periphery knows no ML-DSA-65 key for,
  /// while the file these are recorded in can't be read (`error`):
  /// what it holds for the key is unknown, so nothing is pinned and
  /// the Core is not accepted.
  PostQuantumPinsUnreadable { error: String },
}

/// The ML-DSA-65 key pinned for a Core key ([PostQuantumPins]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostQuantumPin {
  /// The fingerprint of the ML-DSA-65 public key.
  pub fingerprint: PqFingerprint,
  /// Given by the operator with the Core key (in 'core_public_keys'
  /// or in a pin file), rather than recorded by this Periphery.
  pub given: bool,
}

impl CorePublicKeys {
  /// The Core public keys of `config`, loaded. Stops Periphery when
  /// they can't be ([Self::try_new]), as a pin file which doesn't
  /// load does.
  pub fn new(config: &'static PeripheryConfig) -> CorePublicKeys {
    CorePublicKeys::try_new(config).unwrap_or_else(|e| {
      error!("{e:#}");
      std::process::exit(1)
    })
  }

  /// The Core public keys of `config`, loaded. An error when the
  /// file of recorded ML-DSA-65 keys is there and can't be read:
  /// the Cores it pins one for would be accepted without.
  pub fn try_new(
    config: &'static PeripheryConfig,
  ) -> anyhow::Result<CorePublicKeys> {
    let keys = CorePublicKeys {
      config,
      keys: Default::default(),
      candidates: Default::default(),
      to_write: Default::default(),
      post_quantum: PostQuantumPins::new(post_quantum_pins_path(
        config,
      ))?,
      pin_lock: Default::default(),
    };
    keys.refresh();
    Ok(keys)
  }

  pub fn load(&self) -> arc_swap::Guard<Arc<Vec<SpkiPublicKey>>> {
    self.keys.load()
  }

  /// The `core_public_keys` in use.
  fn spec(&self) -> Vec<String> {
    self.config.core_public_keys_spec().unwrap_or_default()
  }

  /// The verdict on the key a Core proved to hold in a login: its
  /// X25519 key, with the fingerprint of its ML-DSA-65 key when it
  /// proved one.
  ///
  /// Pins as it goes: the key of the first Core which connects
  /// while none is pinned, and the ML-DSA-65 key of a pinned Core
  /// the first time it proves one. From then on that Core has to
  /// prove both.
  pub async fn check(
    &self,
    proved: &HybridPublicKey,
  ) -> CoreKeyVerdict {
    // Pins the key of the first Core which connects,
    // while no key is pinned yet.
    self.maybe_write(proved).await;
    // Fails closed: with no key pinned (eg. the first Core's key
    // couldn't be pinned), no Core is accepted.
    let pinned = self.keys.load().contains(&proved.public_key);
    // The next key of a Core key rotation.
    let candidate = !pinned
      && self
        .candidates
        .load()
        .iter()
        .any(|(_, key)| *key == proved.public_key);
    if !pinned && !candidate {
      return CoreKeyVerdict::Unknown;
    }
    let verdict = self.check_post_quantum(proved).await;
    if verdict != CoreKeyVerdict::Accepted {
      return verdict;
    }
    // Core switched to the next key of its rotation, so the
    // rotation's commit is done here (its request didn't arrive,
    // eg. Core restarted, or this Periphery wasn't connected then).
    if candidate {
      self.promote(&proved.public_key).await;
    }
    CoreKeyVerdict::Accepted
  }

  /// Whether the X25519 key of a Core could still be accepted, when
  /// that is all it proved so far: a pinned key or the next key of a
  /// Core key rotation, or any key while the first Core to connect
  /// is still to be pinned. Pins nothing.
  pub fn could_accept(&self, public_key: &SpkiPublicKey) -> bool {
    !self.to_write.load().is_empty() || self.accepts(public_key)
  }

  /// The ML-DSA-65 key pinned for the Core key `public_key`.
  pub fn pinned_post_quantum(
    &self,
    public_key: &SpkiPublicKey,
  ) -> Option<PostQuantumPin> {
    self.post_quantum.pinned(public_key)
  }

  /// The file the ML-DSA-65 keys recorded for Core keys are kept in.
  pub fn post_quantum_pins_path(&self) -> &Path {
    self.post_quantum.path()
  }

  /// Checks the ML-DSA-65 key an accepted Core key came with against
  /// the one pinned for it, and pins it when none is: the first
  /// time a Core proves one (trusted as its X25519 key is, which let
  /// it in).
  async fn check_post_quantum(
    &self,
    proved: &HybridPublicKey,
  ) -> CoreKeyVerdict {
    if let Some(verdict) = self.pinned_verdict(proved) {
      return verdict;
    }
    // Check then write: two logins which prove different ML-DSA-65
    // keys with one Core key must not both be taken.
    let _pin = self.pin_lock.lock().await;
    // None is pinned for the key as far as the file was read, so
    // it is read again: lines are added to it while Periphery runs
    // (the install script adds them), and the one of this key is
    // the pin to check then. The key Core proved is only recorded
    // when the file has none for it.
    match self.post_quantum.record(proved) {
      Ok(true) => info!(
        "Pinned the post-quantum key Core proved with its public key: {proved}. This Core has to prove both from now on."
      ),
      Ok(false) => {}
      Err(e) => {
        return CoreKeyVerdict::PostQuantumPinsUnreadable {
          error: format!("{e:#}"),
        };
      }
    }
    match self.pinned_verdict(proved) {
      Some(verdict) => verdict,
      // None pinned, and none proved: a Core before v2.4.
      None if !proved.is_post_quantum() => CoreKeyVerdict::Accepted,
      // Not reached (the one it proved was just recorded): refused.
      None => CoreKeyVerdict::Unknown,
    }
  }

  /// The verdict on what a Core proved with an accepted key by the
  /// ML-DSA-65 key pinned for it, by mogh_pki's pin rule
  /// ([HybridPublicKey::check]). `None` when none is pinned for the
  /// key.
  fn pinned_verdict(
    &self,
    proved: &HybridPublicKey,
  ) -> Option<CoreKeyVerdict> {
    let pinned = self.post_quantum.pinned(&proved.public_key)?;
    let pin = HybridPublicKey {
      public_key: proved.public_key.clone(),
      post_quantum: Some(pinned.fingerprint.clone()),
    };
    Some(match pin.check(proved) {
      PinVerdict::Match => CoreKeyVerdict::Accepted,
      PinVerdict::PostQuantumRequired => {
        CoreKeyVerdict::PostQuantumRequired { pinned }
      }
      // Not reached (the pin is made of the key which was proved,
      // and names an ML-DSA-65 key): refused.
      PinVerdict::MatchUnpinned | PinVerdict::OtherKey => {
        CoreKeyVerdict::Unknown
      }
    })
  }

  /// The keys accepted now: the pins, and the next keys of the Core
  /// key rotations in progress.
  fn accepted(&self) -> Vec<SpkiPublicKey> {
    let mut keys = self.keys.load().as_ref().clone();
    keys.extend(
      self.candidates.load().iter().map(|(_, key)| key.clone()),
    );
    keys
  }

  /// Drops the ML-DSA-65 keys recorded for the keys of `before`
  /// which are accepted no more: replaced by a Core key rotation, or
  /// the next key of one which was aborted. Called holding the pin
  /// lock, after a [Self::refresh].
  fn forget_replaced(&self, before: Vec<SpkiPublicKey>) {
    for public_key in before {
      if !self.accepts(&public_key) {
        self.post_quantum.forget(&public_key);
      }
    }
  }

  /// Pins the ML-DSA-65 key Core named with a key it is about to
  /// log in with (`key`: the next key of its rotation), when it
  /// named one. For a key accepted already (`before`), only when
  /// none is pinned for it. Called holding the pin lock, before the
  /// key is written where it shows as accepted: it is never accepted
  /// without the ML-DSA-65 key it came with, also when Periphery
  /// stops in between. So an error when that key can't be written to
  /// its file ([PostQuantumPins::pin_in_file]).
  fn pin_named(
    &self,
    key: &HybridPublicKey,
    before: &[SpkiPublicKey],
  ) -> anyhow::Result<()> {
    let replace = !before.contains(&key.public_key);
    self.post_quantum.pin_in_file(key, replace)
  }

  /// Refuses the Core key `next`, named without an ML-DSA-65 key,
  /// in place of `current` when that has one pinned: a key rotation
  /// takes none off a Core, whose logins would prove less than they
  /// do now. Called holding the pin lock, after [Self::pin_named]
  /// (which read the file of recorded keys again).
  fn check_keeps_post_quantum(
    &self,
    next: &HybridPublicKey,
    current: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    if next.is_post_quantum() {
      return Ok(());
    }
    let Some(pinned) = self.post_quantum.pinned(current) else {
      return Ok(());
    };
    Err(anyhow!(
      "Core named its next public key {} without a post-quantum key, while this Periphery has one pinned for its current key {current} ({}): the next key isn't accepted, as Core would log in with less than it proves now. A Core from v2.4 on makes a new next key, with a post-quantum key, when its rotation is run again",
      next.public_key,
      pinned.fingerprint
    ))
  }

  /// Whether `public_key` is accepted: pinned, or the next key of a
  /// Core key rotation.
  pub fn accepts(&self, public_key: &SpkiPublicKey) -> bool {
    self.keys.load().contains(public_key)
      || self
        .candidates
        .load()
        .iter()
        .any(|(_, key)| key == public_key)
  }

  /// Commits the Core key rotation whose next key Core logged in with
  /// (see [commit_core_rotation]). A failure is logged: the key stays
  /// accepted as the next key, and the commit is tried again at
  /// Core's next login.
  async fn promote(&self, public_key: &SpkiPublicKey) {
    match self.commit_rotation(public_key).await {
      Ok(true) => info!(
        "Core logged in with the next key of its key rotation, {public_key}: pinned it, the previous Core key is no longer accepted"
      ),
      Ok(false) => {}
      Err(e) => warn!(
        "Core logged in with the next key of its key rotation, but pinning it failed | {e:#}"
      ),
    }
  }

  /// Phase 1 of a Core key rotation ([prepare_core_rotation]) on the
  /// `core_public_keys` in use: `next` is accepted from here on, as
  /// well as `previous`. The ML-DSA-65 key Core names with `next` is
  /// pinned with it: Core said so over the connection it logged in
  /// on with `previous`.
  ///
  /// The ML-DSA-65 key is written to its file before `next` is
  /// written where it is accepted, and the prepare fails when it
  /// can't be: Periphery stopping in between leaves no next key
  /// which is accepted without it. A `next` named without one is
  /// refused when `previous` has one pinned
  /// ([Self::check_keeps_post_quantum]).
  pub async fn prepare_rotation(
    &self,
    next: &HybridPublicKey,
    previous: &SpkiPublicKey,
  ) -> anyhow::Result<PathBuf> {
    let _pin = self.pin_lock.lock().await;
    let spec = self.spec();
    let before = self.accepted();
    let pin = self
      .pin_named(next, &before)
      .and_then(|()| self.check_keeps_post_quantum(next, previous))
      .and_then(|()| {
        prepare_core_rotation(&spec, &next.public_key, previous)
      });
    self.refresh();
    // With what was pinned for `next`, when it isn't accepted.
    self.forget_replaced(with_key(before, &next.public_key));
    let pin = pin?;
    if !self.accepts(&next.public_key) {
      return Err(anyhow!(
        "Wrote Core's next public key beside {pin:?}, but it isn't accepted after reloading the Core public keys"
      ));
    }
    Ok(pin)
  }

  /// Phase 2 of a Core key rotation ([commit_core_rotation]) on the
  /// `core_public_keys` in use. Whether it changed anything.
  pub async fn commit_rotation(
    &self,
    next: &SpkiPublicKey,
  ) -> anyhow::Result<bool> {
    let _pin = self.pin_lock.lock().await;
    let before = self.accepted();
    let committed = commit_core_rotation(&self.spec(), next);
    self.refresh();
    self.forget_replaced(before);
    committed
  }

  /// An aborted Core key rotation ([abort_core_rotation]) on the
  /// `core_public_keys` in use. Whether it removed a next key.
  pub async fn abort_rotation(
    &self,
    candidate: &SpkiPublicKey,
  ) -> anyhow::Result<bool> {
    let _pin = self.pin_lock.lock().await;
    let before = self.accepted();
    let aborted = abort_core_rotation(&self.spec(), candidate);
    self.refresh();
    self.forget_replaced(before);
    aborted
  }

  async fn maybe_write(&self, proved: &HybridPublicKey) {
    if self.to_write.load().is_empty() {
      return;
    }
    let _pin = self.pin_lock.lock().await;
    // Another connection may have pinned a key meanwhile.
    let to_write = self.to_write.load();
    let path = match to_write.as_slice() {
      // Do nothing if empty
      [] => return,
      [path, _rest @ ..] => path,
    };
    let public_key = &proved.public_key;
    // A key which got there meanwhile (eg. Core rotated its key) is
    // the one checked, never replaced by the connecting one.
    if pinned_at(path).is_some() {
      self.refresh();
      return;
    }
    let written = match resolve_pin_path(path) {
      Ok(resolved) => public_key.write_pem_async(resolved).await,
      Err(e) => Err(e),
    };
    // The ML-DSA-65 key the first Core proved is pinned with its
    // key, in place of one recorded for that key at an earlier time
    // (the pin was removed since: whoever connects first is trusted).
    // When it can't be, this login is refused for it by the check
    // which follows.
    if let Err(e) = self.post_quantum.replace(proved) {
      warn!(
        "The post-quantum key of the Core which connected is not pinned | {e:#}"
      );
    }
    let public_key = proved;
    match written {
      Ok(()) => {
        self.refresh();
        let message = format!(
          "Pinned the public key of the Core which connected, {public_key}, at {path:?}. Core connections with another key are refused from now on: to trust another Core, put its public key there (or set 'core_public_keys') and restart Periphery."
        );
        // Any client reaching the inbound server could be the
        // first, so the pin is worth checking.
        if self.config.server_enabled() {
          warn!("{message}");
        } else {
          info!("{message}");
        }
      }
      Err(e) => {
        // Pinned all the same, rather than accepting
        // any Core until the file can be written.
        warn!(
          "Pinned the public key of the Core which connected, {public_key}, until Periphery restarts: failed to write it to {path:?} | {e:#}"
        );
        let mut keys = self.keys.load().as_ref().clone();
        keys.push(public_key.public_key.clone());
        self.keys.store(Arc::new(keys));
        self.to_write.store(Arc::new(to_write[1..].to_vec()));
      }
    }
  }

  /// Writes `public_key` to the pin file `path` (where it points,
  /// see [resolve_pin_path]), holding the pin lock (a first Core
  /// pinned meanwhile can't be overwritten unseen), and reloads the
  /// keys. The pin file holds the X25519 key as before v2.4; an
  /// ML-DSA-65 key named with it is pinned too, and first, as in
  /// [Self::prepare_rotation]. A key named without one is refused in
  /// place of a key of the file which has one pinned
  /// ([Self::check_keeps_post_quantum]).
  pub async fn write_pin(
    &self,
    path: &Path,
    public_key: &HybridPublicKey,
  ) -> anyhow::Result<()> {
    let _pin = self.pin_lock.lock().await;
    let before = self.accepted();
    let written = async {
      let resolved = resolve_pin_path(path)?;
      self.pin_named(public_key, &before)?;
      if let Some(current) = pinned_at(&resolved)
        && current != public_key.public_key
      {
        self.check_keeps_post_quantum(public_key, &current)?;
      }
      public_key.public_key.write_pem_async(resolved).await
    }
    .await;
    self.refresh();
    self.forget_replaced(with_key(before, &public_key.public_key));
    written
  }

  pub fn refresh(&self) {
    let config = self.config;
    let Some(core_public_keys_spec) = config.core_public_keys_spec()
    else {
      return;
    };
    let mut to_write = Vec::new();
    // The ML-DSA-65 keys given with a Core key, by its fingerprint
    // (`<public key>.<fingerprint>`).
    let mut given_post_quantum = Vec::new();
    let core_public_keys = core_public_keys_spec
      .iter()
      .flat_map(|public_key| {
        // pki's own `file:` rule, which `SpkiPublicKey::from_spec`
        // reads specs with: the path trimmed.
        let path = mogh_pki::key_spec_path(public_key)
          .inspect_err(|e| {
            error!("{e:#}");
            std::process::exit(1)
          })
          .ok()
          .flatten();
        if let Some(path) = path {
          match HybridPublicKey::from_file(PkiKind::Mutual, path) {
            Ok(public_key) => Some(public_key),
            Err(e) => {
              if pins_first_core(config, path) {
                // Written when the first Core connects.
                warn!(
                  "No Core public key is pinned at {path:?} yet: the first Core to log in (in either direction) is trusted, and its key pinned there. To pin Core's key up front, write it there, or set 'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS) | {e:#}"
                );
                to_write.push(path.into());
                None
              } else {
                // This is too dangerous to allow if server_enabled.
                error!("{}", unpinned_key_error(config, path, &e));
                std::process::exit(1)
              }
            }
          }
        } else {
          HybridPublicKey::parse(PkiKind::Mutual, public_key)
            .context("Invalid hardcoded public key. If this is supposed to point to file, add 'file:' prefix.")
            .inspect_err(|e| {
              error!("{e:#}");
              std::process::exit(1)
            })
            .ok()
        }
      })
      .map(|public_key| {
        if public_key.is_post_quantum() {
          given_post_quantum.push(public_key.clone());
        }
        public_key.public_key
      })
      .collect::<Vec<_>>();
    self.keys.store(Arc::new(core_public_keys));
    self.to_write.store(Arc::new(to_write));
    self
      .candidates
      .store(Arc::new(candidate_keys(&core_public_keys_spec)));
    self.post_quantum.reload(given_post_quantum);
  }
}

/// `keys` with `key`, when it isn't one of them.
fn with_key(
  mut keys: Vec<SpkiPublicKey>,
  key: &SpkiPublicKey,
) -> Vec<SpkiPublicKey> {
  if !keys.contains(key) {
    keys.push(key.clone());
  }
  keys
}

/// Where a Periphery keeps the ML-DSA-65 keys it recorded for Core
/// keys ([PostQuantumPins]): `keys/core.pq` in its root directory,
/// beside the default Core public key pin.
pub fn post_quantum_pins_path(config: &PeripheryConfig) -> PathBuf {
  config.root_directory.join("keys/core.pq")
}

/// The ML-DSA-65 keys pinned for Core keys, each by its fingerprint.
///
/// A Core public key (X25519) is pinned as before v2.4: in
/// 'core_public_keys', or in a pin file which the first Core to
/// connect, or a Core key rotation, writes. A Core from v2.4 on also
/// proves an ML-DSA-65 key in its login. The first time a pinned
/// Core does, that key is recorded here, and from then on this Core
/// has to prove both: whoever computes its X25519 private key from
/// the public key some day doesn't log in as Core.
///
/// The recorded keys are kept in a file of their own, a line each
/// (`<public key>.<fingerprint>`), so the pin files stay what a
/// Periphery before v2.4 reads. A key given with its fingerprint by
/// the operator (in 'core_public_keys' or in a pin file) is pinned
/// with it from the start, and wins over a recorded one.
///
/// To accept a Core which no longer has the ML-DSA-65 key recorded
/// for its key (its key file replaced by one without, or Core back
/// on a version before v2.4): remove its line from the file and
/// restart Periphery.
pub struct PostQuantumPins {
  path: PathBuf,
  /// Given by the operator with the key.
  given: ArcSwap<Vec<HybridPublicKey>>,
  /// Recorded by this Periphery.
  recorded: std::sync::Mutex<RecordedPins>,
}

#[derive(Default)]
struct RecordedPins {
  /// The keys which count: what the file holds, and what couldn't
  /// be written to it (kept until Periphery restarts).
  pins: Vec<HybridPublicKey>,
  /// What the file held when it was last read or written. Other
  /// than `pins` while a write failed: what the file holds on top
  /// of this the next time it is read was put there by somebody
  /// else.
  file: Vec<HybridPublicKey>,
}

impl RecordedPins {
  /// Whether the file is behind what is recorded (a write failed).
  fn unwritten(&self) -> bool {
    self.pins.len() != self.file.len()
      || self.pins.iter().any(|pin| !self.file.contains(pin))
  }
}

impl PostQuantumPins {
  /// The keys recorded in the file at `path`. An error when the
  /// file is there and can't be read ([read_post_quantum_pins]).
  pub fn new(path: PathBuf) -> anyhow::Result<PostQuantumPins> {
    let pins = read_post_quantum_pins(&path)?;
    Ok(PostQuantumPins {
      recorded: std::sync::Mutex::new(RecordedPins {
        file: pins.clone(),
        pins,
      }),
      path,
      given: Default::default(),
    })
  }

  /// The file the recorded keys are kept in.
  pub fn path(&self) -> &Path {
    &self.path
  }

  fn recorded(&self) -> std::sync::MutexGuard<'_, RecordedPins> {
    self.recorded.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The ML-DSA-65 key pinned for the Core key `public_key`.
  pub fn pinned(
    &self,
    public_key: &SpkiPublicKey,
  ) -> Option<PostQuantumPin> {
    let of_key = |pins: &[HybridPublicKey], given: bool| {
      pins
        .iter()
        .find(|pin| pin.public_key == *public_key)
        .and_then(|pin| pin.post_quantum.clone())
        .map(|fingerprint| PostQuantumPin { fingerprint, given })
    };
    of_key(&self.given.load(), true)
      .or_else(|| of_key(&self.recorded().pins, false))
  }

  /// Takes the keys given by the operator as they are now, and what
  /// the file holds now ([Self::take_file]). A file which can't be
  /// read is logged: what was recorded stays.
  fn reload(&self, given: Vec<HybridPublicKey>) {
    self.given.store(Arc::new(given));
    if let Err(e) = self.take_file(&mut self.recorded()) {
      error!(
        "{e:#} | The post-quantum keys recorded before stay pinned"
      );
    }
  }

  /// Takes what the file holds now. Lines are added to it while
  /// Periphery runs (the install script adds the keys it is given),
  /// and count like the ones Periphery wrote: what changed in the
  /// file since it was last read or written goes before what is
  /// recorded. The rest stays as recorded, also what couldn't be
  /// written. An error when the file can't be read, which changes
  /// nothing.
  fn take_file(
    &self,
    recorded: &mut RecordedPins,
  ) -> anyhow::Result<()> {
    let file = read_post_quantum_pins(&self.path)?;
    for line in &file {
      if recorded.file.contains(line) {
        continue;
      }
      // Added to the file, or changed in it.
      match recorded
        .pins
        .iter_mut()
        .find(|pin| pin.public_key == line.public_key)
      {
        Some(pin) => *pin = line.clone(),
        None => recorded.pins.push(line.clone()),
      }
    }
    // Removed from the file.
    let RecordedPins { pins, file: before } = recorded;
    for line in before.iter() {
      if !file.iter().any(|now| now.public_key == line.public_key) {
        pins.retain(|pin| pin != line);
      }
    }
    recorded.file = file;
    Ok(())
  }

  /// Records the ML-DSA-65 key of `key` for its public key, unless
  /// one is recorded for it already: see [Self::write]. A file which
  /// can't be written is logged, and the key stays pinned in memory
  /// until Periphery restarts.
  pub fn record(
    &self,
    key: &HybridPublicKey,
  ) -> anyhow::Result<bool> {
    self.write(key, false, false)
  }

  /// Records the ML-DSA-65 key of `key` for its public key, in place
  /// of one recorded for it before: see [Self::write]. A file which
  /// can't be written is logged, and the key stays pinned in memory
  /// until Periphery restarts.
  pub fn replace(
    &self,
    key: &HybridPublicKey,
  ) -> anyhow::Result<bool> {
    self.write(key, true, false)
  }

  /// Records the ML-DSA-65 key of `key` for its public key
  /// ([Self::write]; in place of one recorded for it before when
  /// `replace`), for a key which is not to be accepted before its
  /// ML-DSA-65 key is in the file: an error when the file can't be
  /// written, and nothing is recorded then.
  pub fn pin_in_file(
    &self,
    key: &HybridPublicKey,
    replace: bool,
  ) -> anyhow::Result<()> {
    self.write(key, replace, true).map(|_| ())
  }

  /// Records the ML-DSA-65 key of `key` for its public key, on what
  /// the file holds now ([Self::take_file]). Whether it changed what
  /// is recorded: a key without one records nothing and leaves what
  /// is recorded, and so does a key which has another one recorded,
  /// unless `replace`.
  ///
  /// An error when the file can't be read: nothing is recorded,
  /// what the file holds for the key being unknown (also for a key
  /// without an ML-DSA-65 key). A file which can't be written keeps
  /// the key pinned in memory, with a warning, unless `in_file`:
  /// then what was recorded stays as it was, and the error says
  /// that the file doesn't hold what is recorded for the key.
  fn write(
    &self,
    key: &HybridPublicKey,
    replace: bool,
    in_file: bool,
  ) -> anyhow::Result<bool> {
    let mut recorded = self.recorded();
    self.take_file(&mut recorded)?;
    if !key.is_post_quantum() {
      return Ok(false);
    }
    let before = recorded.pins.clone();
    let changed = match recorded
      .pins
      .iter_mut()
      .find(|pin| pin.public_key == key.public_key)
    {
      Some(pin) if *pin == *key => false,
      Some(_) if !replace => false,
      Some(pin) => {
        *pin = key.clone();
        true
      }
      None => {
        recorded.pins.push(key.clone());
        true
      }
    };
    // Also what an earlier write left behind.
    if !recorded.unwritten() {
      return Ok(changed);
    }
    let Err(e) = self.persist(&mut recorded) else {
      return Ok(changed);
    };
    let in_the_file = recorded
      .pins
      .iter()
      .find(|pin| pin.public_key == key.public_key)
      .is_some_and(|pin| recorded.file.contains(pin));
    if in_file && !in_the_file {
      recorded.pins = before;
      return Err(e.context(format!(
        "Failed to write the post-quantum key of the Core public key {} to {:?}, and the key isn't accepted without it there",
        key.public_key, self.path
      )));
    }
    warn!(
      "Failed to write the post-quantum keys pinned for Core to {:?}: they stay pinned until Periphery restarts | {e:#}",
      self.path
    );
    Ok(changed)
  }

  /// Drops what is recorded for the Core key `public_key`, on what
  /// the file holds now ([Self::take_file]). A file which can't be
  /// read is logged, and nothing is dropped.
  pub fn forget(&self, public_key: &SpkiPublicKey) {
    let mut recorded = self.recorded();
    if let Err(e) = self.take_file(&mut recorded) {
      warn!(
        "Failed to drop the post-quantum key recorded for the Core public key {public_key}, which is no longer accepted | {e:#}"
      );
      return;
    }
    recorded.pins.retain(|pin| pin.public_key != *public_key);
    if recorded.unwritten()
      && let Err(e) = self.persist(&mut recorded)
    {
      warn!(
        "Failed to write the post-quantum keys pinned for Core to {:?}: the one of {public_key} is dropped until Periphery restarts | {e:#}",
        self.path
      );
    }
  }

  /// Writes the recorded keys to the file. When it fails, they stay
  /// as they are in memory, and the file as it was.
  fn persist(
    &self,
    recorded: &mut RecordedPins,
  ) -> anyhow::Result<()> {
    write_post_quantum_pins(&self.path, &recorded.pins)?;
    recorded.file = recorded.pins.clone();
    Ok(())
  }
}

/// A fingerprint no post-quantum key has (32 zero bytes): what a
/// Core key is pinned to by a line whose fingerprint doesn't read
/// ([read_post_quantum_pins]).
fn unprovable_fingerprint() -> PqFingerprint {
  PqFingerprint::parse("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
    .expect("32 zero bytes in base64")
}

/// The ML-DSA-65 keys recorded in the file at `path`
/// ([parse_post_quantum_pins]). No file is none recorded. A file
/// which is there and can't be read is an error: the Cores it pins a
/// key for would be accepted without.
fn read_post_quantum_pins(
  path: &Path,
) -> anyhow::Result<Vec<HybridPublicKey>> {
  match std::fs::read_to_string(path) {
    Ok(contents) => Ok(parse_post_quantum_pins(path, &contents)),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      Ok(Vec::new())
    }
    Err(e) => Err(e).with_context(|| {
      format!(
        "Failed to read the post-quantum keys pinned for Core at {path:?}. Fix the file (its permissions, or its contents: text, a <public key>.<fingerprint> on each line), or remove it, and Periphery pins the post-quantum key each Core proves next"
      )
    }),
  }
}

/// The ML-DSA-65 keys recorded in the `contents` of the file at
/// `path`: a `<public key>.<fingerprint>` on each line, of which the
/// first one of a public key counts.
///
/// A line which starts with a public key, followed by something
/// which is no fingerprint, keeps that key pinned: to a fingerprint
/// no key has ([unprovable_fingerprint]), so no Core logs in with it
/// until the line is corrected. Left out, the next Core to prove
/// that public key would have any post-quantum key pinned. The other
/// lines which pin nothing are left out, with a warning: a public
/// key alone, and what starts with no public key.
fn parse_post_quantum_pins(
  path: &Path,
  contents: &str,
) -> Vec<HybridPublicKey> {
  let mut pins = Vec::<HybridPublicKey>::new();
  for line in contents.lines().map(str::trim) {
    if line.is_empty() || line.starts_with('#') {
      continue;
    }
    let pin = match HybridPublicKey::parse(PkiKind::Mutual, line) {
      Ok(pin) => pin,
      Err(e) => match leading_public_key(line) {
        Some(public_key) => HybridPublicKey {
          public_key,
          post_quantum: Some(unprovable_fingerprint()),
        },
        None => {
          warn!(
            "Ignoring a line of {path:?} which is no key | {e:#}"
          );
          continue;
        }
      },
    };
    if !pin.is_post_quantum()
      || pins.iter().any(|p| p.public_key == pin.public_key)
    {
      warn!(
        "Ignoring a line of {path:?} which pins no post-quantum key, or one for a key an earlier line has: {line}"
      );
      continue;
    }
    if pin.post_quantum == Some(unprovable_fingerprint()) {
      error!(
        "The line `{line}` of {path:?} pins a Core public key to no post-quantum key a Core can prove: what follows the public key is no fingerprint (or the one no key has). No Core logs in with this public key until the line is corrected (<public key>.<fingerprint>, as the Komodo Settings page shows Core's key) or removed, and Periphery restarted"
      );
    }
    pins.push(pin);
  }
  pins
}

/// The Core public key a line of the file of recorded ML-DSA-65
/// keys starts with: its leading base64 characters, when they are
/// one.
fn leading_public_key(line: &str) -> Option<SpkiPublicKey> {
  let end = line
    .find(|c: char| !c.is_ascii_alphanumeric() && !"+/=".contains(c))
    .unwrap_or(line.len());
  SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, &line[..end]).ok()
}

/// Writes `pins` to the file at `path`, a line each: through a
/// temporary file renamed over it, so it is never read half written.
/// The temporary file is synced to the disk before the rename, and
/// the directory after it, so a crash leaves the file either as it
/// was or as written here. No pin left removes the file.
fn write_post_quantum_pins(
  path: &Path,
  pins: &[HybridPublicKey],
) -> anyhow::Result<()> {
  write_post_quantum_pins_synced(path, pins, &std::fs::File::sync_all)
}

/// [write_post_quantum_pins], with `sync` to sync a file or a
/// directory to the disk.
fn write_post_quantum_pins_synced(
  path: &Path,
  pins: &[HybridPublicKey],
  sync: &dyn Fn(&std::fs::File) -> std::io::Result<()>,
) -> anyhow::Result<()> {
  // As far as the system allows: not every one syncs a directory.
  let sync_directory = || {
    if let Some(directory) = path.parent()
      && let Ok(directory) = std::fs::File::open(directory)
    {
      let _ = sync(&directory);
    }
  };
  if pins.is_empty() {
    return match std::fs::remove_file(path) {
      Ok(()) => {
        sync_directory();
        Ok(())
      }
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
      Err(e) => {
        Err(e).with_context(|| format!("Failed to remove {path:?}"))
      }
    };
  }
  if let Some(parent) = path.parent() {
    std::fs::create_dir_all(parent).with_context(|| {
      format!("Failed to create the directory {parent:?}")
    })?;
  }
  let mut contents = String::from(POST_QUANTUM_PINS_HEADER);
  for pin in pins {
    contents.push_str(&pin.to_string());
    contents.push('\n');
  }
  let mut temporary = path.as_os_str().to_owned();
  temporary.push(".tmp");
  let temporary = PathBuf::from(temporary);
  let written = std::fs::File::create(&temporary)
    .and_then(|mut file| {
      use std::io::Write as _;
      file.write_all(contents.as_bytes())?;
      sync(&file)
    })
    .with_context(|| format!("Failed to write {temporary:?}"))
    .and_then(|()| {
      std::fs::rename(&temporary, path).with_context(|| {
        format!("Failed to move {temporary:?} to {path:?}")
      })
    });
  if written.is_err() {
    let _ = std::fs::remove_file(&temporary);
  }
  written?;
  sync_directory();
  Ok(())
}

/// What the file of recorded ML-DSA-65 keys starts with.
const POST_QUANTUM_PINS_HEADER: &str = "# The post-quantum (ML-DSA-65) keys this Periphery pinned for the Core public keys it trusts,\n# as <public key>.<fingerprint>: a Core has to prove the one of its key when it logs in.\n# Written by Periphery. Remove a line to accept that Core without (then restart Periphery).\n";

/// The pin files of the `core_public_keys` `spec`: its `file:`
/// entries.
fn pin_files(spec: &[String]) -> Vec<PathBuf> {
  spec
    .iter()
    .filter_map(|entry| mogh_pki::key_spec_path(entry).ok().flatten())
    .map(PathBuf::from)
    .collect()
}

/// Where the next key of a Core key rotation in progress is pinned,
/// beside the pin file `pin`: `<pin>.next`, beside the file `pin`
/// points to (as a rotation writes the pin there, see
/// [resolve_pin_path]).
pub fn candidate_pin(pin: &Path) -> PathBuf {
  let resolved =
    std::fs::canonicalize(pin).unwrap_or_else(|_| pin.to_path_buf());
  let mut path = resolved.into_os_string();
  path.push(".next");
  PathBuf::from(path)
}

/// The key the file at `path` pins, if it holds one: in any form a
/// Core public key is given in, also with the fingerprint of its
/// ML-DSA-65 key behind it (as the Komodo Settings page shows it).
fn pinned_at(path: &Path) -> Option<SpkiPublicKey> {
  HybridPublicKey::from_file(PkiKind::Mutual, path)
    .ok()
    .map(|key| key.public_key)
}

/// The next keys of the Core key rotations in progress, beside the
/// pin files of `spec` ([candidate_pin]), each with its pin file:
/// accepted as well as the pins. One which doesn't load is left out,
/// with a warning: no Core logs in with it.
pub fn candidate_keys(
  spec: &[String],
) -> Vec<(PathBuf, SpkiPublicKey)> {
  pin_files(spec)
    .into_iter()
    .filter_map(|pin| {
      let candidate = candidate_pin(&pin);
      if !candidate.exists() {
        return None;
      }
      match SpkiPublicKey::from_file(PkiKind::Mutual, &candidate) {
        Ok(key) => Some((pin, key)),
        Err(e) => {
          warn!(
            "Ignoring the next Core public key at {candidate:?} | {e:#}"
          );
          None
        }
      }
    })
    .collect()
}

/// Phase 1 of a two phase Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: the Core whose key is `previous` will
/// switch to `next`. `next` is written beside the pin holding
/// `previous` ([rotation_pin], [candidate_pin]), so both are accepted
/// until the commit: a Core restarted on either key logs in. Repeated,
/// it changes nothing; the next key of an earlier rotation which wasn't
/// committed there is replaced. The pin file is returned.
///
/// When `previous` is itself the next key of an earlier rotation (the
/// Core switched to it, and its commit never arrived here), that
/// rotation is committed first ([commit_core_rotation]).
pub fn prepare_core_rotation(
  spec: &[String],
  next: &SpkiPublicKey,
  previous: &SpkiPublicKey,
) -> anyhow::Result<PathBuf> {
  if candidate_keys(spec).iter().any(|(_, key)| key == previous) {
    commit_core_rotation(spec, previous)?;
  }
  let pin = rotation_pin(spec, Some(previous))?;
  let candidate = candidate_pin(&pin);
  if pinned_at(&candidate).is_some_and(|key| key == *next) {
    return Ok(pin);
  }
  next.write_pem_sync(&candidate).with_context(|| {
    format!("Failed to write Core's next public key to {candidate:?}")
  })?;
  Ok(pin)
}

/// Phase 2 of a two phase Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: `next`, prepared beside a pin
/// ([prepare_core_rotation]), is written to that pin, and its `.next`
/// removed: the previous key is no longer accepted. Whether it changed
/// anything: a pin holding `next` already is done (a repeated commit).
/// A key neither prepared nor pinned is an error, changing nothing.
pub fn commit_core_rotation(
  spec: &[String],
  next: &SpkiPublicKey,
) -> anyhow::Result<bool> {
  let pins = pin_files(spec);
  for pin in &pins {
    let candidate = candidate_pin(pin);
    if !pinned_at(&candidate).is_some_and(|key| key == *next) {
      continue;
    }
    if !pinned_at(pin).is_some_and(|key| key == *next) {
      next.write_pem_sync(resolve_pin_path(pin)?).with_context(
        || {
          format!("Failed to write Core's new public key to {pin:?}")
        },
      )?;
    }
    remove_candidate(&candidate)?;
    return Ok(true);
  }
  if pins
    .iter()
    .any(|pin| pinned_at(pin).is_some_and(|key| key == *next))
  {
    return Ok(false);
  }
  Err(anyhow!(
    "{next} is not the next key of a Core key rotation on this Periphery (not prepared, or aborted), nor a Core public key it pins"
  ))
}

/// An aborted Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: the next key `candidate` is no longer
/// accepted (its `.next` is removed). Whether one was there.
pub fn abort_core_rotation(
  spec: &[String],
  candidate: &SpkiPublicKey,
) -> anyhow::Result<bool> {
  let mut removed = false;
  for pin in pin_files(spec) {
    let path = candidate_pin(&pin);
    if pinned_at(&path).is_some_and(|key| key == *candidate) {
      remove_candidate(&path)?;
      removed = true;
    }
  }
  Ok(removed)
}

fn remove_candidate(path: &Path) -> anyhow::Result<()> {
  match std::fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(e) => Err(e).with_context(|| {
      format!("Failed to remove the next Core public key at {path:?}")
    }),
  }
}

/// The pin file a Core key rotation writes the new key of the Core
/// whose key was `previous` to: the `file:` entry of `spec` (the
/// `core_public_keys` in use) holding `previous`. A Periphery trusting
/// several Cores (a pin file each) keeps the other Cores' pins. Only
/// when no file holds it (eg. Core was pinned in memory as the file
/// couldn't be written), the first `file:` entry which doesn't exist
/// yet: the pin of a first Core.
///
/// Without `previous` (Cores before v2.4 don't send it), only a single
/// pin file is unambiguous.
pub fn rotation_pin(
  spec: &[String],
  previous: Option<&SpkiPublicKey>,
) -> anyhow::Result<PathBuf> {
  let files = spec
    .iter()
    .filter_map(|entry| mogh_pki::key_spec_path(entry).ok().flatten())
    .map(PathBuf::from)
    .collect::<Vec<_>>();
  // Both ways out work whichever Core rotates: one with the two
  // phases (Core keeps its key when this refuses the prepare, so
  // there is no new key to add yet) and an older one (switched).
  let in_config = || {
    anyhow!(
      "This Periphery pins Core's key inline in its config ('core_public_keys'), which a Core key rotation can't update. Either move the pin to a file, which rotations update: write Core's current public key (Komodo Settings page) to <root_directory>/keys/core.pub and remove 'core_public_keys' (or set it to 'file:<path>' of another file), then restart Periphery. Or keep it inline: disable this Server in Komodo for the rotation, and once Core has its new key, put that key in 'core_public_keys', restart Periphery and enable the Server again"
    )
  };
  let Some(previous) = previous else {
    return match files.as_slice() {
      [file] => Ok(file.clone()),
      [] => Err(in_config()),
      _ => Err(anyhow!(
        "Core didn't send the key it replaces (Core before v2.4), and this Periphery pins Core keys in several files ({files:?}): upgrade Core, or add the new key to the file of this Core"
      )),
    };
  };
  if let Some(file) = files.iter().find(|file| {
    pinned_at(file).is_some_and(|pinned| pinned == *previous)
  }) {
    return Ok(file.clone());
  }
  let pinned_inline = spec
    .iter()
    .filter(|entry| {
      mogh_pki::key_spec_path(entry).is_ok_and(|path| path.is_none())
    })
    .any(|entry| {
      HybridPublicKey::parse(PkiKind::Mutual, entry)
        .is_ok_and(|pinned| pinned.public_key == *previous)
    });
  if pinned_inline {
    return Err(in_config());
  }
  files.into_iter().find(|file| !file.exists()).ok_or_else(|| {
    anyhow!(
      "None of the Core public key files of this Periphery holds the key of the Core rotating it, so it can't tell which one to update: write Core's current public key (Komodo Settings page) to the file of this Core and restart Periphery, or disable this Server in Komodo for the rotation, and once Core has its new key, put that key in the file of this Core, restart Periphery and enable the Server again"
    )
  })
}

/// Where the pin file `path` is written: `path` itself while nothing
/// is there (the first Core's pin), else the file it resolves to,
/// absolute and with every symlink followed (mogh_pki's rule for key
/// files). A pin is written through a temporary file renamed over
/// the path, which over a symlink (eg. from the config directory into
/// a volume) would replace the link with a file of its own and leave
/// the previous Core key where the link points: a Periphery set up
/// again with the link would trust the previous key. A link to a file
/// which doesn't exist is an error.
fn resolve_pin_path(path: &Path) -> anyhow::Result<PathBuf> {
  match std::fs::symlink_metadata(path) {
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      Ok(path.to_path_buf())
    }
    Err(e) => Err(e).with_context(|| {
      format!("Failed to read the Core public key pin {path:?}")
    }),
    Ok(_) => std::fs::canonicalize(path).with_context(|| {
      format!(
        "Failed to resolve the Core public key pin {path:?}: a symlink must point to an existing file"
      )
    }),
  }
}

/// Whether a `file:` Core public key which doesn't load is pinned
/// to the first Core which connects, rather than stopping Periphery.
///
/// - With only outbound connections, Periphery connects to the
///   Core it is configured with.
/// - The inbound server, which any client can reach, pins
///   the default file (`keys/core.pub`) when it doesn't exist.
///   A file configured in 'core_public_keys', or a default one
///   which exists but doesn't hold a key, is a mistake to fix:
///   pinning whoever connects next could pin another client.
fn pins_first_core(config: &PeripheryConfig, path: &Path) -> bool {
  !config.server_enabled()
    || (config.core_public_keys.is_none() && !path.exists())
}

/// The startup error for a `file:` Core public key `path` which
/// doesn't load (`e`) and doesn't pin the first Core either (see
/// [pins_first_core]). For a file set in 'core_public_keys' which
/// doesn't exist, it says what to do: the read error alone left an
/// inbound Periphery (eg. the bundled compose file with its
/// PERIPHERY_CORE_ADDRESS left out) restarting in a loop, never
/// saying the file has to be there first.
fn unpinned_key_error(
  config: &PeripheryConfig,
  path: &Path,
  e: &anyhow::Error,
) -> String {
  if config.core_public_keys.is_none() || path.exists() {
    return format!("{e:#}");
  }
  let default = config.root_directory.join("keys/core.pub");
  format!(
    "{e:#} | Periphery accepts inbound connections, and doesn't trust the first Core which connects for a key file set in 'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS): any client reaching it could be the first. Put Core's public key (on the Komodo Settings page) at {path:?} first, or remove 'core_public_keys' to pin the first Core which connects at the default {default:?}."
  )
}

/// Core Address / Host -> Channel
pub type CoreConnection = BufferedChannel<EncodedTransportMessage>;
pub type CoreConnections = CloneCache<String, Arc<CoreConnection>>;

pub fn core_connections() -> &'static CoreConnections {
  static CORE_CONNECTIONS: OnceLock<CoreConnections> =
    OnceLock::new();
  CORE_CONNECTIONS.get_or_init(Default::default)
}

pub fn stats_client() -> &'static RwLock<StatsClient> {
  static STATS_CLIENT: OnceLock<RwLock<StatsClient>> =
    OnceLock::new();
  STATS_CLIENT.get_or_init(|| RwLock::new(StatsClient::default()))
}

pub fn terminals() -> &'static CloneVecCache<Arc<PeripheryTerminal>> {
  static TERMINALS: OnceLock<CloneVecCache<Arc<PeripheryTerminal>>> =
    OnceLock::new();
  TERMINALS.get_or_init(Default::default)
}

#[derive(Default)]
pub struct TerminalChannels(CloneCache<Uuid, Arc<TerminalChannel>>);

impl TerminalChannels {
  pub async fn get(
    &self,
    channel: &Uuid,
  ) -> Option<Arc<TerminalChannel>> {
    self.0.get(channel).await
  }

  pub async fn insert(
    &self,
    channel: Uuid,
    terminal: Arc<TerminalChannel>,
  ) -> Option<Arc<TerminalChannel>> {
    self.0.insert(channel, terminal).await
  }

  pub async fn remove(&self, channel: &Uuid) {
    let Some(channel) = self.0.remove(channel).await else {
      return;
    };
    channel.cancel.cancel();
  }
}

pub fn terminal_channels() -> &'static TerminalChannels {
  static TERMINAL_CHANNELS: OnceLock<TerminalChannels> =
    OnceLock::new();
  TERMINAL_CHANNELS.get_or_init(Default::default)
}

#[derive(Debug)]
pub struct TerminalChannel {
  pub sender: mpsc::Sender<TerminalStdinMessage>,
  pub cancel: CancellationToken,
}

pub fn terminal_triggers() -> &'static TerminalTriggers {
  static TERMINAL_TRIGGERS: OnceLock<TerminalTriggers> =
    OnceLock::new();
  TERMINAL_TRIGGERS.get_or_init(Default::default)
}

/// Periphery must wait for Core to finish setting
/// up channel forwarding before sending message,
/// or the first sent messages may be missed.
#[derive(Default)]
pub struct TerminalTriggers(CloneCache<Uuid, Arc<TerminalTrigger>>);

impl TerminalTriggers {
  #[instrument("InsertTerminalTrigger", skip(self))]
  pub async fn insert(&self, channel: Uuid) {
    let (sender, receiver) = oneshot::channel();
    let trigger = Arc::new(TerminalTrigger {
      sender: Some(sender).into(),
      receiver: Some(receiver).into(),
    });
    self.0.insert(channel, trigger).await;
  }

  pub async fn send(&self, channel: &Uuid) -> anyhow::Result<()> {
    let trigger = self.0.get(channel).await.with_context(|| {
      format!("No trigger found for channel {channel}")
    })?;
    trigger.send().await
  }

  pub async fn recv(&self, channel: &Uuid) -> anyhow::Result<()> {
    let trigger = self.0.get(channel).await.with_context(|| {
      format!("No trigger found for channel {channel}")
    })?;
    trigger.wait().await?;
    self.0.remove(channel).await;
    Ok(())
  }

  /// Remove a trigger which will never be received,
  /// eg. after a timeout waiting for it.
  pub async fn remove(&self, channel: &Uuid) {
    self.0.remove(channel).await;
  }
}

#[derive(Debug)]
pub struct TerminalTrigger {
  sender: Mutex<Option<oneshot::Sender<()>>>,
  receiver: Mutex<Option<oneshot::Receiver<()>>>,
}

impl TerminalTrigger {
  /// This consumes the Trigger Sender.
  pub async fn send(&self) -> anyhow::Result<()> {
    let mut sender = self.sender.lock().await;
    let sender = sender
      .take()
      .context("Called TerminalTrigger 'send' more than once.")?;
    sender
      .send(())
      .map_err(|_| anyhow!("TerminalTrigger sender already used"))
  }

  /// This consumes the Trigger Receiver.
  pub async fn wait(&self) -> anyhow::Result<()> {
    let mut receiver = self.receiver.lock().await;
    let receiver = receiver
      .take()
      .context("Called TerminalTrigger 'wait' more than once.")?;
    receiver.await.context("Failed to receive TerminalTrigger")
  }
}

pub fn docker_client() -> &'static SwappableDockerClient {
  static DOCKER_CLIENT: OnceLock<SwappableDockerClient> =
    OnceLock::new();
  DOCKER_CLIENT.get_or_init(SwappableDockerClient::init)
}

#[derive(Default)]
pub struct SwappableDockerClient(ArcSwap<Option<DockerClient>>);

impl SwappableDockerClient {
  pub fn init() -> Self {
    let docker = DockerClient::connect()
      // Only logs on first init, although keeps trying to connect
      .inspect_err(|e| warn!("{e:#}"))
      .ok();
    Self(ArcSwap::new(Arc::new(docker)))
  }

  pub fn load(&self) -> arc_swap::Guard<Arc<Option<DockerClient>>> {
    let res = self.0.load();
    if res.is_some() {
      return res;
    }
    self.reload();
    self.0.load()
  }

  pub fn reload(&self) {
    self.0.store(Arc::new(DockerClient::connect().ok()));
  }
}

pub type ContainerStatsMap = HashMap<String, ContainerStats>;

pub fn container_stats() -> &'static ArcSwap<ContainerStatsMap> {
  static CONTAINER_STATS: OnceLock<ArcSwap<ContainerStatsMap>> =
    OnceLock::new();
  CONTAINER_STATS.get_or_init(Default::default)
}

pub async fn host_public_ip() -> Option<&'static String> {
  static PUBLIC_IPS: OnceCell<Option<String>> = OnceCell::const_new();
  PUBLIC_IPS
    .get_or_init(|| async {
      resolve_host_public_ip()
        .await
        .inspect_err(|e| {
          warn!("Failed to resolve host public ip | {e:#}")
        })
        .ok()
    })
    .await
    .as_ref()
}

type CancelCache = CloneCache<String, CancellationToken>;

/// Maps build id => CancellationToken
pub fn build_cancel_cache() -> &'static CancelCache {
  static BUILD_CANCEL_CACHE: OnceLock<CancelCache> = OnceLock::new();
  BUILD_CANCEL_CACHE.get_or_init(Default::default)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A directory of its own for a test, empty.
  fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_state_test_{}_{name}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// The config of a Periphery which only connects out, with its
  /// root directory at `root`: the default pin file
  /// (`<root>/keys/core.pub`) is written by the first Core.
  fn outbound(root: &Path) -> PeripheryConfig {
    PeripheryConfig {
      root_directory: root.to_path_buf(),
      core_addresses: vec![String::from("wss://komodo.example.com")],
      ..Default::default()
    }
  }

  /// The Core public keys of `config` as a Periphery start loads
  /// them.
  fn started(config: PeripheryConfig) -> CorePublicKeys {
    CorePublicKeys::new(Box::leak(Box::new(config)))
  }

  /// Core public keys which pin `keys` in memory, with nothing on
  /// disk (a root directory of their own, which doesn't exist).
  fn core_public_keys_with(
    keys: Vec<SpkiPublicKey>,
  ) -> CorePublicKeys {
    static NEXT: std::sync::atomic::AtomicUsize =
      std::sync::atomic::AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
      "komodo_periphery_state_test_{}_memory_{}",
      std::process::id(),
      NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(PeripheryConfig {
        root_directory: root,
        ..Default::default()
      }));
    CorePublicKeys {
      config,
      keys: ArcSwap::new(Arc::new(keys)),
      candidates: Default::default(),
      to_write: Default::default(),
      post_quantum: PostQuantumPins::new(post_quantum_pins_path(
        config,
      ))
      .unwrap(),
      pin_lock: Default::default(),
    }
  }

  /// A Core key pair from v2.4 on: with a post-quantum key.
  fn core_keys() -> EncodedKeyPair {
    let keys = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    assert!(proved(&keys).is_post_quantum());
    keys
  }

  /// What a Core with `keys` proves in a login from v2.4 on.
  fn proved(keys: &EncodedKeyPair) -> HybridPublicKey {
    hybrid_public_key(keys).unwrap()
  }

  /// What a Core with `keys` proves in a login before v2.4, and what
  /// somebody proves who only has the X25519 private key.
  fn classical(keys: &EncodedKeyPair) -> HybridPublicKey {
    HybridPublicKey::classical(keys.public.clone())
  }

  /// The X25519 key of `keys` with another post-quantum key: what a
  /// Core proves whose key file was given a new one, and somebody
  /// with the X25519 private key and a post-quantum key of their own.
  fn with_another_post_quantum_key(
    keys: &EncodedKeyPair,
  ) -> HybridPublicKey {
    HybridPublicKey {
      public_key: keys.public.clone(),
      post_quantum: proved(&core_keys()).post_quantum,
    }
  }

  fn fingerprint(keys: &EncodedKeyPair) -> PqFingerprint {
    proved(keys).post_quantum.unwrap()
  }

  fn required(keys: &EncodedKeyPair, given: bool) -> CoreKeyVerdict {
    CoreKeyVerdict::PostQuantumRequired {
      pinned: PostQuantumPin {
        fingerprint: fingerprint(keys),
        given,
      },
    }
  }

  /// The lines of the file of recorded post-quantum keys which pin
  /// one (comments left out).
  fn recorded_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
      .unwrap_or_default()
      .lines()
      .filter(|line| !line.starts_with('#') && !line.is_empty())
      .map(String::from)
      .collect()
  }

  /// No pinned key is no Core accepted, not any.
  #[tokio::test]
  async fn an_empty_pinned_list_accepts_no_core() {
    let core = core_keys();
    let other = core_keys();
    let none = core_public_keys_with(Vec::new());
    for key in [proved(&core), classical(&core)] {
      assert_eq!(none.check(&key).await, CoreKeyVerdict::Unknown);
      assert!(!none.could_accept(&key.public_key));
    }
    let pinned = core_public_keys_with(vec![core.public.clone()]);
    assert_eq!(
      pinned.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    assert!(pinned.could_accept(&core.public));
    for key in [proved(&other), classical(&other)] {
      assert_eq!(pinned.check(&key).await, CoreKeyVerdict::Unknown);
      assert!(!pinned.could_accept(&key.public_key));
    }
  }

  /// The first Core to connect is pinned with both keys it proved:
  /// the X25519 key in the pin file, as a Periphery before v2.4
  /// reads it, the ML-DSA-65 key in the file beside it. From then on
  /// the X25519 key alone logs nobody in (what its private key
  /// computed from the public key some day gives), nor does another
  /// ML-DSA-65 key with it, also after a restart.
  #[tokio::test]
  async fn the_first_core_is_pinned_with_its_post_quantum_key() {
    let root = test_dir("first_core");
    let (core, other) = (core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let pins = root.join("keys/core.pq");

    let keys = started(outbound(&root));
    assert_eq!(keys.post_quantum_pins_path(), pins);
    // Whoever connects first is trusted.
    assert!(keys.could_accept(&core.public));
    assert!(keys.could_accept(&other.public));
    // Looking at a key pins nothing.
    assert!(!pin.exists());

    assert_eq!(
      keys.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap(),
      core.public
    );
    assert_eq!(recorded_lines(&pins), [proved(&core).to_string()]);
    assert_eq!(
      keys.pinned_post_quantum(&core.public),
      Some(PostQuantumPin {
        fingerprint: fingerprint(&core),
        given: false
      })
    );

    for keys in [&keys, &started(outbound(&root))] {
      assert!(keys.could_accept(&core.public));
      assert!(!keys.could_accept(&other.public));
      assert_eq!(
        keys.check(&proved(&core)).await,
        CoreKeyVerdict::Accepted
      );
      assert_eq!(
        keys.check(&classical(&core)).await,
        required(&core, false)
      );
      assert_eq!(
        keys.check(&with_another_post_quantum_key(&core)).await,
        required(&core, false)
      );
      assert_eq!(
        keys.check(&proved(&other)).await,
        CoreKeyVerdict::Unknown
      );
    }
    // Refusals change nothing.
    assert_eq!(recorded_lines(&pins), [proved(&core).to_string()]);

    let _ = std::fs::remove_dir_all(&root);
  }

  /// A Core pinned before v2.4 (the X25519 key alone) is accepted as
  /// before, until it proves an ML-DSA-65 key: that one is pinned,
  /// and required from then on. Removing its line from the file (and
  /// a restart) accepts the Core without again, eg. after its key
  /// file was replaced by one without.
  #[tokio::test]
  async fn a_pinned_core_is_held_to_the_post_quantum_key_it_proves() {
    let root = test_dir("enrolls");
    let core = core_keys();
    let pin = root.join("keys/core.pub");
    let pins = root.join("keys/core.pq");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    core.public.write_pem_sync(&pin).unwrap();

    let keys = started(outbound(&root));
    // A Core before v2.4, as often as it likes.
    for _ in 0..2 {
      assert_eq!(
        keys.check(&classical(&core)).await,
        CoreKeyVerdict::Accepted
      );
    }
    assert!(!pins.exists());
    assert_eq!(keys.pinned_post_quantum(&core.public), None);

    // Core v2.4.
    assert_eq!(
      keys.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(recorded_lines(&pins), [proved(&core).to_string()]);
    assert_eq!(
      keys.check(&classical(&core)).await,
      required(&core, false)
    );
    // The first one proved stays: another one doesn't replace it.
    assert_eq!(
      keys.check(&with_another_post_quantum_key(&core)).await,
      required(&core, false)
    );
    assert_eq!(recorded_lines(&pins), [proved(&core).to_string()]);
    // The pin file is what it was.
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap(),
      core.public
    );

    // The operator removes the line: the Core is accepted without
    // after a restart, and pins what it proves next.
    std::fs::remove_file(&pins).unwrap();
    let restarted = started(outbound(&root));
    assert_eq!(
      restarted.check(&classical(&core)).await,
      CoreKeyVerdict::Accepted
    );
    let again = with_another_post_quantum_key(&core);
    assert_eq!(
      restarted.check(&again).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(recorded_lines(&pins), [again.to_string()]);
    assert_eq!(
      restarted.check(&proved(&core)).await,
      CoreKeyVerdict::PostQuantumRequired {
        pinned: PostQuantumPin {
          fingerprint: again.post_quantum.clone().unwrap(),
          given: false
        }
      }
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// A Core key given with the fingerprint of its ML-DSA-65 key
  /// (as the Komodo Settings page shows it) requires both from the
  /// first login, inline and in a pin file, and wins over one this
  /// Periphery recorded.
  #[tokio::test]
  async fn a_core_key_given_with_its_fingerprint_requires_both() {
    let root = test_dir("given");
    let (inline, in_file) = (core_keys(), core_keys());
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let file = root.join("keys/other-core.pub");
    std::fs::write(&file, format!("{}\n", proved(&in_file))).unwrap();
    // Recorded at an earlier time, for the key now given.
    let pins = root.join("keys/core.pq");
    std::fs::write(
      &pins,
      format!("{}\n", with_another_post_quantum_key(&inline)),
    )
    .unwrap();
    let config = PeripheryConfig {
      core_public_keys: Some(vec![
        proved(&inline).to_string(),
        format!("file:{}", file.display()),
      ]),
      ..outbound(&root)
    };

    let keys = started(config);
    assert_eq!(
      *keys.load().as_ref(),
      [inline.public.clone(), in_file.public.clone()]
    );
    for core in [&inline, &in_file] {
      assert!(keys.could_accept(&core.public));
      assert_eq!(
        keys.check(&classical(core)).await,
        required(core, true)
      );
      assert_eq!(
        keys.check(&with_another_post_quantum_key(core)).await,
        required(core, true)
      );
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Accepted
      );
    }
    // Nothing given is written to the file of recorded keys.
    assert_eq!(recorded_lines(&pins).len(), 1);

    let _ = std::fs::remove_dir_all(&root);
  }

  /// The next key of a Core key rotation comes with its ML-DSA-65
  /// key, pinned at the prepare: a login with the next X25519 key
  /// alone is refused and commits nothing. Core's login with both
  /// commits the rotation, and the line of the previous key goes.
  /// An aborted rotation's line goes too.
  #[tokio::test]
  async fn a_core_key_rotation_pins_the_next_post_quantum_key() {
    let root = test_dir("rotation");
    let (previous, next, aborted) =
      (core_keys(), core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let pins = root.join("keys/core.pq");
    let pinned =
      || SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap();

    let keys = started(outbound(&root));
    assert_eq!(
      keys.check(&proved(&previous)).await,
      CoreKeyVerdict::Accepted
    );

    // Aborted: the next key and its line are gone.
    keys
      .prepare_rotation(&proved(&aborted), &previous.public)
      .await
      .unwrap();
    assert_eq!(
      recorded_lines(&pins),
      [proved(&previous).to_string(), proved(&aborted).to_string()]
    );
    assert!(keys.abort_rotation(&aborted.public).await.unwrap());
    assert_eq!(
      recorded_lines(&pins),
      [proved(&previous).to_string()]
    );
    assert_eq!(
      keys.check(&proved(&aborted)).await,
      CoreKeyVerdict::Unknown
    );

    // Prepared: both keys are accepted, each with its own
    // post-quantum key only. Repeated, nothing changes.
    for _ in 0..2 {
      keys
        .prepare_rotation(&proved(&next), &previous.public)
        .await
        .unwrap();
      assert_eq!(
        recorded_lines(&pins),
        [proved(&previous).to_string(), proved(&next).to_string()]
      );
    }
    assert!(keys.could_accept(&next.public));
    for refused in
      [classical(&next), with_another_post_quantum_key(&next)]
    {
      assert_eq!(keys.check(&refused).await, required(&next, false));
    }
    // Nothing was committed by them, also after a restart.
    assert_eq!(pinned(), previous.public);
    let restarted = started(outbound(&root));
    assert_eq!(
      restarted.check(&classical(&next)).await,
      required(&next, false)
    );
    assert_eq!(
      restarted.check(&proved(&previous)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(pinned(), previous.public);

    // Core logs in with its next key: the commit.
    assert_eq!(
      keys.check(&proved(&next)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(pinned(), next.public);
    assert_eq!(recorded_lines(&pins), [proved(&next).to_string()]);
    assert_eq!(
      keys.check(&proved(&previous)).await,
      CoreKeyVerdict::Unknown
    );
    assert_eq!(
      keys.check(&classical(&next)).await,
      required(&next, false)
    );

    // The commit request: the same, and repeated it changes nothing.
    let (after, then) = (core_keys(), core_keys());
    keys
      .prepare_rotation(&proved(&after), &next.public)
      .await
      .unwrap();
    for changed in [true, false] {
      assert_eq!(
        keys.commit_rotation(&after.public).await.unwrap(),
        changed
      );
      assert_eq!(pinned(), after.public);
      assert_eq!(recorded_lines(&pins), [proved(&after).to_string()]);
    }

    // The single request of a rotation (a Core before v2.4), which
    // replaces the pin at once: a key named with its post-quantum
    // key is pinned with it, and the line of the key it replaces
    // goes.
    keys.write_pin(&pin, &proved(&then)).await.unwrap();
    assert_eq!(pinned(), then.public);
    assert_eq!(recorded_lines(&pins), [proved(&then).to_string()]);
    assert_eq!(
      keys.check(&classical(&then)).await,
      required(&then, false)
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// A Core key rotation takes no post-quantum key off a Core. The
  /// next key of a Core whose key has one pinned (recorded, or
  /// given with the key) is named with one too: named without, it
  /// is refused by both rotation requests, which change nothing. A
  /// Core without one pinned (before v2.4) rotates as before.
  #[tokio::test]
  async fn a_core_key_rotation_keeps_the_post_quantum_key() {
    for given in [false, true] {
      let root = test_dir(&format!("rotation_keeps_{given}"));
      let (current, next) = (core_keys(), core_keys());
      let pin = root.join("keys/core.pub");
      let pins = root.join("keys/core.pq");
      std::fs::create_dir_all(root.join("keys")).unwrap();
      if given {
        // Pinned by the operator, with the fingerprint.
        std::fs::write(&pin, format!("{}\n", proved(&current)))
          .unwrap();
      }
      let keys = started(outbound(&root));
      assert_eq!(
        keys.check(&proved(&current)).await,
        CoreKeyVerdict::Accepted
      );
      assert_eq!(
        keys.pinned_post_quantum(&current.public).unwrap().given,
        given
      );
      let before = (
        std::fs::read_to_string(&pin).unwrap(),
        std::fs::read_to_string(&pins).ok(),
      );

      let named_without = [
        keys
          .prepare_rotation(&classical(&next), &current.public)
          .await
          .map(|_| ()),
        keys.write_pin(&pin, &classical(&next)).await,
      ];
      for refused in named_without {
        let e = refused.unwrap_err().to_string();
        assert!(
          e.starts_with(&format!(
            "Core named its next public key {} without a post-quantum key, while this Periphery has one pinned for its current key {} ({})",
            next.public,
            current.public,
            fingerprint(&current)
          )),
          "{e}"
        );
      }
      // Nothing changed.
      assert_eq!(
        (
          std::fs::read_to_string(&pin).unwrap(),
          std::fs::read_to_string(&pins).ok(),
        ),
        before
      );
      assert!(!candidate_pin(&pin).exists());
      assert!(!keys.could_accept(&next.public));
      assert_eq!(
        keys.check(&proved(&current)).await,
        CoreKeyVerdict::Accepted
      );

      // Named with one: prepared.
      keys
        .prepare_rotation(&proved(&next), &current.public)
        .await
        .unwrap();
      assert!(keys.could_accept(&next.public));
      assert_eq!(
        keys.check(&classical(&next)).await,
        required(&next, false)
      );

      let _ = std::fs::remove_dir_all(&root);
    }

    // A Core before v2.4, whose key has no post-quantum key pinned:
    // its next key is named without one, by either request.
    let root = test_dir("rotation_keeps_legacy");
    let (current, next, then) =
      (core_keys(), core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let pins = root.join("keys/core.pq");
    let pinned =
      || SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap();
    let keys = started(outbound(&root));
    assert_eq!(
      keys.check(&classical(&current)).await,
      CoreKeyVerdict::Accepted
    );
    keys
      .prepare_rotation(&classical(&next), &current.public)
      .await
      .unwrap();
    assert_eq!(
      keys.check(&classical(&next)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(pinned(), next.public);
    keys.write_pin(&pin, &classical(&then)).await.unwrap();
    assert_eq!(pinned(), then.public);
    assert_eq!(
      keys.check(&classical(&then)).await,
      CoreKeyVerdict::Accepted
    );
    assert!(!pins.exists());

    let _ = std::fs::remove_dir_all(&root);
  }

  /// The post-quantum key of a rotation's next key is written to its
  /// file before the next key is written where it is accepted. When
  /// it can't be written, the rotation request fails, and the next
  /// key is accepted nowhere: Periphery stopping in between leaves
  /// no next key which logs in without it. A next key which then
  /// can't be written leaves no line either.
  #[tokio::test]
  async fn a_next_key_is_accepted_only_with_its_post_quantum_key_written()
   {
    let root = test_dir("rotation_unwritten");
    let (current, next) = (core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let pins = root.join("keys/core.pq");
    let pinned =
      || SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap();
    let keys = started(outbound(&root));
    assert_eq!(
      keys.check(&proved(&current)).await,
      CoreKeyVerdict::Accepted
    );
    let candidate = candidate_pin(&pin);
    let contents = std::fs::read_to_string(&pins).unwrap();

    // The file of recorded keys can't be written (a directory is
    // where its temporary file goes).
    let blocking = root.join("keys/core.pq.tmp");
    std::fs::create_dir(&blocking).unwrap();
    let unwritten = [
      keys
        .prepare_rotation(&proved(&next), &current.public)
        .await
        .map(|_| ()),
      keys.write_pin(&pin, &proved(&next)).await,
    ];
    for refused in unwritten {
      let e = format!("{:#}", refused.unwrap_err());
      assert!(
        e.starts_with(&format!(
          "Failed to write the post-quantum key of the Core public key {} to {pins:?}, and the key isn't accepted without it there",
          next.public
        )),
        "{e}"
      );
    }
    assert!(!candidate.exists());
    assert_eq!(pinned(), current.public);
    assert!(!keys.could_accept(&next.public));
    assert_eq!(keys.pinned_post_quantum(&next.public), None);
    assert_eq!(std::fs::read_to_string(&pins).unwrap(), contents);
    assert_eq!(
      keys.check(&proved(&current)).await,
      CoreKeyVerdict::Accepted
    );

    // The next key can't be written where it is accepted (a
    // directory is there): its line doesn't stay.
    std::fs::remove_dir(&blocking).unwrap();
    std::fs::create_dir(&candidate).unwrap();
    assert!(
      keys
        .prepare_rotation(&proved(&next), &current.public)
        .await
        .is_err()
    );
    assert!(!keys.could_accept(&next.public));
    assert_eq!(keys.pinned_post_quantum(&next.public), None);
    assert_eq!(recorded_lines(&pins), [proved(&current).to_string()]);

    // Both can be written: prepared.
    std::fs::remove_dir(&candidate).unwrap();
    keys
      .prepare_rotation(&proved(&next), &current.public)
      .await
      .unwrap();
    assert!(candidate.exists());
    assert_eq!(
      recorded_lines(&pins),
      [proved(&current).to_string(), proved(&next).to_string()]
    );
    assert_eq!(
      keys.check(&classical(&next)).await,
      required(&next, false)
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// The file of recorded post-quantum keys: a line per Core key,
  /// read again as written. Keys which can't be written stay pinned
  /// in memory, and are written once they can be.
  #[test]
  fn recorded_post_quantum_keys_are_kept_in_their_file() {
    let root = test_dir("pins_file");
    let (first, second) = (core_keys(), core_keys());
    let path = root.join("keys/core.pq");

    let pins = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(pins.pinned(&first.public), None);
    // A key without a post-quantum key records nothing.
    assert!(!pins.record(&classical(&first)).unwrap());
    assert!(!pins.replace(&classical(&first)).unwrap());
    assert!(!path.exists());

    assert!(pins.record(&proved(&first)).unwrap());
    assert!(pins.record(&proved(&second)).unwrap());
    // Recorded once: only a replace changes it.
    let other = with_another_post_quantum_key(&first);
    assert!(!pins.record(&other).unwrap());
    assert_eq!(
      recorded_lines(&path),
      [proved(&first).to_string(), proved(&second).to_string()]
    );
    assert!(
      std::fs::read_to_string(&path).unwrap().starts_with("# ")
    );
    // No temporary file is left beside it.
    assert_eq!(
      std::fs::read_dir(root.join("keys")).unwrap().count(),
      1
    );
    assert!(pins.replace(&other).unwrap());
    assert!(!pins.replace(&other).unwrap());
    assert_eq!(
      recorded_lines(&path),
      [other.to_string(), proved(&second).to_string()]
    );

    // Read again by the next start.
    let restarted = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(
      restarted.pinned(&first.public).unwrap().fingerprint,
      other.post_quantum.clone().unwrap()
    );
    assert_eq!(
      restarted.pinned(&second.public).unwrap().fingerprint,
      fingerprint(&second)
    );

    // The last one forgotten removes the file.
    restarted.forget(&first.public);
    assert_eq!(recorded_lines(&path), [proved(&second).to_string()]);
    restarted.forget(&second.public);
    assert!(!path.exists());
    restarted.forget(&second.public);

    // A file which can't be written (a directory is where its
    // temporary file goes): the keys stay pinned in memory, also
    // through a reload.
    let blocked = root.join("blocked/core.pq");
    let blocking = root.join("blocked/core.pq.tmp");
    std::fs::create_dir_all(&blocking).unwrap();
    let unwritable = PostQuantumPins::new(blocked.clone()).unwrap();
    assert!(unwritable.record(&proved(&first)).unwrap());
    assert!(!blocked.exists());
    assert_eq!(
      unwritable.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    unwritable.reload(Vec::new());
    assert_eq!(
      unwritable.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    // Given by the operator: wins over the recorded one.
    unwritable.reload(vec![other.clone()]);
    assert_eq!(
      unwritable.pinned(&first.public),
      Some(PostQuantumPin {
        fingerprint: other.post_quantum.clone().unwrap(),
        given: true
      })
    );
    // Written with the next key, once the file can be.
    std::fs::remove_dir(&blocking).unwrap();
    assert!(unwritable.record(&proved(&second)).unwrap());
    assert_eq!(
      recorded_lines(&blocked),
      [proved(&first).to_string(), proved(&second).to_string()]
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// A file of recorded post-quantum keys edited by hand. The first
  /// line of a key counts, a key alone pins nothing, and what starts
  /// with no key is left out. A key followed by something which is
  /// no fingerprint stays pinned, to a fingerprint no Core proves:
  /// left out, the next Core to prove that key would have any
  /// post-quantum key pinned.
  #[tokio::test]
  async fn a_recorded_key_whose_fingerprint_does_not_read_stays_pinned()
   {
    let root = test_dir("pins_edited");
    let path = root.join("keys/core.pq");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let (first, alone, elsewhere) =
      (core_keys(), core_keys(), core_keys());
    // The same fingerprint with other trailing bits: no canonical
    // base64, which mogh_pki reads no fingerprint from.
    let other_spelling = |keys: &EncodedKeyPair| {
      const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      let fingerprint = fingerprint(keys).to_string();
      let last = fingerprint.as_bytes()[42] as char;
      let next =
        ALPHABET.as_bytes()[ALPHABET.find(last).unwrap() + 1] as char;
      format!("{}{next}=", &fingerprint[..42])
    };
    // What follows a key in place of its fingerprint.
    let unread: Vec<(EncodedKeyPair, String)> = [
      String::from(".short"),
      String::from("."),
      String::from(".47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="),
      String::from(" {fingerprint}"),
      String::from(":{fingerprint}"),
      String::from(".{fingerprint} # core"),
      String::from(".{fingerprint}.{fingerprint}"),
      String::from(".{other_spelling}"),
    ]
    .into_iter()
    .map(|behind| {
      let keys = core_keys();
      let behind = behind
        .replace("{fingerprint}", fingerprint(&keys).as_str())
        .replace("{other_spelling}", &other_spelling(&keys));
      (keys, behind)
    })
    .collect();
    let unprovable = PostQuantumPin {
      fingerprint: unprovable_fingerprint(),
      given: false,
    };

    let mut contents = format!(
      "# a comment\n\n  {}  \n{}\nnot a key\nnot a key.{}\n{}\n",
      proved(&first),
      with_another_post_quantum_key(&first),
      fingerprint(&elsewhere),
      alone.public,
    );
    for (keys, behind) in &unread {
      // A line which reads, further down, changes nothing.
      contents.push_str(&format!(
        "{}{behind}\n{}\n",
        keys.public,
        proved(keys)
      ));
    }
    std::fs::write(&path, &contents).unwrap();

    let edited = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(
      edited.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    assert_eq!(edited.pinned(&alone.public), None);
    assert_eq!(edited.pinned(&elsewhere.public), None);
    for (keys, behind) in &unread {
      assert_eq!(
        edited.pinned(&keys.public),
        Some(unprovable.clone()),
        "{behind}"
      );
    }

    // The Core of such a key is refused, whatever it proves.
    let config = || PeripheryConfig {
      core_public_keys: Some(
        unread
          .iter()
          .map(|(keys, _)| keys.public.to_string())
          .chain([alone.public.to_string()])
          .collect(),
      ),
      ..outbound(&root)
    };
    let keys = started(config());
    let refused = CoreKeyVerdict::PostQuantumRequired {
      pinned: unprovable.clone(),
    };
    for (core, _) in &unread {
      for proved in [
        proved(core),
        classical(core),
        with_another_post_quantum_key(core),
      ] {
        assert_eq!(keys.check(&proved).await, refused);
      }
    }
    // Nothing was written for it.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);

    // Written again with another key's pin, the keys stay pinned to
    // what no Core proves, also after a restart.
    assert_eq!(
      keys.check(&proved(&alone)).await,
      CoreKeyVerdict::Accepted
    );
    let lines = recorded_lines(&path);
    assert_eq!(lines.len(), unread.len() + 2);
    assert_eq!(lines[0], proved(&first).to_string());
    assert_eq!(lines[lines.len() - 1], proved(&alone).to_string());
    let restarted = started(config());
    for (core, _) in &unread {
      assert!(lines.contains(&format!(
        "{}.{}",
        core.public, unprovable.fingerprint
      )));
      assert_eq!(restarted.check(&proved(core)).await, refused);
    }

    let _ = std::fs::remove_dir_all(&root);
  }

  /// The lines of the file of recorded post-quantum keys in the
  /// spellings a hand edit leaves: which read as the pin, which
  /// keep the key pinned to a fingerprint no Core proves, and which
  /// pin nothing. The install script (`scripts/setup-periphery.py`)
  /// reads the file the same way before it adds a line.
  #[test]
  fn each_spelling_of_a_recorded_line_reads_one_way() {
    let keys = core_keys();
    let key = keys.public.to_string();
    let fp = fingerprint(&keys).to_string();
    // The same bytes with a bit set which the last character before
    // the padding doesn't use: no canonical base64.
    let respelled = |text: &str| {
      const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      let last = text.as_bytes()[text.len() - 2] as char;
      let next =
        ALPHABET.as_bytes()[ALPHABET.find(last).unwrap() + 1] as char;
      format!("{}{next}=", &text[..text.len() - 2])
    };
    // `{K}` the key, `{F}` its fingerprint; `'` respelled, `-`
    // without its end.
    let spelled = |line: &str| {
      line
        .replace("{K'}", &respelled(&key))
        .replace("{F'}", &respelled(&fp))
        .replace("{K-}", &key[..key.len() - 4])
        .replace("{F-}", &fp[..fp.len() - 1])
        .replace("{K}", &key)
        .replace("{F}", &fp)
    };
    // The fingerprint the line pins the key to, if it pins it.
    let read = |line: &str| {
      let line = spelled(line);
      let pins = parse_post_quantum_pins(
        Path::new("core.pq"),
        &format!("# recorded\n{line}\n"),
      );
      assert!(pins.len() <= 1, "{line:?}");
      pins.first().map(|pin| {
        assert_eq!(pin.public_key, keys.public, "{line:?}");
        pin.post_quantum.clone().unwrap().to_string()
      })
    };

    for pin in [
      "{K}.{F}",
      "  {K}.{F}  ",
      "{K}.{F}\r",
      "\t{K}.{F}\t",
      "{K} .{F}",
      "{K}\t.{F}",
      "\u{a0}{K}.{F}\u{2028}",
    ] {
      assert_eq!(read(pin).as_deref(), Some(fp.as_str()), "{pin:?}");
    }

    for nothing in [
      "{K}",
      "  {K}  ",
      "junk",
      "not a pin",
      ".{F}",
      "{F}",
      "# {K}.junk",
      "{K'}.{F}",
      "{K'}",
      "{K'} junk",
      "x{K}.{F}",
      "{K}=.{F}",
      "{K-}.{F}",
      "-----BEGIN PUBLIC KEY-----{K}-----END PUBLIC KEY-----.{F}",
    ] {
      assert_eq!(read(nothing), None, "{nothing:?}");
    }

    let unprovable = unprovable_fingerprint().to_string();
    for unread in [
      "{K}.",
      "{K}.short",
      "{K}.AAAA",
      "{K}.47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
      "{K}.{F}.{F}",
      "{K}.{F}.",
      "{K} {F}",
      "{K}:{F}",
      "{K},{F}",
      "{K}.{F} # comment",
      "{K}. {F}",
      "{K}.{F'}",
      "{K}.{F-}",
      "{K}.{F}x",
      "{K}.{F}=",
      "{K} junk",
      "{K}\tjunk",
      "{K}.not base64!!",
      "{K}.{K}",
      "{K}-",
      "{K}é",
    ] {
      assert_eq!(
        read(unread).as_deref(),
        Some(unprovable.as_str()),
        "{unread:?}"
      );
    }
  }

  /// A file of recorded post-quantum keys which is there and can't
  /// be read stops the start, with an error naming the file: the
  /// Cores it pins a key for would be accepted without. No file is
  /// nothing recorded.
  #[test]
  fn an_unreadable_file_of_recorded_keys_stops_the_start() {
    let root = test_dir("pins_unreadable");
    let path = root.join("keys/core.pq");
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(outbound(&root)));
    let error = || {
      let e = CorePublicKeys::try_new(config)
        .err()
        .expect("the Core public keys loaded");
      let e = format!("{e:#}");
      assert!(e.contains(&format!("{path:?}")), "{e}");
      assert_eq!(
        format!(
          "{:#}",
          PostQuantumPins::new(path.clone()).err().unwrap()
        ),
        e
      );
      e
    };

    // No file, and no directory for it.
    assert!(CorePublicKeys::try_new(config).is_ok());
    std::fs::create_dir_all(root.join("keys")).unwrap();
    assert!(CorePublicKeys::try_new(config).is_ok());

    // No text.
    std::fs::write(&path, [b'#', 0xff, 0xfe, b'\n']).unwrap();
    assert!(error().contains("UTF-8"));
    // No file.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    error();
    // A file nobody may read (which root reads all the same).
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, "").unwrap();
    {
      use std::os::unix::fs::PermissionsExt as _;
      std::fs::set_permissions(
        &path,
        std::fs::Permissions::from_mode(0o000),
      )
      .unwrap();
    }
    if std::fs::read(&path).is_err() {
      error();
    }

    let _ = std::fs::remove_dir_all(&root);
  }

  /// A Core key with no post-quantum key pinned is checked on what
  /// the file of recorded keys holds at its login: lines are added
  /// to it while Periphery runs (by the install script). The line of
  /// the key is its pin, and a key pinned then is written beside
  /// the lines which were added.
  #[tokio::test]
  async fn a_post_quantum_key_is_pinned_on_what_the_file_holds_now() {
    let root = test_dir("pins_read_again");
    let path = root.join("keys/core.pq");
    let (first, added, same, legacy, new, elsewhere) = (
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
    );
    let config = || PeripheryConfig {
      core_public_keys: Some(
        [&first, &added, &same, &legacy, &new]
          .map(|keys| keys.public.to_string())
          .to_vec(),
      ),
      ..outbound(&root)
    };
    let keys = started(config());
    assert_eq!(
      keys.check(&proved(&first)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(recorded_lines(&path), [proved(&first).to_string()]);

    // Added while Periphery runs, for a key whose Core proves none:
    // a Core before v2.4, or somebody with its X25519 key alone.
    let mut contents = std::fs::read_to_string(&path).unwrap();
    let mut add = |lines: &[&HybridPublicKey]| {
      for line in lines {
        contents.push_str(&format!("{line}\n"));
      }
      std::fs::write(&path, &contents).unwrap();
      contents.clone()
    };
    add(&[&proved(&legacy)]);
    assert_eq!(
      keys.check(&classical(&legacy)).await,
      required(&legacy, false)
    );

    // Added for `added`: another post-quantum key than its Core
    // proves. For `same`, its own. And a key which is no Core key of
    // this Periphery.
    let other = with_another_post_quantum_key(&added);
    let contents =
      add(&[&other, &proved(&same), &proved(&elsewhere)]);
    let pinned = CoreKeyVerdict::PostQuantumRequired {
      pinned: PostQuantumPin {
        fingerprint: other.post_quantum.clone().unwrap(),
        given: false,
      },
    };
    assert_eq!(keys.check(&proved(&added)).await, pinned);
    assert_eq!(keys.check(&classical(&added)).await, pinned);
    assert_eq!(keys.check(&other).await, CoreKeyVerdict::Accepted);
    assert_eq!(
      keys.check(&proved(&same)).await,
      CoreKeyVerdict::Accepted
    );
    // Nothing was written for them.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    let lines = [
      proved(&first),
      proved(&legacy),
      other.clone(),
      proved(&same),
      proved(&elsewhere),
    ]
    .map(|line| line.to_string());
    assert_eq!(recorded_lines(&path), lines);

    // A key pinned now is written beside the lines added.
    assert_eq!(
      keys.check(&proved(&new)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      recorded_lines(&path),
      lines
        .iter()
        .cloned()
        .chain([proved(&new).to_string()])
        .collect::<Vec<_>>()
    );
    // As the next start reads them.
    let restarted = started(config());
    assert_eq!(restarted.check(&proved(&added)).await, pinned);
    assert_eq!(
      restarted.check(&classical(&new)).await,
      required(&new, false)
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// While the file of recorded post-quantum keys can't be read, a
  /// Core key this Periphery knows no post-quantum key for is not
  /// accepted, and nothing is pinned for it: what the file holds for
  /// it is unknown. A key with one pinned is checked as before.
  #[tokio::test]
  async fn no_post_quantum_key_is_pinned_while_the_file_is_unreadable()
   {
    let root = test_dir("pins_unreadable_login");
    let path = root.join("keys/core.pq");
    let (pinned, unpinned, legacy, given) =
      (core_keys(), core_keys(), core_keys(), core_keys());
    let keys = started(PeripheryConfig {
      core_public_keys: Some(vec![
        pinned.public.to_string(),
        unpinned.public.to_string(),
        legacy.public.to_string(),
        proved(&given).to_string(),
      ]),
      ..outbound(&root)
    });
    assert_eq!(
      keys.check(&proved(&pinned)).await,
      CoreKeyVerdict::Accepted
    );
    let contents = std::fs::read_to_string(&path).unwrap();

    // No text any more.
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    for core in [proved(&unpinned), classical(&legacy)] {
      let CoreKeyVerdict::PostQuantumPinsUnreadable { error } =
        keys.check(&core).await
      else {
        panic!("{core} got another verdict");
      };
      assert!(error.contains(&format!("{path:?}")), "{error}");
      assert_eq!(keys.pinned_post_quantum(&core.public_key), None);
    }
    assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
    // The keys with a pin this Periphery knows: as before.
    for core in [&pinned, &given] {
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Accepted
      );
      assert!(matches!(
        keys.check(&classical(core)).await,
        CoreKeyVerdict::PostQuantumRequired { .. }
      ));
    }

    // Readable again: the keys are checked, and pinned.
    std::fs::write(&path, &contents).unwrap();
    assert_eq!(
      keys.check(&classical(&legacy)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      keys.check(&proved(&unpinned)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      recorded_lines(&path),
      [proved(&pinned).to_string(), proved(&unpinned).to_string()]
    );

    let _ = std::fs::remove_dir_all(&root);
  }

  /// What changed in the file of recorded post-quantum keys since
  /// Periphery read or wrote it goes before what is recorded, also
  /// while Periphery has keys it couldn't write. What Periphery
  /// changed and couldn't write stays.
  #[test]
  fn changes_to_the_file_meet_what_could_not_be_written() {
    let root = test_dir("pins_merge");
    let path = root.join("keys/core.pq");
    let blocking = root.join("keys/core.pq.tmp");
    let (kept, dropped, replaced, unwritten, added, changed) = (
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
    );
    let fingerprint_of =
      |pins: &PostQuantumPins, keys: &EncodedKeyPair| {
        pins.pinned(&keys.public).map(|pin| pin.fingerprint)
      };

    let pins = PostQuantumPins::new(path.clone()).unwrap();
    for keys in [&kept, &dropped, &replaced] {
      assert!(pins.record(&proved(keys)).unwrap());
    }
    let written = std::fs::read_to_string(&path).unwrap();

    // The file can't be written from here on: a key forgotten, one
    // replaced and two recorded stay so in memory.
    std::fs::create_dir(&blocking).unwrap();
    pins.forget(&dropped.public);
    let replacement = with_another_post_quantum_key(&replaced);
    assert!(pins.replace(&replacement).unwrap());
    assert!(pins.record(&proved(&unwritten)).unwrap());
    assert!(pins.record(&proved(&changed)).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

    // Meanwhile the file gets a line for a new key, and one for a
    // key recorded since, with another post-quantum key.
    let other = with_another_post_quantum_key(&changed);
    std::fs::write(
      &path,
      format!("{written}{}\n{other}\n", proved(&added)),
    )
    .unwrap();
    pins.reload(Vec::new());
    // The lines of the file which Periphery wrote don't undo what
    // it recorded since.
    assert_eq!(fingerprint_of(&pins, &dropped), None);
    assert_eq!(
      fingerprint_of(&pins, &replaced),
      replacement.post_quantum
    );
    assert_eq!(
      fingerprint_of(&pins, &unwritten),
      Some(fingerprint(&unwritten))
    );
    assert_eq!(
      fingerprint_of(&pins, &kept),
      Some(fingerprint(&kept))
    );
    // The lines it got since count.
    assert_eq!(
      fingerprint_of(&pins, &added),
      Some(fingerprint(&added))
    );
    assert_eq!(fingerprint_of(&pins, &changed), other.post_quantum);

    // A line removed from the file meanwhile is forgotten.
    std::fs::write(
      &path,
      format!(
        "{}\n{}\n{other}\n",
        proved(&dropped),
        proved(&replaced)
      ),
    )
    .unwrap();
    pins.reload(Vec::new());
    assert_eq!(fingerprint_of(&pins, &kept), None);
    assert_eq!(fingerprint_of(&pins, &added), None);
    assert_eq!(fingerprint_of(&pins, &changed), other.post_quantum);
    assert_eq!(
      fingerprint_of(&pins, &replaced),
      replacement.post_quantum
    );

    // Written once the file can be, with the next key recorded.
    std::fs::remove_dir(&blocking).unwrap();
    assert!(pins.record(&proved(&kept)).unwrap());
    let mut lines = recorded_lines(&path);
    lines.sort();
    let mut expected = [
      replacement.to_string(),
      proved(&unwritten).to_string(),
      other.to_string(),
      proved(&kept).to_string(),
    ];
    expected.sort();
    assert_eq!(lines, expected);

    let _ = std::fs::remove_dir_all(&root);
  }

  /// The file of recorded post-quantum keys is written through a
  /// temporary file, which is synced to the disk before it is
  /// renamed over the file, and the directory after: a crash leaves
  /// the file as it was, or as written. A temporary file which
  /// can't be synced replaces nothing.
  #[test]
  fn the_file_of_recorded_keys_is_synced_around_its_rename() {
    let root = test_dir("pins_sync");
    let path = root.join("keys/core.pq");
    let (first, second) = (core_keys(), core_keys());
    let entries =
      || std::fs::read_dir(root.join("keys")).unwrap().count();
    write_post_quantum_pins(&path, &[proved(&first)]).unwrap();
    assert_eq!(recorded_lines(&path), [proved(&first).to_string()]);

    // What is synced (a directory or a file), and what the file
    // holds then.
    let synced = std::cell::RefCell::new(Vec::new());
    let sync = |file: &std::fs::File| {
      synced
        .borrow_mut()
        .push((file.metadata()?.is_dir(), recorded_lines(&path)));
      Ok(())
    };
    write_post_quantum_pins_synced(&path, &[proved(&second)], &sync)
      .unwrap();
    assert_eq!(
      synced.take(),
      [
        (false, vec![proved(&first).to_string()]),
        (true, vec![proved(&second).to_string()]),
      ]
    );

    // A temporary file which can't be synced: the file stays, and
    // the temporary one goes.
    let fails =
      |_: &std::fs::File| Err(std::io::Error::other("full"));
    let e = write_post_quantum_pins_synced(
      &path,
      &[proved(&first)],
      &fails,
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("core.pq.tmp"), "{e:#}");
    assert_eq!(recorded_lines(&path), [proved(&second).to_string()]);
    assert_eq!(entries(), 1);

    // The directory is synced as far as the system allows.
    let directory_fails = |file: &std::fs::File| {
      if file.metadata()?.is_dir() {
        return Err(std::io::Error::other("not here"));
      }
      Ok(())
    };
    write_post_quantum_pins_synced(
      &path,
      &[proved(&first)],
      &directory_fails,
    )
    .unwrap();
    assert_eq!(recorded_lines(&path), [proved(&first).to_string()]);

    // No pin left: the file goes, and the directory is synced.
    write_post_quantum_pins_synced(&path, &[], &sync).unwrap();
    assert_eq!(synced.take(), [(true, Vec::new())]);
    assert_eq!(entries(), 0);
    write_post_quantum_pins_synced(&path, &[], &sync).unwrap();
    assert_eq!(synced.take(), []);

    let _ = std::fs::remove_dir_all(&root);
  }

  #[test]
  fn which_missing_core_public_keys_pin_the_first_core() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_pin_test_{}",
      std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("missing.pub");
    let existing = dir.join("invalid.pub");
    std::fs::write(&existing, "not a key").unwrap();

    // Outbound only: pins whatever doesn't load, as before.
    let outbound = PeripheryConfig {
      core_addresses: vec![String::from("wss://komodo.example.com")],
      ..Default::default()
    };
    assert!(pins_first_core(&outbound, &missing));
    assert!(pins_first_core(&outbound, &existing));
    let outbound_configured = PeripheryConfig {
      core_public_keys: Some(vec![format!(
        "file:{}",
        missing.display()
      )]),
      ..outbound.clone()
    };
    assert!(pins_first_core(&outbound_configured, &missing));

    // Inbound without 'core_public_keys': the default pin file is
    // written by the first Core, also for both directions.
    let inbound = PeripheryConfig::default();
    assert!(inbound.server_enabled());
    assert!(pins_first_core(&inbound, &missing));
    let both = PeripheryConfig {
      server_enabled: Some(true),
      ..outbound.clone()
    };
    assert!(pins_first_core(&both, &missing));
    // But a default pin file which doesn't hold a key is no
    // missing pin, and a configured file is the operator's.
    assert!(!pins_first_core(&inbound, &existing));
    let inbound_configured = PeripheryConfig {
      core_public_keys: Some(vec![format!(
        "file:{}",
        missing.display()
      )]),
      ..Default::default()
    };
    assert!(!pins_first_core(&inbound_configured, &missing));

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// An inbound Periphery refusing a 'core_public_keys' file which
  /// doesn't exist says what to do, next to the read error. A file
  /// which exists but holds no key gets the read error alone.
  #[test]
  fn a_missing_configured_key_file_says_what_to_do() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_missing_pin_test_{}",
      std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let missing = dir.join("core.pub");
    let existing = dir.join("invalid.pub");
    std::fs::write(&existing, "not a key").unwrap();
    let inbound_configured = PeripheryConfig {
      core_public_keys: Some(vec![format!(
        "file:{}",
        missing.display()
      )]),
      root_directory: dir.join("root"),
      ..Default::default()
    };
    assert!(!pins_first_core(&inbound_configured, &missing));

    let e = SpkiPublicKey::from_file(PkiKind::Mutual, &missing)
      .unwrap_err();
    let message =
      unpinned_key_error(&inbound_configured, &missing, &e);
    assert!(message.starts_with(&format!("{e:#} | ")), "{message}");
    assert!(
      message.contains(&format!("at {missing:?} first")),
      "{message}"
    );
    assert!(
      message.contains("remove 'core_public_keys'"),
      "{message}"
    );
    assert!(
      message.contains(&format!(
        "{:?}",
        dir.join("root").join("keys/core.pub")
      )),
      "{message}"
    );

    let e = SpkiPublicKey::from_file(PkiKind::Mutual, &existing)
      .unwrap_err();
    assert_eq!(
      unpinned_key_error(&inbound_configured, &existing, &e),
      format!("{e:#}")
    );
    // The default pin file which holds no key: the read error alone.
    assert_eq!(
      unpinned_key_error(&PeripheryConfig::default(), &existing, &e),
      format!("{e:#}")
    );

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A pin file which is a symlink (eg. from the config directory into
  /// a volume) is written where it points: the link stays, so a
  /// Periphery set up again with it reads the new Core key, not the
  /// one the link would still point to.
  #[tokio::test]
  async fn a_symlinked_pin_is_written_where_it_points() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_symlinked_pin_test_{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let (volume, config) = (dir.join("volume"), dir.join("config"));
    std::fs::create_dir_all(&volume).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    let key =
      || EncodedKeyPair::generate(PkiKind::Mutual).unwrap().public;
    let (old, new) = (key(), key());
    let new_pin = HybridPublicKey::classical(new.clone());
    let target = volume.join("core.pub");
    old.write_pem_sync(&target).unwrap();
    let link = config.join("core.pub");
    std::os::unix::fs::symlink("../volume/core.pub", &link).unwrap();

    core_public_keys_with(vec![old.clone()])
      .write_pin(&link, &new_pin)
      .await
      .unwrap();
    assert_eq!(
      std::fs::read_link(&link).unwrap(),
      Path::new("../volume/core.pub")
    );
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &target).unwrap(),
      new
    );
    // Nothing was written beside the link.
    assert_eq!(std::fs::read_dir(&config).unwrap().count(), 1);

    // A link to a file which doesn't exist is an error, and stays.
    let dangling = config.join("dangling.pub");
    std::os::unix::fs::symlink("../volume/missing.pub", &dangling)
      .unwrap();
    assert!(
      core_public_keys_with(Vec::new())
        .write_pin(&dangling, &new_pin)
        .await
        .is_err()
    );
    assert!(
      std::fs::symlink_metadata(&dangling)
        .unwrap()
        .file_type()
        .is_symlink()
    );

    // Nothing there yet (the first Core's pin): written as given.
    let first = config.join("first.pub");
    core_public_keys_with(Vec::new())
      .write_pin(&first, &new_pin)
      .await
      .unwrap();
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &first).unwrap(),
      new
    );

    let _ = std::fs::remove_dir_all(&dir);
  }
}
