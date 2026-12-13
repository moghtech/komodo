use std::net::IpAddr;

use anyhow::Context as _;
use database::bson::doc;
use komodo_client::entities::{
  api_key::ApiKey, komodo_timestamp, user::User,
};
use mogh_auth_client::api::manage::CreateApiKey;
use mogh_auth_server::{
  api_key::StoredApiKey, middleware::check_cidr_whitelist,
};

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
    expires: stored_expires(expires)?,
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

/// A key's `expires` (unix ms, `0` for never) as Core stores it,
/// signed: an api key's or a signing key's. The auth server refuses
/// (400) one above `i64::MAX` before calling in here; were one to get
/// through, it is an error, never cast around to a negative expiry
/// (a key answered `200` that is long expired from its first
/// request, see [stored_api_key]).
pub fn stored_expires(expires: u64) -> anyhow::Result<i64> {
  i64::try_from(expires).map_err(|_| {
    anyhow::anyhow!(
      "Invalid key expiry: past the largest unix timestamp in \
      milliseconds Core stores"
    )
  })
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

/// Whether the api key still authenticates a connection opened with
/// it from `ip` ([super::check_credential]): enabled, not expired by
/// the auth server's rule (`expires` unix ms, `0` never, a negative
/// one long expired), and its cidr whitelist still accepting `ip`, by
/// the auth server's own check (`check_cidr_whitelist`, which accepts
/// no ip for a whitelist it can't parse). So narrowing the whitelist
/// ends the open connections from the ips it no longer accepts, as it
/// refuses their new requests.
pub fn usable(api_key: &ApiKey, ip: IpAddr) -> bool {
  let expires = stored_api_key(api_key.clone()).expires;
  api_key.enabled
    && (expires == 0 || expires > komodo_timestamp() as u64)
    && check_cidr_whitelist(ip, &api_key.cidr_whitelist).is_ok()
}

/// The api key as the auth server authenticates it: it refuses a
/// disabled one (`UpdateApiKey` disables and enables keys) as it does
/// an expired one, before the secret is checked (uncounted whatever
/// the secret, no bcrypt). `expires` is unix ms,
/// `0` for never: a negative one (never written by `CreateApiKey`)
/// counts as long expired, never as `0`.
pub fn stored_api_key(api_key: ApiKey) -> StoredApiKey {
  StoredApiKey {
    user_id: api_key.user_id,
    hashed_secret: api_key.secret,
    enabled: api_key.enabled,
    expires: u64::try_from(api_key.expires).unwrap_or(1),
    cidr_whitelist: api_key.cidr_whitelist,
  }
}

/// Deletes the api key, logging whose it was and who deleted it
/// ([deletion_description]): `operator` is the admin deleting a
/// service user's key, `None` the owner (the auth server's
/// `DeleteApiKey`, which checked the caller owns it).
pub async fn delete_api_key(
  key: &str,
  operator: Option<&User>,
) -> anyhow::Result<()> {
  let deleted = db_client()
    .api_keys
    .find_one_and_delete(doc! { "key": key })
    .await
    .context("Failed to delete api key from database")?;
  if let Some(api_key) = deleted {
    info!(
      "{}",
      deletion_description(
        "api key",
        &api_key.name,
        &api_key.key,
        &api_key.user_id,
        operator,
      )
    );
  }
  Ok(())
}

/// How a deleted key (an api key, or a signing key by its public key)
/// reads in the log: the key, its owner, and who deleted it, the
/// `operator` (an admin deleting a service user's key) or its owner
/// (`None`). An update's line names its operator the same way.
pub fn deletion_description(
  kind: &str,
  name: &str,
  key: &str,
  owner_id: &str,
  operator: Option<&User>,
) -> String {
  match operator {
    Some(operator) => format!(
      "{} ({}) deleted {kind} '{name}' ({key}) of user {owner_id}",
      operator.username, operator.id
    ),
    None => format!(
      "Deleted {kind} '{name}' ({key}) of user {owner_id}, by its owner"
    ),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The stored key keeps its owner, hash, enabled state, expiry and
  /// whitelist; a negative expiry is long expired, not "never" (`0`).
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
    assert!(stored.enabled);
    assert_eq!(stored.expires, 1_700_000_000_000);
    assert_eq!(stored.cidr_whitelist, ["10.0.0.0/8"]);
    assert_eq!(stored_api_key(api_key(0)).expires, 0);
    assert_eq!(stored_api_key(api_key(-5)).expires, 1);
    // A connection opened with one stops with it.
    let ip = IpAddr::from([10, 1, 2, 3]);
    assert!(usable(&api_key(0), ip));
    assert!(usable(&api_key(komodo_timestamp() + 60_000), ip));
    assert!(!usable(&api_key(komodo_timestamp() - 1), ip));
    assert!(!usable(&api_key(-5), ip));
    // A disabled key stops its connections too, whatever its expiry,
    // and is disabled for the auth server.
    let mut disabled = api_key(0);
    disabled.enabled = false;
    assert!(!usable(&disabled, ip));
    assert!(!stored_api_key(disabled).enabled);
    // So does one whose whitelist no longer accepts the ip.
    assert!(!usable(&api_key(0), IpAddr::from([203, 0, 113, 9])));
  }

  /// An expiry is stored as it was given, or refused: one past
  /// `i64::MAX` ms is not cast around to a negative (long expired)
  /// one. What is stored reads back the same for the auth server.
  #[test]
  fn key_expiries_are_stored_or_refused_never_wrapped() {
    for expires in [0, 1_700_000_000_000, i64::MAX as u64] {
      let stored = stored_expires(expires).unwrap();
      assert_eq!(u64::try_from(stored).unwrap(), expires);
    }
    for expires in [i64::MAX as u64 + 1, u64::MAX] {
      let e = stored_expires(expires).unwrap_err().to_string();
      assert!(e.contains("Invalid key expiry"), "{e}");
    }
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

  /// A deleted key's line names the key, its owner and who deleted
  /// it: the admin deleting a service user's key (K1-6), or the owner.
  #[test]
  fn deletions_are_described_with_their_operator() {
    let admin = User {
      id: String::from("a1"),
      username: String::from("alice"),
      admin: true,
      ..Default::default()
    };
    assert_eq!(
      deletion_description(
        "api key",
        "ci",
        "K-abc",
        "s1",
        Some(&admin)
      ),
      "alice (a1) deleted api key 'ci' (K-abc) of user s1"
    );
    assert_eq!(
      deletion_description("signing key", "tf", "MCow", "u1", None),
      "Deleted signing key 'tf' (MCow) of user u1, by its owner"
    );
  }
}
