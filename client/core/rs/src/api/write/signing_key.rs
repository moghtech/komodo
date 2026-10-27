use mogh_auth_client::api::manage::CreateSigningKeyResponse;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{I64, NoData};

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
/// the requests. Without `public_key`, Core generates the pair and
/// returns the private key once.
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
  /// key (spki, base64 or pem). Otherwise, a private key will be
  /// generated and returned in the response.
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
  /// The public key of the signing key to delete.
  pub public_key: String,
}

#[typeshare]
pub type DeleteSigningKeyForServiceUserResponse = NoData;
