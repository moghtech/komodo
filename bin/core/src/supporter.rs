//! The Mogh supporter key (`mogh_supporter`), whose api is served
//! with [KomodoAuthImpl]. The key is long, so it
//! is no config setting: a super admin sets it in the UI
//! (`SetSupporterKey`), and it is kept in the `SupporterKey`
//! collection (one document), encrypted like the other secrets
//! ([SUPPORTER_KEY]) under Komodo's encryption key.
//!
//! The branding of an organization's key (`SetSupporterBranding`:
//! its icon, the icon's size, and whether it takes the place of the
//! KOMODO home button) is kept next to it in the `SupporterBranding`
//! collection (one document). Nothing in it is secret, every user's
//! browser reads it, so it is not encrypted, and it outlives the
//! key: the UI shows it only for a key it verified.

use anyhow::Context as _;
use database::{
  bson::{doc, oid::ObjectId},
  mungos::mongodb::Collection,
};
use komodo_client::entities::komodo_timestamp;
use mogh_auth_server::DynFuture;
use mogh_supporter::{
  SupporterBranding, Zeroizing, server::SupporterImpl,
};
use serde::{Deserialize, Serialize};

use crate::{
  auth::KomodoAuthImpl,
  encryption::{self, SUPPORTER_KEY},
  state::db_client,
};

/// The one document of the `SupporterKey` collection.
#[derive(Serialize, Deserialize)]
struct SupporterKeyRecord {
  #[serde(rename = "_id")]
  id: ObjectId,
  /// The key, encrypted under [SUPPORTER_KEY] with the hex of the
  /// id as the document key.
  key: String,
  updated_at: i64,
}

fn collection() -> Collection<SupporterKeyRecord> {
  db_client().db.collection("SupporterKey")
}

async fn find_record() -> anyhow::Result<Option<SupporterKeyRecord>> {
  collection()
    .find_one(doc! {})
    .await
    .context("Failed to query the stored supporter key")
}

/// The id of the one document of the `SupporterBranding`
/// collection.
const BRANDING_ID: &str = "branding";

/// The one document of the `SupporterBranding` collection.
#[derive(Serialize, Deserialize)]
struct SupporterBrandingRecord {
  #[serde(rename = "_id")]
  id: String,
  /// The branding as json: an uploaded icon is in it as a `data:`
  /// url, up to about 350 KB.
  branding: String,
  updated_at: i64,
}

fn branding_collection() -> Collection<SupporterBrandingRecord> {
  db_client().db.collection("SupporterBranding")
}

/// The root public keys of mogh.tech which sign Komodo's supporter
/// keys: Komodo's own, hardcoded. Core verifies the key in use
/// under them, and serves it to the UI only when it verifies (an
/// admin is told why it does not). The UI verifies what it is
/// served again, with the same keys hardcoded in
/// `ui/src/lib/supporter.ts`: change both together, a test below
/// compares them.
///
/// An entry is the Ed25519 public key as base64 SPKI DER, given by
/// Mogh. Its id is derived from it, and logged at startup: compare
/// it with the id Mogh published. Rotation adds an entry, and the
/// old one is removed a few releases later.
///
/// An entry can also carry the root's ML-DSA-65 public key, behind a
/// `.`: only keys which carry both signatures then verify under it.
/// Without it, an Ed25519 signature is all a key needs, and a quantum
/// computer can make one.
const SUPPORTER_ROOT_KEYS: &[&str] = &[
  "MCowBQYDK2VwAyEACmDni0R+FXPhdd3G2tU6hFPLZRXYgaQRekvch/+4DxI=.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",
];

