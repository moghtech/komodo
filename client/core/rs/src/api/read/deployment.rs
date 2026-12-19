use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{
  I64, SearchCombinator, U64,
  deployment::{
    Deployment, DeploymentActionState, DeploymentListItem,
    DeploymentQuery, DeploymentSortBy, DeploymentState,
  },
  docker::{
    container::{Container, ContainerListItem, ContainerStats},
    service::SwarmService,
  },
  update::Log,
};

use super::KomodoReadRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeployment",
  description = "Get a specific deployment by name or id.",
  request_body(content = GetDeployment),
  responses(
    (status = 200, description = "The deployment", body = crate::entities::deployment::DeploymentSchema),
  ),
)]
pub fn get_deployment() {}

/// Get a specific deployment by name or id. Response: [Deployment].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetDeploymentResponse)]
#[error(mogh_error::Error)]
pub struct GetDeployment {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

#[typeshare]
pub type GetDeploymentResponse = Deployment;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListDeployments",
  description = "List deployments matching optional query.",
  request_body(content = ListDeployments),
  responses(
    (status = 200, description = "The list of deployments", body = [crate::entities::deployment::DeploymentListItemSchema]),
  ),
)]
pub fn list_deployments() {}

/// List deployments matching optional query.
/// Response: [ListDeploymentsResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListDeploymentsResponse)]
#[error(mogh_error::Error)]
pub struct ListDeployments {
  /// optional structured query to filter deployments.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::deployment::DeploymentQuerySchema)
  )]
  pub query: DeploymentQuery,

  /// Retrieve more results by incrementing the page.
  /// `page: 0` is default.
  #[serde(default)]
  pub page: U64,

  /// Set the limit for number of resources per-page.
  /// If not provided, uses the Core config
  /// `default_pagination_limit` (default: 50).
  ///
  /// Passing `limit: 0` returns all results (unlimited).
  ///
  /// Note: the page logic relies on this being consistent
  /// across queries for more pages.
  pub limit: Option<U64>,

  /// Sort the results by this field.
  /// Defaults to Name. Non-Name sorts are applied in memory
  /// after querying all matching resources.
  #[serde(default)]
  pub sort_by: DeploymentSortBy,

  /// Reverse the sort direction.
  #[serde(default)]
  pub sort_desc: bool,
}

#[typeshare]
pub type ListDeploymentsResponse = Vec<DeploymentListItem>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListFullDeployments",
  description = "List deployments matching optional query.",
  request_body(content = ListFullDeployments),
  responses(
    (status = 200, description = "The list of deployments", body = [crate::entities::deployment::DeploymentSchema]),
  ),
)]
pub fn list_full_deployments() {}

/// List deployments matching optional query.
/// Response: [ListFullDeploymentsResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListFullDeploymentsResponse)]
#[error(mogh_error::Error)]
pub struct ListFullDeployments {
  /// optional structured query to filter deployments.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::deployment::DeploymentQuerySchema)
  )]
  pub query: DeploymentQuery,

  /// Retrieve more results by incrementing the page.
  /// `page: 0` is default.
  #[serde(default)]
  pub page: U64,

  /// Set the limit for number of resources per-page.
  /// If not provided, uses the Core config
  /// `default_pagination_limit` (default: 50).
  ///
  /// Passing `limit: 0` returns all results (unlimited).
  ///
  /// Note: the page logic relies on this being consistent
  /// across queries for more pages.
  pub limit: Option<U64>,
}

#[typeshare]
pub type ListFullDeploymentsResponse = Vec<Deployment>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeploymentContainer",
  description = "Get the container, including image / status, of the target deployment.",
  request_body(content = GetDeploymentContainer),
  responses(
    (status = 200, description = "The deployment container", body = GetDeploymentContainerResponse),
  ),
)]
pub fn get_deployment_container() {}

