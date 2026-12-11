use mogh_resolver::{HasResponse, Resolve};
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[cfg(feature = "utoipa")]
pub mod openapi;

mod action;
mod alert;
mod alerter;
mod build;
mod builder;
mod deployment;
mod docker;
mod onboarding_key;
mod permission;
mod procedure;
mod provider;
mod repo;
mod schedule;
mod server;
mod stack;
mod swarm;
mod sync;
mod tag;
mod terminal;
mod toml;
mod update;
mod user;
mod user_group;
mod variable;

pub use action::*;
pub use alert::*;
pub use alerter::*;
pub use build::*;
pub use builder::*;
pub use deployment::*;
pub use docker::*;
pub use onboarding_key::*;
pub use permission::*;
pub use procedure::*;
pub use provider::*;
pub use repo::*;
pub use schedule::*;
pub use server::*;
pub use stack::*;
pub use swarm::*;
pub use sync::*;
pub use tag::*;
pub use terminal::*;
pub use toml::*;
pub use update::*;
pub use user::*;
pub use user_group::*;
pub use variable::*;

use crate::entities::{
  ResourceTarget, Timelength, U64,
  action::ActionListItem,
  build::BuildListItem,
  config::{GitProvider, ImageRegistry},
  deployment::DeploymentListItem,
  procedure::ProcedureListItem,
  repo::RepoListItem,
  stack::StackListItem,
  update::UpdateListItem,
};

pub trait KomodoReadRequest: HasResponse {}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetVersion",
  description = "Get the version of the Komodo Core API.",
  request_body(content = GetVersion),
  responses(
    (status = 200, description = "Komodo Core version", body = GetVersionResponse),
  ),
)]
pub fn get_version() {}

/// Get the version of the Komodo Core API.
/// Response: [GetVersionResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetVersionResponse)]
#[error(mogh_error::Error)]
pub struct GetVersion {}

/// Response for [GetVersion].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetVersionResponse {
  /// The version of the Komodo Core API.
  pub version: String,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetCoreInfo",
  description = "Get information about the Komodo Core API configuration.",
  request_body(content = GetCoreInfo),
  responses(
    (status = 200, description = "Komodo Core info", body = GetCoreInfoResponse),
  ),
)]
pub fn get_core_info() {}

/// Get information about the Komodo Core API configuration.
/// Response: [GetCoreInfoResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetCoreInfoResponse)]
#[error(mogh_error::Error)]
pub struct GetCoreInfo {}

/// Response for [GetCoreInfo].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetCoreInfoResponse {
  /// The title assigned to this core api.
  pub title: String,
  /// The monitoring interval of this core api.
  pub monitoring_interval: Timelength,
  /// The webhook base url.
  pub webhook_base_url: String,
  /// Whether transparent mode is enabled, which gives all users read access to all resources.
  pub transparent_mode: bool,
  /// Whether UI write access should be disabled
  pub ui_write_disabled: bool,
  /// Whether non admins can create resources
  pub disable_non_admin_create: bool,
  /// Whether confirm dialog should be disabled
  pub disable_confirm_dialog: bool,
  /// Whether to disable websocket automatic reconnect.
  pub disable_websocket_reconnect: bool,
  /// Whether to enable fancy toml highlighting.
  pub enable_fancy_toml: bool,
  /// TZ identifier Core is using, if manually set.
  pub timezone: String,
  /// Public key for Core / Periphery authentication, followed by a
  /// `.` and the fingerprint of Core's post-quantum (ML-DSA-65) key
  /// when its private key has one: `<public key>.<fingerprint>`. A
  /// Periphery pinning this form requires both from Core's first
  /// login. For a Periphery before v2.4, give it the part before
  /// the `.`.
  pub public_key: String,
  /// Default pagination limit for the UI to use.
  pub default_pagination_limit: U64,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListGitProvidersFromConfig",
  description = "List the git providers available in Core / Periphery config files, and the stored git provider accounts (by username, never with a token).",
  request_body(content = ListGitProvidersFromConfig),
  responses(
    (status = 200, description = "The available git providers", body = [GitProvider]),
    (status = 400, description = "Target must be `Server` or `Builder`", body = mogh_error::Serror),
    (status = 500, description = "Failed", body = mogh_error::Serror),
  ),
)]
pub fn list_git_providers_from_config() {}

/// List the git providers available in Core / Periphery config files,
/// and the stored git provider accounts. Open to every user: the
/// accounts are listed by username, never with a token.
/// Response: [ListGitProvidersFromConfigResponse].
///
/// Includes:
///   - providers in core config
///   - providers on the optional Server or Builder (none from a Server
///     which can't be reached now: the rest is still listed)
///   - the stored accounts (Settings > Providers, `ListGitProviderAccounts`)
///   - providers configured on builds, repos, syncs
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListGitProvidersFromConfigResponse)]
#[error(mogh_error::Error)]
pub struct ListGitProvidersFromConfig {
  /// Accepts an optional Server or Builder target to expand the core list with
  /// providers available on that specific resource.
  pub target: Option<ResourceTarget>,
}

