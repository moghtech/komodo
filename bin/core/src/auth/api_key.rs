use anyhow::Context as _;
use database::bson::doc;
use komodo_client::entities::{api_key::ApiKey, komodo_timestamp};
use mogh_auth_client::api::manage::CreateApiKey;

use crate::state::db_client;

/// Api Key Clock skew tolerance in milliseconds (5 minutes for Api Keys)
const API_KEY_CLOCK_SKEW_TOLERANCE_MS: i64 = 5 * 60 * 1000;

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
  let api_key = ApiKey {
    name,
    key,
    secret: hashed_secret,
    user_id,
    created_at: komodo_timestamp(),
    expires: expires as i64,
    cidr_whitelist,
  };

  db_client()
    .api_keys
    .insert_one(api_key)
    .await
    .context("Failed to create api key on database")?;

  Ok(())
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

/// Whether the api key is expired,
/// applying the clock skew tolerance.
pub fn api_key_expired(api_key: &ApiKey) -> bool {
  // Token is invalid if expiration is less than (now - tolerance)
  api_key.expires != 0
    && api_key.expires
      < komodo_timestamp()
        .saturating_sub(API_KEY_CLOCK_SKEW_TOLERANCE_MS)
}

pub async fn delete_api_key(key: &str) -> anyhow::Result<()> {
  db_client()
    .api_keys
    .delete_one(doc! { "key": key })
    .await
    .context("Failed to delete api key from database")?;
  Ok(())
}
