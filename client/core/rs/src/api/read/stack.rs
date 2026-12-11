use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{
  SearchCombinator, U64,
  docker::{
    container::Container, service::SwarmService, stack::SwarmStack,
  },
  stack::{
    Stack, StackActionState, StackListItem, StackQuery, StackService,
    StackServiceState, StackSortBy,
  },
  update::Log,
};

use super::KomodoReadRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetStack",
  description = "Get a specific stack. The cached file contents on `info` need Write (or Inspect: masked), null otherwise.",
  request_body(content = GetStack),
  responses(
    (status = 200, description = "The stack", body = crate::entities::stack::StackSchema),
  ),
)]
pub fn get_stack() {}

/// Get a specific stack. Response: [Stack].
///
/// The cached file contents on `info` (`deployed_contents`,
/// `deployed_config`, `remote_contents`, `remote_errors`) are a
/// permission outcome: as they are for admins and users with Write
/// on the Stack, masked for users with only the Inspect permission
/// (the secrets Komodo knows replaced by their `<NAME>`, so not to be
/// written back as they are), and null for everyone else.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetStackResponse)]
#[error(mogh_error::Error)]
pub struct GetStack {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
}

#[typeshare]
pub type GetStackResponse = Stack;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListStacks",
  description = "List stacks matching optional query.",
  request_body(content = ListStacks),
  responses(
    (status = 200, description = "The list of stacks", body = [crate::entities::stack::StackListItemSchema]),
  ),
)]
pub fn list_stacks() {}

/// List stacks matching optional query. Response: [ListStacksResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListStacksResponse)]
#[error(mogh_error::Error)]
pub struct ListStacks {
  /// optional structured query to filter stacks.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::stack::StackQuerySchema)
  )]
  pub query: StackQuery,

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
  pub sort_by: StackSortBy,

  /// Reverse the sort direction.
  #[serde(default)]
  pub sort_desc: bool,
}

#[typeshare]
pub type ListStacksResponse = Vec<StackListItem>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListFullStacks",
  description = "List stacks matching optional query. The cached file contents on `info` need Write (or Inspect: masked), null otherwise.",
  request_body(content = ListFullStacks),
  responses(
    (status = 200, description = "The list of stacks", body = [crate::entities::stack::StackSchema]),
  ),
)]
pub fn list_full_stacks() {}

/// List stacks matching optional query. Response: [ListFullStacksResponse].
///
/// As [GetStack], each one's cached file contents on `info`
/// depend on the user's permission on it.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListFullStacksResponse)]
#[error(mogh_error::Error)]
pub struct ListFullStacks {
  /// optional structured query to filter stacks.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::stack::StackQuerySchema)
  )]
  pub query: StackQuery,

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
pub type ListFullStacksResponse = Vec<Stack>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListStackServices",
  description = "Lists a specific stacks services (the containers).",
  request_body(content = ListStackServices),
  responses(
    (status = 200, description = "The list of services", body = [StackService]),
  ),
)]
pub fn list_stack_services() {}

/// Lists a specific stacks services (the containers). Response: [ListStackServicesResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListStackServicesResponse)]
#[error(mogh_error::Error)]
pub struct ListStackServices {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
}

#[typeshare]
pub type ListStackServicesResponse = Vec<StackService>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListAllStackServices",
  description = "List all stack services on the target servers / stacks.",
  request_body(content = ListAllStackServices),
  responses(
    (status = 200, description = "The list of stack services", body = [StackService]),
  ),
)]
pub fn list_all_stack_services() {}

/// List all stack services part of the target stacks.
/// Response: [ListStackServicesResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListAllStackServicesResponse)]
#[error(mogh_error::Error)]
pub struct ListAllStackServices {
  /// Filter by stack name.
  #[serde(default)]
  pub stacks: Vec<String>,

  /// Filter stacks by tag.
  #[serde(default)]
  pub tags: Vec<String>,

  /// Filter by service name.
  /// Returned services have names which contain all terms.
  #[serde(default)]
  pub terms: Vec<String>,

  /// Filter by service state.
  #[serde(default)]
  pub state: Vec<StackServiceState>,

