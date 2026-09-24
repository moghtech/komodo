//! At-rest encryption of the secrets Komodo stores on the database,
//! under the single configured `encryption_key`.
//!
//! Values are encrypted where they are written, and stay encrypted
//! in memory until code which needs the plaintext opens them.
//! Every encrypted value carries the id of its key, so on startup
//! ([init]) Core knows which key each value needs:
//!
//! - Plaintext values (stored before encryption, or written
//!   directly to the database) are encrypted.
//! - Values under `last_encryption_key` are rotated to `encryption_key`.
//! - Values under any other key stop Core from starting,
//!   rather than leaving secrets it can't read.

use std::{collections::BTreeSet, path::Path, sync::OnceLock};

use anyhow::{Context as _, anyhow};
use database::encryption::{
  Census, EncryptionKeys, FieldId, KeyId, SealedField, census,
  decode_key, encode_key, full_registry, key_id, sweep,
};
use mogh_encryption::Key;
use zeroize::Zeroizing;

pub use database::encryption::fields::*;

use crate::{config::core_config, state::db_client};

static KEYS: OnceLock<EncryptionKeys> = OnceLock::new();

pub fn keys() -> &'static EncryptionKeys {
  KEYS.get().unwrap_or_else(|| {
    error!(
      "FATAL: Encryption keys accessed before initialization | Ensure encryption::init() has been called before using encryption"
    );
    std::process::exit(1)
  })
}

/// Initializes the keys with a fixed test key, for unit
/// tests of code which seals / opens values.
#[cfg(test)]
pub fn init_test_keys() {
  KEYS.get_or_init(|| {
    EncryptionKeys::new(Key::from_bytes(&mut [7u8; 32]), None)
  });
}

/// Encrypts the value of the field on the document with `doc_key`.
/// Empty values stay empty.
pub fn seal(
  plaintext: &str,
  field: FieldId,
  doc_key: &str,
) -> anyhow::Result<String> {
  keys()
    .seal(plaintext, &field.aad(doc_key))
    .with_context(|| {
      format!("Failed to encrypt {}.{}", field.entity, field.path)
    })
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
/// variables, accounts, login providers, and the resource
/// config secrets.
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
  let census = census(db, &fields)
    .await
    .context("Failed to scan the database for encrypted values")?;
  let sealed = census.sealed_kids();

  let config = core_config();
  let last = config
    .last_encryption_key
    .as_deref()
    .filter(|spec| !spec.trim().is_empty())
    .and_then(|spec| match load_key(spec) {
      Ok(key) => Some(key),
      Err(e) => {
        warn!("Ignoring 'last_encryption_key' | {e:#}");
        None
      }
    });
  let last_id = last.as_ref().map(key_id);
  let current =
    load_current_key(&config.encryption_key, &census, last_id)?;
  let current_id = key_id(&current);

  let unknown = sealed
    .iter()
    .filter(|kid| **kid != current_id && Some(**kid) != last_id)
    .collect::<Vec<_>>();
  if !unknown.is_empty() {
    let unknown = unknown
      .into_iter()
      .map(|kid| format!("{kid} ({})", census.describe(*kid)))
      .collect::<Vec<_>>()
      .join(", ");
    return Err(anyhow!(
      "The database holds values encrypted with unknown key id(s): {unknown}. \
      The configured 'encryption_key' has id {current_id}, 'last_encryption_key' {}. \
      Configure the matching key as 'encryption_key' or 'last_encryption_key'. \
      Use 'km encryption-key id <key>' to see the id of a key.",
      last_id
        .map(|id| format!("has id {id}"))
        .unwrap_or_else(|| String::from("is not set"))
    ));
  }

  info!("Encryption key id: {current_id}");
  let keys = EncryptionKeys::new(current, last);
  let keys = KEYS.get_or_init(|| keys);

  let report = sweep(db, &fields, keys).await.context(
    "Failed to bring encrypted values under the encryption key",
  )?;
  report.log_summary();

  if let Some(last_id) = keys.last_id() {
    if report.conflicts_total() > 0 {
      warn!(
        "Some values changed during the rotation, keep 'last_encryption_key' configured to retry on the next startup."
      );
    } else {
      info!(
        "No values remain encrypted with 'last_encryption_key' (id {last_id}), it can be removed from the config."
      );
    }
  }

  Ok(())
}

