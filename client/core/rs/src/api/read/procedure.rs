use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::{
  U64,
  procedure::{
    Procedure, ProcedureActionState, ProcedureListItem,
    ProcedureQuery, ProcedureSortBy,
  },
};

use super::KomodoReadRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetProcedure",
  description = "Get a specific procedure.",
  request_body(content = GetProcedure),
  responses(
    (status = 200, description = "The procedure", body = crate::entities::procedure::ProcedureSchema),
  ),
)]
pub fn get_procedure() {}

/// Get a specific procedure. Response: [Procedure].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetProcedureResponse)]
#[error(mogh_error::Error)]
pub struct GetProcedure {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub procedure: String,
}

#[typeshare]
pub type GetProcedureResponse = Procedure;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListProcedures",
  description = "List procedures matching optional query.",
  request_body(content = ListProcedures),
  responses(
    (status = 200, description = "The list of procedures", body = [crate::entities::procedure::ProcedureListItemSchema]),
  ),
)]
pub fn list_procedures() {}

/// List procedures matching optional query. Response: [ListProceduresResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListProceduresResponse)]
#[error(mogh_error::Error)]
pub struct ListProcedures {
  /// optional structured query to filter procedures.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::procedure::ProcedureQuerySchema)
  )]
  pub query: ProcedureQuery,

  /// Retrieve more results by incrementing the page.
  /// `page: 0` is default.
  #[serde(default)]
  pub page: U64,

  /// Set the limit for number of resources per-page.
  /// If not provided, uses the Core config
  /// `default_pagination_limit` (default: 30).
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
  pub sort_by: ProcedureSortBy,

  /// Reverse the sort direction.
  #[serde(default)]
  pub sort_desc: bool,
}

#[typeshare]
pub type ListProceduresResponse = Vec<ProcedureListItem>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListFullProcedures",
  description = "List procedures matching optional query.",
  request_body(content = ListFullProcedures),
  responses(
    (status = 200, description = "The list of procedures", body = [crate::entities::procedure::ProcedureSchema]),
  ),
)]
pub fn list_full_procedures() {}

/// List procedures matching optional query. Response: [ListFullProceduresResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListFullProceduresResponse)]
#[error(mogh_error::Error)]
pub struct ListFullProcedures {
  /// optional structured query to filter procedures.
  #[serde(default)]
  #[cfg_attr(
    feature = "utoipa",
    schema(value_type = crate::entities::procedure::ProcedureQuerySchema)
  )]
  pub query: ProcedureQuery,

  /// Retrieve more results by incrementing the page.
  /// `page: 0` is default.
  #[serde(default)]
  pub page: U64,

  /// Set the limit for number of resources per-page.
  /// If not provided, uses the Core config
  /// `default_pagination_limit` (default: 30).
  ///
  /// Passing `limit: 0` returns all results (unlimited).
  ///
  /// Note: the page logic relies on this being consistent
  /// across queries for more pages.
  pub limit: Option<U64>,
}

#[typeshare]
pub type ListFullProceduresResponse = Vec<Procedure>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetProcedureActionState",
  description = "Get current action state for the procedure.",
  request_body(content = GetProcedureActionState),
  responses(
    (status = 200, description = "The procedure action state", body = GetProcedureActionStateResponse),
  ),
)]
pub fn get_procedure_action_state() {}

/// Get current action state for the procedure. Response: [ProcedureActionState].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetProcedureActionStateResponse)]
#[error(mogh_error::Error)]
pub struct GetProcedureActionState {
  /// Id or name
  #[serde(alias = "id", alias = "name")]
  pub procedure: String,
}

#[typeshare]
pub type GetProcedureActionStateResponse = ProcedureActionState;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetProceduresSummary",
  description = "Gets a summary of data relating to all procedures.",
  request_body(content = GetProceduresSummary),
  responses(
    (status = 200, description = "The procedures summary", body = GetProceduresSummaryResponse),
  ),
)]
pub fn get_procedures_summary() {}

/// Gets a summary of data relating to all procedures.
/// Response: [GetProceduresSummaryResponse].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetProceduresSummaryResponse)]
#[error(mogh_error::Error)]
pub struct GetProceduresSummary {}

/// Response for [GetProceduresSummary].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetProceduresSummaryResponse {
  /// The total number of procedures.
  pub total: u32,
  /// The number of procedures with Ok state.
  pub ok: u32,
  /// The number of procedures currently running.
  pub running: u32,
  /// The number of procedures with failed state.
  pub failed: u32,
  /// The number of procedures with unknown state.
  pub unknown: u32,
}
