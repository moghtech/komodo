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
use mogh_pki::{PkiKind, RotatableKeyPair, SpkiPublicKey};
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

pub fn core_public_keys() -> &'static CorePublicKeys {
  static CORE_PUBLIC_KEYS: OnceLock<CorePublicKeys> = OnceLock::new();
  CORE_PUBLIC_KEYS.get_or_init(CorePublicKeys::default)
}

pub struct CorePublicKeys {
  keys: ArcSwap<Vec<SpkiPublicKey>>,
  /// The next keys of the Core key rotations in progress, each with
  /// its pin file ([candidate_keys]): accepted as well as `keys`.
  candidates: ArcSwap<Vec<(PathBuf, SpkiPublicKey)>>,
  /// The pin files which don't hold a key yet: the key of the
  /// next Core which connects is written there (pinned).
  to_write: ArcSwap<Vec<PathBuf>>,
  /// Pinning is check then write: two Cores connecting at
  /// once must not both be accepted, the second one's key
  /// replacing the first.
  pin_lock: Mutex<()>,
}

impl Default for CorePublicKeys {
  fn default() -> Self {
    let keys = CorePublicKeys {
      keys: Default::default(),
      candidates: Default::default(),
      to_write: Default::default(),
      pin_lock: Default::default(),
    };
    keys.refresh();
    keys
  }
}

impl CorePublicKeys {
  pub fn load(&self) -> arc_swap::Guard<Arc<Vec<SpkiPublicKey>>> {
    self.keys.load()
  }