#[typeshare]
pub type ListGitProvidersFromConfigResponse = Vec<GitProvider>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListImageRegistriesFromConfig",
  description = "List the image registry providers available in Core / Periphery config files, and the stored image registry accounts (by username, never with a token).",
  request_body(content = ListImageRegistriesFromConfig),
  responses(
    (status = 200, description = "The available image registries", body = [ImageRegistry]),
    (status = 400, description = "Target must be `Server` or `Builder`", body = mogh_error::Serror),
    (status = 500, description = "Failed", body = mogh_error::Serror),
  ),
)]
pub fn list_image_registries_from_config() {}

/// List the image registry providers available in Core / Periphery config files,
/// and the stored image registry accounts. Open to every user: the
/// accounts are listed by username, never with a token.
/// Response: [ListImageRegistriesFromConfigResponse].
///
/// Includes:
///   - registries in core config
///   - registries on the optional Server or Builder (none from a
///     Server which can't be reached now: the rest is still listed)
///   - the stored accounts (Settings > Providers, `ListImageRegistryAccounts`)
///
/// Pre v2.3.0, called `ListDockerRegistriesFromConfig`
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListImageRegistriesFromConfigResponse)]
#[error(mogh_error::Error)]
pub struct ListImageRegistriesFromConfig {
  /// Accepts an optional Server or Builder target to expand the core list with
  /// providers available on that specific resource.
  pub target: Option<ResourceTarget>,
}

#[typeshare]
pub type ListImageRegistriesFromConfigResponse = Vec<ImageRegistry>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListSecrets",
  description = "List the secret keys (not values) in the core configuration file.",
  request_body(content = ListSecrets),
  responses(
    (status = 200, description = "The available secret keys", body = [String]),
    (status = 400, description = "Target must be `Server` or `Builder`", body = mogh_error::Serror),
    (status = 500, description = "Failed", body = mogh_error::Serror),
  ),
)]
pub fn list_secrets() {}

/// List the secret keys (not values) in the core configuration file.
/// Response: [ListSecretsResponse].
///
/// With a Server or Builder target, also the secret keys of that
/// Periphery (or of the Builder's first Server, or an AWS Builder's).
/// A Server which can't be reached now adds none: the rest is still
/// listed.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListSecretsResponse)]
#[error(mogh_error::Error)]
pub struct ListSecrets {
  /// Accepts an optional Server or Builder target to expand the core list with
  /// the secrets available on that specific resource.
  pub target: Option<ResourceTarget>,
}

#[typeshare]
pub type ListSecretsResponse = Vec<String>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListActiveResources",
  description = "List all resources the user can read which currently have an operation in progress.",
  request_body(content = ListActiveResources),
  responses(
    (status = 200, description = "The active resources", body = ListActiveResourcesResponse),
  ),
)]
pub fn list_active_resources() {}

/// List all resources the user can read which currently have
/// an operation in progress, grouped by resource type.
/// Response: [ListActiveResourcesResponse].
///
/// Includes:
///   - Stacks: `Deploying`, `Restarting`, `Removing`
///   - Deployments: `Deploying`, `Restarting`, `Removing`
///   - Builds: `Building`
///   - Repos: `Cloning`, `Pulling`, `Building`
///   - Procedures: `Running`
///   - Actions: `Running`
///   - In progress `GlobalAutoUpdate` updates (admins only)
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListActiveResourcesResponse)]
#[error(mogh_error::Error)]
pub struct ListActiveResources {}

/// Response for [ListActiveResources].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ListActiveResourcesResponse {
  /// Stacks which are `Deploying`, `Restarting`, or `Removing`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::stack::StackListItemSchema>)
  )]
  pub stacks: Vec<StackListItem>,
  /// Deployments which are `Deploying`, `Restarting`, or `Removing`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::deployment::DeploymentListItemSchema>)
  )]
  pub deployments: Vec<DeploymentListItem>,
  /// Builds which are `Building`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::build::BuildListItemSchema>)
  )]
  pub builds: Vec<BuildListItem>,
  /// Repos which are `Cloning`, `Pulling`, or `Building`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::repo::RepoListItemSchema>)
  )]
  pub repos: Vec<RepoListItem>,
  /// Procedures which are `Running`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::procedure::ProcedureListItemSchema>)
  )]
  pub procedures: Vec<ProcedureListItem>,
  /// Actions which are `Running`.
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = Vec<crate::entities::action::ActionListItemSchema>)
  )]
  pub actions: Vec<ActionListItem>,
  /// `GlobalAutoUpdate` updates which are `InProgress`.
  /// Only populated for admins.
  pub global_auto_updates: Vec<UpdateListItem>,
}