/// Get the container, including image / status, of the target deployment.
/// Response: [GetDeploymentContainerResponse].
///
/// Note. This does not hit the server directly. The status comes from an
/// in memory cache on the core, which hits the server periodically
/// to keep it up to date.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetDeploymentContainerResponse)]
#[error(mogh_error::Error)]
pub struct GetDeploymentContainer {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

/// Response for [GetDeploymentContainer].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetDeploymentContainerResponse {
  pub state: DeploymentState,
  pub container: Option<ContainerListItem>,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/InspectDeploymentContainer",
  description = "Inspect the docker container associated with the Deployment. Needs the Inspect permission; without Write on the Deployment, the secrets Komodo knows are masked (`<NAME>`) in every text of the answer.",
  request_body(content = InspectDeploymentContainer),
  responses(
    (status = 200, description = "The container", body = InspectDeploymentContainerResponse),
  ),
)]
pub fn inspect_deployment_container() {}

/// Inspect the docker container associated with the Deployment.
/// Response: [Container].
///
/// Needs the Inspect permission on the Deployment. The answer holds the
/// environment as deployed, with the secrets interpolated: for users
/// without Write on the Deployment (admins aside), every secret Komodo
/// knows is masked as its `<NAME>` in every text of the answer
/// (environment, command, args, entrypoint, labels, healthcheck,
/// mounts), as in the Deployment's config. A keyword of the answer (eg. a
/// container state) stays as it is, also when a secret has the same
/// value: it is no secret. The Server's and the Swarm's own inspect
/// requests mask the same way, by Write on the Server / Swarm.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(InspectDeploymentContainerResponse)]
#[error(mogh_error::Error)]
pub struct InspectDeploymentContainer {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

#[typeshare]
pub type InspectDeploymentContainerResponse = Container;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/InspectDeploymentSwarmService",
  description = "Inspect the swarm service associated with the Deployment. Needs the Inspect permission; without Write on the Deployment, the secrets Komodo knows are masked (`<NAME>`) in every text of the answer.",
  request_body(content = InspectDeploymentSwarmService),
  responses(
    (status = 200, description = "The swarm service", body = InspectDeploymentSwarmServiceResponse),
  ),
)]
pub fn inspect_deployment_swarm_service() {}

/// Inspect the swarm service associated with the Deployment.
/// Response: [SwarmService].
///
/// Needs the Inspect permission on the Deployment. The answer holds the
/// environment as deployed, with the secrets interpolated: for users
/// without Write on the Deployment (admins aside), every secret Komodo
/// knows is masked as its `<NAME>` in every text of the answer
/// (environment, command, args, entrypoint, labels, healthcheck,
/// mounts), as in the Deployment's config. A keyword of the answer (eg. a
/// container state) stays as it is, also when a secret has the same
/// value: it is no secret. The Server's and the Swarm's own inspect
/// requests mask the same way, by Write on the Server / Swarm.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(InspectDeploymentSwarmServiceResponse)]
#[error(mogh_error::Error)]
pub struct InspectDeploymentSwarmService {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

#[typeshare]
pub type InspectDeploymentSwarmServiceResponse = SwarmService;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeploymentLog",
  description = "Get the deployment log's tail, split by stdout/stderr.",
  request_body(content = GetDeploymentLog),
  responses(
    (status = 200, description = "The log", body = GetDeploymentLogResponse),
  ),
)]
pub fn get_deployment_log() {}

/// Get the deployment log's tail, split by stdout/stderr.
/// Response: [Log].
///
/// Note. This call will hit the underlying server directly for most up to date log.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetDeploymentLogResponse)]
#[error(mogh_error::Error)]
pub struct GetDeploymentLog {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
  /// The number of lines of the log tail to include.
  /// Default: 100.
  /// Max: 5000.
  #[serde(default = "default_tail")]
  pub tail: U64,
  /// Enable `--timestamps`
  #[serde(default)]
  pub timestamps: bool,
}

fn default_tail() -> u64 {
  50
}

#[typeshare]
pub type GetDeploymentLogResponse = Log;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/SearchDeploymentLog",
  description = "Search the deployment log's tail using `grep`.",
  request_body(content = SearchDeploymentLog),
  responses(
    (status = 200, description = "The log", body = SearchDeploymentLogResponse),
  ),
)]
pub fn search_deployment_log() {}

