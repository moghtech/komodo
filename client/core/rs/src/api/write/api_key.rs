use mogh_auth_client::api::manage::CreateApiKeyResponse;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{I64, NoData, api_key::ApiKey};

use super::KomodoWriteRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/CreateApiKeyForServiceUser",
  description = "**Admin only**. Create an api key for a service user.",
  request_body(content = CreateApiKeyForServiceUser),
  responses(
    (status = 200, description = "The new api key and secret", body = CreateApiKeyForServiceUserResponse),
  ),
)]
pub fn create_api_key_for_service_user() {}

/// **Admin only**. Create an api key for a service user.
/// Response: [CreateApiKeyResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(CreateApiKeyForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct CreateApiKeyForServiceUser {
  /// Must be service user
  pub user_id: String,
  /// The name for the api key
  pub name: String,
  /// A unix timestamp in millseconds specifying api key expire time.
  /// Default is 0, which means no expiry.
  #[serde(default)]
  pub expires: I64,
  /// Whitelist of CIDR ranges (eg `10.0.0.0/8`) or ip addresses
  /// from which requests using this api key are accepted.
  /// Empty (the default) means all ips are allowed.
  #[serde(default)]
  pub cidr_whitelist: Vec<String>,
}

#[typeshare]
pub type CreateApiKeyForServiceUserResponse = CreateApiKeyResponse;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/DeleteApiKeyForServiceUser",
  description = "**Admin only.** Delete an api key for a service user.",
  request_body(content = DeleteApiKeyForServiceUser),
  responses(
    (status = 200, description = "No data", body = DeleteApiKeyForServiceUserResponse),
  ),
)]
pub fn delete_api_key_for_service_user() {}

/// **Admin only.** Delete an api key for a service user.
/// Response: [NoData].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(DeleteApiKeyForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct DeleteApiKeyForServiceUser {
  pub key: String,
}

#[typeshare]
pub type DeleteApiKeyForServiceUserResponse = NoData;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/UpdateApiKey",
  description = "Update an api key: rename it, disable or enable it, or change its source ip whitelist.",
  request_body(content = UpdateApiKey),
  responses(
    (status = 200, description = "The updated api key", body = UpdateApiKeyResponse),
    (status = 400, description = "Invalid name or whitelist entry", body = mogh_error::Serror),
    (status = 403, description = "Not a key the caller manages, or reauthentication required", body = mogh_error::Serror),
  ),
)]
pub fn update_api_key() {}

/// Update an api key: rename it (`name`), disable or enable it
/// (`enabled`), or change its source ip whitelist
/// (`cidr_whitelist`). Only the fields given change.
/// Response: [UpdateApiKeyResponse].
///
/// A user updates their own keys. An admin also updates a service
/// user's keys. Any other key is refused (`403`), whether it exists
/// or not.
///
/// A disabled key is refused (`401`) like an unknown one, though
/// before its secret is checked (no bcrypt) and not counted against
/// the client's auth rate limit, whatever the secret (the key id is
/// no guess), and a connection opened with it (a terminal,
/// the update stream) closes; enabling it brings it back, with the
/// same key and secret. Enabling a key again, or a whitelist letting
/// in addresses the stored one does not, needs, from a login
/// session, a login within `reauthentication_window_seconds` (`403
/// Reauthentication required ...`, as creating a key does); api keys
/// and signing keys pass, and disabling, narrowing and renaming never
/// ask.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(UpdateApiKeyResponse)]
#[error(mogh_error::Error)]
pub struct UpdateApiKey {
  /// The api key to update (its `key`).
  pub key: String,
  /// Rename the api key. Validated like the name `CreateApiKey`
  /// takes (at most 200 characters, `400` otherwise).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  /// Whether the api key authenticates requests.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub enabled: Option<bool>,
  /// Whitelist of CIDR ranges (eg `10.0.0.0/8`) or ip addresses
  /// from which requests using this api key are accepted.
  /// Empty means all ips are allowed. Invalid entries are refused
  /// (`400`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub cidr_whitelist: Option<Vec<String>>,
}

/// The updated api key, without its secret.
#[typeshare]
pub type UpdateApiKeyResponse = ApiKey;
