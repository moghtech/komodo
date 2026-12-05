use std::{
  path::{Path, PathBuf},
  sync::{Arc, OnceLock},
};

use anyhow::{Context, anyhow};
use arc_swap::ArcSwap;
use komodo_client::entities::config::periphery::PeripheryConfig;
use mogh_pki::{
  EncodedKeyPair, PkiKind, RotatableKeyPair, SpkiPublicKey,
  pq::{HybridPublicKey, PinVerdict},
};
use tokio::sync::Mutex;

use crate::config::periphery_config;

pub mod pins;
pub mod post_quantum;

use self::{
  pins::{
    abort_core_rotation, candidate_keys, commit_core_rotation,
    is_missing, pinned_at, prepare_core_rotation, resolve_pin_path,
  },
  post_quantum::{
    GivenIn, PostQuantumPin, PostQuantumPins, post_quantum_pins_path,
  },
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
/// as it is. From mogh_pki 4.2.1, a key file under `/run/secrets/`
/// fails too, also one Periphery can write: it may be a copy of a
/// secret, which the next start of the container writes again,
/// without the post-quantum key.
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
      "No post-quantum key was added to the private key: logins prove the X25519 key alone until it has one | {e:#}"
    ),
  }
  let post_quantum = hybrid_public_key(&keys.load())
    .is_ok_and(|public_key| public_key.is_post_quantum());
  if !post_quantum && keys.path().is_none() {
    info!(
      "The private key given inline has no post-quantum key, so logins prove the X25519 key alone. To prove both, put the same key in a file which persists and Periphery can write (private_key = \"file:<path>\"): Periphery adds the post-quantum key there, and its public key stays the same"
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
  /// The key of each pin file, as it was last read there, or pinned
  /// in its place when the file couldn't be written. It stays pinned
  /// until Periphery restarts when it can't be read there later on
  /// ([Self::pinned_in_file]).
  pin_files: ArcSwap<Vec<(PathBuf, HybridPublicKey)>>,
  /// The next keys of the Core key rotations in progress, each with
  /// its pin file ([candidate_keys]): accepted as well as `keys`.
  candidates: ArcSwap<Vec<(PathBuf, SpkiPublicKey)>>,
  /// The pin files which aren't there yet: the key of the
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

impl CorePublicKeys {
  /// The Core public keys of `config`, loaded. Stops Periphery when
  /// they can't be ([Self::try_new]).
  pub fn new(config: &'static PeripheryConfig) -> CorePublicKeys {
    CorePublicKeys::try_new(config).unwrap_or_else(|e| {
      error!("{e:#}");
      std::process::exit(1)
    })
  }

  /// The Core public keys of `config`, loaded. An error when one of
  /// them can't be read ([Self::try_refresh]), or the file of
  /// recorded ML-DSA-65 keys is there and can't be: the Cores it
  /// pins one for would be accepted without.
  pub fn try_new(
    config: &'static PeripheryConfig,
  ) -> anyhow::Result<CorePublicKeys> {
    let keys = CorePublicKeys {
      config,
      keys: Default::default(),
      pin_files: Default::default(),
      candidates: Default::default(),
      to_write: Default::default(),
      post_quantum: PostQuantumPins::new(post_quantum_pins_path(
        config,
      ))?,
      pin_lock: Default::default(),
    };
    keys.try_refresh()?;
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
    // A key pinned in the place of a file which can't be read
    // ([Self::pinned_in_file]) is rotated there, never in the file of
    // another Core which isn't there yet.
    let spec = self
      .pin_files
      .load()
      .iter()
      .find(|(path, pinned)| {
        pinned.public_key == *previous && pinned_at(path).is_none()
      })
      .map(|(path, _)| vec![format!("file:{}", path.display())])
      .unwrap_or_else(|| self.spec());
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

  /// Pins the key of the first Core which connects (`proved`) in the
  /// pin file which isn't there yet, when there is one. A Core which
  /// is trusted already doesn't take it: the file is for another one.
  async fn maybe_write(&self, proved: &HybridPublicKey) {
    if self.to_write.load().is_empty() {
      return;
    }
    let _pin = self.pin_lock.lock().await;
    if self.accepts(&proved.public_key) {
      return;
    }
    // Another connection may have pinned a key meanwhile.
    let to_write = self.to_write.load();
    let path = match to_write.as_slice() {
      // Do nothing if empty
      [] => return,
      [path, _rest @ ..] => path,
    };
    // Written as a new file, never over what got there meanwhile (eg.
    // Core wrote its key to a volume shared with it, or the operator
    // put one there). A key there is the one checked. While it can't
    // be read, no Core is trusted in its place, and Periphery looks
    // at it again at the next login.
    let written = mogh_secret_file::write_new_async(
      path,
      proved.public_key.as_pem(),
    )
    .await;
    if written
      .as_ref()
      .is_err_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
    {
      match HybridPublicKey::from_file(PkiKind::Mutual, path) {
        Ok(_) => self.refresh(),
        Err(e) => {
          error!("{}", unpinned_key_error(self.config, path, &e))
        }
      }
      return;
    }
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
    match written {
      Ok(()) => {
        let message = format!(
          "Pinned the public key of the Core which connected, {proved}, at {path:?}. Core connections with another key are refused from now on: to trust another Core, put its public key there (or set 'core_public_keys') and restart Periphery."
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
          "Pinned the public key of the Core which connected, {proved}, until Periphery restarts: failed to write it to {path:?} | {e:#}"
        );
        let mut pin_files = self.pin_files.load().as_ref().clone();
        pin_files.push((
          path.clone(),
          HybridPublicKey::classical(proved.public_key.clone()),
        ));
        self.pin_files.store(Arc::new(pin_files));
      }
    }
    self.refresh();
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

  /// Loads the Core public keys again, as they are now. Stops
  /// Periphery when one can't be read ([Self::try_refresh]).
  pub fn refresh(&self) {
    if let Err(e) = self.try_refresh() {
      error!("{e:#}");
      std::process::exit(1)
    }
  }

  /// Loads the Core public keys as they are now. An error, which
  /// changes nothing, when one of them is there and can't be read:
  /// a damaged pin is never taken for one which isn't there yet,
  /// where the next Core to connect would be trusted.
  fn try_refresh(&self) -> anyhow::Result<()> {
    let config = self.config;
    let Some(core_public_keys_spec) = config.core_public_keys_spec()
    else {
      return Ok(());
    };
    let mut core_public_keys = Vec::new();
    let mut pin_files = Vec::new();
    let mut to_write = Vec::new();
    // The ML-DSA-65 keys given with a Core key, by its fingerprint
    // (`<public key>.<fingerprint>`).
    let mut given_post_quantum = Vec::new();
    for entry in &core_public_keys_spec {
      // pki's own `file:` rule, which `SpkiPublicKey::from_spec`
      // reads specs with: the path trimmed.
      let path = mogh_pki::key_spec_path(entry)?;
      let (public_key, given_in) = match path {
        Some(path) => match self.pinned_in_file(path)? {
          Some(public_key) => {
            pin_files.push((path.to_path_buf(), public_key.clone()));
            (public_key, GivenIn::File(path.to_path_buf()))
          }
          None => {
            to_write.push(path.to_path_buf());
            continue;
          }
        },
        None => (
          HybridPublicKey::parse(PkiKind::Mutual, entry)
            .context("Invalid hardcoded public key. If this is supposed to point to file, add 'file:' prefix.")?,
          GivenIn::Config,
        ),
      };
      if public_key.is_post_quantum() {
        given_post_quantum.push((public_key.clone(), given_in));
      }
      core_public_keys.push(public_key.public_key);
    }
    self.keys.store(Arc::new(core_public_keys));
    self.pin_files.store(Arc::new(pin_files));
    self.to_write.store(Arc::new(to_write));
    self
      .candidates
      .store(Arc::new(candidate_keys(&core_public_keys_spec)));
    self.post_quantum.reload(given_post_quantum);
    Ok(())
  }

  /// The key the pin file `path` pins. `None` for a file which isn't
  /// there yet, where the first Core which connects is pinned.
  ///
  /// A key which can't be read there anymore, or couldn't be written
  /// there, stays pinned until Periphery restarts. Otherwise a file
  /// which is there and can't be read is an error.
  fn pinned_in_file(
    &self,
    path: &Path,
  ) -> anyhow::Result<Option<HybridPublicKey>> {
    // Looked at first: a file which is created in between is read,
    // or looked at again at the first login.
    let missing = is_missing(path);
    let e = match HybridPublicKey::from_file(PkiKind::Mutual, path) {
      Ok(public_key) => return Ok(Some(public_key)),
      Err(e) => e,
    };
    let pin_files = self.pin_files.load();
    if let Some((_, pinned)) =
      pin_files.iter().find(|(file, _)| file == path)
    {
      warn!(
        "{e:#} | The Core public key {pinned} stays pinned in its place until Periphery restarts"
      );
      return Ok(Some(pinned.clone()));
    }
    if missing && pins_first_core(self.config) {
      // Written when the first Core connects.
      warn!(
        "No Core public key is pinned at {path:?} yet: the first Core to log in (in either direction) is trusted, and its key pinned there. To pin Core's key up front, write it there, or set 'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS) | {e:#}"
      );
      return Ok(None);
    }
    Err(anyhow!(unpinned_key_error(self.config, path, &e)))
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

/// Whether a Core public key file which isn't there yet
/// ([is_missing]) pins the first Core which connects, rather than
/// stopping Periphery.
///
/// - With only outbound connections, Periphery connects to the
///   Core it is configured with.
/// - The inbound server, which any client can reach, pins
///   the default file (`keys/core.pub`) only. A file configured in
///   'core_public_keys' is the operator's, who has to put the key
///   there: pinning whoever connects first could pin another client.
fn pins_first_core(config: &PeripheryConfig) -> bool {
  !config.server_enabled() || config.core_public_keys.is_none()
}

/// The error for a Core public key file `path` which can't be read
/// (`e`), and doesn't pin the first Core either, with the way out:
/// the read error alone left an inbound Periphery (eg. the bundled
/// compose file with its PERIPHERY_CORE_ADDRESS left out) restarting
/// in a loop, never saying that the file has to be there first.
fn unpinned_key_error(
  config: &PeripheryConfig,
  path: &Path,
  e: &anyhow::Error,
) -> String {
  if !is_missing(path) {
    let pin = if path.is_symlink() {
      "the file this symlink points to"
    } else {
      "this file"
    };
    let or_remove = if pins_first_core(config) {
      format!(
        ", or remove {path:?} to trust the first Core which connects"
      )
    } else {
      String::new()
    };
    return format!(
      "{e:#} | Core's public key is pinned in {pin}, and no Core is trusted while it can't be read. Put Core's public key (on the Komodo Settings page) there{or_remove}."
    );
  }
  let default = config.root_directory.join("keys/core.pub");
  format!(
    "{e:#} | Periphery accepts inbound connections, and doesn't trust the first Core which connects for a key file set in 'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS): any client reaching it could be the first. Put Core's public key (on the Komodo Settings page) at {path:?} first, or remove 'core_public_keys' to pin the first Core which connects at the default {default:?}."
  )
}

#[cfg(test)]
mod tests {
  use mogh_pki::pq::PqFingerprint;

  use super::{pins::candidate_pin, *};
  use crate::test_dir::{TestDir, test_dir};

  /// The config of a Periphery which only connects out, with its
  /// root directory at `root`: the default pin file
  /// (`<root>/keys/core.pub`) is written by the first Core.
  pub fn outbound(root: &Path) -> PeripheryConfig {
    PeripheryConfig {
      root_directory: root.to_path_buf(),
      core_addresses: vec![String::from("wss://komodo.example.com")],
      ..Default::default()
    }
  }

  /// The Core public keys of `config` as a Periphery start loads
  /// them.
  pub fn started(config: PeripheryConfig) -> CorePublicKeys {
    CorePublicKeys::new(Box::leak(Box::new(config)))
  }

  /// [CorePublicKeys] which pin keys in memory
  /// ([core_public_keys_with]), with their root directory: a Core
  /// they accept is recorded there. Removed with them ([TestDir]).
  pub struct InMemoryKeys {
    keys: CorePublicKeys,
    _root: TestDir,
  }

  impl std::ops::Deref for InMemoryKeys {
    type Target = CorePublicKeys;

    fn deref(&self) -> &CorePublicKeys {
      &self.keys
    }
  }

  /// Core public keys which pin `keys` in memory, with nothing on
  /// disk (a root directory of their own, which doesn't exist).
  fn core_public_keys_with(keys: Vec<SpkiPublicKey>) -> InMemoryKeys {
    let root = TestDir::absent("memory");
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(PeripheryConfig {
        root_directory: root.to_path_buf(),
        ..Default::default()
      }));
    let keys = CorePublicKeys {
      config,
      keys: ArcSwap::new(Arc::new(keys)),
      pin_files: Default::default(),
      candidates: Default::default(),
      to_write: Default::default(),
      post_quantum: PostQuantumPins::new(post_quantum_pins_path(
        config,
      ))
      .unwrap(),
      pin_lock: Default::default(),
    };
    InMemoryKeys { keys, _root: root }
  }

  /// A Core key pair from v2.4 on: with a post-quantum key.
  pub fn core_keys() -> EncodedKeyPair {
    let keys = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    assert!(proved(&keys).is_post_quantum());
    keys
  }

  /// What a Core with `keys` proves in a login from v2.4 on.
  pub fn proved(keys: &EncodedKeyPair) -> HybridPublicKey {
    hybrid_public_key(keys).unwrap()
  }

  /// What a Core with `keys` proves in a login before v2.4, and what
  /// somebody proves who only has the X25519 private key.
  pub fn classical(keys: &EncodedKeyPair) -> HybridPublicKey {
    HybridPublicKey::classical(keys.public.clone())
  }

  /// The X25519 key of `keys` with another post-quantum key: what a
  /// Core proves whose key file was given a new one, and somebody
  /// with the X25519 private key and a post-quantum key of their own.
  pub fn with_another_post_quantum_key(
    keys: &EncodedKeyPair,
  ) -> HybridPublicKey {
    HybridPublicKey {
      public_key: keys.public.clone(),
      post_quantum: proved(&core_keys()).post_quantum,
    }
  }

  pub fn fingerprint(keys: &EncodedKeyPair) -> PqFingerprint {
    proved(keys).post_quantum.unwrap()
  }

  pub fn required(
    keys: &EncodedKeyPair,
    given: Option<GivenIn>,
  ) -> CoreKeyVerdict {
    CoreKeyVerdict::PostQuantumRequired {
      pinned: PostQuantumPin {
        fingerprint: fingerprint(keys),
        given,
      },
    }
  }

  /// The lines of the file of recorded post-quantum keys which pin
  /// one (comments left out).
  pub fn recorded_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
      .unwrap_or_default()
      .lines()
      .filter(|line| !line.starts_with('#') && !line.is_empty())
      .map(String::from)
      .collect()
  }

  /// Whether this process writes where it isn't permitted to, as root
  /// does: what can't be written can't be tested then.
  pub fn writes_anywhere() -> bool {
    let root = unsafe { libc::geteuid() } == 0;
    if root {
      eprintln!("Running as root, which writes anyway: skipping");
    }
    root
  }

  /// Lets this process write the file at `path` (there or not yet),
  /// or not: its directory too, as a file which can't be replaced is
  /// written in place.
  pub fn set_writable(path: &Path, writable: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let set_mode = |path: &Path, mode: u32| {
      let mode = if writable { mode | 0o200 } else { mode };
      std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(mode),
      )
      .unwrap()
    };
    if path.exists() {
      set_mode(path, 0o400);
    }
    set_mode(path.parent().unwrap(), 0o500);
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

  /// O-K-7: a failing test leaves no directory behind either. The
  /// last line of each test removed its directory, which a failure
  /// skips, so each failing run left directories in the system's
  /// temporary directory, with the pins written there.
  #[tokio::test]
  async fn a_failing_test_leaves_no_directory() {
    let core = core_keys();
    let root = test_dir("fails");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    std::fs::write(root.join("keys/core.pub"), "").unwrap();
    // A directory without the write permission, as a test which
    // failed while it was so left it.
    let blocked = root.join("blocked/core.pq");
    std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    std::fs::write(&blocked, "").unwrap();
    set_writable(&blocked, false);
    // A Core accepted is recorded in the root of in memory keys.
    let pinned = core_public_keys_with(vec![core.public.clone()]);
    assert_eq!(
      pinned.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    let written = [
      root.to_path_buf(),
      pinned.config.root_directory.join("keys/core.pq"),
    ];
    assert!(written.iter().all(|path| path.exists()));

    let failed = std::panic::catch_unwind(
      std::panic::AssertUnwindSafe(move || {
        let _held = (root, pinned);
        // A panic, without the panic hook's message.
        std::panic::resume_unwind(Box::new("a failing test"));
      }),
    );
    assert!(failed.is_err());
    for path in written {
      assert!(!path.exists(), "{path:?}");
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
        given: None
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
        required(&core, None)
      );
      assert_eq!(
        keys.check(&with_another_post_quantum_key(&core)).await,
        required(&core, None)
      );
      assert_eq!(
        keys.check(&proved(&other)).await,
        CoreKeyVerdict::Unknown
      );
    }
    // Refusals change nothing.
    assert_eq!(recorded_lines(&pins), [proved(&core).to_string()]);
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
      required(&core, None)
    );
    // The first one proved stays: another one doesn't replace it.
    assert_eq!(
      keys.check(&with_another_post_quantum_key(&core)).await,
      required(&core, None)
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
          given: None
        }
      }
    );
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
    for (core, given_in) in
      [(&inline, GivenIn::Config), (&in_file, GivenIn::File(file))]
    {
      assert!(keys.could_accept(&core.public));
      for refused in
        [classical(core), with_another_post_quantum_key(core)]
      {
        assert_eq!(
          keys.check(&refused).await,
          required(core, Some(given_in.clone()))
        );
      }
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Accepted
      );
    }
    // Nothing given is written to the file of recorded keys.
    assert_eq!(recorded_lines(&pins).len(), 1);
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
      assert_eq!(keys.check(&refused).await, required(&next, None));
    }
    // Nothing was committed by them, also after a restart.
    assert_eq!(pinned(), previous.public);
    let restarted = started(outbound(&root));
    assert_eq!(
      restarted.check(&classical(&next)).await,
      required(&next, None)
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
      required(&next, None)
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
      required(&then, None)
    );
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
        given.then(|| GivenIn::File(pin.clone()))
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
        required(&next, None)
      );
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
    if writes_anywhere() {
      return;
    }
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

    // The file of recorded keys can't be written, where the pin file
    // beside it can: it is a symlink into another directory.
    let volume = root.join("volume/core.pq");
    std::fs::create_dir(root.join("volume")).unwrap();
    std::fs::rename(&pins, &volume).unwrap();
    std::os::unix::fs::symlink(&volume, &pins).unwrap();
    set_writable(&volume, false);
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
    set_writable(&volume, true);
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
      required(&next, None)
    );
  }

  /// A Core public key file which is there and doesn't read is a pin
  /// which is damaged, not one which is missing. Periphery stops with
  /// an error which names the file, whichever side connects, rather
  /// than trust the next Core in its place: eg. for the key as the
  /// Settings page shows it, with a character of its fingerprint left
  /// out, or a link into a volume which isn't mounted.
  #[test]
  fn a_damaged_core_key_file_stops_the_start() {
    let root = test_dir("damaged_pin");
    let pin = root.join("keys/core.pub");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let configured = || Some(vec![format!("file:{}", pin.display())]);
    let inbound = || PeripheryConfig {
      root_directory: root.to_path_buf(),
      ..Default::default()
    };
    let configs = [
      outbound(&root),
      PeripheryConfig {
        core_public_keys: configured(),
        ..outbound(&root)
      },
      PeripheryConfig {
        server_enabled: Some(true),
        ..outbound(&root)
      },
      inbound(),
      PeripheryConfig {
        core_public_keys: configured(),
        ..inbound()
      },
    ]
    .map(|config| -> &'static PeripheryConfig {
      Box::leak(Box::new(config))
    });
    let stops = |there: &str| {
      for config in configs {
        let e = CorePublicKeys::try_new(config)
          .err()
          .unwrap_or_else(|| panic!("started with {there:?}"));
        let e = format!("{e:#}");
        assert!(e.contains(&format!("{pin:?}")), "{e}");
        assert!(e.contains("Put Core's public key"), "{e}");
      }
    };

    let core = proved(&core_keys()).to_string();
    for contents in [
      core[..core.len() - 1].to_string(),
      format!("{core}x"),
      String::from("not a key"),
      String::new(),
    ] {
      std::fs::write(&pin, &contents).unwrap();
      stops(&contents);
      assert_eq!(std::fs::read_to_string(&pin).unwrap(), contents);
    }
    // A file nobody may read (which root reads all the same).
    std::fs::write(&pin, &core).unwrap();
    {
      use std::os::unix::fs::PermissionsExt as _;
      std::fs::set_permissions(
        &pin,
        std::fs::Permissions::from_mode(0o000),
      )
      .unwrap();
    }
    if std::fs::read(&pin).is_err() {
      stops("an unreadable file");
    }
    std::fs::remove_file(&pin).unwrap();
    // What Docker creates for a mount of a file which isn't there.
    std::fs::create_dir(&pin).unwrap();
    stops("a directory");
    std::fs::remove_dir(&pin).unwrap();
    std::os::unix::fs::symlink("../volume/core.pub", &pin).unwrap();
    stops("a link to nothing");
    std::fs::remove_file(&pin).unwrap();

    // Nothing there is no Core pinned yet.
    for config in &configs[..4] {
      assert!(CorePublicKeys::try_new(config).is_ok());
    }
  }

  /// What gets to the place of a missing pin while Periphery runs is
  /// never written over by the key of a Core which connects. A key
  /// there is the one checked, and while it doesn't read, no Core is
  /// trusted for it.
  #[tokio::test]
  async fn the_first_core_writes_over_no_pin() {
    let root = test_dir("pin_meanwhile");
    let (core, other) = (core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let keys = started(outbound(&root));

    // The operator's pin, with a character left out.
    let given = proved(&core).to_string();
    let damaged = &given[..given.len() - 1];
    std::fs::create_dir_all(root.join("keys")).unwrap();
    std::fs::write(&pin, damaged).unwrap();
    for core in [&other, &core] {
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Unknown
      );
    }
    assert_eq!(std::fs::read_to_string(&pin).unwrap(), damaged);
    assert_eq!(
      std::fs::read_dir(root.join("keys")).unwrap().count(),
      1
    );

    // Corrected: checked at the next login, without a restart.
    std::fs::write(&pin, &given).unwrap();
    assert_eq!(
      keys.check(&proved(&other)).await,
      CoreKeyVerdict::Unknown
    );
    assert_eq!(
      keys.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      keys.check(&classical(&core)).await,
      required(&core, Some(GivenIn::File(pin.clone())))
    );
    assert_eq!(std::fs::read_to_string(&pin).unwrap(), given);
  }

  /// A pin file which isn't there yet is for a Core this Periphery
  /// doesn't trust yet: one which is trusted already (inline, or by
  /// another file) doesn't take it, however often it logs in, and
  /// keeps the post-quantum key pinned for it.
  #[tokio::test]
  async fn a_trusted_core_takes_no_other_pin_file() {
    for inline in [true, false] {
      let root = test_dir(&format!("other_pin_{inline}"));
      let (first, second, third) =
        (core_keys(), core_keys(), core_keys());
      let pins = root.join("keys/core.pq");
      let file = |of: &str| root.join(format!("keys/{of}-core.pub"));
      let spec = |of: &str| format!("file:{}", file(of).display());
      let keys = started(PeripheryConfig {
        core_public_keys: Some(vec![
          if inline {
            first.public.to_string()
          } else {
            spec("first")
          },
          spec("second"),
        ]),
        ..outbound(&root)
      });

      assert_eq!(
        keys.check(&proved(&first)).await,
        CoreKeyVerdict::Accepted
      );
      for refused in
        [with_another_post_quantum_key(&first), classical(&first)]
      {
        assert_eq!(
          keys.check(&refused).await,
          required(&first, None)
        );
      }
      assert_eq!(
        keys.check(&proved(&first)).await,
        CoreKeyVerdict::Accepted
      );
      assert!(!file("second").exists());
      assert_eq!(recorded_lines(&pins), [proved(&first).to_string()]);

      assert_eq!(
        keys.check(&proved(&second)).await,
        CoreKeyVerdict::Accepted
      );
      assert_eq!(
        SpkiPublicKey::from_file(PkiKind::Mutual, file("second"))
          .unwrap(),
        second.public
      );
      assert_eq!(
        keys.check(&proved(&first)).await,
        CoreKeyVerdict::Accepted
      );
      assert_eq!(
        keys.check(&proved(&third)).await,
        CoreKeyVerdict::Unknown
      );
    }
  }

  /// The first Core's key stays pinned until Periphery restarts when
  /// its file can't be written, also through the rotation requests of
  /// Core, which load the keys again: the next Core to log in isn't
  /// trusted in its place.
  #[tokio::test]
  async fn a_pin_which_could_not_be_written_stays_until_the_restart()
  {
    let root = test_dir("unwritten_pin");
    let (core, next, other) = (core_keys(), core_keys(), core_keys());
    // Nothing can be created in procfs, also not by root.
    let pin = Path::new("/proc/self/keys/core.pub");
    let config = || PeripheryConfig {
      core_public_keys: Some(vec![format!("file:{}", pin.display())]),
      ..outbound(&root)
    };
    let keys = started(config());
    assert_eq!(
      keys.check(&proved(&core)).await,
      CoreKeyVerdict::Accepted
    );
    assert!(!pin.exists());

    for _ in 0..2 {
      // The next key can't be written beside the pin either.
      assert!(
        keys
          .prepare_rotation(&proved(&next), &core.public)
          .await
          .is_err()
      );
      assert!(keys.commit_rotation(&next.public).await.is_err());
      assert!(!keys.abort_rotation(&next.public).await.unwrap());

      assert!(!keys.could_accept(&other.public));
      for core in [&other, &next] {
        assert_eq!(
          keys.check(&proved(core)).await,
          CoreKeyVerdict::Unknown
        );
      }
      assert_eq!(
        keys.check(&classical(&core)).await,
        required(&core, None)
      );
      assert_eq!(
        keys.check(&proved(&core)).await,
        CoreKeyVerdict::Accepted
      );
    }

    // Nothing is pinned for the next start.
    assert!(started(config()).could_accept(&other.public));
  }

  /// A pin file which is removed, or damaged, while Periphery runs
  /// keeps pinning the key it held until Periphery restarts: the keys
  /// are loaded again for a rotation request of any Core this
  /// Periphery trusts.
  #[tokio::test]
  async fn a_pin_file_which_is_gone_stays_pinned_until_the_restart() {
    let root = test_dir("pin_gone");
    let (core, other) = (core_keys(), core_keys());
    let pin = root.join("keys/core.pub");
    let given = proved(&core).to_string();
    std::fs::create_dir_all(root.join("keys")).unwrap();
    std::fs::write(&pin, &given).unwrap();
    let keys = started(outbound(&root));

    for damaged in [None, Some(&given[..given.len() - 1])] {
      match damaged {
        None => std::fs::remove_file(&pin).unwrap(),
        Some(damaged) => std::fs::write(&pin, damaged).unwrap(),
      }
      assert!(!keys.abort_rotation(&other.public).await.unwrap());
      assert_eq!(
        keys.check(&proved(&other)).await,
        CoreKeyVerdict::Unknown
      );
      assert_eq!(
        keys.check(&classical(&core)).await,
        required(&core, Some(GivenIn::File(pin.clone())))
      );
      assert_eq!(
        keys.check(&proved(&core)).await,
        CoreKeyVerdict::Accepted
      );
    }

    // A key put there is the one checked.
    std::fs::write(&pin, proved(&other).to_string()).unwrap();
    assert!(!keys.abort_rotation(&other.public).await.unwrap());
    assert_eq!(
      keys.check(&proved(&other)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      keys.check(&proved(&core)).await,
      CoreKeyVerdict::Unknown
    );
  }

  /// A Core whose key stays pinned in the place of its file keeps
  /// that file in a rotation of its key: not the one of another Core
  /// which isn't there either.
  #[tokio::test]
  async fn a_rotation_keeps_the_place_of_a_pin_file_which_is_gone() {
    let root = test_dir("rotation_pin_gone");
    let (first, second, next) =
      (core_keys(), core_keys(), core_keys());
    let file = |of: &str| root.join(format!("keys/{of}-core.pub"));
    let keys = started(PeripheryConfig {
      core_public_keys: Some(
        ["first", "second"]
          .map(|of| format!("file:{}", file(of).display()))
          .to_vec(),
      ),
      ..outbound(&root)
    });
    for core in [&first, &second] {
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Accepted
      );
    }
    for of in ["first", "second"] {
      std::fs::remove_file(file(of)).unwrap();
    }

    assert_eq!(
      keys
        .prepare_rotation(&proved(&next), &second.public)
        .await
        .unwrap(),
      file("second")
    );
    assert!(keys.commit_rotation(&next.public).await.unwrap());
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, file("second"))
        .unwrap(),
      next.public
    );
    assert!(!file("first").exists());
    for (core, verdict) in [
      (&first, CoreKeyVerdict::Accepted),
      (&second, CoreKeyVerdict::Unknown),
      (&next, CoreKeyVerdict::Accepted),
    ] {
      assert_eq!(keys.check(&proved(core)).await, verdict);
    }
  }

  /// Which Core public key files that aren't there yet pin the first
  /// Core to connect, and what isn't there yet.
  #[test]
  fn which_missing_core_public_keys_pin_the_first_core() {
    let dir = test_dir("missing_pin");
    let missing = dir.join("missing.pub");
    let configured =
      Some(vec![format!("file:{}", missing.display())]);

    // Outbound only: also a configured file.
    let outbound = outbound(&dir);
    assert!(pins_first_core(&outbound));
    assert!(pins_first_core(&PeripheryConfig {
      core_public_keys: configured.clone(),
      ..outbound.clone()
    }));

    // Inbound without 'core_public_keys': the default pin file is
    // written by the first Core, also for both directions. A
    // configured file is the operator's.
    let inbound = PeripheryConfig::default();
    assert!(inbound.server_enabled());
    let both = PeripheryConfig {
      server_enabled: Some(true),
      ..outbound
    };
    for config in [inbound, both] {
      assert!(pins_first_core(&config));
      assert!(!pins_first_core(&PeripheryConfig {
        core_public_keys: configured.clone(),
        ..config
      }));
    }

    // Nothing there, nor a directory for it. Anything else is no
    // missing pin.
    assert!(is_missing(&missing));
    assert!(is_missing(&dir.join("keys/core.pub")));
    let file = dir.join("empty.pub");
    std::fs::write(&file, "").unwrap();
    let link = dir.join("link.pub");
    std::os::unix::fs::symlink("missing.pub", &link).unwrap();
    for there in [
      &file,
      &link,
      &dir.to_path_buf(),
      &file.join("core.pub"),
      &link.join("keys/core.pub"),
    ] {
      assert!(!is_missing(there), "{there:?}");
    }
  }

  /// A Core public key file which can't be read is refused with the
  /// read error and the way out: the key to put there, and for a
  /// file which may pin the first Core, or an inbound Periphery
  /// whose configured file isn't there, how to trust the first one.
  #[test]
  fn a_core_key_file_which_is_refused_says_what_to_do() {
    let dir = test_dir("refused_pin");
    let missing = dir.join("core.pub");
    let invalid = dir.join("invalid.pub");
    std::fs::write(&invalid, "not a key").unwrap();
    let link = dir.join("link.pub");
    std::os::unix::fs::symlink("volume/core.pub", &link).unwrap();
    let inbound_configured = PeripheryConfig {
      core_public_keys: Some(vec![format!(
        "file:{}",
        missing.display()
      )]),
      root_directory: dir.join("root"),
      ..Default::default()
    };
    let refused = |config: &PeripheryConfig, path: &Path| {
      let e = HybridPublicKey::from_file(PkiKind::Mutual, path)
        .unwrap_err();
      let message = unpinned_key_error(config, path, &e);
      message
        .strip_prefix(&format!("{e:#} | "))
        .unwrap_or_else(|| panic!("{message}"))
        .to_string()
    };

    let message = refused(&inbound_configured, &missing);
    for part in [
      &format!("at {missing:?} first"),
      "remove 'core_public_keys'",
      &format!("{:?}", dir.join("root/keys/core.pub")),
    ] {
      assert!(message.contains(part), "{message}");
    }

    // The operator's file of an inbound Periphery: removing it
    // trusts no first Core.
    assert_eq!(
      refused(&inbound_configured, &invalid),
      "Core's public key is pinned in this file, and no Core is trusted while it can't be read. Put Core's public key (on the Komodo Settings page) there."
    );
    for config in [PeripheryConfig::default(), outbound(&dir)] {
      assert_eq!(
        refused(&config, &invalid),
        format!(
          "Core's public key is pinned in this file, and no Core is trusted while it can't be read. Put Core's public key (on the Komodo Settings page) there, or remove {invalid:?} to trust the first Core which connects."
        )
      );
      assert_eq!(
        refused(&config, &link),
        format!(
          "Core's public key is pinned in the file this symlink points to, and no Core is trusted while it can't be read. Put Core's public key (on the Komodo Settings page) there, or remove {link:?} to trust the first Core which connects."
        )
      );
    }
  }

  /// A pin file which is a symlink (eg. from the config directory into
  /// a volume) is written where it points: the link stays, so a
  /// Periphery set up again with it reads the new Core key, not the
  /// one the link would still point to.
  #[tokio::test]
  async fn a_symlinked_pin_is_written_where_it_points() {
    let dir = test_dir("symlinked_pin");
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
  }
}
