//! At-rest encryption of the secrets Komodo stores on the database,
//! under the configured `encryption_key`.
//!
//! Values are encrypted where they are written, and stay encrypted
//! in memory until code which needs the plaintext opens them.
//! Every encrypted value carries the id of its key, so on startup
//! ([init]) Core knows which key each value needs:
//!
//! - Plaintext values (stored before encryption, or written
//!   directly to the database) are encrypted.
//! - Values under a previous key (`last_encryption_key`, or the
//!   key a rotation kept at `<key file>.old`) are rotated to
//!   `encryption_key`.
//! - Values under any other key stop Core from starting,
//!   rather than leaving secrets it can't read.
//! - The texts of the Updates, which no sweep reads (the collection
//!   grows without bound), are brought under `encryption_key` in the
//!   background once Core is up ([spawn_update_pass]): the ones stored
//!   in their own places (Updates written before 2.4) are encrypted
//!   together as the writers store them, the ones under a previous key
//!   rewrapped. A runtime rotation rewraps them too, before replacing
//!   the key it keeps and after rotating.
//!
//! The key can be rotated two ways:
//!
//! - Through the config, for any key: set `last_encryption_key`
//!   to the current key and `encryption_key` to the new one, and
//!   restart Core.
//! - At runtime, when `encryption_key` is a key file
//!   (`file:<path>`, the default): [rotate_file_key], the
//!   `RotateEncryptionKey` execution. See [KeyFiles] for the files
//!   involved, and how an interrupted rotation is completed.

use std::{
  collections::BTreeSet,
  ffi::OsString,
  fs::{File, OpenOptions, TryLockError},
  path::{Path, PathBuf},
  sync::{Arc, OnceLock},
  time::{Duration, Instant},
};

use anyhow::{Context as _, anyhow};
use arc_swap::ArcSwap;
use database::{
  bson::Document,
  encryption::{
    Census, EncryptionKeys, FieldId, KeyId, SEALED_PREFIX,
    SealedField, SweepReport, census, full_registry, key_id, sweep,
    updates::{
      UpdatesRewrap, rewrap_updates, seal_updates,
      updates_sealed_outside,
    },
  },
  mungos::mongodb::Collection,
};
use mogh_encryption::Key;
use tokio::sync::Mutex;
use tracing::Level;
use zeroize::Zeroizing;

pub use database::encryption::fields::*;

use crate::{
  config::core_config,
  helpers::{
    docker_secrets::{DOCKER_SECRETS, resolves_under},
    status::bad_request,
  },
  state::db_client,
};

/// Swapped as a whole by a rotation. Readers take one snapshot per
/// operation ([keys]), so a value is always sealed and opened
/// with one consistent key set.
static KEYS: OnceLock<ArcSwap<EncryptionKeys>> = OnceLock::new();

/// A snapshot of the current key set.
pub fn keys() -> Arc<EncryptionKeys> {
  KEYS
    .get()
    .unwrap_or_else(|| {
      error!(
        "FATAL: Encryption keys accessed before initialization | Ensure encryption::init() has been called before using encryption"
      );
      std::process::exit(1)
    })
    .load_full()
}

/// Makes `keys` the key set used from now on.
fn install_keys(keys: EncryptionKeys) -> Arc<EncryptionKeys> {
  let keys = Arc::new(keys);
  KEYS
    .get_or_init(|| ArcSwap::new(keys.clone()))
    .store(keys.clone());
  keys
}

/// Initializes the keys with a fixed test key, for unit
/// tests of code which seals / opens values.
#[cfg(test)]
pub fn init_test_keys() {
  KEYS.get_or_init(|| {
    ArcSwap::from_pointee(EncryptionKeys::new(
      Key::from_bytes(&mut [7u8; 32]),
      Vec::new(),
    ))
  });
}

/// Encrypts the value of the field on the document with `doc_key`.
/// Empty values stay empty.
///
/// A value which already looks encrypted (it starts with `enc:v1:`)
/// is refused as a bad request (`400`), naming the field: the values
/// sealed here come from requests (a config's secrets and contents,
/// a Variable, an account token, a client secret, ...), and one in
/// that form was copied from an encrypted field (eg. one which
/// failed to decrypt), it is no plaintext to store. Values Core
/// takes as they are from elsewhere use [seal_any].
pub fn seal(
  plaintext: &str,
  field: FieldId,
  doc_key: &str,
) -> anyhow::Result<String> {
  if database::encryption::is_sealed(plaintext) {
    return Err(bad_request(format!(
      "{field} looks like an already encrypted value (it starts with '{SEALED_PREFIX}'), which can't be stored. Enter the plaintext value."
    )));
  }
  keys()
    .seal(plaintext, &field.aad(doc_key))
    .with_context(|| {
      format!("Failed to encrypt {}.{}", field.entity, field.path)
    })
}

/// [seal] for a value Core takes as it is from elsewhere (eg. a file
/// read from a repo or a host), which can hold anything: one which
/// only looks encrypted is encrypted too, rather than refused, and
/// opens back to that text. Check a value which may be one Core
/// sealed itself first ([sealed_for]).
pub fn seal_any(
  plaintext: &str,
  field: FieldId,
  doc_key: &str,
) -> anyhow::Result<String> {
  keys()
    .seal_any(plaintext, &field.aad(doc_key))
    .with_context(|| {
      format!("Failed to encrypt {}.{}", field.entity, field.path)
    })
}

/// Whether `stored` is a value Core sealed for the field of the
/// document with `doc_key`: it opens under a configured key with
/// the field's associated data. A value which only carries the
/// sealed prefix (eg. a file holding such text, or a value sealed
/// for another field or document) is not.
pub fn sealed_for(
  stored: &str,
  field: FieldId,
  doc_key: &str,
) -> bool {
  database::encryption::is_sealed(stored)
    && keys().verify(stored, &field.aad(doc_key)).is_ok()
}

/// Decrypts the value of the field on the document with `doc_key`.
/// Values which aren't encrypted are returned as they are.
pub fn open(
  stored: &str,
  field: FieldId,
  doc_key: &str,
) -> anyhow::Result<Zeroizing<String>> {
  keys().open(stored, &field.aad(doc_key)).with_context(|| {
    format!("Failed to decrypt {}.{}", field.entity, field.path)
  })
}

/// The encrypted fields the startup sweep covers: users,
/// variables, accounts, login providers, the supporter key, the
/// resource config secrets, the file contents
/// cached on resource infos, a Resource Sync's pending view, and the
/// environments and file contents written on resource configs. Not
/// the texts of the Updates ([UPDATE_SEALED]), sealed where they are
/// written and brought under the current key by passes of their own
/// ([spawn_update_pass], [rewrap_updates_after_rotation]).
fn fields() -> Vec<SealedField> {
  full_registry()
}

/// Loads the encryption keys, and brings every encrypted
/// field on the database under the current key.
/// Must run after the database is initialized and
/// before anything reads or writes encrypted values.
pub async fn init() -> anyhow::Result<()> {
  let db = db_client();
  let fields = fields();
  let found = census(db, &fields)
    .await
    .context("Failed to scan the database for encrypted values")?;
  let sealed = found.sealed_kids();

  let config = core_config();
  let last = configured_last_key().and_then(|key| match key {
    Ok(key) => Some(key),
    Err(e) => {
      warn!("Ignoring 'last_encryption_key' | {e:#}");
      None
    }
  });
  let last_id = last.as_ref().map(key_id);

  let files = KeyFiles::from_spec(&config.encryption_key);
  let mut old = None;
  if let Some(files) = &files {
    // Before the key is loaded: this changes which key is current.
    if let Some(committed) =
      complete_interrupted_rotation(files, |kid| {
        found.count_for(kid) > 0
      })
      .await?
    {
      let mut replaced = String::new();
      if let Some(id) = committed.replaced_old {
        replaced = format!(
          " {:?} held key id {id}, which was replaced: database backups \
          taken before the previous rotation need it, make sure a copy is kept with them.",
          files.old
        );
      }
      warn!(
        "Completed an interrupted rotation of the encryption key: {} -> {}. \
        Back up the new key file {:?}.{replaced}",
        committed
          .from
          .map(|id| id.to_string())
          .unwrap_or_else(|| String::from("(no key file)")),
        committed.to,
        files.current,
      );
    }
    old = files.load_old();
  }
  let old_id = old.as_ref().map(key_id);

  let previous = last.into_iter().chain(old).collect::<Vec<_>>();
  let previous_ids = previous.iter().map(key_id).collect::<Vec<_>>();
  // The Updates are no field of the census (no sweep reads them),
  // but a key file generated while they hold texts under another key
  // would leave them unreadable too. Only asked when it would be
  // generated.
  let updates_sealed = match &files {
    Some(files) if !files.current.exists() => {
      updates_sealed_outside(&updates_collection(), &previous_ids)
        .await
        .context("Failed to check the Updates for encrypted texts")?
    }
    _ => false,
  };
  let current = load_current_key(
    &config.encryption_key,
    &found,
    &previous_ids,
    updates_sealed,
  )?;
  let current_id = key_id(&current);
  if last_id == Some(current_id) {
    warn!(
      "'last_encryption_key' is the same key as 'encryption_key' (id {current_id}), ignoring it"
    );
  }

  let keys = EncryptionKeys::new(current, previous);
  let unknown = sealed
    .iter()
    .filter(|kid| !keys.knows(**kid))
    .map(|kid| format!("{kid} ({})", found.describe(*kid)))
    .collect::<Vec<_>>();
  if !unknown.is_empty() {
    let previous = match keys.previous_ids().as_slice() {
      [] => String::from("none"),
      ids => ids
        .iter()
        .map(KeyId::to_string)
        .collect::<Vec<_>>()
        .join(", "),
    };
    return Err(anyhow!(
      "The database holds values encrypted with unknown key id(s): {}. \
      The configured 'encryption_key' has id {current_id}, the previous keys \
      ('last_encryption_key', and the key file's '.old' key): {previous}. \
      Configure the matching key as 'encryption_key' or 'last_encryption_key'. \
      Use 'km encryption-key id <key>' to see the id of a key.",
      unknown.join(", ")
    ));
  }

  info!("Encryption key id: {current_id}");
  let keys = install_keys(keys);

  let report = sweep(db, &fields, &keys).await.context(
    "Failed to bring encrypted values under the encryption key",
  )?;
  report.log_summary();

  let last_id = last_id.filter(|id| *id != current_id);
  let old = old_id
    .filter(|id| *id != current_id)
    .zip(files.as_ref().map(|files| files.old.as_path()));
  if last_id.is_some() || old.is_some() {
    let after = census(db, &fields).await.context(
      "Failed to scan the database for encrypted values after the sweep",
    )?;
    log_previous_keys(&after, last_id, old);
  }

  Ok(())
}

/// Whether values remain under the previous keys, and so whether
/// they can be removed.
fn log_previous_keys(
  census: &Census,
  last: Option<KeyId>,
  old: Option<(KeyId, &Path)>,
) {
  if let Some(last) = last {
    match census.count_for(last) {
      0 => info!(
        "No values remain encrypted with 'last_encryption_key' (id {last}). Once the texts of the Updates are re-encrypted in the background (logged when done), it can be removed from the config."
      ),
      count => warn!(
        "{count} values remain encrypted with 'last_encryption_key' (id {last}): {}. \
        Keep it configured, they are rotated on the next startup.",
        census.describe(last)
      ),
    }
  }
  if let Some((old, path)) = old {
    match census.count_for(old) {
      0 => info!(
        "No values remain encrypted with the previous encryption key (id {old}) \
        kept at {path:?}, but for the texts of Updates being re-encrypted in the \
        background (logged when done). Then it is only needed to restore database \
        backups taken before the rotation: delete it once those are no longer needed."
      ),
      count => warn!(
        "{count} values remain encrypted with the previous encryption key (id {old}) \
        kept at {path:?}: {}. Keep it, they are rotated on the next startup.",
        census.describe(old)
      ),
    }
  }
}

/// The configured `last_encryption_key`, if one is set.
fn configured_last_key() -> Option<anyhow::Result<Key>> {
  core_config()
    .last_encryption_key
    .as_deref()
    .filter(|spec| !spec.trim().is_empty())
    .map(load_key)
}

/// A key given as `file:/path/to/key`, or the key itself
/// (base64url or base64, see [Key::decode]).
fn load_key(spec: &str) -> anyhow::Result<Key> {
  match spec.trim().strip_prefix("file:") {
    Some(path) => read_key_file(Path::new(path.trim())),
    None => Key::decode(spec),
  }
}

/// [Key::read_file]: read into a buffer which is wiped, errors name
/// the path ("Failed to read key file ..." / "Invalid key in key
/// file ..."), never the contents, and keep the [std::io::Error] of
/// a failed read.
fn read_key_file(path: &Path) -> anyhow::Result<Key> {
  Key::read_file(path)
}

/// Writes the key to a new file at `path` (0600), never over an
/// existing one: anything at the path is an error of kind
/// [AlreadyExists](std::io::ErrorKind::AlreadyExists)
/// ([is_already_exists]), and left as it is. The file appears whole
/// or not at all (`mogh_secret_file::write_new`: a temp file hard
/// linked into place), and the directory is synced. An error can be
/// returned after the file is in place (the directory sync failed).
///
/// For the paths which have no file: a generated key file, `.next`.
/// Use [replace_key_file] for the others.
fn write_key_file(path: &Path, key: &Key) -> anyhow::Result<()> {
  mogh_secret_file::write_new(path, key.to_base64url().as_bytes())
    .with_context(|| format!("Failed to write key file {path:?}"))
}

/// Whether `e` is [write_key_file] finding something at the path.
fn is_already_exists(e: &anyhow::Error) -> bool {
  e.downcast_ref::<std::io::Error>()
    .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
}

/// Replaces the key file at `path` with a new file holding `key`,
/// never writing it in place (`mogh_secret_file::replace`): a
/// crash midway leaves the file with the old key or the new key,
/// never a torn one or none. Other hard links of the file (eg. a
/// backup made with `ln`) keep the key they held. An existing file
/// keeps its owner, group, mode and access control, and one which
/// can't keep them (or can't be renamed onto, eg. a bind mount) is
/// an error rather than written in place.
///
/// Only for files whose key is kept elsewhere while this runs (as
/// [KeyFiles] does with `.old`).
fn replace_key_file(path: &Path, key: &Key) -> anyhow::Result<()> {
  mogh_secret_file::replace(path, key.to_base64url().as_bytes())
    .with_context(|| format!("Failed to write key file {path:?}"))
}

