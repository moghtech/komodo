use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use super::{I64, MongoId};

/// A record of a user logging in.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
#[cfg_attr(feature = "mongo", doc_index({ "kind.type": 1 }))]
#[cfg_attr(feature = "mongo", sparse_doc_index({ "kind.data.provider_id": 1 }))]
#[cfg_attr(feature = "mongo", sparse_doc_index({ "kind.data.issuer_id": 1 }))]
pub struct LoginRecord {
  /// The Mongo ID of the record.
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: MongoId,

  /// The id of the user who logged in.
  #[cfg_attr(feature = "mongo", index)]
  pub user_id: String,

  /// The username at the time of the login.
  pub username: String,

  /// The client ip the login came from.
  pub ip: String,

  /// Unix timestamp in milliseconds of the login.
  #[cfg_attr(feature = "mongo", index)]
  pub ts: I64,

  /// How the user was authenticated.
  pub kind: LoginRecordKind,

  /// The second factor the login was completed with, if any.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub second_factor: Option<LoginSecondFactor>,
}

/// How a login authenticated the user.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "type", content = "data")]
pub enum LoginRecordKind {
  /// Username and password.
  Local {},
  /// Through an external login provider,
  /// either at its login page or by token exchange.
  Provider {
    provider_id: String,
    provider_name: String,
  },
  /// A workloads token exchanged, verified by
  /// a trusted issuer and matched to one of its rules.
  Workload {
    issuer_id: String,
    issuer_name: String,
    rule_id: String,
    rule_name: String,
    /// Unix timestamp in milliseconds when the token issued for
    /// this exchange expires. `0` on records from before this
    /// was recorded.
    #[serde(default)]
    expires_at: I64,
  },
}

impl Default for LoginRecordKind {
  fn default() -> Self {
    Self::Local {}
  }
}

/// The second factor a login was completed with.
#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum LoginSecondFactor {
  Passkey,
  Totp,
  /// A TOTP recovery code.
  TotpRecovery,
}
