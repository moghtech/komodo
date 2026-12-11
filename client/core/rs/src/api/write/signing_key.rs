use mogh_auth_client::api::manage::CreateSigningKeyResponse;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{I64, NoData, signing_key::SigningKey};

use super::KomodoWriteRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/CreateSigningKeyForServiceUser",
  description = "**Admin only**. Create a signing key for a service user.",
  request_body(content = CreateSigningKeyForServiceUser),
  responses(
    (status = 200, description = "The private key, if one was generated", body = CreateSigningKeyForServiceUserResponse),
  ),
)]
pub fn create_signing_key_for_service_user() {}

/// **Admin only**. Create a signing key for a service user: a key
/// pair whose public key Core stores, and whose private key signs
/// the requests. Without `public_key`, Core generates the pair,
/// stores it enrolled for post-quantum signatures, and returns the
/// private key once.
/// Response: [CreateSigningKeyResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(CreateSigningKeyForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct CreateSigningKeyForServiceUser {
  /// Must be service user
  pub user_id: String,
  /// The name for the signing key
  pub name: String,
  /// A unix timestamp in millseconds specifying signing key expire time.
  /// Default is 0, which means no expiry.
  #[serde(default)]
  pub expires: I64,
  /// Whitelist of CIDR ranges (eg `10.0.0.0/8`) or ip addresses
  /// from which requests signed with this key are accepted.
  /// Empty (the default) means all ips are allowed.
  #[serde(default)]
  pub cidr_whitelist: Vec<String>,
  /// Optionally provide a pre-existing public key: an Ed25519
  /// key (spki, base64 or pem), alone or followed by `.` and the
  /// fingerprint of its post-quantum key
  /// (`<public key>.<fingerprint>`), which enrolls the key from the
  /// start (see Core's `signed_request_post_quantum_signatures`).
  /// Alone, the key is enrolled by its first request signed with both
  /// keys: the key for a client which signs with the Ed25519 key
  /// alone. Otherwise, a private key will be generated and returned
  /// in the response, and the key stored enrolled. Core's
  /// `signed_request_post_quantum_signatures = "required"` refuses a
  /// public key without its fingerprint (`400`).
  #[serde(default)]
  pub public_key: String,
}

#[typeshare]
pub type CreateSigningKeyForServiceUserResponse =
  CreateSigningKeyResponse;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/DeleteSigningKeyForServiceUser",
  description = "**Admin only.** Delete a signing key for a service user.",
  request_body(content = DeleteSigningKeyForServiceUser),
  responses(
    (status = 200, description = "No data", body = DeleteSigningKeyForServiceUserResponse),
  ),
)]
pub fn delete_signing_key_for_service_user() {}

/// **Admin only.** Delete a signing key for a service user.
/// Response: [NoData].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(DeleteSigningKeyForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct DeleteSigningKeyForServiceUser {
  /// The public key of the signing key to delete, as listed, or
  /// with the fingerprint of its post-quantum key.
  pub public_key: String,
}

#[typeshare]
pub type DeleteSigningKeyForServiceUserResponse = NoData;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/UpdateSigningKey",
  description = "Update a signing key: rename it, disable or enable it, or change its source ip whitelist.",
  request_body(content = UpdateSigningKey),
  responses(
    (status = 200, description = "The updated signing key", body = UpdateSigningKeyResponse),
    (status = 400, description = "Invalid name or whitelist entry", body = mogh_error::Serror),
    (status = 403, description = "Not a key the caller manages, or reauthentication required", body = mogh_error::Serror),
  ),
)]
pub fn update_signing_key() {}

/// Update a signing key: rename it (`name`), disable or enable it
/// (`enabled`), or change its source ip whitelist
/// (`cidr_whitelist`). Only the fields given change; the public key
/// can't: create another key. Response: [UpdateSigningKeyResponse].
///
/// A user updates their own keys. An admin also updates a service
/// user's keys. Any other key is refused (`403`), whether it exists
/// or not.
///
/// A disabled key is refused (`401`) like an unknown one, though
/// not counted against the client's auth rate limit (its signature
/// verified: no guess), and a connection opened with it (a terminal,
/// the update stream) closes; enabling it brings it back. Enabling a
/// key again, or a whitelist letting in addresses the stored one
/// does not, needs, from a login session, a login within
/// `reauthentication_window_seconds` (`403 Reauthentication required
/// ...`, as creating a key does); api keys and signing keys pass, and
/// disabling, narrowing and renaming never ask.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoWriteRequest)]
#[response(UpdateSigningKeyResponse)]
#[error(mogh_error::Error)]
pub struct UpdateSigningKey {
  /// The signing key to update (its `public_key`, base64 spki der
  /// as listed, or with the fingerprint of its post-quantum key).
  pub public_key: String,
  /// Rename the signing key. Validated like the name
  /// `CreateSigningKey` takes (at most 200 characters, `400`
  /// otherwise).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub name: Option<String>,
  /// Whether the signing key authenticates requests.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub enabled: Option<bool>,
  /// Whitelist of CIDR ranges (eg `10.0.0.0/8`) or ip addresses
  /// from which requests signed with this key are accepted.
  /// Empty means all ips are allowed. Invalid entries are refused
  /// (`400`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub cidr_whitelist: Option<Vec<String>>,
}

/// The updated signing key.
#[typeshare]
pub type UpdateSigningKeyResponse = SigningKey;
