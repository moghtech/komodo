use mogh_auth_client::config::{
  ExternalLoginProvider, ExternalLoginProviderConfig,
  TokenExchangeConfig,
};
use serde::{Deserialize, Serialize};

use super::{I64, MongoId};

/// An external login provider (OIDC / Github / Google) managed
/// by super admins over the auth api, stored on the database.
///
/// The providers configured in the Core config are not stored,
/// they are served read-only under the reserved ids of their kind.
///
/// The client secret (`config.params.client_secret`)
/// is stored encrypted.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
pub struct LoginProvider {
  /// The Mongo ID of the LoginProvider.
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: MongoId,

  /// The id the auth server generated for the provider.
  /// The users external logins reference this id.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub provider_id: String,

  /// Used in the providers login / callback urls.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub slug: String,

  /// The display name.
  pub name: String,

  /// Disable new user registration through the provider.
  #[serde(default)]
  pub registration_disabled: bool,

  /// Accept the providers tokens at the token exchange.
  #[serde(default)]
  pub token_exchange: TokenExchangeConfig,

  /// The provider configuration, with the client secret encrypted.
  pub config: ExternalLoginProviderConfig,

  #[serde(default)]
  pub created_at: I64,

  #[serde(default)]
  pub updated_at: I64,
}

impl LoginProvider {
  pub fn into_external(self) -> ExternalLoginProvider {
    ExternalLoginProvider {
      id: self.provider_id,
      name: self.name,
      slug: self.slug,
      registration_disabled: self.registration_disabled,
      token_exchange: self.token_exchange,
      config: self.config,
    }
  }
}