  pub async fn is_valid(&self, public_key: &str) -> bool {
    // Pins the key of the first Core which connects,
    // while no key is pinned yet.
    self.maybe_write(public_key).await;
    // Fails closed: with no key pinned (eg. the first Core's key
    // didn't parse, so nothing was pinned), no Core is accepted.
    if self.keys.load().iter().any(|pk| pk.as_str() == public_key) {
      return true;
    }
    // The next key of a Core key rotation: Core switched to it, so
    // the rotation's commit is done here (its request didn't arrive,
    // eg. Core restarted, or this Periphery wasn't connected then).
    if self
      .candidates
      .load()
      .iter()
      .any(|(_, key)| key.as_str() == public_key)
    {
      self.promote(public_key).await;
      return true;
    }
    false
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
  async fn promote(&self, public_key: &str) {
    let Ok(public_key) =
      SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, public_key)
    else {
      return;
    };
    match self.commit_rotation(&public_key).await {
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
  /// well as `previous`.
  pub async fn prepare_rotation(
    &self,
    next: &SpkiPublicKey,
    previous: &SpkiPublicKey,
  ) -> anyhow::Result<PathBuf> {
    let _pin = self.pin_lock.lock().await;
    let spec = core_public_keys_spec();
    let pin = prepare_core_rotation(&spec, next, previous);
    self.refresh();
    let pin = pin?;
    if !self.accepts(next) {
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
    let committed =
      commit_core_rotation(&core_public_keys_spec(), next);
    self.refresh();
    committed
  }

  /// An aborted Core key rotation ([abort_core_rotation]) on the
  /// `core_public_keys` in use. Whether it removed a next key.
  pub async fn abort_rotation(
    &self,
    candidate: &SpkiPublicKey,
  ) -> anyhow::Result<bool> {
    let _pin = self.pin_lock.lock().await;
    let aborted =
      abort_core_rotation(&core_public_keys_spec(), candidate);
    self.refresh();
    aborted
  }

  async fn maybe_write(&self, public_key: &str) {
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
    let public_key = match SpkiPublicKey::from_maybe_pem(
      PkiKind::Mutual,
      public_key,
    ) {
      Ok(public_key) => public_key,
      Err(e) => {
        error!("Invalid incoming public key | {e:#}");
        return;
      }
    };
    // A key which got there meanwhile (eg. Core rotated its key) is
    // the one checked, never replaced by the connecting one.
    if SpkiPublicKey::from_file(PkiKind::Mutual, path).is_ok() {
      self.refresh();
      return;
    }
    let written = match resolve_pin_path(path) {
      Ok(resolved) => public_key.write_pem_async(resolved).await,
      Err(e) => Err(e),
    };
    match written {
      Ok(()) => {
        self.refresh();
        let message = format!(
          "Pinned the public key of the Core which connected, {public_key}, at {path:?}. Core connections with another key are refused from now on: to trust another Core, put its public key there (or set 'core_public_keys') and restart Periphery."
        );
        // Any client reaching the inbound server could be the
        // first, so the pin is worth checking.
        if periphery_config().server_enabled() {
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
        keys.push(public_key);
        self.keys.store(Arc::new(keys));
        self.to_write.store(Arc::new(to_write[1..].to_vec()));
      }
    }
  }

  /// Writes `public_key` to the pin file `path` (where it points,
  /// see [resolve_pin_path]), holding the pin lock (a first Core
  /// pinned meanwhile can't be overwritten unseen), and reloads the
  /// keys.
  pub async fn write_pin(
    &self,
    path: &Path,
    public_key: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    let _pin = self.pin_lock.lock().await;
    public_key.write_pem_async(resolve_pin_path(path)?).await?;
    self.refresh();
    Ok(())
  }

  pub fn refresh(&self) {
    let config = periphery_config();
    let Some(core_public_keys_spec) = config.core_public_keys_spec()
    else {
      return;
    };
    let mut to_write = Vec::new();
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
          match SpkiPublicKey::from_file(PkiKind::Mutual, path) {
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
          SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, public_key)
            .context("Invalid hardcoded public key. If this is supposed to point to file, add 'file:' prefix.")
            .inspect_err(|e| {
              error!("{e:#}");
              std::process::exit(1)
            })
            .ok()
        }
      })
      .collect::<Vec<_>>();
    self.keys.store(Arc::new(core_public_keys));
    self.to_write.store(Arc::new(to_write));
    self
      .candidates
      .store(Arc::new(candidate_keys(&core_public_keys_spec)));
  }
}

/// The `core_public_keys` in use.
fn core_public_keys_spec() -> Vec<String> {
  periphery_config()
    .core_public_keys_spec()
    .unwrap_or_default()
}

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

/// The key the file at `path` pins, if it holds one.
fn pinned_at(path: &Path) -> Option<SpkiPublicKey> {
  SpkiPublicKey::from_file(PkiKind::Mutual, path).ok()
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
    SpkiPublicKey::from_file(PkiKind::Mutual, file)
      .is_ok_and(|pinned| pinned == *previous)
  }) {
    return Ok(file.clone());
  }
  let pinned_inline = spec
    .iter()
    .filter(|entry| {
      mogh_pki::key_spec_path(entry).is_ok_and(|path| path.is_none())
    })
    .any(|entry| {
      SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, entry)
        .is_ok_and(|pinned| pinned == *previous)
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
  use mogh_pki::EncodedKeyPair;

  use super::*;

  fn core_public_keys_with(
    keys: Vec<SpkiPublicKey>,
  ) -> CorePublicKeys {
    CorePublicKeys {
      keys: ArcSwap::new(Arc::new(keys)),
      candidates: Default::default(),
      to_write: Default::default(),
      pin_lock: Default::default(),
    }
  }

  /// No pinned key is no Core accepted, not any.
  #[tokio::test]
  async fn an_empty_pinned_list_accepts_no_core() {
    let core = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let other = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let none = core_public_keys_with(Vec::new());
    assert!(!none.is_valid(core.public.as_str()).await);
    assert!(!none.is_valid("").await);
    let pinned = core_public_keys_with(vec![core.public.clone()]);
    assert!(pinned.is_valid(core.public.as_str()).await);
    assert!(!pinned.is_valid(other.public.as_str()).await);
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
    let target = volume.join("core.pub");
    old.write_pem_sync(&target).unwrap();
    let link = config.join("core.pub");
    std::os::unix::fs::symlink("../volume/core.pub", &link).unwrap();

    core_public_keys_with(vec![old.clone()])
      .write_pin(&link, &new)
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
        .write_pin(&dangling, &new)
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
      .write_pin(&first, &new)
      .await
      .unwrap();
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &first).unwrap(),
      new
    );

    let _ = std::fs::remove_dir_all(&dir);
  }
}
