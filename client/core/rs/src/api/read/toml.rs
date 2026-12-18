use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{ResourceTarget, toml::ResourcesToml};

use super::KomodoReadRequest;

/// Response containing pretty formatted toml contents.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct TomlResponse {
  pub toml: String,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ExportAllResourcesToToml",
  description = "Get sync toml for all resources which the user has permissions to view.",
  request_body(content = ExportAllResourcesToToml),
  responses(
    (status = 200, description = "The toml response", body = ExportAllResourcesToTomlResponse),
  ),
)]
pub fn export_all_resources_to_toml() {}

/// Get sync toml for all resources which the user has permissions to view.
/// Response: [TomlResponse].
///
/// A resource is exported as it is to admins and users with Write
/// on it. For everyone else its secrets (webhook secret, Alerter
/// url, Build secret args) are exported as `##############`, and so
/// is each environment or file of it which holds a secret Komodo
/// knows. The values of secret Variables are exported as
/// `##############` to non admins, and to admins encrypted (see
/// `encrypt_secret_variables`). A Sync keeps the current value of
/// whatever a sync file sets to `##############`.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ExportAllResourcesToTomlResponse)]
#[error(mogh_error::Error)]
pub struct ExportAllResourcesToToml {
  /// Whether to include any resources (servers, stacks, etc.)
  /// in the exported contents.
  /// Default: `true`
  #[serde(default = "default_include_resources")]
  pub include_resources: bool,
  /// Filter resources by tag.
  /// Accepts tag name or id. Empty array will not filter by tag.
  #[serde(default)]
  pub tags: Vec<String>,
  /// Whether to include variables in the exported contents.
  /// Default: false
  #[serde(default)]
  pub include_variables: bool,
  /// Whether to export the values of secret Variables encrypted, as
  /// Core stores them (sealed under its encryption key, for the
  /// Variable of the name). A Sync of the export opens them with the
  /// key. Otherwise they are exported in plaintext (to admins).
  /// Default: `true`
  #[serde(default = "default_encrypt_secret_variables")]
  pub encrypt_secret_variables: bool,
  /// Whether to include user groups in the exported contents.
  /// Default: false
  #[serde(default)]
  pub include_user_groups: bool,
  /// Pass an existing [ResourcesToml] to preserve
  /// the meta configuration.
  pub existing: Option<ResourcesToml>,
}

fn default_include_resources() -> bool {
  true
}

fn default_encrypt_secret_variables() -> bool {
  true
}

#[typeshare]
pub type ExportAllResourcesToTomlResponse = TomlResponse;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ExportResourcesToToml",
  description = "Get sync toml for specific resources, variables, and user groups.",
  request_body(content = ExportResourcesToToml),
  responses(
    (status = 200, description = "The toml response", body = ExportResourcesToTomlResponse),
  ),
)]
pub fn export_resources_to_toml() {}

/// Get sync toml for specific resources, variables, and user groups.
/// Response: [TomlResponse].
///
/// Secrets are exported as [ExportAllResourcesToToml] exports them.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ExportResourcesToTomlResponse)]
#[error(mogh_error::Error)]
pub struct ExportResourcesToToml {
  /// The targets to include in the export.
  #[serde(default)]
  pub targets: Vec<ResourceTarget>,
  /// The user group names or ids to include in the export.
  #[serde(default)]
  pub user_groups: Vec<String>,
  /// Whether to include variables
  #[serde(default)]
  pub include_variables: bool,
  /// See [ExportAllResourcesToToml::encrypt_secret_variables].
  /// Default: `true`
  #[serde(default = "default_encrypt_secret_variables")]
  pub encrypt_secret_variables: bool,
  /// Pass an existing [ResourcesToml] to preserve
  /// the meta configuration.
  pub existing: Option<ResourcesToml>,
}

#[typeshare]
pub type ExportResourcesToTomlResponse = TomlResponse;
