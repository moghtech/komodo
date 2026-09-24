use mogh_auth_client::config::TrustedIssuer;
use serde::{Deserialize, Serialize};

use super::{I64, MongoId};

/// A token issuer trusted for workload identity, managed
/// by super admins over the auth api, stored on the database.
///
/// The issuers configured in the Core config are not stored,
/// they are served read-only.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
pub struct TrustedIssuerRecord {
  /// The Mongo ID of the record.
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: MongoId,

  /// The id the auth server generated for the issuer,
  /// the same as `issuer.id`.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub issuer_id: String,

  /// The issuer, as given by the auth server.
  /// Nothing about it is secret.
  pub issuer: TrustedIssuer,

  #[serde(default)]
  pub created_at: I64,

  #[serde(default)]
  pub updated_at: I64,
}