  /// Retrieve more results by incrementing the page.
  /// `page: 0` is default.
  #[serde(default)]
  pub page: U64,

  /// Set the limit for number of services per-page.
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
pub type ListAllStackServicesResponse = Vec<StackService>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/InspectStackContainer",
  description = "Inspect a docker container associated with a Stack. Needs the Inspect permission; without Write on the Stack, the secrets Komodo knows are masked (`<NAME>`) in every text of the answer.",
  request_body(content = InspectStackContainer),
  responses(
    (status = 200, description = "The container", body = InspectStackContainerResponse),
  ),
)]
pub fn inspect_stack_container() {}

/// Inspect a docker container associated with a Stack.
/// Response: [Container].
///
/// Needs the Inspect permission on the Stack. The answer holds the
/// environment as deployed, with the secrets interpolated: for users
/// without Write on the Stack (admins aside), every secret Komodo
/// knows is masked as its `<NAME>` in every text of the answer
/// (environment, command, args, entrypoint, labels, healthcheck,
/// mounts), as in the Stack's config. A keyword of the answer (eg. a
/// container state) stays as it is, also when a secret has the same
/// value: it is no secret. The Server's and the Swarm's own inspect
/// requests mask the same way, by Write on the Server / Swarm.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(InspectStackContainerResponse)]
#[error(mogh_error::Error)]
pub struct InspectStackContainer {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
  /// The service name to inspect
  pub service: String,
}

#[typeshare]
pub type InspectStackContainerResponse = Container;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/InspectStackSwarmService",
  description = "Inspect a swarm service associated with a Stack. Needs the Inspect permission; without Write on the Stack, the secrets Komodo knows are masked (`<NAME>`) in every text of the answer.",
  request_body(content = InspectStackSwarmService),
  responses(
    (status = 200, description = "The swarm service", body = InspectStackSwarmServiceResponse),
  ),
)]
pub fn inspect_stack_swarm_service() {}

/// Inspect a swarm service associated with a Stack.
/// Response: [SwarmService].
///
/// Needs the Inspect permission on the Stack. The answer holds the
/// environment as deployed, with the secrets interpolated: for users
/// without Write on the Stack (admins aside), every secret Komodo
/// knows is masked as its `<NAME>` in every text of the answer
/// (environment, command, args, entrypoint, labels, healthcheck,
/// mounts), as in the Stack's config. A keyword of the answer (eg. a
/// container state) stays as it is, also when a secret has the same
/// value: it is no secret. The Server's and the Swarm's own inspect
/// requests mask the same way, by Write on the Server / Swarm.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(InspectStackSwarmServiceResponse)]
#[error(mogh_error::Error)]
pub struct InspectStackSwarmService {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
  /// The service name to inspect
  pub service: String,
}

#[typeshare]
pub type InspectStackSwarmServiceResponse = SwarmService;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/InspectStackSwarmInfo",
  description = "Inspect swarm info associated with a Stack.",
  request_body(content = InspectStackSwarmInfo),
  responses(
    (status = 200, description = "The swarm info", body = InspectStackSwarmInfoResponse),
  ),
)]
pub fn inspect_stack_swarm_info() {}

/// Inspect swarm info associated with a Stack.
/// Response: [SwarmStack].
///
/// Needs the Inspect permission on the Stack. For users without
/// Write on the Stack (admins aside), every secret Komodo knows is
/// masked as its `<NAME>` in every text of the answer, as
/// `InspectStackSwarmService` masks it.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(InspectStackSwarmInfoResponse)]
#[error(mogh_error::Error)]
pub struct InspectStackSwarmInfo {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
}

#[typeshare]
pub type InspectStackSwarmInfoResponse = SwarmStack;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetStackLog",
  description = "Get a stack's logs. Filter down included services.",
  request_body(content = GetStackLog),
  responses(
    (status = 200, description = "The stack log", body = GetStackLogResponse),
  ),
)]
pub fn get_stack_log() {}