/// Best effort: a rename is only durable once its directory is
/// synced. Without it, a power loss may undo the rename, which
/// the key file protocol tolerates (see [KeyFiles]). A directory
/// which can't be synced is skipped.
fn sync_parent_dir(path: &Path) {
  let _ = mogh_secret_file::sync_parent_dir(path);
}

/// Gives the file at `to` (`.next` or `.old`, just written by Core)
/// the owner, group, mode and access control (on Linux its ACL and
/// SELinux / Smack label) of the key file `from`:
/// `mogh_secret_file::copy_identity` through a handle opened without
/// following a symlink at `to`. A symlink at `from` (or anything
/// else but a regular file) has nothing to give, `to` stays Core's,
/// `0600`. Fails when they can't be given, see
/// `mogh_secret_file::is_not_permitted`.
fn copy_identity(from: &Path, to: &Path) -> std::io::Result<()> {
  use std::os::unix::fs::OpenOptionsExt as _;
  #[cfg(test)]
  if tests::NOT_PERMITTED.get() {
    return Err(std::io::ErrorKind::PermissionDenied.into());
  }
  let file = OpenOptions::new()
    .read(true)
    .custom_flags(libc::O_NOFOLLOW)
    .open(to)?;
  mogh_secret_file::copy_identity(from, &file)
}

fn parent_dir(path: &Path) -> &Path {
  match path.parent() {
    Some(dir) if !dir.as_os_str().is_empty() => dir,
    _ => Path::new("."),
  }
}

#[derive(Debug, PartialEq, Eq)]
enum CurrentKeyPlan {
  Load,
  Generate,
  Refuse,
}

/// A missing key file is only generated when nothing on the
/// database needs a key other than a previous one: neither a value
/// of the census (`sealed`) nor an Update text (`updates_sealed`:
/// one is encrypted under a key which is not `previous`). Otherwise
/// the key was lost (or the path is wrong), and a new one would leave
/// those values unreadable for good.
fn plan_current_key(
  file_exists: bool,
  sealed: &BTreeSet<KeyId>,
  previous: &[KeyId],
  updates_sealed: bool,
) -> CurrentKeyPlan {
  if file_exists {
    CurrentKeyPlan::Load
  } else if !updates_sealed
    && sealed.iter().all(|kid| previous.contains(kid))
  {
    CurrentKeyPlan::Generate
  } else {
    CurrentKeyPlan::Refuse
  }
}

fn load_current_key(
  spec: &str,
  census: &Census,
  previous: &[KeyId],
  updates_sealed: bool,
) -> anyhow::Result<Key> {
  let spec = spec.trim();
  if spec.is_empty() {
    return Err(anyhow!("'encryption_key' must not be empty"));
  }
  let Some(path) = spec.strip_prefix("file:") else {
    return Key::decode(spec).context(
      "Invalid 'encryption_key' (generate a key with 'openssl rand -base64 32')",
    );
  };
  let path = path.trim();
  if path.is_empty() {
    return Err(anyhow!(
      "'encryption_key' file path must not be empty"
    ));
  }
  let path = Path::new(path);
  let sealed = census.sealed_kids();
  match plan_current_key(
    path.exists(),
    &sealed,
    previous,
    updates_sealed,
  ) {
    CurrentKeyPlan::Load => read_key_file(path),
    CurrentKeyPlan::Generate => {
      let (key, generated) = generate_key_file(path)?;
      if generated {
        warn!(
          "Generated a new encryption key at {path:?} (id {}). \
          Back it up separately from the database backups: \
          the encrypted values can't be recovered without it.",
          key_id(&key)
        );
      } else {
        info!(
          "The encryption key file {path:?} was created by another \
          process while Core started (id {}), using its key",
          key_id(&key)
        );
      }
      Ok(key)
    }
    CurrentKeyPlan::Refuse => {
      let mut held = sealed
        .iter()
        .filter(|kid| !previous.contains(kid))
        .map(|kid| format!("{kid} ({})", census.describe(*kid)))
        .collect::<Vec<_>>();
      if updates_sealed {
        held.push(String::from(
          "the texts of Updates (their tomls and logs)",
        ));
      }
      let held = held.join(", ");
      Err(anyhow!(
        "The 'encryption_key' file {path:?} does not exist, but the database \
        holds values encrypted with keys which are not configured: {held}. \
        Refusing to generate a new key, which couldn't decrypt them. \
        Restore the key file, or configure the key as 'encryption_key'."
      ))
    }
  }
}

/// Generates the key file at `path`, which was missing. Another
/// process (eg. a new container starting next to the old one) may
/// create it at the same time: then its key is taken,
/// never written over (a key another process may already seal with).
/// Returns the key, and whether this generated it.
fn generate_key_file(path: &Path) -> anyhow::Result<(Key, bool)> {
  let key = Key::try_generate()
    .context("Failed to generate encryption key")?;
  match write_key_file(path, &key) {
    Ok(()) => Ok((key, true)),
    Err(e) if is_already_exists(&e) => {
      read_key_file(path).map(|key| (key, false))
    }
    Err(e) => Err(e),
  }
}

// =================
// = UPDATE TEXTS
// =================

/// The Updates as raw documents, for the passes over their texts.
fn updates_collection() -> Collection<Document> {
  db_client().updates.clone_with_type()
}

/// How many Updates a pass reads at once. Small: an Update can hold
/// megabytes of logs.
const UPDATE_BATCH: usize = 32;

/// How often a running pass over the Updates logs its progress.
const UPDATE_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);

/// Brings the Update texts sealed under one of `kids` under the
/// current key of `keys` (see [database::encryption::updates]).
/// `label` names the pass in the progress lines, logged every
/// [UPDATE_PROGRESS_INTERVAL].
async fn rewrap_update_texts(
  keys: &EncryptionKeys,
  kids: &[KeyId],
  label: &str,
) -> anyhow::Result<UpdatesRewrap> {
  let mut logged = Instant::now();
  rewrap_updates(
    &updates_collection(),
    keys,
    kids,
    UPDATE_BATCH,
    |report| {
      if logged.elapsed() >= UPDATE_PROGRESS_INTERVAL {
        logged = Instant::now();
        info!(
          "{label} | the texts of {} Updates re-encrypted so far",
          report.rewrapped_total()
        );
      }
    },
  )
  .await
}

/// The ids of the previous keys which Updates may be encrypted
/// with, for the logs.
fn ids_list(kids: &[KeyId]) -> String {
  kids
    .iter()
    .map(KeyId::to_string)
    .collect::<Vec<_>>()
    .join(", ")
}

/// After a rotation (RotateEncryptionKey): rewraps the Update texts
/// still under a previous key under the new one, as a step of its
/// own after the rotation (its Update reports it, see
/// [rotate_file_key] for the other values). Under the rotation lock,
/// so no other rotation starts meanwhile. What it leaves (a restart
/// in between, a write racing it) the next startup ([spawn_update_pass])
/// or the next rotation's prepare step finishes: the previous key is
/// kept at `.old` until then.
pub async fn rewrap_updates_after_rotation()
-> anyhow::Result<UpdatesRewrap> {
  let _lock = rotation_lock().lock().await;
  let keys = keys();
  rewrap_update_texts(
    &keys,
    &keys.previous_ids(),
    "Re-encrypting the Updates after the key rotation",
  )
  .await
}

/// [rewrap_update_texts], and in the same pass the Update texts
/// stored in their own places (in plaintext) are encrypted together
/// under the current key of `keys` (see
/// [database::encryption::updates]). Says so when it finds the first,
/// then its progress every [UPDATE_PROGRESS_INTERVAL].
async fn seal_update_texts(
  keys: &EncryptionKeys,
  kids: &[KeyId],
) -> anyhow::Result<UpdatesRewrap> {
  let current = keys.current_id();
  let mut announced = false;
  let mut logged = Instant::now();
  seal_updates(
    &updates_collection(),
    keys,
    kids,
    UPDATE_BATCH,
    |report| {
      if !announced && report.sealed > 0 {
        announced = true;
        logged = Instant::now();
        info!(
          "Update texts are stored in plaintext (Updates from before v2.4): encrypting them with key id {current}, in the background"
        );
      } else if logged.elapsed() >= UPDATE_PROGRESS_INTERVAL {
        logged = Instant::now();
        info!(
          "Encrypting the Updates | {} plaintext texts encrypted and the texts of {} Updates re-encrypted so far, of {} Updates",
          report.sealed,
          report.rewrapped_total(),
          report.documents
        );
      }
    },
  )
  .await
}

/// Once Core is up, in the background: brings the stored texts of
/// the Updates under the current key, each Update's encrypted
/// together as the writers store them. The ones in plaintext are
/// encrypted (the Updates written before 2.4, also ones a restored
/// backup brought back, and the log the startup cleanup pushes), and
/// the ones still under a previous key (`last_encryption_key`, the
/// key kept at `.old`) are rewrapped. Reads take them as they are
/// meanwhile: plaintext as stored, the others through the key they
/// name.
///
/// Nothing records which Updates are done: each start scans them
/// once on the database, and with nothing left to do that is all it
/// does. So a database restored from a backup of before 2.4 is
/// encrypted like one upgraded from it. Logs what it finds, its
/// progress, and when it is done; an error stops it until the next
/// startup, which goes on where it stopped.
pub fn spawn_update_pass() {
  tokio::spawn(async move {
    // No rotation while this runs: one would replace the key kept at
    // `.old` only after finishing this pass itself.
    let _lock = rotation_lock().lock().await;
    let keys = self::keys();
    let previous = keys.previous_ids();
    let current = keys.current_id();
    if !previous.is_empty() {
      info!(
        "Re-encrypting the texts of the Updates encrypted with previous key id(s) {} with key id {current}, in the background",
        ids_list(&previous)
      );
    }
    match seal_update_texts(&keys, &previous).await {
      Ok(report) => {
        for (level, line) in update_pass_summary(&report, &previous) {
          match level {
            Level::WARN => warn!("{line}"),
            Level::INFO => info!("{line}"),
            _ => debug!("{line}"),
          }
        }
      }
      Err(e) => warn!(
        "Encrypting the texts of the Updates in the background stopped, it goes on at the next startup | {e:#}"
      ),
    }
  });
}

/// What an operator can do about Updates the database refused to
/// write ([UpdatesRewrap::refused]). No request deletes Updates, so:
/// on the database, or by the prune of `keep_updates_for_days`, which
/// keeps the latest runs the resources read their state from.
pub const REFUSED_UPDATES_WAY_OUT: &str = "Delete them on the database \
  (eg. in mongosh: db.Update.deleteOne({ _id: ObjectId(\"<id>\") })), or let \
  'keep_updates_for_days' prune them (it keeps the latest run of each resource)";

/// The outcome of a background pass over the Updates
/// ([spawn_update_pass]), as the lines to log: what was rewrapped
/// from the `previous` keys (when there are any; never "done" while
/// an Update the database refused still needs one of them), what was
/// encrypted from plaintext, and the Updates left as they are.
fn update_pass_summary(
  report: &UpdatesRewrap,
  previous: &[KeyId],
) -> Vec<(Level, String)> {
  let mut lines = Vec::new();
  if !previous.is_empty() {
    lines.push(match report.rewrapped_total() {
      _ if report.refused_holding_previous > 0 => (
        Level::WARN,
        format!(
          "Re-encrypting the Updates is not done: {} Update(s) which the database refused to write still hold texts encrypted with previous key id(s) {} (named below). Keep the previous key(s) until those Updates are gone",
          report.refused_holding_previous,
          ids_list(previous)
        ),
      ),
      0 => (
        Level::INFO,
        format!(
          "Re-encrypting the Updates done: no Update text is encrypted with previous key id(s) {}",
          ids_list(previous)
        ),
      ),
      rewrapped => (
        Level::INFO,
        format!(
          "Re-encrypting the Updates done: the texts of {rewrapped} Updates re-encrypted ({})",
          UpdatesRewrap::describe(&report.rewrapped)
        ),
      ),
    });
  }
  if report.failed_total() > 0 || report.malformed > 0 {
    lines.push((
      Level::WARN,
      format!(
        "The texts of {} Updates failed to decrypt with the key their id names ({}), of {} they are malformed: left as they are, their texts don't show",
        report.failed_total(),
        UpdatesRewrap::describe(&report.failed),
        report.malformed
      ),
    ));
  }
  match report.sealed {
    0 => lines.push((
      Level::DEBUG,
      String::from("No Update text is stored in plaintext"),
    )),
    sealed => lines.push((
      Level::INFO,
      format!(
        "Encrypting the Updates done: {sealed} texts which were stored in plaintext are encrypted"
      ),
    )),
  }
  if report.refused > 0 {
    lines.push((
      Level::WARN,
      format!(
        "{} Update(s) were refused by the database and keep their texts as they are (in plaintext, or encrypted with a previous key): {}. {REFUSED_UPDATES_WAY_OUT}",
        report.refused,
        report.describe_refused()
      ),
    ));
  }
  lines
}

/// Whether the rotation may replace the key kept at `.old` (id
/// `old`) as far as the Updates go, given the pass of its prepare
/// step from the previous keys (`pass`). Done, every value left under
/// a previous key failed to open even with it (counted in the
/// report), so no Update needs the key any more. Failed, or done
/// with Updates the database refused to write (their texts still
/// under a previous key), the Updates still need it: refused, saying
/// what is pending, and for refused Updates which ones and what the
/// operator can do about them.
fn updates_allow_replacing_old(
  old: Option<KeyId>,
  previous: &[KeyId],
  pass: anyhow::Result<UpdatesRewrap>,
) -> anyhow::Result<UpdatesRewrap> {
  let kept = old
    .map(|old| {
      format!(
        " The rotation would replace the key kept at '.old' (id {old})."
      )
    })
    .unwrap_or_default();
  let report = pass.map_err(|e| {
    anyhow!(
      "Updates may still hold texts encrypted with previous key id(s) {}, \
      and re-encrypting them under the current key failed: {e:#}.{kept} \
      Retry the rotation once the database is reachable.",
      ids_list(previous)
    )
  })?;
  if report.refused_holding_previous > 0 {
    return Err(anyhow!(
      "{} Update(s) hold texts encrypted with previous key id(s) {}, which \
      the database refused to re-encrypt under the current key: {}.{kept} \
      They need that key. {REFUSED_UPDATES_WAY_OUT}, then retry the rotation.",
      report.refused_holding_previous,
      ids_list(previous),
      report.describe_refused()
    ));
  }
  Ok(report)
}

// =================
// = KEY FILE ROTATION
// =================

