use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use super::I64;

/// A key pair a user signs requests with (the auth api's
/// `CreateSigningKey`), an Ed25519 pair. The user keeps the private
/// key and signs each request with it (`X-API-PUBLIC-KEY` /
/// `X-API-HOST` / `X-API-TIMESTAMP` / `X-API-NONCE` /
/// `X-API-SIGNATURE`); Core keeps the public key only, verifies the
/// signature with it, and recognizes the signer by it.
///
/// Like an api key, a signing key carries the full permissions of
/// its user, and can expire and be limited to source ips.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
pub struct SigningKey {
  /// The public key requests are signed with (base64 spki der),
  /// unique among every signing key.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub public_key: String,

  /// User associated with the signing key
  #[cfg_attr(feature = "mongo", index)]
  pub user_id: String,

  /// Name associated with the signing key for management
  pub name: String,

  /// Timestamp of key creation
  pub created_at: I64,

  /// Expiry of key, or 0 if never expires
  pub expires: I64,

  /// Whitelist of CIDR ranges (eg `10.0.0.0/8`) or ip addresses
  /// from which requests signed with this key are accepted.
  /// Empty (the default) means all ips are allowed.
  #[serde(default)]
  pub cidr_whitelist: Vec<String>,
}
