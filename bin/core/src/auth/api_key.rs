use anyhow::Context as _;
use database::bson::doc;
use komodo_client::entities::{api_key::ApiKey, komodo_timestamp};
use mogh_auth_client::api::manage::CreateApiKey;
use mogh_auth_server::api_key::StoredApiKey;

use crate::state::db_client;

pub async fn create_api_key(
  user_id: String,
  CreateApiKey {
    name,
    expires,
    cidr_whitelist,
  }: CreateApiKey,
  key: String,
  hashed_secret: String,
) -> anyhow::Result<()> {
  let created_at = komodo_timestamp();
  let api_key = ApiKey {
    name,
    key,
    secret: hashed_secret,
    user_id,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires: expires as i64,
    cidr_whitelist,
  };

  db_client()
    .api_keys
    .insert_one(&api_key)
    .await
    .context("Failed to create api key on database")?;

  info!(
    "Created api key '{}' ({}) for user {}: {}, {}",
    api_key.name,
    api_key.key,
    api_key.user_id,
    expiry_description(api_key.expires),
    whitelist_description(&api_key.cidr_whitelist),
  );

  Ok(())
}

/// How a key's expiry reads in the log: `never expires`, or
/// `expires at <unix ms>`.
pub fn expiry_description(expires: i64) -> String {
  if expires == 0 {
    String::from("never expires")
  } else {
    format!("expires at {expires}")
  }
}

/// How a key's source ip whitelist reads in the log.
pub fn whitelist_description(cidr_whitelist: &[String]) -> String {
  if cidr_whitelist.is_empty() {
    String::from("accepted from every ip")
  } else {
    format!("accepted from {}", cidr_whitelist.join(", "))
  }
}

/// Find the api key by key, or None if it does not exist.
pub async fn find_api_key(
  key: &str,
) -> anyhow::Result<Option<ApiKey>> {
  db_client()
    .api_keys
    .find_one(doc! { "key": key })
    .await
    .context("Failed to query database for api key")
}

/// Whether the api key still authenticates: enabled, and not
/// expired by the auth server's rule (`expires` unix ms, `0` never, a
/// negative one long expired), for a connection opened with it
/// ([super::check_credential]).
pub fn usable(api_key: &ApiKey) -> bool {
  let expires = stored_api_key(api_key.clone()).expires;
  api_key.enabled
    && (expires == 0 || expires > komodo_timestamp() as u64)
}

/// The api key as the auth server authenticates it. `expires` is
/// unix ms, `0` for never: a negative one (never written by
/// `CreateApiKey`) counts as long expired, never as `0`.
pub fn stored_api_key(api_key: ApiKey) -> StoredApiKey {
  StoredApiKey {
    user_id: api_key.user_id,
    hashed_secret: api_key.secret,
    expires: u64::try_from(api_key.expires).unwrap_or(1),
    cidr_whitelist: api_key.cidr_whitelist,
  }
}

/// Deletes the api key, logging whose it was.
pub async fn delete_api_key(key: &str) -> anyhow::Result<()> {
  let deleted = db_client()
    .api_keys
    .find_one_and_delete(doc! { "key": key })
    .await
    .context("Failed to delete api key from database")?;
  if let Some(api_key) = deleted {
    info!(
      "Deleted api key '{}' ({}) of user {}",
      api_key.name, api_key.key, api_key.user_id
    );
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The stored key keeps its owner, hash, expiry and whitelist; a
  /// negative expiry is long expired, not "never" (`0`).
  #[test]
  fn api_keys_are_stored_keys_of_the_auth_server() {
    let api_key = |expires| ApiKey {
      name: String::from("ci"),
      key: String::from("K-abc"),
      secret: String::from("$2b$10$hash"),
      user_id: String::from("user"),
      enabled: true,
      created_at: 1,
      updated_at: 1,
      expires,
      cidr_whitelist: vec![String::from("10.0.0.0/8")],
    };
    let stored = stored_api_key(api_key(1_700_000_000_000));
    assert_eq!(stored.user_id, "user");
    assert_eq!(stored.hashed_secret, "$2b$10$hash");
    assert_eq!(stored.expires, 1_700_000_000_000);
    assert_eq!(stored.cidr_whitelist, ["10.0.0.0/8"]);
    assert_eq!(stored_api_key(api_key(0)).expires, 0);
    assert_eq!(stored_api_key(api_key(-5)).expires, 1);
    // A connection opened with one stops with it.
    assert!(usable(&api_key(0)));
    assert!(usable(&api_key(komodo_timestamp() + 60_000)));
    assert!(!usable(&api_key(komodo_timestamp() - 1)));
    assert!(!usable(&api_key(-5)));
    // A disabled key stops its connections too, whatever its expiry.
    let mut disabled = api_key(0);
    disabled.enabled = false;
    assert!(!usable(&disabled));
  }

  #[test]
  fn keys_are_described_for_the_log() {
    assert_eq!(expiry_description(0), "never expires");
    assert_eq!(
      expiry_description(1_700_000_000_000),
      "expires at 1700000000000"
    );
    assert_eq!(whitelist_description(&[]), "accepted from every ip");
    assert_eq!(
      whitelist_description(&[
        String::from("10.0.0.0/8"),
        String::from("::1")
      ]),
      "accepted from 10.0.0.0/8, ::1"
    );
  }
}