impl SupporterImpl for KomodoAuthImpl {
  fn supporter_app(&self) -> &'static str {
    "komodo"
  }

  // No `supporter_config_key`: the key is set in the UI alone.

  fn supporter_root_keys(&self) -> &'static [&'static str] {
    SUPPORTER_ROOT_KEYS
  }

  fn load_stored_supporter_key(
    &self,
  ) -> DynFuture<mogh_error::Result<Option<Zeroizing<String>>>> {
    Box::pin(async {
      let Some(record) = find_record().await? else {
        return Ok(None);
      };
      let key = encryption::open(
        &record.key,
        SUPPORTER_KEY,
        &record.id.to_hex(),
      )
      .context("Failed to decrypt the stored supporter key")?;
      Ok(Some(key))
    })
  }

  fn store_supporter_key(
    &self,
    key: Option<Zeroizing<String>>,
  ) -> DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let collection = collection();
      let Some(key) = key else {
        collection
          .delete_many(doc! {})
          .await
          .context("Failed to remove the stored supporter key")?;
        return Ok(());
      };
      // One document, which keeps its id: the document key the
      // value is encrypted with.
      let id = match find_record().await? {
        Some(record) => record.id,
        None => ObjectId::new(),
      };
      let record = SupporterKeyRecord {
        id,
        key: encryption::seal(&key, SUPPORTER_KEY, &id.to_hex())?,
        updated_at: komodo_timestamp(),
      };
      collection
        .replace_one(doc! { "_id": id }, record)
        .upsert(true)
        .await
        .context("Failed to store the supporter key")?;
      Ok(())
    })
  }

  fn load_supporter_branding(
    &self,
  ) -> DynFuture<mogh_error::Result<Option<SupporterBranding>>> {
    Box::pin(async {
      let Some(record) = branding_collection()
        .find_one(doc! { "_id": BRANDING_ID })
        .await
        .context("Failed to query the supporter branding")?
      else {
        return Ok(None);
      };
      // A branding which does not read is no reason to stop Core:
      // it only changes how a badge looks.
      match serde_json::from_str(&record.branding) {
        Ok(branding) => Ok(Some(branding)),
        Err(e) => {
          warn!("Ignoring the stored supporter branding | {e}");
          Ok(None)
        }
      }
    })
  }

  fn store_supporter_branding(
    &self,
    branding: SupporterBranding,
  ) -> DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let record = SupporterBrandingRecord {
        id: BRANDING_ID.to_string(),
        branding: serde_json::to_string(&branding)
          .context("Failed to serialize the supporter branding")?,
        updated_at: komodo_timestamp(),
      };
      branding_collection()
        .replace_one(doc! { "_id": BRANDING_ID }, record)
        .upsert(true)
        .await
        .context("Failed to store the supporter branding")?;
      Ok(())
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_root_keys_are_valid() {
    // Every entry is a key, listed once, and none is the public test
    // root of the fixture. A refused list fails with the reason (the
    // error's message), where `unwrap` shows its Debug form.
    mogh_supporter::check_root_keys(SUPPORTER_ROOT_KEYS)
      .unwrap_or_else(|e| panic!("{e}"));
  }

  /// The entries of `SUPPORTER_ROOT_KEYS` in the UI's source.
  fn ui_root_keys(ts: &str) -> Vec<String> {
    let declaration = ts
      .find("export const SUPPORTER_ROOT_KEYS")
      .expect("The UI declares no SUPPORTER_ROOT_KEYS");
    let rest = &ts[declaration..];
    let open =
      rest.find('[').expect("No `[` after SUPPORTER_ROOT_KEYS");
    let close =
      rest.find(']').expect("No `]` after SUPPORTER_ROOT_KEYS");
    rest[open + 1..close]
      .lines()
      .filter(|line| {
        let line = line.trim_start();
        !(line.starts_with("//")
          || line.starts_with("/*")
          || line.starts_with('*'))
      })
      .collect::<String>()
      .split(',')
      .map(|entry| entry.trim().trim_matches(['"', '\'', '`']))
      .filter(|entry| !entry.is_empty())
      .map(String::from)
      .collect()
  }

  /// The UI verifies what Core serves again: it has to trust the
  /// same root keys.
  #[test]
  fn the_ui_trusts_the_same_root_keys() {
    let path = concat!(
      env!("CARGO_MANIFEST_DIR"),
      "/../../ui/src/lib/supporter.ts"
    );
    let ts = std::fs::read_to_string(path)
      .unwrap_or_else(|e| panic!("Failed to read {path} | {e}"));
    assert_eq!(
      ui_root_keys(&ts),
      SUPPORTER_ROOT_KEYS,
      "ui/src/lib/supporter.ts and Core list different root keys"
    );
  }

  #[test]
  fn the_ui_root_keys_are_read_as_written() {
    let ts = r#"
/** The public keys, `"<public key>"`. */
export const SUPPORTER_ROOT_KEYS: RootKeys = Object.freeze([
  // Since 2026.
  "MCowBQYDK2VwAyEAaa//bb+cc=",
  "MCowBQYDK2VwAyEAdd==",
]);
"#;
    assert_eq!(
      ui_root_keys(ts),
      ["MCowBQYDK2VwAyEAaa//bb+cc=", "MCowBQYDK2VwAyEAdd=="]
    );
    assert!(
      ui_root_keys(
        "export const SUPPORTER_ROOT_KEYS: RootKeys = Object.freeze([]);"
      )
      .is_empty()
    );
  }
}