/// Get a stack's logs. Filter down included services. Response: [GetStackLogResponse].
///
/// Note. This call will hit the underlying server directly for most up to date log.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetStackLogResponse)]
#[error(mogh_error::Error)]
pub struct GetStackLog {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
  /// Filter the logs to only ones from specific services.
  /// If empty, will include logs from all services.
  pub services: Vec<String>,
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
pub type GetStackLogResponse = Log;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/SearchStackLog",
  description = "Search the stack log's tail using `grep`.",
  request_body(content = SearchStackLog),
  responses(
    (status = 200, description = "The search results", body = SearchStackLogResponse),
  ),
)]
pub fn search_stack_log() {}

/// Search the stack log's tail using `grep`. All lines go to stdout.
/// Response: [SearchStackLogResponse].
///
/// Note. This call will hit the underlying server directly for most up to date log.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(SearchStackLogResponse)]
#[error(mogh_error::Error)]
pub struct SearchStackLog {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
  /// Filter the logs to only ones from specific services.
  /// If empty, will include logs from all services.
  pub services: Vec<String>,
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
pub type SearchStackLogResponse = Log;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListCommonStackExtraArgs",
  description = "Gets a list of existing values used as extra args across other stacks.",
  request_body(content = ListCommonStackExtraArgs),
  responses(
    (status = 200, description = "The list of extra args", body = [String]),
  ),
)]
pub fn list_common_stack_extra_args() {}

/// Gets a list of existing values used as extra args across other stacks.
/// Useful to offer suggestions. Response: [ListCommonStackExtraArgsResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListCommonStackExtraArgsResponse)]
#[error(mogh_error::Error)]
pub struct ListCommonStackExtraArgs {
  /// optional structured query to filter stacks.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::stack::StackQuerySchema)
  )]
  pub query: StackQuery,
}

#[typeshare]
pub type ListCommonStackExtraArgsResponse = Vec<String>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListCommonStackBuildExtraArgs",
  description = "Gets a list of existing values used as build extra args across other stacks.",
  request_body(content = ListCommonStackBuildExtraArgs),
  responses(
    (status = 200, description = "The list of build extra args", body = [String]),
  ),
)]
pub fn list_common_stack_build_extra_args() {}

/// Gets a list of existing values used as build extra args across other stacks.
/// Useful to offer suggestions. Response: [ListCommonStackBuildExtraArgsResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListCommonStackBuildExtraArgsResponse)]
#[error(mogh_error::Error)]
pub struct ListCommonStackBuildExtraArgs {
  /// optional structured query to filter stacks.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::stack::StackQuerySchema)
  )]
  pub query: StackQuery,
}

#[typeshare]
pub type ListCommonStackBuildExtraArgsResponse = Vec<String>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetStackActionState",
  description = "Get current action state for the stack.",
  request_body(content = GetStackActionState),
  responses(
    (status = 200, description = "The stack action state", body = GetStackActionStateResponse),
  ),
)]
pub fn get_stack_action_state() {}

/// Get current action state for the stack. Response: [StackActionState].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetStackActionStateResponse)]
#[error(mogh_error::Error)]
pub struct GetStackActionState {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub stack: String,
}

#[typeshare]
pub type GetStackActionStateResponse = StackActionState;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetStacksSummary",
  description = "Gets a summary of data relating to all syncs.",
  request_body(content = GetStacksSummary),
  responses(
    (status = 200, description = "The stacks summary", body = GetStacksSummaryResponse),
  ),
)]
pub fn get_stacks_summary() {}

/// Gets a summary of data relating to all syncs.
/// Response: [GetStacksSummaryResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetStacksSummaryResponse)]
#[error(mogh_error::Error)]
pub struct GetStacksSummary {}

/// Response for [GetStacksSummary]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetStacksSummaryResponse {
  /// The total number of stacks
  pub total: u32,
  /// The number of stacks with Running state.
  pub running: u32,
  /// The number of stacks with Stopped or Paused state.
  pub stopped: u32,
  /// The number of stacks with Down state.
  pub down: u32,
  /// The number of stacks with Unhealthy or Restarting or Dead or Created or Removing state.
  pub unhealthy: u32,
  /// The number of stacks with Unknown state.
  pub unknown: u32,
}