/// The files of a key file `encryption_key` (`file:<path>`):
///
/// - `<path>`: the current key.
/// - `<path>.next`: the key a rotation moves to. Written before
///   anything is encrypted with it, and renamed onto `<path>` to
///   commit the rotation.
/// - `<path>.old`: the key the last rotation moved away from.
///   Kept after the rotation, so values not rotated yet, and
///   database backups taken before the rotation, stay readable.
///   Replaced by the next rotation: removed, then written as a new
///   file ([replace_key_file]), never written in place.
/// - `<path>.lock`: empty. Locked (`flock`) while a process
///   changes the files: a Core rotating the key (steps 1 - 3
///   below), or completing an interrupted rotation on startup.
///   So Core processes sharing the key files (eg. a new container
///   starting while the old one rotates) never interleave the steps
///   of two rotations.
///
/// `.next` and `.old` are given the owner, group, mode and access
/// control (ACL / security label) of the key file ([copy_identity]), so
/// a rotation doesn't change who can read the key. A rotation which
/// can't give them (eg. Core isn't root, and the key file belongs
/// to another user) is abandoned before the key file changes.
///
/// A rotation from K1 (with K0 kept at `.old` by an earlier
/// rotation) to K2 goes, with what a crash after each step leaves
/// and what the next startup does:
///
/// 0. Prepare: sweep the database under the current keys, and
///    check nothing remains under a previous key, so K0 is not
///    needed. The Update texts, which the sweep doesn't read, still
///    under K0 (the pass after the rotation to K1 was interrupted)
///    are rewrapped to K1 too: a text left under K0 then failed to
///    open even with it, so K0 is not needed for it either; a pass
///    which fails, or leaves an Update the database refused to write
///    under K0, refuses the rotation ([updates_allow_replacing_old]).
///    Disk: `<path>`=K1, `.old`=K0. Values under K1.
///    Startup: as usual. Then, under the lock: check `<path>`
///    still holds K1, there is no `.next`, and `<path>` can be
///    replaced (it is not a mount point of its own) and keeps what
///    is written there (it is not under /run/secrets/).
/// 1. Write `.next`=K2. Disk: `<path>`=K1, `.old`=K0, `.next`=K2.
///    Values under K1. Startup completes the rotation
///    ([KeyFiles::complete_interrupted_rotation]): writes K1 to
///    `.old`, renames `.next` onto `<path>`, then sweeps K1 -> K2.
/// 2. Replace `.old` with K1 (removed first, a crash in between
///    leaves no `.old`: startup as for 1). Disk: `<path>`=K1,
///    `.old`=K1, `.next`=K2. Values under K1. Startup: as for 1,
///    `.old` already holds K1.
/// 3. Rename `.next` onto `<path>` (atomic). Disk: `<path>`=K2,
///    `.old`=K1. Values under K1. Startup: K2 current, K1 previous
///    (from `.old`), sweeps K1 -> K2. A power loss undoing the
///    rename leaves the state of 2.
/// 4. Swap the in memory keys to K2 (K1 and the other previous
///    keys still open). From here values are sealed under K2 too:
///    K2 is at `<path>` (or, if a power loss undid the rename, at
///    `.next`, which startup commits), K1 at `.old`.
/// 5. Sweep K1 -> K2, and repeat while values sealed from a key
///    snapshot taken before the swap remain under K1. Startup after
///    a crash: as for 3.
/// 6. Rewrap the Update texts K1 -> K2 ([rewrap_updates_after_rotation],
///    a step of its own the rotation's Update reports). Startup after
///    a crash, or with texts left by writes racing it: rewrapped in
///    the background ([spawn_update_pass]), K1 being at `.old`; the
///    next rotation finishes them in its step 0 before replacing it.
///
/// Completing an interrupted rotation (`.next` exists) keeps the key
/// at `<path>` at `.old`, replacing the key there only when no value
/// of the census needs it. The Updates need not be asked: `.next` is
/// only written after step 0 rewrapped their texts from that key.
///
/// Every step which can fail (1 - 3) comes before anything is
/// sealed under K2, so K2 can always be dropped, while K1 must stay
/// on disk until the sweep. A step can report an error and have
/// happened anyway (a rename retried over NFS, a directory sync
/// failing after the rename), so on failure `.next` is removed and
/// the key file read back ([KeyFiles::settle_failed_rotation]):
/// holding K2, the rotation committed and goes ahead (K1 kept at
/// `.old`). Holding K1, it is abandoned: `.old` is put back as it
/// was (K0, or no file), and the in memory keys are unchanged. If
/// `.next` can't be removed, `.old` keeps K1 and the next startup
/// completes the rotation instead, which is safe as well. Holding
/// anything else (or unreadable), or K1 while the written `.next`
/// was gone already (renamed after all, with the key file read
/// back from a stale cache, eg. NFS or FUSE), nothing is undone:
/// `.old` keeps K1, and Core keeps using it.
#[derive(Debug, Clone)]
struct KeyFiles {
  current: PathBuf,
  next: PathBuf,
  old: PathBuf,
  lock: PathBuf,
}

/// A rotation completed on startup.
#[derive(Debug, PartialEq, Eq)]
struct CommittedRotation {
  /// The key which was at `<path>`, now at `<path>.old`.
  from: Option<KeyId>,
  /// The key which was at `<path>.next`, now at `<path>`.
  to: KeyId,
  /// The key `<path>.old` held before, which completing the
  /// rotation replaced (only when nothing on the database needed
  /// it). Database backups from before the previous rotation
  /// need it.
  replaced_old: Option<KeyId>,
}

/// How long startup waits for another Core process to finish
/// the file steps of a rotation (milliseconds, normally).
const STARTUP_LOCK_WAIT: Duration = Duration::from_secs(30);

