//! Users' signing keys (mogh_auth's `CreateSigningKey`): key pairs
//! whose private key signs each request, recognized by the public
//! key Core stores (the `SigningKey` collection). The auth server
//! finds them by their public key ([KomodoAuthImpl]'s
//! `find_signing_key`), checks their expiry (its `verify_signing_key`)
//! and, like an api key's, the key's source ip whitelist, then Core
//! loads the user.
//!
//! [KomodoAuthImpl]: super::KomodoAuthImpl

use anyhow::Context as _;
use database::bson::doc;
use komodo_client::entities::{
  komodo_timestamp, signing_key::SigningKey,
};
use mogh_auth_client::api::manage::CreateApiKey;
use mogh_auth_server::api_key::StoredSigningKey;

use crate::{
  auth::api_key::{expiry_description, whitelist_description},
  helpers::status::conflict_on_duplicate,
  state::db_client,
};

/// Stores a new signing key of the user, as the auth server's
/// `CreateSigningKey` validated it (the name and whitelist, and the
/// public key normalized to base64 spki der).
pub async fn create_signing_key(
  user_id: String,
  CreateApiKey {
    name,
    expires,
    cidr_whitelist,
  }: CreateApiKey,
  public_key: String,
) -> anyhow::Result<SigningKey> {
  let created_at = komodo_timestamp();
  let signing_key = SigningKey {
    public_key,
    user_id,
    name,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires: expires as i64,
    cidr_whitelist,
  };
  insert_signing_key(&signing_key).await?;
  info!(
    "Created signing key '{}' ({}) for user {}: {}, {}",
    signing_key.name,
    signing_key.public_key,
    signing_key.user_id,
    expiry_description(signing_key.expires),
    whitelist_description(&signing_key.cidr_whitelist),
  );
  Ok(signing_key)
}

/// Inserts the key. Requests are recognized by the public key
/// alone, so one stored already (for any user) is refused with a
/// `409`: the unique index on it keeps two creates racing each other
/// from storing it twice.
pub async fn insert_signing_key(
  signing_key: &SigningKey,
) -> anyhow::Result<()> {
  db_client()
    .signing_keys
    .insert_one(signing_key)
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        String::from("This public key is already in use")
      })
    })
    .context("Failed to create signing key on database")?;
  Ok(())
}

/// Find the signing key by public key (base64 spki der, as a
/// signed request names its signer), or None if it does not exist.
pub async fn find_signing_key(
  public_key: &str,
) -> anyhow::Result<Option<SigningKey>> {
  db_client()
    .signing_keys
    .find_one(doc! { "public_key": public_key })
    .await
    .context("Failed to query database for signing key")
}

/// Whether the signing key still authenticates: enabled, and not
/// expired by the auth server's rule (`expires` unix ms, `0` never,
/// a negative one long expired), for a connection opened with it
/// ([super::check_credential]).
pub fn usable(signing_key: &SigningKey) -> bool {
  let expires = stored_signing_key(signing_key.clone()).expires;
  signing_key.enabled
    && (expires == 0 || expires > komodo_timestamp() as u64)
}

/// The signing key as the auth server authenticates it. `expires`
/// is unix ms, `0` for never: a negative one (never written by
/// `CreateSigningKey`) counts as long expired, never as `0`.
pub fn stored_signing_key(
  signing_key: SigningKey,
) -> StoredSigningKey {
  StoredSigningKey {
    user_id: signing_key.user_id,
    expires: u64::try_from(signing_key.expires).unwrap_or(1),
    cidr_whitelist: signing_key.cidr_whitelist,
  }
}

/// Deletes the signing key, logging whose it was.
pub async fn delete_signing_key(
  public_key: &str,
) -> anyhow::Result<()> {
  let deleted = db_client()
    .signing_keys
    .find_one_and_delete(doc! { "public_key": public_key })
    .await
    .context("Failed to delete signing key from database")?;
  if let Some(signing_key) = deleted {
    info!(
      "Deleted signing key '{}' ({}) of user {}",
      signing_key.name, signing_key.public_key, signing_key.user_id
    );
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The stored key keeps its owner, expiry and whitelist; a
  /// negative expiry is long expired, not "never" (`0`).
  #[test]
  fn signing_keys_are_stored_keys_of_the_auth_server() {
    let signing_key = |expires| SigningKey {
      public_key: String::from("MCowBQYDK2VwAyEApublic"),
      user_id: String::from("user"),
      name: String::from("terraform"),
      enabled: true,
      created_at: 1,
      updated_at: 1,
      expires,
      cidr_whitelist: vec![String::from("10.0.0.0/8")],
    };
    let stored = stored_signing_key(signing_key(1_700_000_000_000));
    assert_eq!(stored.user_id, "user");
    assert_eq!(stored.expires, 1_700_000_000_000);
    assert_eq!(stored.cidr_whitelist, ["10.0.0.0/8"]);
    assert_eq!(stored_signing_key(signing_key(0)).expires, 0);
    assert_eq!(stored_signing_key(signing_key(-5)).expires, 1);
    // A connection opened with one stops with it.
    assert!(usable(&signing_key(0)));
    assert!(usable(&signing_key(komodo_timestamp() + 60_000)));
    assert!(!usable(&signing_key(komodo_timestamp() - 1)));
    assert!(!usable(&signing_key(-5)));
    // A disabled key stops its connections too, whatever its expiry.
    let mut disabled = signing_key(0);
    disabled.enabled = false;
    assert!(!usable(&disabled));
  }
}