/// Search the deployment log's tail using `grep`. All lines go to stdout.
/// Response: [Log].
///
/// Note. This call will hit the underlying server directly for most up to date log.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(SearchDeploymentLogResponse)]
#[error(mogh_error::Error)]
pub struct SearchDeploymentLog {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
  /// The terms to search for.
  pub terms: Vec<String>,
  /// When searching for multiple terms, can use `AND` or `OR` combinator.
  ///
  /// - `AND`: Only include lines with **all** terms present in that line.
  /// - `OR`: Include lines that have one or more matches in the terms.
  #[serde(default)]
  pub combinator: SearchCombinator,
  /// Invert the results, ie return all lines that DON'T match the terms / combinator.
  #[serde(default)]
  pub invert: bool,
  /// Enable `--timestamps`
  #[serde(default)]
  pub timestamps: bool,
}

#[typeshare]
pub type SearchDeploymentLogResponse = Log;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeploymentStats",
  description = "Get the deployment container's stats using `docker stats`.",
  request_body(content = GetDeploymentStats),
  responses(
    (status = 200, description = "The deployment stats", body = GetDeploymentStatsResponse),
  ),
)]
pub fn get_deployment_stats() {}

/// Get the deployment container's stats using `docker stats`.
/// Response: [GetDeploymentStatsResponse].
///
/// Note. This call will hit the underlying server directly for most up to date stats.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetDeploymentStatsResponse)]
#[error(mogh_error::Error)]
pub struct GetDeploymentStats {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

#[typeshare]
pub type GetDeploymentStatsResponse = ContainerStats;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeploymentActionState",
  description = "Get current action state for the deployment.",
  request_body(content = GetDeploymentActionState),
  responses(
    (status = 200, description = "The deployment action state", body = GetDeploymentActionStateResponse),
  ),
)]
pub fn get_deployment_action_state() {}

/// Get current action state for the deployment.
/// Response: [DeploymentActionState].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(DeploymentActionState)]
#[error(mogh_error::Error)]
pub struct GetDeploymentActionState {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub deployment: String,
}

#[typeshare]
pub type GetDeploymentActionStateResponse = DeploymentActionState;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetDeploymentsSummary",
  description = "Gets a summary of data relating to all deployments.",
  request_body(content = GetDeploymentsSummary),
  responses(
    (status = 200, description = "The deployments summary", body = GetDeploymentsSummaryResponse),
  ),
)]
pub fn get_deployments_summary() {}

/// Gets a summary of data relating to all deployments.
/// Response: [GetDeploymentsSummaryResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetDeploymentsSummaryResponse)]
#[error(mogh_error::Error)]
pub struct GetDeploymentsSummary {}

/// Response for [GetDeploymentsSummary].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetDeploymentsSummaryResponse {
  /// The total number of Deployments
  pub total: I64,
  /// The number of Deployments with Running state
  pub running: I64,
  /// The number of Deployments with Stopped or Paused state
  pub stopped: I64,
  /// The number of Deployments with NotDeployed state
  pub not_deployed: I64,
  /// The number of Deployments with Restarting or Dead or Created (other) state
  pub unhealthy: I64,
  /// The number of Deployments with Unknown state
  pub unknown: I64,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListCommonDeploymentExtraArgs",
  description = "Gets a list of existing values used as extra args across other deployments.",
  request_body(content = ListCommonDeploymentExtraArgs),
  responses(
    (status = 200, description = "The common extra args", body = [String]),
  ),
)]
pub fn list_common_deployment_extra_args() {}

/// Gets a list of existing values used as extra args across other deployments.
/// Useful to offer suggestions. Response: [ListCommonDeploymentExtraArgsResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListCommonDeploymentExtraArgsResponse)]
#[error(mogh_error::Error)]
pub struct ListCommonDeploymentExtraArgs {
  /// optional structured query to filter deployments.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::deployment::DeploymentQuerySchema)
  )]
  pub query: DeploymentQuery,
}

#[typeshare]
pub type ListCommonDeploymentExtraArgsResponse = Vec<String>;