/// [KeyFiles::complete_interrupted_rotation] under the key files
/// lock. A `.next` may be the rotation another Core process
/// (sharing the key files) is running right now: wait for it to
/// finish rather than committing it from under it.
async fn complete_interrupted_rotation(
  files: &KeyFiles,
  needed: impl Fn(KeyId) -> bool,
) -> anyhow::Result<Option<CommittedRotation>> {
  if !files.next.exists() {
    return Ok(None);
  }
  let start = Instant::now();
  let _lock = loop {
    if let Some(lock) = files.try_lock()? {
      break lock;
    }
    if start.elapsed() >= STARTUP_LOCK_WAIT {
      return Err(files.locked_error());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
  };
  files.complete_interrupted_rotation(needed)
}

impl KeyFiles {
  /// None when the spec is not a key file.
  fn from_spec(spec: &str) -> Option<KeyFiles> {
    let path = spec.trim().strip_prefix("file:")?.trim();
    (!path.is_empty()).then(|| KeyFiles::new(PathBuf::from(path)))
  }

  fn new(current: PathBuf) -> KeyFiles {
    KeyFiles {
      next: with_suffix(&current, ".next"),
      old: with_suffix(&current, ".old"),
      lock: with_suffix(&current, ".lock"),
      current,
    }
  }

  /// The key kept at `.old`, if there is a usable one. One which
  /// can't be read is ignored with a warning: if values need it,
  /// they are reported as under an unknown key.
  fn load_old(&self) -> Option<Key> {
    if !self.old.exists() {
      return None;
    }
    match read_key_file(&self.old) {
      Ok(key) => Some(key),
      Err(e) => {
        warn!("Ignoring the previous encryption key | {e:#}");
        None
      }
    }
  }

  /// The key at `.old`, if any. Errors when it exists but can't
  /// be read, rather than replacing a key which may be the only
  /// copy.
  fn read_old(&self) -> anyhow::Result<Option<Key>> {
    if !self.old.exists() {
      return Ok(None);
    }
    read_key_file(&self.old).map(Some).with_context(|| {
      format!(
        "The previous encryption key file {:?} can't be read. \
        Fix it, or move it elsewhere if it is no longer needed",
        self.old
      )
    })
  }

  /// The id of the key at `.old`, if any. See [KeyFiles::read_old].
  fn old_id(&self) -> anyhow::Result<Option<KeyId>> {
    Ok(self.read_old()?.as_ref().map(key_id))
  }

  /// Keeps `key` at `.old`, unless it holds it already. Returns
  /// the key `.old` held before, if this replaced one.
  fn keep_as_old(&self, key: &Key) -> anyhow::Result<Option<Key>> {
    let old = self.read_old()?;
    if old.as_ref().map(key_id) == Some(key_id(key)) {
      return Ok(None);
    }
    replace_key_file(&self.old, key)?;
    self.keep_identity_or_warn(&self.old);
    Ok(old)
  }

  /// Gives `path` (`.next` or `.old`, just written) the owner, group,
  /// mode and access control of the key file, see [copy_identity]. Nothing
  /// to keep while there is no key file.
  fn keep_identity(&self, path: &Path) -> anyhow::Result<()> {
    let e = match copy_identity(&self.current, path) {
      Ok(()) => return Ok(()),
      Err(e)
        if e.kind() == std::io::ErrorKind::NotFound
          && !self.current.exists() =>
      {
        return Ok(());
      }
      Err(e) => e,
    };
    let hint = if mogh_secret_file::is_not_permitted(&e) {
      ". Core isn't allowed to give them to a new file (eg. it doesn't run \
      as root, and the key file belongs to another user): make the key file \
      Core's own, or rotate the key through the config"
    } else {
      ""
    };
    Err(e).with_context(|| {
      format!(
        "Failed to give {path:?} the owner, group, mode and access control \
        (ACL / security label) of the key file {:?}{hint}",
        self.current
      )
    })
  }

  /// [KeyFiles::keep_identity] where keeping the key on disk comes
  /// first (completing a rotation, or putting `.old` back): a
  /// failure is logged, the file stays readable by Core's user.
  fn keep_identity_or_warn(&self, path: &Path) {
    if let Err(e) = self.keep_identity(path) {
      warn!(
        "{e:#}. Check who can read {path:?}, it may not be the same \
        users as for the key file"
      );
    }
  }

  /// The key files lock (see [KeyFiles]), held until the returned
  /// file is dropped. None when another process holds it.
  fn try_lock(&self) -> anyhow::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = OpenOptions::new()
      .read(true)
      .write(true)
      .create(true)
      .truncate(false)
      .mode(0o600)
      .open(&self.lock)
      .with_context(|| {
        format!(
          "Failed to open the key files lock {:?}. \
          The key file's directory must be writable",
          self.lock
        )
      })?;
    match file.try_lock() {
      Ok(()) => Ok(Some(file)),
      Err(TryLockError::WouldBlock) => Ok(None),
      Err(TryLockError::Error(e)) => Err(e)
        .with_context(|| format!("Failed to lock {:?}", self.lock)),
    }
  }

  fn locked_error(&self) -> anyhow::Error {
    anyhow!(
      "The key files are locked ({:?}) by another Core process, which is \
      rotating the encryption key or completing a rotation on startup. \
      Retry once it is done.",
      self.lock
    )
  }

  /// The rename committing a rotation fails when the key file is
  /// a mount point of its own (a single file bind mount, or a
  /// compose secret). Checked before changing anything, so such a
  /// rotation is refused rather than failing at the commit.
  ///
  /// A symlinked key file is refused too: the rename would replace
  /// the link, leaving the file it points to (which other paths or
  /// backups may use) with the previous key.
  ///
  /// So is a key file under /run/secrets/, first
  /// ([KeyFiles::check_outside]): the rotation would go through, and
  /// the next start of the container could bring back the previous
  /// key.
  fn check_replaceable(&self) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    self.check_outside(Path::new(DOCKER_SECRETS))?;
    let file = std::fs::symlink_metadata(&self.current)
      .with_context(|| {
        format!("Failed to read {:?}", self.current)
      })?;
    if file.file_type().is_symlink() {
      let real = std::fs::canonicalize(&self.current)
        .map(|path| format!(" ('file:{}')", path.display()))
        .unwrap_or_default();
      return Err(anyhow!(
        "The key file {:?} is a symlink. A rotation would replace the link, \
        not the file it points to, so it is refused. Set 'encryption_key' \
        to the real path{real}, restart Core, then rotate. A key file managed \
        outside Core (eg. a Kubernetes Secret) is rotated through the config instead.",
        self.current
      ));
    }
    let dir = parent_dir(&self.current);
    let dir_meta = std::fs::metadata(dir)
      .with_context(|| format!("Failed to read {dir:?}"))?;
    if file.dev() != dir_meta.dev() {
      return Err(anyhow!(
        "The key file {:?} is mounted on its own (eg. a single file bind mount, \
        or a compose secret), so it can't be replaced. Mount its directory \
        instead, or rotate the key through the config.",
        self.current
      ));
    }
    Ok(())
  }

  /// Refuses a rotation of a key file which resolves under `secrets`
  /// ([DOCKER_SECRETS], or a test's directory in its place), whatever
  /// its mode and whatever mount it is on (see
  /// [crate::helpers::docker_secrets::under_docker_secrets]). It may
  /// be a copy of a secret, which Docker Compose writes again at each
  /// start of the container: that start would bring back the previous
  /// key, and the new key would be nowhere, while the rotation sealed
  /// every value under it. Checked before the sweep: no value is
  /// sealed again.
  fn check_outside(&self, secrets: &Path) -> anyhow::Result<()> {
    if !resolves_under(&self.current, secrets) {
      return Ok(());
    }
    let resolved = std::fs::canonicalize(&self.current)
      .ok()
      .filter(|resolved| *resolved != self.current)
      .map(|resolved| format!(" ({resolved:?})"))
      .unwrap_or_default();
    Err(anyhow!(
      "The key file {:?}{resolved} is under {}/, where Docker puts \
      secrets, so it isn't rotated: it may be a copy of a secret, which \
      Docker Compose writes again at each start of the container. That \
      copy would bring back the previous key, and the values the \
      rotation encrypted with the new key could no longer be decrypted. \
      Rotate the key through the config instead: put the new key in the \
      secret, set 'last_encryption_key' to the current one, and restart \
      Core. Or keep the key file in a directory which persists, outside \
      {}/, to rotate it with RotateEncryptionKey.",
      self.current,
      secrets.display(),
      secrets.display(),
    ))
  }

  /// Renames `.next` onto the key file: the commit point of a
  /// rotation.
  fn commit(&self) -> anyhow::Result<()> {
    std::fs::rename(&self.next, &self.current).with_context(
      || {
        format!(
          "Failed to rename {:?} to {:?}. The key file must be replaceable: \
          mount its directory rather than the file itself",
          self.next, self.current
        )
      },
    )?;
    sync_parent_dir(&self.current);
    Ok(())
  }

  /// Completes a rotation interrupted after `.next` was written,
  /// but before it was renamed onto the key file. It may already be
  /// in use, so the rotation is completed rather than undone: the
  /// key at `<path>` is kept at `.old` (first, so it is never
  /// lost), then `.next` is renamed onto `<path>`.
  ///
  /// `needed` tells whether the database holds values under a key
  /// id. The key at `.old` is only replaced when none need it.
  ///
  /// Called under the key files lock on startup (see
  /// [complete_interrupted_rotation]).
  fn complete_interrupted_rotation(
    &self,
    needed: impl Fn(KeyId) -> bool,
  ) -> anyhow::Result<Option<CommittedRotation>> {
    if !self.next.exists() {
      return Ok(None);
    }
    let next = read_key_file(&self.next).with_context(|| {
      format!(
        "An encryption key rotation was interrupted, and the new key at {:?} \
        can't be read. Restore it, or if nothing is encrypted with it yet \
        (Core never used it), remove it to cancel the rotation",
        self.next
      )
    })?;
    let to = key_id(&next);
    let mut replaced_old = None;
    let from = if self.current.exists() {
      let current =
        read_key_file(&self.current).context(
          "An encryption key rotation was interrupted, and the key file \
          can't be read to keep it as the previous key",
        )?;
      let from = key_id(&current);
      if from != to {
        if let Some(old) = self.old_id()?
          && old != from
          && old != to
          && needed(old)
        {
          return Err(anyhow!(
            "An encryption key rotation was interrupted. Completing it keeps \
            the key at {:?} (id {from}) at {:?}, but that file holds key id \
            {old}, which values on the database still need. Move {:?} \
            elsewhere and configure it as 'last_encryption_key', then restart.",
            self.current,
            self.old,
            self.old,
          ));
        }
        // A replaced key which is being committed is not lost.
        replaced_old = self
          .keep_as_old(&current)?
          .map(|old| key_id(&old))
          .filter(|old| *old != to);
      }
      Some(from)
    } else {
      None
    };
    // Unless the interrupted rotation got to it already.
    self.keep_identity_or_warn(&self.next);
    self.commit()?;
    Ok(Some(CommittedRotation {
      from,
      to,
      replaced_old,
    }))
  }

  /// Removes `.next` after a failed rotation, which never used it.
  /// Whether this removed it: `false` when it was gone already.
  fn abandon(&self) -> anyhow::Result<bool> {
    match std::fs::remove_file(&self.next) {
      Ok(()) => {
        sync_parent_dir(&self.next);
        Ok(true)
      }
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
      Err(e) => Err(e)
        .with_context(|| format!("Failed to remove {:?}", self.next)),
    }
  }

  /// Steps 1 - 3 of a rotation from the key `from` (see
  /// [KeyFiles]), under the key files lock: the key file must
  /// still hold `from`, and no other rotation be in progress.
  /// Returns the id of the key `.old` held before, if the rotation
  /// replaced it.
  fn rotate_from(
    &self,
    from: KeyId,
    new: &Key,
  ) -> anyhow::Result<Option<KeyId>> {
    let Some(_lock) = self.try_lock()? else {
      return Err(self.locked_error());
    };
    if self.next.exists() {
      return Err(anyhow!(
        "{:?} exists, from an interrupted rotation. Restart Core to complete it.",
        self.next
      ));
    }
    let current = read_key_file(&self.current)?;
    let on_disk = key_id(&current);
    if on_disk != from {
      return Err(anyhow!(
        "The key file {:?} holds key id {on_disk}, but Core is using key id {from}. \
        It was changed since Core started (eg. replaced outside Core). \
        Restart Core before rotating.",
        self.current
      ));
    }
    self.rotate(&current, new)
  }

  /// Steps 1 - 3 of a rotation (see [KeyFiles]): write `new` to
  /// `.next`, keep `current` at `.old`, and rename `.next` onto the
  /// key file. Returns the id of the key `.old` held before, if it
  /// was replaced.
  fn rotate(
    &self,
    current: &Key,
    new: &Key,
  ) -> anyhow::Result<Option<KeyId>> {
    self.rotate_with(current, new, KeyFiles::commit)
  }

  /// [KeyFiles::rotate], committing with `commit`.
  ///
  /// Nothing is sealed under `new` yet, so a failed step abandons
  /// the rotation. But a step can report an error and have happened
  /// anyway (a rename retried over NFS, or on some FUSE file
  /// systems, a directory sync failing after the rename), so the
  /// files are read back before anything is undone, see
  /// [KeyFiles::settle_failed_rotation].
  fn rotate_with(
    &self,
    current: &Key,
    new: &Key,
    commit: impl FnOnce(&KeyFiles) -> anyhow::Result<()>,
  ) -> anyhow::Result<Option<KeyId>> {
    self
      .check_replaceable()
      .context("Rotation abandoned, nothing changed")?;
    // What `.old` holds, put back should the rotation not commit.
    // One which can't be read stops the rotation untouched, rather
    // than replacing a key which may be the only copy.
    let old = self
      .read_old()
      .context("Rotation abandoned, nothing changed")?;
    let keeps_current =
      old.as_ref().map(key_id) == Some(key_id(current));
    // `.next` doesn't exist (checked under the lock), so it is
    // written as a new file.
    let wrote_next = write_key_file(&self.next, new);
    let next_written = wrote_next.is_ok();
    let res = wrote_next.and_then(|()| {
      // Before the rename makes it the key file. One which can't be
      // given the key file's owner / access control is abandoned.
      self.keep_identity(&self.next)?;
      if !keeps_current {
        replace_key_file(&self.old, current)?;
        self.keep_identity(&self.old)?;
      }
      commit(self)
    });
    if let Err(e) = res {
      self.settle_failed_rotation(
        e,
        current,
        new,
        old.as_ref(),
        next_written,
      )?;
    }
    let replaced =
      old.as_ref().map(key_id).filter(|_| !keeps_current);
    // Committed. Before anything is sealed under the new key, the
    // key file must read back as it.
    let written =
      read_key_file(&self.current).map(|key| key_id(&key));
    if written.as_ref().ok() != Some(&key_id(new)) {
      let found = match written {
        Ok(id) => format!("holds key id {id}"),
        Err(e) => format!("can't be read back ({e:#})"),
      };
      let replaced = replaced
        .map(|id| self.replaced_old_note(id))
        .unwrap_or_default();
      return Err(anyhow!(
        "After the rotation, the key file {:?} {found}. Core keeps using the \
        current key, which is kept at {:?}: check the key files before restarting Core.{replaced}",
        self.current,
        self.old,
      ));
    }
    Ok(replaced)
  }

  /// After a step of [KeyFiles::rotate_with] failed with `e`, reads
  /// back where the files are rather than assuming the step changed
  /// nothing. `current` is the key values are under until the in
  /// memory swap, so it never leaves the disk. `new` is not in use
  /// yet, so it can always be dropped. `old` is what `.old` held
  /// before the rotation, `next_written` whether writing `.next`
  /// succeeded.
  ///
  /// `.next` is removed first: once it is gone, no rename still in
  /// flight can replace the key file after it was read. Then, by
  /// what the key file holds:
  ///
  /// - `new`: the commit happened after all. `Ok`, the rotation
  ///   goes ahead (swap and sweep), `current` kept at `.old`.
  /// - `current`: abandoned. `.old` is put back as it was (`old`,
  ///   or no file). Unless `.next` could not be removed: the next
  ///   startup may still complete the rotation, so `.old` keeps
  ///   `current`.
  /// - `current`, but the written `.next` was gone before this
  ///   removed it: nothing but the rename removes it under the
  ///   lock, so it may have been renamed onto the key file after
  ///   all, with the key file read back from a stale cache (eg.
  ///   NFS, or FUSE after a failed rename). Not known to be
  ///   abandoned, so as for anything else:
  /// - Anything else: `.old` keeps `current`, nothing else is
  ///   touched.
  fn settle_failed_rotation(
    &self,
    e: anyhow::Error,
    current: &Key,
    new: &Key,
    old: Option<&Key>,
    next_written: bool,
  ) -> anyhow::Result<()> {
    let current_id = key_id(current);
    let removed = self.abandon();
    let vanished = next_written && matches!(removed, Ok(false));
    match read_key_file(&self.current).map(|key| key_id(&key)) {
      Ok(id) if id == key_id(new) => {
        if let Err(keep) = self.keep_current_at_old(current) {
          error!(
            "The key file holds the new key, but the key rotated from \
            (id {current_id}) could not be kept at {:?} ({keep:#}). Don't \
            restart Core before the sweep after the rotation completes.",
            self.old
          );
        }
        warn!(
          "Committed the encryption key rotation, though it reported \
          an error | {e:#}"
        );
        Ok(())
      }
      Ok(id) if id == current_id && !vanished => {
        let abandoned = match removed {
          Ok(_) => self.restore_old(old),
          Err(remove) => {
            let (kept, replaced) =
              self.keep_current_at_old_for_error(current, old);
            format!(
              ". The unused new key could not be removed ({remove:#}): \
              remove {:?} to cancel the rotation, or Core completes it on \
              the next startup. Core keeps using the current key (id \
              {current_id}) meanwhile, {kept}.{replaced}",
              self.next
            )
          }
        };
        Err(e.context(format!(
          "Rotation abandoned, the key file is unchanged{abandoned}"
        )))
      }
      found => {
        let found = match found {
          Ok(id) if vanished => format!(
            "holds key id {id}, but {:?} was gone before the rotation \
            removed it, so it may have been renamed onto the key file \
            all the same",
            self.next
          ),
          Ok(id) => format!("holds key id {id}"),
          Err(e) => format!("can't be read ({e:#})"),
        };
        let (kept, replaced) =
          self.keep_current_at_old_for_error(current, old);
        Err(e.context(format!(
          "Rotation failed, and the key file {:?} {found}. Core keeps \
          using key id {current_id}, {kept}. Check the key files before \
          restarting Core.{replaced}",
          self.current
        )))
      }
    }
  }

  /// Makes sure `.old` holds `current`.
  fn keep_current_at_old(&self, current: &Key) -> anyhow::Result<()> {
    if self.old_id().ok().flatten() == Some(key_id(current)) {
      return Ok(());
    }
    replace_key_file(&self.old, current)?;
    self.keep_identity_or_warn(&self.old);
    Ok(())
  }

  /// [KeyFiles::keep_current_at_old] after a rotation which failed,
  /// and is not known to be abandoned. Returns what it did, for the
  /// error: where `current` is (`which ...`), and a note when `.old`
  /// no longer holds `old`, the key it held before the rotation.
  fn keep_current_at_old_for_error(
    &self,
    current: &Key,
    old: Option<&Key>,
  ) -> (String, String) {
    let kept = match self.keep_current_at_old(current) {
      Ok(()) => format!("which {:?} holds", self.old),
      Err(keep) => format!(
        "which could not be kept at {:?} ({keep:#}): keep a copy of it",
        self.old
      ),
    };
    let replaced = old
      .map(key_id)
      .filter(|id| {
        *id != key_id(current)
          && self.old_id().ok().flatten() != Some(*id)
      })
      .map(|id| self.replaced_old_note(id))
      .unwrap_or_default();
    (kept, replaced)
  }

  /// For an error: `.old` no longer holds the key `id`, which it
  /// held before the rotation.
  fn replaced_old_note(&self, id: KeyId) -> String {
    format!(
      " The key {:?} held before (id {id}) was replaced: restore it \
      from your key backups if database backups taken before the \
      previous rotation need it.",
      self.old
    )
  }

  /// Puts `.old` back as it was before an abandoned rotation: `old`,
  /// or no file. Only called once the key file is known to hold the
  /// current key, so no key in use is lost. Returns what it did, for
  /// the error.
  fn restore_old(&self, old: Option<&Key>) -> String {
    let Some(old) = old else {
      return match std::fs::remove_file(&self.old) {
        Ok(()) => {
          sync_parent_dir(&self.old);
          String::new()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
          String::new()
        }
        Err(e) => format!(
          ". {:?} could not be removed ({e:#}): it holds the current key",
          self.old
        ),
      };
    };
    let id = key_id(old);
    if self.old_id().ok().flatten() == Some(id) {
      return String::new();
    }
    match replace_key_file(&self.old, old) {
      Ok(()) => {
        self.keep_identity_or_warn(&self.old);
        format!(
          ", and {:?} holds its previous key (id {id}) again",
          self.old
        )
      }
      Err(restore) => format!(
        ". {:?} held key id {id}, which was replaced, and restoring it \
        failed ({restore:#}). Database backups taken before the previous \
        rotation need that key: restore {:?} from your key backups if you \
        keep such database backups",
        self.old, self.old
      ),
    }
  }
}

/// `<path><suffix>`
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
  let mut path = OsString::from(path.as_os_str());
  path.push(suffix);
  PathBuf::from(path)
}

/// What a runtime rotation of the key file did. Holds no key
/// material.
#[derive(Debug)]
pub struct RotationReport {
  /// The key rotated from, now kept at `old_key_file`.
  pub from: KeyId,
  /// The new key, at `key_file`.
  pub to: KeyId,
  pub key_file: PathBuf,
  pub old_key_file: PathBuf,
  /// The key `old_key_file` held before, replaced by this
  /// rotation. Database backups from before the previous rotation
  /// need it.
  pub replaced_old: Option<KeyId>,
  /// The sweep bringing the database under the current key before
  /// rotating (plaintext encrypted, previous keys rotated).
  pub prepared: SweepReport,
  /// The Update texts brought under the current key before rotating
  /// (left under a previous key by an earlier rotation). Those under
  /// the key rotated from are rewrapped after the rotation, as a step
  /// of its own ([rewrap_updates_after_rotation]).
  pub prepared_updates: UpdatesRewrap,
  /// Values rewrapped under `to`, by field.
  pub rotated: Vec<(FieldId, u64)>,
  /// The sweeps run after the rotation.
  pub passes: usize,
  /// Values still under a key other than `to` after the last
  /// sweep (from writes racing the rotation, or which failed to
  /// decrypt), by key.
  pub remaining: Vec<RemainingValues>,
  /// Documents changed during the sweeps, over all passes.
  pub conflicts: u64,
  /// Documents with a value which failed to decrypt, in the last
  /// sweep.
  pub auth_failures: usize,
  /// Documents with a malformed value, in the last sweep.
  pub malformed: usize,
  /// The error which stopped the sweeps, if any. The rotation is
  /// committed regardless: values left under `from` are rotated
  /// on the next startup.
  pub sweep_error: Option<String>,
}

impl RotationReport {
  pub fn rotated_total(&self) -> u64 {
    self.rotated.iter().map(|(_, count)| count).sum()
  }
}

/// Values left under a key other than the new one after a
/// rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemainingValues {
  pub kid: KeyId,
  pub count: u64,
  /// By field, eg. `Variable.value: 1`.
  pub by_field: String,
  pub kept_at: KeptAt,
}