/// A key given as `file:/path/to/key`, or the key itself.
fn load_key(spec: &str) -> anyhow::Result<Key> {
  match spec.strip_prefix("file:") {
    Some(path) => read_key_file(Path::new(path.trim())),
    None => decode_key(spec),
  }
}

fn read_key_file(path: &Path) -> anyhow::Result<Key> {
  let contents = Zeroizing::new(
    std::fs::read_to_string(path)
      .with_context(|| format!("Failed to read key file {path:?}"))?,
  );
  decode_key(&contents)
    .with_context(|| format!("Invalid key in key file {path:?}"))
}

#[derive(Debug, PartialEq, Eq)]
enum CurrentKeyPlan {
  Load,
  Generate,
  Refuse,
}

/// A missing key file is only generated when nothing on the
/// database needs a key other than the last one. Otherwise the key
/// was lost (or the path is wrong), and a new one would leave those
/// values unreadable for good.
fn plan_current_key(
  file_exists: bool,
  sealed: &BTreeSet<KeyId>,
  last: Option<KeyId>,
) -> CurrentKeyPlan {
  if file_exists {
    CurrentKeyPlan::Load
  } else if sealed.iter().all(|kid| Some(*kid) == last) {
    CurrentKeyPlan::Generate
  } else {
    CurrentKeyPlan::Refuse
  }
}

fn load_current_key(
  spec: &str,
  census: &Census,
  last: Option<KeyId>,
) -> anyhow::Result<Key> {
  let spec = spec.trim();
  if spec.is_empty() {
    return Err(anyhow!("'encryption_key' must not be empty"));
  }
  let Some(path) = spec.strip_prefix("file:") else {
    return decode_key(spec).context("Invalid 'encryption_key'");
  };
  let path = Path::new(path.trim());
  let sealed = census.sealed_kids();
  match plan_current_key(path.exists(), &sealed, last) {
    CurrentKeyPlan::Load => read_key_file(path),
    CurrentKeyPlan::Generate => {
      let key = Key::try_generate()
        .context("Failed to generate encryption key")?;
      mogh_secret_file::write(path, encode_key(&key).as_bytes())
        .with_context(|| {
          format!("Failed to write encryption key to {path:?}")
        })?;
      warn!(
        "Generated a new encryption key at {path:?} (id {}). \
        Back it up separately from the database backups: \
        the encrypted values can't be recovered without it.",
        key_id(&key)
      );
      Ok(key)
    }
    CurrentKeyPlan::Refuse => {
      let held = sealed
        .iter()
        .map(|kid| format!("{kid} ({})", census.describe(*kid)))
        .collect::<Vec<_>>()
        .join(", ");
      Err(anyhow!(
        "The 'encryption_key' file {path:?} does not exist, but the database \
        holds values encrypted with key id(s): {held}. \
        Refusing to generate a new key, which couldn't decrypt them. \
        Restore the key file, or configure the key as 'encryption_key'."
      ))
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn kid(key: &Key) -> KeyId {
    key_id(key)
  }

  #[test]
  fn current_key_is_only_generated_when_nothing_needs_another() {
    let a = Key::generate();
    let b = Key::generate();
    let none = BTreeSet::new();
    let under_a = BTreeSet::from([kid(&a)]);

    assert_eq!(
      plan_current_key(true, &under_a, None),
      CurrentKeyPlan::Load
    );
    // Fresh install.
    assert_eq!(
      plan_current_key(false, &none, None),
      CurrentKeyPlan::Generate
    );
    // Rotation: the old key file was moved to 'last_encryption_key'.
    assert_eq!(
      plan_current_key(false, &under_a, Some(kid(&a))),
      CurrentKeyPlan::Generate
    );
    // Lost key file.
    assert_eq!(
      plan_current_key(false, &under_a, None),
      CurrentKeyPlan::Refuse
    );
    assert_eq!(
      plan_current_key(false, &under_a, Some(kid(&b))),
      CurrentKeyPlan::Refuse
    );
  }
}