/// Where the next startup finds the key of [RemainingValues].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptAt {
  /// `<key file>.old`: the key rotated from. The next startup
  /// rotates the values.
  OldKeyFile,
  /// The configured `last_encryption_key`. The next startup
  /// rotates the values.
  LastEncryptionKey,
  /// Nowhere on disk or in the config: an earlier previous key,
  /// only still in memory (eg. the key this rotation replaced at
  /// `.old`). Core refuses to start while values need it.
  Nowhere,
}

/// The values of `census` under a key other than `to`, by key.
fn remaining_values(
  census: &Census,
  to: KeyId,
  from: KeyId,
  last: Option<KeyId>,
) -> Vec<RemainingValues> {
  census
    .sealed_kids()
    .into_iter()
    .filter(|kid| *kid != to)
    .map(|kid| RemainingValues {
      kid,
      count: census.count_for(kid),
      by_field: census.describe(kid),
      kept_at: if kid == from {
        KeptAt::OldKeyFile
      } else if Some(kid) == last {
        KeptAt::LastEncryptionKey
      } else {
        KeptAt::Nowhere
      },
    })
    .collect()
}

/// How many times the sweep runs after a rotation while values
/// remain under a previous key.
const ROTATION_PASSES: usize = 3;

/// Once a sweep leaves no values under a previous key, how long
/// to wait before checking again. Requests which sealed (or read)
/// values with the keys from before the swap may still be writing
/// them.
const ROTATION_SETTLE: Duration = Duration::from_secs(5);

/// One rotation at a time, in this process. Other processes
/// sharing the key files are kept out by the key files lock (see
/// [KeyFiles]).
fn rotation_lock() -> &'static Mutex<()> {
  static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
}

/// Rotates the encryption key at runtime, when `encryption_key` is
/// a key file (`file:<path>`, the default): generates a new key,
/// keeps the current one at `<path>.old`, and rewraps every value
/// under the new key. See [KeyFiles] for the steps, and how a
/// crash at each is recovered.
pub async fn rotate_file_key() -> anyhow::Result<RotationReport> {
  let _lock = rotation_lock().try_lock().map_err(|_| {
    anyhow!(
      "An encryption key rotation is already in progress, or the texts of \
      the Updates are being encrypted in the background after the startup \
      (see the Core log). Retry once it is done."
    )
  })?;

  let Some(files) =
    KeyFiles::from_spec(&core_config().encryption_key)
  else {
    return Err(anyhow!(
      "Rotating the encryption key at runtime requires 'encryption_key' \
      to be a key file (eg. the default 'file:/config/keys/encryption.key'). A key given directly \
      is rotated through the config: set 'last_encryption_key' to the \
      current key and 'encryption_key' to the new one, then restart Core."
    ));
  };

  // Refused before the sweep as well, rather than after it.
  files
    .check_replaceable()
    .context("Rotation abandoned, nothing changed")?;

  let db = db_client();
  let fields = fields();

  // 0. Bring the database fully under the current key, so no
  //    previous key is needed after the rotation replaces `.old`.
  let before = keys();
  let from = before.current_id();
  let census_before = census(db, &fields)
    .await
    .context("Failed to scan the database for encrypted values")?;
  let unknown = census_before
    .sealed_kids()
    .into_iter()
    .filter(|kid| !before.knows(*kid))
    .map(|kid| format!("{kid} ({})", census_before.describe(kid)))
    .collect::<Vec<_>>();
  if !unknown.is_empty() {
    return Err(anyhow!(
      "The database holds values encrypted with unknown key id(s): {}. \
      Configure the matching key as 'last_encryption_key' and restart Core \
      before rotating.",
      unknown.join(", ")
    ));
  }
  let prepared = sweep(db, &fields, &before).await.context(
    "Failed to bring encrypted values under the current key",
  )?;
  prepared.log_summary();
  let census_before = census(db, &fields)
    .await
    .context("Failed to scan the database for encrypted values")?;
  let pending = before
    .previous_ids()
    .into_iter()
    .filter(|kid| census_before.count_for(*kid) > 0)
    .map(|kid| format!("{kid} ({})", census_before.describe(kid)))
    .collect::<Vec<_>>();
  if !pending.is_empty() {
    let mut retry = Vec::new();
    if prepared.conflicts_total() > 0 {
      retry.push(format!(
        "{} documents changed during the sweep: retry the rotation.",
        prepared.conflicts_total()
      ));
    }
    if prepared.auth_failures_total() > 0 {
      retry.push(format!(
        "{} documents hold values which failed to decrypt (see the Core \
        logs for which): set those values again, or remove them, then retry.",
        prepared.auth_failures_total()
      ));
    }
    if retry.is_empty() {
      retry.push(String::from("Retry the rotation."));
    }
    return Err(anyhow!(
      "Values are still encrypted with previous key id(s): {}. \
      A rotation now would replace the key kept at {:?}, which may be \
      the only copy. {}",
      pending.join(", "),
      files.old,
      retry.join(" "),
    ));
  }
  // The Updates aren't in the census: their texts still under a
  // previous key (the pass after the previous rotation was
  // interrupted, or hasn't finished since a restart) are rewrapped
  // now, before the key kept at `.old` is replaced below.
  let previous = before.previous_ids();
  let prepared_updates = updates_allow_replacing_old(
    files.old_id()?,
    &previous,
    rewrap_update_texts(
      &before,
      &previous,
      "Re-encrypting the Updates before the key rotation",
    )
    .await,
  )
  .context("Rotation abandoned, nothing changed")?;

  // 1 - 3. The files, under the key files lock, after checking
  //        they still match the keys in use. Nothing is sealed
  //        under the new key yet, so a failure here abandons the
  //        rotation.
  let new = Key::try_generate()
    .context("Failed to generate the new encryption key")?;
  let to = key_id(&new);
  let replaced_old = files.rotate_from(from, &new)?;

  // 4. Seal under the new key from now on. The previous keys all
  //    still open, including ones no longer stored (the key this
  //    rotation replaced at `.old`), so the sweeps below can still
  //    rotate late writes under them.
  let rotated_keys = install_keys(before.rotated_to(new));
  drop(before);
  info!(
    "Rotated the encryption key: {from} -> {to}. The previous key is kept at {:?}.",
    files.old
  );

  // The keys the next startup loads besides `to`: `from` at
  // `.old`, and the configured `last_encryption_key`.
  let last_id = configured_last_key()
    .and_then(Result::ok)
    .map(|key| key_id(&key));

  // 5. Rewrap. Writes which sealed under a key snapshot taken
  //    before the swap (or wrote back values read before a sweep)
  //    can land after the sweep passed their document: sweep again
  //    while any remain.
  let mut report = RotationReport {
    from,
    to,
    key_file: files.current.clone(),
    old_key_file: files.old.clone(),
    replaced_old,
    prepared,
    prepared_updates,
    rotated: fields.iter().map(|field| (field.field, 0)).collect(),
    passes: 0,
    // Until a sweep says otherwise.
    remaining: remaining_values(&census_before, to, from, last_id),
    conflicts: 0,
    auth_failures: 0,
    malformed: 0,
    sweep_error: None,
  };
  let res = async {
    loop {
      report.passes += 1;
      let pass = sweep(db, &fields, &rotated_keys).await.context(
        "Failed to rewrap values under the new encryption key",
      )?;
      pass.log_summary();
      for (total, field) in
        report.rotated.iter_mut().zip(&pass.by_field)
      {
        total.1 += field.rotated;
      }
      report.conflicts += pass.conflicts_total();
      report.auth_failures = pass.auth_failures_total();
      report.malformed = pass.malformed_total();
      let mut after = census(db, &fields)
        .await
        .context("Failed to scan the database after the rotation")?;
      if remaining_values(&after, to, from, last_id).is_empty() {
        // Writes from before the swap may still land: check
        // again once they had the time to.
        tokio::time::sleep(ROTATION_SETTLE).await;
        after = census(db, &fields).await.context(
          "Failed to scan the database after the rotation",
        )?;
      }
      report.remaining = remaining_values(&after, to, from, last_id);
      if report.remaining.is_empty()
        || report.passes >= ROTATION_PASSES
      {
        return anyhow::Ok(());
      }
    }
  }
  .await;
  if let Err(e) = res {
    warn!("Encryption key rotation | {e:#}");
    report.sweep_error = Some(format!("{e:#}"));
  }
  for RemainingValues {
    kid,
    count,
    by_field,
    kept_at,
  } in &report.remaining
  {
    match kept_at {
      KeptAt::OldKeyFile | KeptAt::LastEncryptionKey => warn!(
        "{count} values remain encrypted with the previous key (id {kid}): \
        {by_field}. They are rotated on the next startup."
      ),
      KeptAt::Nowhere => error!(
        "{count} values are encrypted with key id {kid}: {by_field}. \
        Neither the key files nor 'last_encryption_key' hold that key any more, \
        so Core refuses to start while they remain. Restore the key from your \
        key backups and configure it as 'last_encryption_key' before restarting Core."
      ),
    }
  }

  Ok(report)
}

#[cfg(test)]
mod tests {
  use std::{cell::Cell, os::unix::fs::PermissionsExt as _};

  use super::*;
  use crate::helpers::docker_secrets::tests::no_process_started;

  thread_local! {
    /// Makes [copy_identity] fail as not permitted, in this thread.
    pub static NOT_PERMITTED: Cell<bool> = const { Cell::new(false) };
  }

  fn kid(key: &Key) -> KeyId {
    key_id(key)
  }

  fn key(byte: u8) -> Key {
    Key::from_bytes(&mut [byte; 32])
  }

  fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
  }

  fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(
      path,
      std::fs::Permissions::from_mode(mode),
    )
    .unwrap();
  }

  /// D-K1: a rotation replaces the key kept at `.old` only once its
  /// prepare step re-encrypted the Update texts still under a previous
  /// key; texts which failed to open even with it don't hold it back.
  /// A pass which failed refuses, naming what is pending.
  #[test]
  fn the_kept_key_is_only_replaced_after_the_update_pass() {
    let old = kid(&Key::generate());
    let last = kid(&Key::generate());
    let done = UpdatesRewrap {
      documents: 3,
      rewrapped: [(old, 5)].into(),
      failed: [(old, 1)].into(),
      ..Default::default()
    };
    assert_eq!(
      updates_allow_replacing_old(
        Some(old),
        &[old],
        Ok(done.clone())
      )
      .unwrap(),
      done
    );
    assert_eq!(
      updates_allow_replacing_old(None, &[], Ok(Default::default()))
        .unwrap(),
      UpdatesRewrap::default()
    );
    let refused = updates_allow_replacing_old(
      Some(old),
      &[last, old],
      Err(anyhow!("server selection timeout")),
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains(&old.to_string()), "{refused}");
    assert!(refused.contains(&last.to_string()), "{refused}");
    assert!(
      refused.contains("server selection timeout"),
      "{refused}"
    );
    assert!(refused.contains("Retry the rotation"), "{refused}");
  }

  /// What the background pass over the Updates logs when it is done:
  /// nothing above debug when there was nothing to do, what it
  /// encrypted and re-encrypted, and a warning for what it had to
  /// leave.
  #[test]
  fn the_update_pass_says_what_it_did() {
    use database::mungos::mongodb::bson::oid::ObjectId;

    let old = kid(&Key::generate());
    // Nothing in plaintext, no previous keys: quiet.
    let lines = update_pass_summary(&UpdatesRewrap::default(), &[]);
    assert_eq!(
      lines,
      [(
        Level::DEBUG,
        String::from("No Update text is stored in plaintext")
      )]
    );
    // With a previous key, the rewrap part always reports.
    let lines =
      update_pass_summary(&UpdatesRewrap::default(), &[old]);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].0, Level::INFO);
    assert!(
      lines[0]
        .1
        .contains("no Update text is encrypted with previous"),
      "{}",
      lines[0].1
    );
    assert_eq!(lines[1].0, Level::DEBUG);

    // The history of before 2.4, encrypted.
    let lines = update_pass_summary(
      &UpdatesRewrap {
        documents: 40,
        sealed: 120,
        ..Default::default()
      },
      &[],
    );
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, Level::INFO);
    assert_eq!(
      lines[0].1,
      "Encrypting the Updates done: 120 texts which were stored in plaintext are encrypted"
    );
    // Both kinds, and texts which don't open.
    let ids = (0..3).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let lines = update_pass_summary(
      &UpdatesRewrap {
        documents: 50,
        rewrapped: [(old, 7)].into(),
        failed: [(old, 1)].into(),
        sealed: 9,
        ..Default::default()
      },
      &[old],
    );
    let levels =
      lines.iter().map(|(level, _)| *level).collect::<Vec<_>>();
    assert_eq!(levels, [Level::INFO, Level::WARN, Level::INFO]);
    assert!(
      lines[0].1.contains("the texts of 7 Updates re-encrypted"),
      "{}",
      lines[0].1
    );
    assert!(
      lines[1].1.starts_with("The texts of 1 Updates failed"),
      "{}",
      lines[1].1
    );
    assert!(lines[2].1.contains("9 texts"));

    // Updates the database refused: named with their codes and what
    // to do, and the rewrap is not "done" while one of them holds a
    // text under the previous key (which may only go once it is).
    let refused = refused_report(&ids[..2], 1);
    let lines = update_pass_summary(&refused, &[old]);
    let levels =
      lines.iter().map(|(level, _)| *level).collect::<Vec<_>>();
    assert_eq!(levels, [Level::WARN, Level::INFO, Level::WARN]);
    assert!(
      lines[0]
        .1
        .starts_with("Re-encrypting the Updates is not done"),
      "{}",
      lines[0].1
    );
    assert!(lines[0].1.contains(&old.to_string()), "{}", lines[0].1);
    let named = &lines[2].1;
    assert!(named.starts_with("2 Update(s) were refused"), "{named}");
    for id in &ids[..2] {
      assert!(
        named.contains(&format!(
          "{} (BSONObjectTooLarge 10334)",
          id.to_hex()
        )),
        "{named}"
      );
    }
    assert!(named.contains("deleteOne"), "{named}");
    assert!(named.contains("keep_updates_for_days"), "{named}");
    // Refused in plaintext only: the previous key isn't held back.
    let lines =
      update_pass_summary(&refused_report(&ids[..1], 0), &[old]);
    assert_eq!(lines[0].0, Level::INFO);
    assert!(lines[0].1.contains("done"), "{}", lines[0].1);
  }

  /// A pass's report with `ids` refused by the database, of which the
  /// first `holding` still hold texts under a previous key.
  fn refused_report(
    ids: &[database::mungos::mongodb::bson::oid::ObjectId],
    holding: usize,
  ) -> UpdatesRewrap {
    use database::encryption::updates::RefusedUpdate;
    UpdatesRewrap {
      documents: ids.len() as u64,
      sealed: 3,
      refused: ids.len() as u64,
      refused_holding_previous: holding as u64,
      refused_updates: ids
        .iter()
        .enumerate()
        .map(|(index, id)| RefusedUpdate {
          id: *id,
          code: 10334,
          code_name: String::from("BSONObjectTooLarge"),
          holds_previous: index < holding,
        })
        .collect(),
      ..Default::default()
    }
  }

  /// K-A-1: Updates the database refused to re-encrypt, which still
  /// hold texts under a previous key, keep the rotation from
  /// replacing the key kept at `.old`: the refusal names them and
  /// what the operator can do, rather than "retry".
  #[test]
  fn refused_updates_hold_the_kept_key() {
    use database::mungos::mongodb::bson::oid::ObjectId;
    let old = kid(&Key::generate());
    let ids = (0..2).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let refused = updates_allow_replacing_old(
      Some(old),
      &[old],
      Ok(refused_report(&ids, 2)),
    )
    .unwrap_err()
    .to_string();
    assert!(
      refused.starts_with("2 Update(s) hold texts"),
      "{refused}"
    );
    assert!(refused.contains(&old.to_string()), "{refused}");
    for id in &ids {
      assert!(refused.contains(&id.to_hex()), "{refused}");
    }
    assert!(
      refused.contains("BSONObjectTooLarge 10334"),
      "{refused}"
    );
    assert!(refused.contains("deleteOne"), "{refused}");
    assert!(refused.contains("keep_updates_for_days"), "{refused}");
    assert!(refused.contains("then retry the rotation"), "{refused}");
    // Refused in plaintext only (not a pass of a rotation, but the
    // rule holds): nothing under the kept key, it may go.
    let report = refused_report(&ids, 0);
    assert_eq!(
      updates_allow_replacing_old(
        Some(old),
        &[old],
        Ok(report.clone())
      )
      .unwrap(),
      report
    );
  }

  #[test]
  fn current_key_is_only_generated_when_nothing_needs_another() {
    let a = Key::generate();
    let b = Key::generate();
    let c = Key::generate();
    let none = BTreeSet::new();
    let under_a = BTreeSet::from([kid(&a)]);
    let under_a_b = BTreeSet::from([kid(&a), kid(&b)]);

    assert_eq!(
      plan_current_key(true, &under_a, &[], false),
      CurrentKeyPlan::Load
    );
    assert_eq!(
      plan_current_key(true, &none, &[], true),
      CurrentKeyPlan::Load
    );
    // Fresh install.
    assert_eq!(
      plan_current_key(false, &none, &[], false),
      CurrentKeyPlan::Generate
    );
    // Rotation: the old key file was moved to 'last_encryption_key'
    // (the Updates' texts are under it too, or plaintext).
    assert_eq!(
      plan_current_key(false, &under_a, &[kid(&a)], false),
      CurrentKeyPlan::Generate
    );
    // Several previous keys: every sealed kid is one of them.
    assert_eq!(
      plan_current_key(false, &under_a_b, &[kid(&b), kid(&a)], false),
      CurrentKeyPlan::Generate
    );
    // Lost key file.
    assert_eq!(
      plan_current_key(false, &under_a, &[], false),
      CurrentKeyPlan::Refuse
    );
    assert_eq!(
      plan_current_key(false, &under_a, &[kid(&b)], false),
      CurrentKeyPlan::Refuse
    );
    // One sealed kid is not a previous key.
    assert_eq!(
      plan_current_key(false, &under_a_b, &[kid(&a), kid(&c)], false),
      CurrentKeyPlan::Refuse
    );
    // Only Updates hold texts under a key which is not a previous
    // one (eg. every other value was removed): lost too (D-K1).
    assert_eq!(
      plan_current_key(false, &none, &[], true),
      CurrentKeyPlan::Refuse
    );
    assert_eq!(
      plan_current_key(false, &under_a, &[kid(&a)], true),
      CurrentKeyPlan::Refuse
    );
  }

  /// A scratch directory with the key file `encryption.key`.
  struct Scratch {
    dir: PathBuf,
    files: KeyFiles,
    /// The key files lock is taken again at once in these tests: no
    /// test starts a process meanwhile, which could hold on to it
    /// ([no_process_started]).
    _no_process: std::sync::RwLockReadGuard<'static, ()>,
  }

  impl Scratch {
    fn new() -> Scratch {
      let _no_process = no_process_started();
      let dir = std::env::temp_dir().join(format!(
        "komodo-encryption-test-{}",
        uuid::Uuid::new_v4()
      ));
      std::fs::create_dir_all(&dir).unwrap();
      let files = KeyFiles::new(dir.join("encryption.key"));
      Scratch {
        dir,
        files,
        _no_process,
      }
    }

    /// Writes the key file fixture at `path`, over what is there.
    fn write(&self, path: &Path, byte: u8) {
      mogh_secret_file::write(
        path,
        key(byte).to_base64url().as_bytes(),
      )
      .unwrap();
    }

    /// The key id at `path`, if the file exists.
    fn id(&self, path: &Path) -> Option<KeyId> {
      path.exists().then(|| kid(&read_key_file(path).unwrap()))
    }

    /// The key files, excluding temp files.
    fn names(&self) -> BTreeSet<String> {
      std::fs::read_dir(&self.dir)
        .unwrap()
        .map(|entry| {
          entry.unwrap().file_name().to_string_lossy().to_string()
        })
        .filter(|name| !name.starts_with('.'))
        .collect()
    }
  }

  impl Drop for Scratch {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.dir);
    }
  }

  /// Setting / reading the access ACL of a key file.
  #[cfg(target_os = "linux")]
  mod linux {
    use std::{
      ffi::{CStr, CString},
      os::unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
      path::Path,
    };

    pub const ACL_ACCESS: &CStr = c"system.posix_acl_access";

    // POSIX ACL entry tags, and the id of the entries without one.
    const USER_OBJ: u16 = 0x01;
    const USER: u16 = 0x02;
    const GROUP_OBJ: u16 = 0x04;
    const MASK: u16 = 0x10;
    const OTHER: u16 = 0x20;
    const NO_ID: u32 = u32::MAX;

    /// `setfacl -m u:<owner>:r` on a `0600` file: a named user can
    /// read it, the owning group can't. The mode shows the mask,
    /// `0640`. The named user is the file's owner, as the id has to
    /// be mapped in the user namespace the tests run in.
    pub fn reader_acl(path: &Path) -> Vec<u8> {
      let uid = std::fs::metadata(path).unwrap().uid();
      let mut acl = 2u32.to_le_bytes().to_vec();
      for (tag, perm, id) in [
        (USER_OBJ, 6u16, NO_ID),
        (USER, 4, uid),
        (GROUP_OBJ, 0, NO_ID),
        (MASK, 4, NO_ID),
        (OTHER, 0, NO_ID),
      ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
      }
      acl
    }

    fn c_path(path: &Path) -> CString {
      CString::new(path.as_os_str().as_bytes()).unwrap()
    }

    pub fn get_xattr(path: &Path, name: &CStr) -> Option<Vec<u8>> {
      let path = c_path(path);
      let mut buf = vec![0u8; 64 * 1024];
      // SAFETY: path and name are nul terminated,
      // buf is valid for writes of buf.len() bytes.
      let len = unsafe {
        libc::lgetxattr(
          path.as_ptr(),
          name.as_ptr(),
          buf.as_mut_ptr().cast(),
          buf.len(),
        )
      };
      if len < 0 {
        return None;
      }
      buf.truncate(len as usize);
      Some(buf)
    }

    /// Sets the xattr. `false` when the filesystem doesn't support
    /// it, and the test is skipped.
    pub fn set_xattr(path: &Path, name: &CStr, value: &[u8]) -> bool {
      let path = c_path(path);
      // SAFETY: path and name are nul terminated,
      // value is valid for reads of value.len() bytes.
      let res = unsafe {
        libc::lsetxattr(
          path.as_ptr(),
          name.as_ptr(),
          value.as_ptr().cast(),
          value.len(),
          0,
        )
      };
      if res == 0 {
        return true;
      }
      let e = std::io::Error::last_os_error();
      eprintln!("Can't set {name:?} here, skipping: {e}");
      false
    }
  }

  /// Key files are read with [Key::read_file]: base64url or base64,
  /// a trailing newline is fine, and errors name the file, never
  /// its contents.
  #[test]
  fn key_files_are_read_without_showing_their_contents() {
    let scratch = Scratch::new();
    let path = scratch.dir.join("standard.key");
    let standard =
      key(0xfb).to_base64url().replace('-', "+").replace('_', "/");
    std::fs::write(&path, format!("{standard}\n")).unwrap();
    assert_eq!(kid(&read_key_file(&path).unwrap()), kid(&key(0xfb)));

    let short = scratch.dir.join("short.key");
    std::fs::write(&short, "c2hvcnQga2V5\n").unwrap();
    let e = format!("{:#}", read_key_file(&short).unwrap_err());
    assert!(e.contains("Invalid key in key file"), "{e}");
    assert!(e.contains("short.key"), "{e}");
    assert!(!e.contains("c2hvcnQga2V5"), "{e}");
    assert!(load_key(&format!(" file:{}", short.display())).is_err());

    let missing = scratch.dir.join("missing.key");
    let e = read_key_file(&missing).unwrap_err();
    assert_eq!(
      e.downcast_ref::<std::io::Error>().unwrap().kind(),
      std::io::ErrorKind::NotFound
    );
  }

  /// A key file another process created while Core started (eg. a
  /// new container next to the old one) is taken, never written
  /// over: that process may seal with its key.
  #[test]
  fn a_key_file_created_meanwhile_is_taken_not_replaced() {
    let scratch = Scratch::new();
    let path = scratch.dir.join("generated.key");
    let (generated, created) = generate_key_file(&path).unwrap();
    assert!(created);
    assert_eq!(mode(&path), 0o600);
    assert_eq!(kid(&read_key_file(&path).unwrap()), kid(&generated));
    // Created by another process between the look and the write.
    let (taken, created) = generate_key_file(&path).unwrap();
    assert!(!created);
    assert_eq!(kid(&taken), kid(&generated));
    assert_eq!(kid(&read_key_file(&path).unwrap()), kid(&generated));
    // `.next` is never written over either.
    let files = &scratch.files;
    scratch.write(&files.next, 2);
    let e = write_key_file(&files.next, &key(3)).unwrap_err();
    assert!(is_already_exists(&e), "{e:#}");
    assert_eq!(scratch.id(&files.next), Some(kid(&key(2))));
  }

  /// `.old` is replaced, never written in place: other hard links
  /// of it (eg. a backup made with `ln`) keep the key they held,
  /// and the replaced file keeps its mode.
  #[test]
  fn replaced_key_files_split_off_their_hard_links() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.old, 0);
    set_mode(&files.old, 0o640);
    let backup = scratch.dir.join("backup.key");
    std::fs::hard_link(&files.old, &backup).unwrap();
    replace_key_file(&files.old, &key(1)).unwrap();
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    assert_eq!(scratch.id(&backup), Some(kid(&key(0))));
    assert_eq!(mode(&files.old), 0o640);
  }

  #[test]
  fn key_files_from_spec() {
    let files =
      KeyFiles::from_spec(" file: /config/keys/encryption.key ")
        .unwrap();
    assert_eq!(
      files.current,
      Path::new("/config/keys/encryption.key")
    );
    assert_eq!(
      files.next,
      Path::new("/config/keys/encryption.key.next")
    );
    assert_eq!(
      files.old,
      Path::new("/config/keys/encryption.key.old")
    );
    assert!(KeyFiles::from_spec("file:").is_none());
    assert!(KeyFiles::from_spec("file:  ").is_none());
    let literal = key(1).to_base64url();
    assert!(KeyFiles::from_spec(&literal).is_none());
  }

  #[test]
  fn key_files_are_written_owner_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    files.rotate_from(kid(&key(1)), &key(2)).unwrap();
    for path in [&files.current, &files.old, &files.lock] {
      let mode =
        std::fs::metadata(path).unwrap().permissions().mode();
      assert_eq!(mode & 0o777, 0o600, "{path:?}");
    }
  }

  /// A rotation keeps who can read the key: the new key file and
  /// `.old` get the key file's mode, and its ACL where the file
  /// system has them (the owner and group: see the tests of
  /// `mogh_secret_file::copy_identity`).
  #[test]
  fn rotation_keeps_the_key_files_access() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    set_mode(&files.current, 0o640);
    #[cfg(target_os = "linux")]
    let acl = {
      use linux::*;
      let acl = reader_acl(&files.current);
      set_xattr(&files.current, ACL_ACCESS, &acl).then_some(acl)
    };
    let check = |files: &KeyFiles| {
      for path in [&files.current, &files.old] {
        assert_eq!(mode(path), 0o640, "{path:?}");
        #[cfg(target_os = "linux")]
        if let Some(acl) = &acl {
          use linux::*;
          assert_eq!(
            get_xattr(path, ACL_ACCESS).as_ref(),
            Some(acl),
            "{path:?}"
          );
        }
      }
    };
    files.rotate_from(kid(&key(1)), &key(2)).unwrap();
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    check(files);
    // The next rotation replaces `.old` the same way.
    files.rotate_from(kid(&key(2)), &key(3)).unwrap();
    assert_eq!(scratch.id(&files.old), Some(kid(&key(2))));
    check(files);
    // The lock file holds nothing.
    assert_eq!(mode(&files.lock), 0o600);
  }

  /// A rotation which can't give the new key file the key file's
  /// owner / access control is abandoned before anything changes,
  /// like `mogh_secret_file` refuses to replace such a file.
  #[test]
  fn rotation_is_abandoned_when_access_cant_be_kept() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    NOT_PERMITTED.set(true);
    let res = files.rotate_from(kid(&key(1)), &key(2));
    NOT_PERMITTED.set(false);
    let e = format!("{:#}", res.unwrap_err());
    assert!(e.contains("Rotation abandoned"), "{e}");
    assert!(e.contains("make the key file Core's own"), "{e}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(0))));
    assert!(!files.next.exists());
    // Nothing is left in the way of a later rotation.
    files.rotate_from(kid(&key(1)), &key(2)).unwrap();
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
  }

  /// Completing an interrupted rotation on startup gives the new key
  /// file and `.old` the key file's access, and completes it even
  /// when that fails: the key in use must not be lost.
  #[test]
  fn completed_rotation_keeps_the_key_files_access() {
    for not_permitted in [false, true] {
      let scratch = Scratch::new();
      let files = &scratch.files;
      scratch.write(&files.current, 1);
      set_mode(&files.current, 0o640);
      // Crashed before `.next` got the key file's access.
      scratch.write(&files.next, 2);
      NOT_PERMITTED.set(not_permitted);
      let committed = files.complete_interrupted_rotation(|_| true);
      NOT_PERMITTED.set(false);
      assert!(committed.unwrap().is_some());
      assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
      assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
      let expected = if not_permitted { 0o600 } else { 0o640 };
      assert_eq!(mode(&files.current), expected);
      assert_eq!(mode(&files.old), expected);
    }
  }

  /// Core runs as pid 1 in its container, so a crash midway through
  /// a key file write left a temp file whose name (by pid and a
  /// counter, before `mogh_secret_file` 1.2) the next boot picked
  /// again, failing every later write. Temp names are random now:
  /// leftovers don't block writes, and are left alone.
  #[test]
  fn leftover_temp_files_do_not_block_key_writes() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    let pid = std::process::id();
    let leftovers = (0..16)
      .map(|count| {
        let path = scratch
          .dir
          .join(format!(".encryption.key.{pid}.{count}.tmp"));
        std::fs::write(&path, "partial").unwrap();
        path
      })
      .collect::<Vec<_>>();
    scratch.write(&files.current, 1);
    files.rotate_from(kid(&key(1)), &key(2)).unwrap();
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    for path in leftovers {
      assert_eq!(std::fs::read_to_string(path).unwrap(), "partial");
    }
  }

  #[test]
  fn nothing_to_complete_without_next() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    assert_eq!(
      files.complete_interrupted_rotation(|_| true).unwrap(),
      None
    );
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    assert_eq!(
      files.complete_interrupted_rotation(|_| true).unwrap(),
      None
    );
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(0))));
  }

  /// A rotation from K1 (K0 kept at `.old` by an earlier one) to
  /// K2, crashing after each of its file steps: after the restart,
  /// every key values may be under is available, and the right one
  /// is current.
  #[test]
  fn rotation_interrupted_at_each_step_recovers_on_startup() {
    let (k0, k1, k2) = (kid(&key(0)), kid(&key(1)), kid(&key(2)));
    let steps: [fn(&KeyFiles); 3] = [
      // 1. Write the new key to `.next`.
      |files| write_key_file(&files.next, &key(2)).unwrap(),
      // 2. Keep the current key at `.old`.
      |files| {
        files.keep_as_old(&key(1)).unwrap();
      },
      // 3. Commit.
      |files| files.commit().unwrap(),
    ];
    for crash_after in 0..=steps.len() {
      let scratch = Scratch::new();
      let files = &scratch.files;
      scratch.write(&files.current, 1);
      scratch.write(&files.old, 0);
      for step in &steps[..crash_after] {
        step(files);
      }

      // Restart. Nothing on the database needs K0 (checked before
      // the rotation).
      let needed = |id: KeyId| id != k0;
      let committed =
        files.complete_interrupted_rotation(needed).unwrap();
      let current = scratch.id(&files.current);
      let old = files.load_old().map(|key| kid(&key));
      assert!(!files.next.exists(), "step {crash_after}");
      match crash_after {
        // Nothing written: K1 stays current.
        0 => {
          assert_eq!(committed, None);
          assert_eq!(current, Some(k1));
          assert_eq!(old, Some(k0));
        }
        // `.next` written: the rotation completes.
        1 | 2 => {
          assert_eq!(
            committed,
            Some(CommittedRotation {
              from: Some(k1),
              to: k2,
              // Step 2 already replaced K0.
              replaced_old: (crash_after == 1).then_some(k0),
            })
          );
          assert_eq!(current, Some(k2));
          assert_eq!(old, Some(k1));
        }
        // Committed: K2 current, K1 kept.
        _ => {
          assert_eq!(committed, None);
          assert_eq!(current, Some(k2));
          assert_eq!(old, Some(k1));
        }
      }
      // K1 always stays available: values are under it until the
      // sweep after the swap.
      assert!(
        current == Some(k1) || old == Some(k1),
        "step {crash_after}"
      );
      assert_eq!(
        scratch.names(),
        BTreeSet::from([
          String::from("encryption.key"),
          String::from("encryption.key.old")
        ]),
        "step {crash_after}"
      );

      // A second restart changes nothing.
      assert_eq!(
        files.complete_interrupted_rotation(needed).unwrap(),
        None
      );
      assert_eq!(scratch.id(&files.current), current);
    }
  }

  /// The rename is only durable once the directory is synced: a
  /// power loss after the swap may bring back `.next` next to the
  /// old key file, while values are already under the new key.
  /// Startup must commit it, not drop it.
  #[test]
  fn undone_rename_is_committed_on_startup() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 1);
    scratch.write(&files.next, 2);
    let committed =
      files.complete_interrupted_rotation(|_| true).unwrap();
    assert_eq!(
      committed,
      Some(CommittedRotation {
        from: Some(kid(&key(1))),
        to: kid(&key(2)),
        replaced_old: None,
      })
    );
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
  }

  #[test]
  fn next_without_key_file_becomes_current() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.next, 2);
    let committed =
      files.complete_interrupted_rotation(|_| true).unwrap();
    assert_eq!(
      committed,
      Some(CommittedRotation {
        from: None,
        to: kid(&key(2)),
        replaced_old: None,
      })
    );
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert!(!files.old.exists());
  }

  #[test]
  fn next_equal_to_current_is_committed_without_touching_old() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    scratch.write(&files.next, 1);
    files.complete_interrupted_rotation(|_| true).unwrap();
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(0))));
    assert!(!files.next.exists());
  }

  /// A key at `.old` which values still need is never replaced.
  #[test]
  fn needed_old_key_is_not_replaced_on_startup() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    scratch.write(&files.next, 2);
    let k0 = kid(&key(0));
    let err = files
      .complete_interrupted_rotation(|id| id == k0)
      .unwrap_err()
      .to_string();
    assert!(err.contains(&k0.to_string()), "{err}");
    assert!(err.contains("last_encryption_key"), "{err}");
    // Untouched.
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.old), Some(k0));
    assert_eq!(scratch.id(&files.next), Some(kid(&key(2))));

    // A needed `.old` holding the key being committed is not lost
    // by replacing it: that key becomes the key file.
    let k2 = kid(&key(2));
    scratch.write(&files.old, 2);
    let committed =
      files.complete_interrupted_rotation(|id| id == k2).unwrap();
    assert_eq!(committed.unwrap().replaced_old, None);
    assert_eq!(scratch.id(&files.current), Some(k2));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
  }

  #[test]
  fn unreadable_next_or_old_stops_startup_untouched() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    std::fs::write(&files.next, "not a key").unwrap();
    let err = format!(
      "{:#}",
      files.complete_interrupted_rotation(|_| false).unwrap_err()
    );
    assert!(err.contains("interrupted"), "{err}");
    assert!(!err.contains("not a key"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));

    scratch.write(&files.next, 2);
    std::fs::write(&files.old, "garbage").unwrap();
    assert!(files.complete_interrupted_rotation(|_| false).is_err());
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.next), Some(kid(&key(2))));
    // The unusable `.old` is ignored when loading keys.
    assert!(files.load_old().is_none());
  }

  #[test]
  fn rotate_writes_the_files_in_order() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    assert_eq!(
      files.rotate(&key(1), &key(2)).unwrap(),
      Some(kid(&key(0)))
    );
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    assert!(!files.next.exists());
    // Nothing else left behind (temp files included).
    let all = std::fs::read_dir(&scratch.dir).unwrap().count();
    assert_eq!(all, 2);
  }

  /// A failing file step (here `.old` is a directory, so it can't
  /// be read or replaced) abandons the rotation: `.next` is
  /// removed, the key file is untouched.
  #[test]
  fn failed_rotation_is_abandoned() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    std::fs::create_dir_all(files.old.join("blocker")).unwrap();
    let err =
      format!("{:#}", files.rotate(&key(1), &key(2)).unwrap_err());
    assert!(err.contains("abandoned"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert!(!files.next.exists());
  }

  /// A commit failing before the rename (`.old` held K0): `.next` is
  /// removed, `.old` holds K0 again, the key file K1.
  #[test]
  fn failed_commit_restores_old() {
    let (k0, k1) = (kid(&key(0)), kid(&key(1)));
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let err = format!(
      "{:#}",
      files
        .rotate_with(&key(1), &key(2), |_| Err(anyhow!("injected")))
        .unwrap_err()
    );
    assert!(err.contains("abandoned"), "{err}");
    assert!(err.contains(&k0.to_string()), "{err}");
    assert!(err.contains("again"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(k1));
    assert_eq!(scratch.id(&files.old), Some(k0));
    assert!(!files.next.exists());
  }

  /// `.old` is replaced by a new file, never written in place (as
  /// `mogh_secret_file` does for a file with other hard links): a
  /// backup of it made with `ln` keeps K0.
  #[test]
  fn rotation_keeps_hard_linked_backup_of_old() {
    use std::os::unix::fs::PermissionsExt as _;
    let scratch = Scratch::new();
    let files = &scratch.files;
    // Where `mogh_secret_file` trusts hard links (a directory only
    // its owner can write to), it would write through them.
    std::fs::set_permissions(
      &scratch.dir,
      std::fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let backup = scratch.dir.join("backup.key");
    std::fs::hard_link(&files.old, &backup).unwrap();
    assert_eq!(
      files.rotate(&key(1), &key(2)).unwrap(),
      Some(kid(&key(0)))
    );
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    assert_eq!(scratch.id(&backup), Some(kid(&key(0))));
  }

  /// Without a `.old` before the rotation, a failed commit leaves none.
  #[test]
  fn failed_commit_without_old_leaves_none() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    let err = format!(
      "{:#}",
      files
        .rotate_with(&key(1), &key(2), |_| Err(anyhow!("injected")))
        .unwrap_err()
    );
    assert!(err.contains("abandoned"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert!(!files.old.exists());
    assert!(!files.next.exists());
    assert_eq!(
      scratch.names(),
      BTreeSet::from([String::from("encryption.key")])
    );
  }

  /// The rename reports an error but happened (a retried NFS rename):
  /// the rotation goes ahead with K1 kept at `.old`, rather than K0
  /// put back while values are under K1 (the bug: K1 in no file).
  #[test]
  fn commit_reported_failed_but_done_goes_ahead() {
    let (k0, k1, k2) = (kid(&key(0)), kid(&key(1)), kid(&key(2)));
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let replaced = files
      .rotate_with(&key(1), &key(2), |files| {
        files.commit()?;
        Err(anyhow!("injected: the rename reported an error"))
      })
      .unwrap();
    assert_eq!(replaced, Some(k0));
    assert_eq!(scratch.id(&files.current), Some(k2));
    assert_eq!(scratch.id(&files.old), Some(k1));
    assert!(!files.next.exists());
  }

  /// The same, with no `.old` before: K1 stays at `.old`.
  #[test]
  fn commit_reported_failed_but_done_without_old() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    let replaced = files
      .rotate_with(&key(1), &key(2), |files| {
        files.commit()?;
        Err(anyhow!("injected"))
      })
      .unwrap();
    assert_eq!(replaced, None);
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
  }

  /// A copying rename (some FUSE) which reported an error, leaving
  /// `.next` behind: dropped (it equals the key file), rotation goes
  /// ahead.
  #[test]
  fn copying_commit_reported_failed_goes_ahead() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    files
      .rotate_with(&key(1), &key(2), |files| {
        std::fs::copy(&files.next, &files.current)?;
        Err(anyhow!("injected"))
      })
      .unwrap();
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(1))));
    assert!(!files.next.exists());
  }

  /// `.next` can't be removed after a failed commit: the next startup
  /// may complete the rotation, so `.old` keeps K1 (K0 not restored).
  #[test]
  fn failed_commit_keeps_current_at_old_while_next_remains() {
    let k1 = kid(&key(1));
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let err = format!(
      "{:#}",
      files
        .rotate_with(&key(1), &key(2), |files| {
          std::fs::remove_file(&files.next)?;
          std::fs::create_dir_all(files.next.join("blocker"))?;
          Err(anyhow!("injected"))
        })
        .unwrap_err()
    );
    assert!(err.contains("could not be removed"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(k1));
    assert_eq!(scratch.id(&files.old), Some(k1));
  }

  /// The key file can't be read after a failed commit: nothing is
  /// undone, `.old` keeps K1.
  #[test]
  fn unknown_key_file_after_failed_commit_keeps_current_at_old() {
    let k1 = kid(&key(1));
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let err = format!(
      "{:#}",
      files
        .rotate_with(&key(1), &key(2), |files| {
          std::fs::remove_file(&files.current)?;
          std::fs::create_dir_all(files.current.join("blocker"))?;
          Err(anyhow!("injected"))
        })
        .unwrap_err()
    );
    assert!(err.contains("Check the key files"), "{err}");
    assert!(err.contains("holds"), "{err}");
    assert_eq!(scratch.id(&files.old), Some(k1));
    assert!(!files.next.exists());
  }

  /// Then restart: whatever each failure left, K1 (values' key) is on
  /// disk, and startup succeeds without losing it.
  #[test]
  fn every_failure_keeps_current_on_disk_through_restart() {
    type Commit = fn(&KeyFiles) -> anyhow::Result<()>;
    let commits: [Commit; 4] = [
      |_| Err(anyhow!("before")),
      |files| {
        files.commit()?;
        Err(anyhow!("after"))
      },
      |files| {
        std::fs::copy(&files.next, &files.current)?;
        Err(anyhow!("copy"))
      },
      |files| {
        std::fs::remove_file(&files.next)?;
        std::fs::create_dir_all(files.next.join("blocker"))?;
        Err(anyhow!("stuck next"))
      },
    ];
    let k1 = kid(&key(1));
    for (i, commit) in commits.into_iter().enumerate() {
      for old in [None, Some(0u8), Some(1u8)] {
        let scratch = Scratch::new();
        let files = &scratch.files;
        scratch.write(&files.current, 1);
        if let Some(old) = old {
          scratch.write(&files.old, old);
        }
        let res = files.rotate_with(&key(1), &key(2), commit);
        let current = scratch.id(&files.current);
        let on_old = files.load_old().map(|k| kid(&k));
        // Committed iff Ok: memory swaps to K2 only then.
        match &res {
          Ok(_) => {
            assert_eq!(current, Some(kid(&key(2))), "{i} {old:?}")
          }
          Err(_) => assert_eq!(current, Some(k1), "{i} {old:?}"),
        }
        assert!(
          current == Some(k1) || on_old == Some(k1),
          "{i} {old:?}: K1 in no file"
        );
      }
    }
  }

  /// Writing `.old` reported an error but replaced it (a directory sync
  /// failing after the rename): K0 is put back, not silently lost.
  #[test]
  fn old_write_reported_failed_but_done_is_restored() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.next, 2);
    scratch.write(&files.old, 1);
    let err = format!(
      "{:#}",
      files
        .settle_failed_rotation(
          anyhow!("injected"),
          &key(1),
          &key(2),
          Some(&key(0)),
          true,
        )
        .unwrap_err()
    );
    assert!(err.contains("again"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(1))));
    assert_eq!(scratch.id(&files.old), Some(kid(&key(0))));
    assert!(!files.next.exists());
  }

  /// The rename reports an error but happened, and the key file
  /// still reads back as K1 (a stale view, eg. FUSE keeping the old
  /// entry after a failed rename, or NFS caching). `.next` is gone
  /// though the rotation didn't remove it, so K0 is not put back:
  /// `.old` keeps K1, which is on disk once the view catches up.
  #[test]
  fn commit_done_unseen_keeps_current_at_old() {
    let (k0, k1, k2) = (kid(&key(0)), kid(&key(1)), kid(&key(2)));
    for old in [None, Some(0u8)] {
      let scratch = Scratch::new();
      let files = &scratch.files;
      scratch.write(&files.current, 1);
      if let Some(old) = old {
        scratch.write(&files.old, old);
      }
      // Where the renamed file is, while the key file's entry
      // still shows K1.
      let renamed = scratch.dir.join("renamed");
      let err = format!(
        "{:#}",
        files
          .rotate_with(&key(1), &key(2), |files| {
            std::fs::rename(&files.next, &renamed)?;
            Err(anyhow!("injected"))
          })
          .unwrap_err()
      );
      assert!(err.contains("Check the key files"), "{err}");
      assert!(err.contains("may have been renamed"), "{err}");
      assert_eq!(
        err.contains(&format!("(id {k0}) was replaced")),
        old.is_some(),
        "{err}"
      );
      assert_eq!(scratch.id(&files.old), Some(k1), "{old:?}");
      // The view catches up: K2 current, K1 still at `.old`.
      std::fs::rename(&renamed, &files.current).unwrap();
      assert_eq!(scratch.id(&files.current), Some(k2), "{old:?}");
      assert_eq!(scratch.id(&files.old), Some(k1), "{old:?}");
    }
  }

  /// Writing `.next` reported an error (after the file was in place),
  /// and `.next` can't be removed: `.old` keeps K1 as the error says,
  /// and the error names K0 as replaced.
  #[test]
  fn unremovable_next_after_failed_write_keeps_current_at_old() {
    let (k0, k1) = (kid(&key(0)), kid(&key(1)));
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    std::fs::create_dir_all(files.next.join("blocker")).unwrap();
    let err = format!(
      "{:#}",
      files
        .settle_failed_rotation(
          anyhow!("injected"),
          &key(1),
          &key(2),
          Some(&key(0)),
          false,
        )
        .unwrap_err()
    );
    assert!(err.contains("could not be removed"), "{err}");
    assert!(err.contains(&format!("(id {k1})")), "{err}");
    assert!(
      err.contains(&format!("(id {k0}) was replaced")),
      "{err}"
    );
    assert_eq!(scratch.id(&files.current), Some(k1));
    assert_eq!(scratch.id(&files.old), Some(k1));
  }

  /// Two Core processes sharing the key files, both on K1, rotate
  /// one after the other: the second is refused, as the key file
  /// no longer holds the key it uses, rather than replacing the
  /// first one's new key (which values may already be under).
  #[test]
  fn rotation_is_refused_when_the_key_file_changed() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    let k1 = kid(&key(1));
    files.rotate_from(k1, &key(2)).unwrap();
    let err = files.rotate_from(k1, &key(3)).unwrap_err().to_string();
    assert!(err.contains(&kid(&key(2)).to_string()), "{err}");
    assert!(err.contains("Restart Core"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
    assert_eq!(scratch.id(&files.old), Some(k1));
    assert!(!files.next.exists());
  }

  /// A symlinked key file is refused untouched: the rotation would
  /// replace the link, leaving its target with the previous key.
  #[test]
  fn rotation_is_refused_for_a_symlinked_key_file() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    let target = scratch.dir.join("real.key");
    scratch.write(&target, 1);
    std::os::unix::fs::symlink(&target, &files.current).unwrap();
    let k1 = kid(&key(1));
    let err =
      format!("{:#}", files.rotate_from(k1, &key(2)).unwrap_err());
    assert!(err.contains("is a symlink"), "{err}");
    let real = std::fs::canonicalize(&target).unwrap();
    assert!(
      err.contains(&format!("'file:{}'", real.display())),
      "{err}"
    );
    assert!(
      std::fs::symlink_metadata(&files.current)
        .unwrap()
        .file_type()
        .is_symlink()
    );
    assert_eq!(scratch.id(&target), Some(k1));
    assert!(!files.next.exists());
    assert!(!files.old.exists());
  }

  /// O-K-16: a key file under /run/secrets/ (here a directory in its
  /// place) is refused, also through a symlink: it may be a copy of a
  /// secret, which the next start of the container writes again with
  /// the previous key, and the values the rotation sealed under the
  /// new key could no longer be opened. The error says what to do.
  #[test]
  fn rotation_is_refused_for_a_key_file_among_the_secrets() {
    let scratch = Scratch::new();
    // Resolved: the temporary directory may be behind a symlink.
    let root = std::fs::canonicalize(&scratch.dir).unwrap();
    let secrets = root.join("secrets");
    let beside = root.join("secrets2");
    for dir in [&secrets, &beside] {
      std::fs::create_dir(dir).unwrap();
      scratch.write(&dir.join("encryption.key"), 1);
    }
    let in_secrets = KeyFiles::new(secrets.join("encryption.key"));
    let e = format!(
      "{:#}",
      in_secrets.check_outside(&secrets).unwrap_err()
    );
    assert!(
      e.contains(&format!(
        "{:?} is under {}/, where Docker puts secrets",
        in_secrets.current,
        secrets.display()
      )),
      "{e}"
    );
    assert!(e.contains("'last_encryption_key'"), "{e}");
    // Through a symlinked directory: the resolved path is named too.
    let link = root.join("link");
    std::os::unix::fs::symlink(&secrets, &link).unwrap();
    let linked = KeyFiles::new(link.join("encryption.key"));
    let e =
      format!("{:#}", linked.check_outside(&secrets).unwrap_err());
    assert!(
      e.contains(&format!(
        "{:?} ({:?}) is under",
        linked.current, in_secrets.current
      )),
      "{e}"
    );
    // Beside it, and the scratch key file: not refused.
    KeyFiles::new(beside.join("encryption.key"))
      .check_outside(&secrets)
      .unwrap();
    scratch.files.check_outside(&secrets).unwrap();
  }

  /// O-K-16: the encryption key file under the real /run/secrets/ is
  /// refused before the rotation's sweep (the check it runs first),
  /// and by its file steps, writing nothing: modes 0600 and 0444, as
  /// root, which writes each. Before, the rotation went through. In
  /// /run/ and /run/secrets2/, the same key file rotates. Runs
  /// [encryption_key_under_run_secrets_in_namespace] in a user and
  /// mount namespace with a tmpfs over /run.
  #[test]
  fn rotation_is_refused_for_a_key_file_under_run_secrets() {
    crate::helpers::docker_secrets::tests::run_in_namespace(
      "encryption::tests::encryption_key_under_run_secrets_in_namespace",
    );
  }

  #[test]
  #[ignore = "run in a mount namespace by rotation_is_refused_for_a_key_file_under_run_secrets"]
  fn encryption_key_under_run_secrets_in_namespace() {
    let Some(_dir) =
      crate::helpers::docker_secrets::tests::tmpfs_over_run()
    else {
      return;
    };
    let scratch = Scratch::new();
    let k1 = kid(&key(1));
    let files =
      KeyFiles::new(PathBuf::from("/run/secrets/encryption.key"));
    for file_mode in [0o600, 0o444] {
      scratch.write(&files.current, 1);
      set_mode(&files.current, file_mode);
      let listing = || {
        let mut names = std::fs::read_dir(DOCKER_SECRETS)
          .unwrap()
          .map(|entry| entry.unwrap().file_name())
          .collect::<Vec<_>>();
        names.sort();
        names
      };
      let before = listing();
      let e = format!("{:#}", files.check_replaceable().unwrap_err());
      assert!(
        e.contains(
          "\"/run/secrets/encryption.key\" is under /run/secrets/"
        ),
        "{e}"
      );
      assert_eq!(listing(), before);
      let e =
        format!("{:#}", files.rotate_from(k1, &key(2)).unwrap_err());
      assert!(e.contains("is under /run/secrets/"), "{e}");
      assert_eq!(scratch.id(&files.current), Some(k1));
      assert_eq!(mode(&files.current), file_mode);
      assert!(!files.next.exists());
      assert!(!files.old.exists());
      std::fs::remove_file(&files.current).unwrap();
    }
    for path in
      ["/run/encryption.key", "/run/secrets2/encryption.key"]
    {
      let files = KeyFiles::new(PathBuf::from(path));
      std::fs::create_dir_all(parent_dir(&files.current)).unwrap();
      scratch.write(&files.current, 1);
      files.check_replaceable().unwrap();
      files.rotate_from(k1, &key(2)).unwrap();
      assert_eq!(scratch.id(&files.current), Some(kid(&key(2))));
      assert_eq!(scratch.id(&files.old), Some(k1));
    }
  }

  /// While another process holds the key files lock, a rotation is
  /// refused untouched. So is one with a leftover `.next`.
  #[test]
  fn rotation_is_refused_while_locked_or_interrupted() {
    let scratch = Scratch::new();
    let files = &scratch.files;
    scratch.write(&files.current, 1);
    scratch.write(&files.old, 0);
    let k1 = kid(&key(1));
    {
      // A separate open file: conflicts like another process.
      let _held = files.try_lock().unwrap().unwrap();
      assert!(files.try_lock().unwrap().is_none());
      let err =
        files.rotate_from(k1, &key(2)).unwrap_err().to_string();
      assert!(err.contains("locked"), "{err}");
      assert_eq!(scratch.id(&files.current), Some(k1));
      assert_eq!(scratch.id(&files.old), Some(kid(&key(0))));
      assert!(!files.next.exists());
    }
    scratch.write(&files.next, 2);
    let err = files.rotate_from(k1, &key(3)).unwrap_err().to_string();
    assert!(err.contains("interrupted"), "{err}");
    assert_eq!(scratch.id(&files.current), Some(k1));
    assert_eq!(scratch.id(&files.next), Some(kid(&key(2))));
    // Released: the next rotation can lock.
    assert!(files.try_lock().unwrap().is_some());
  }

  #[test]
  fn remaining_values_by_where_their_key_is_kept() {
    use database::encryption::FieldCensus;
    let (k0, k1, k2, k3) =
      (kid(&key(0)), kid(&key(1)), kid(&key(2)), kid(&key(3)));
    let census = Census {
      by_field: vec![FieldCensus {
        field: VARIABLE_VALUE,
        plaintext: 4,
        by_kid: [(k0, 1), (k1, 2), (k2, 5), (k3, 3)].into(),
        malformed: Vec::new(),
      }],
    };
    // Rotated K1 -> K2, K3 configured as 'last_encryption_key',
    // K0 only in memory.
    let remaining = remaining_values(&census, k2, k1, Some(k3));
    let kept = remaining
      .iter()
      .map(|r| (r.kid, (r.count, r.kept_at)))
      .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
      kept,
      [
        (k0, (1, KeptAt::Nowhere)),
        (k1, (2, KeptAt::OldKeyFile)),
        (k3, (3, KeptAt::LastEncryptionKey)),
      ]
      .into()
    );
    assert!(
      remaining
        .iter()
        .all(|r| r.by_field.starts_with("Variable.value: "))
    );
    let only_new = Census {
      by_field: vec![FieldCensus {
        field: VARIABLE_VALUE,
        plaintext: 0,
        by_kid: [(k2, 5)].into(),
        malformed: Vec::new(),
      }],
    };
    assert!(remaining_values(&only_new, k2, k1, None).is_empty());
  }

  /// A value in the encrypted form sent to be stored is a bad
  /// request (`400`, not a hidden `500`), naming the field, without
  /// echoing the value. [seal_any] seals it.
  #[test]
  fn sealing_an_encrypted_looking_value_is_a_bad_request() {
    use crate::helpers::status::marked_status;
    init_test_keys();
    let value = "enc:v1:0123456789abcdef:AA:AA:AA:AA";
    let e = seal(value, STACK_ENVIRONMENT, "id").unwrap_err();
    let message = format!("{e:#}");
    assert!(
      message.contains("Stack.config.environment"),
      "{message}"
    );
    assert!(message.contains("already encrypted value"), "{message}");
    assert!(!message.contains("0123456789abcdef"), "{message}");
    assert_eq!(
      marked_status(e.context("Failed to update Stack").into())
        .status,
      mogh_error::StatusCode::BAD_REQUEST
    );
    let sealed = seal_any(value, STACK_ENVIRONMENT, "id").unwrap();
    assert_eq!(
      open(&sealed, STACK_ENVIRONMENT, "id").unwrap().as_str(),
      value
    );
    assert!(sealed_for(&sealed, STACK_ENVIRONMENT, "id"));
    assert!(!sealed_for(&sealed, STACK_ENVIRONMENT, "other"));
    assert!(!sealed_for(value, STACK_ENVIRONMENT, "id"));
  }

  #[test]
  fn rotated_keys_open_everything_known_before() {
    let aad = "komodo:Variable.value:A";
    let under_0 = EncryptionKeys::new(key(0), Vec::new())
      .seal("zero", aad)
      .unwrap();
    let before = EncryptionKeys::new(key(1), vec![key(0)]);
    let under_1 = before.seal("one", aad).unwrap();
    let after = before.rotated_to(key(2));
    assert_eq!(after.current_id(), kid(&key(2)));
    assert_eq!(after.previous_ids(), [kid(&key(1)), kid(&key(0))]);
    assert_eq!(after.open(&under_0, aad).unwrap().as_str(), "zero");
    assert_eq!(after.open(&under_1, aad).unwrap().as_str(), "one");
    let under_2 = after.seal("two", aad).unwrap();
    assert!(before.open(&under_2, aad).is_err());
    assert_eq!(after.open(&under_2, aad).unwrap().as_str(), "two");
  }
}
