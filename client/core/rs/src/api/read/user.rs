use clap::ValueEnum;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use strum::Display;
use typeshare::typeshare;

use crate::entities::{
  api_key::ApiKey, login_record::LoginRecord,
  signing_key::SigningKey, user::User,
};

use super::KomodoReadRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListApiKeys",
  description = "Gets list of api keys for the calling user.",
  request_body(content = ListApiKeys),
  responses(
    (status = 200, description = "The list of api keys", body = [ApiKey]),
  ),
)]
pub fn list_api_keys() {}

/// Gets list of api keys for the calling user.
/// Response: [ListApiKeysResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListApiKeysResponse)]
#[error(mogh_error::Error)]
pub struct ListApiKeys {}

#[typeshare]
pub type ListApiKeysResponse = Vec<ApiKey>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListApiKeysForServiceUser",
  description = "**Admin only.** Gets list of api keys for the user.",
  request_body(content = ListApiKeysForServiceUser),
  responses(
    (status = 200, description = "The list of api keys", body = [ApiKey]),
  ),
)]
pub fn list_api_keys_for_service_user() {}

/// **Admin only.**
/// Gets list of api keys for the user.
/// Will still fail if you call for a user_id that isn't a service user.
/// Response: [ListApiKeysForServiceUserResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListApiKeysForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct ListApiKeysForServiceUser {
  /// Id or username
  #[serde(alias = "id", alias = "username")]
  pub user: String,
}

#[typeshare]
pub type ListApiKeysForServiceUserResponse = Vec<ApiKey>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListSigningKeys",
  description = "Gets list of signing keys for the calling user.",
  request_body(content = ListSigningKeys),
  responses(
    (status = 200, description = "The list of signing keys", body = [SigningKey]),
  ),
)]
pub fn list_signing_keys() {}

/// Gets list of signing keys for the calling user (created with the
/// auth api's `CreateSigningKey`).
/// Response: [ListSigningKeysResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListSigningKeysResponse)]
#[error(mogh_error::Error)]
pub struct ListSigningKeys {}

#[typeshare]
pub type ListSigningKeysResponse = Vec<SigningKey>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListSigningKeysForServiceUser",
  description = "**Admin only.** Gets list of signing keys for the user.",
  request_body(content = ListSigningKeysForServiceUser),
  responses(
    (status = 200, description = "The list of signing keys", body = [SigningKey]),
  ),
)]
pub fn list_signing_keys_for_service_user() {}

/// **Admin only.**
/// Gets list of signing keys for the user.
/// Will still fail if you call for a user_id that isn't a service user.
/// Response: [ListSigningKeysForServiceUserResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListSigningKeysForServiceUserResponse)]
#[error(mogh_error::Error)]
pub struct ListSigningKeysForServiceUser {
  /// Id or username
  #[serde(alias = "id", alias = "username")]
  pub user: String,
}

#[typeshare]
pub type ListSigningKeysForServiceUserResponse = Vec<SigningKey>;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListLoginRecords",
  description = "List login records, most recent first. Non admins only get their own.",
  request_body(content = ListLoginRecords),
  responses(
    (status = 200, description = "The page of login records", body = ListLoginRecordsResponse),
  ),
)]
pub fn list_login_records() {}

/// List login records, most recent first, 100 per page.
/// Non admins can only list their own logins.
/// Response: [ListLoginRecordsResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListLoginRecordsResponse)]
#[error(mogh_error::Error)]
pub struct ListLoginRecords {
  /// Filter by user id or username.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub user: Option<String>,
  /// Filter by login provider id.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub provider_id: Option<String>,
  /// Filter by trusted issuer id.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub issuer_id: Option<String>,
  /// The page of records, starting at 0.
  #[serde(default)]
  pub page: u32,
}

/// Response for [ListLoginRecords].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ListLoginRecordsResponse {
  pub records: Vec<LoginRecord>,
  /// The next page, if there are more records.
  pub next_page: Option<u32>,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/FindUser",
  description = "**Admin only.** Find a user.",
  request_body(content = FindUser),
  responses(
    (status = 200, description = "The user", body = FindUserResponse),
  ),
)]
pub fn find_user() {}

/// **Admin only.**
/// Find a user.
/// Response: [FindUserResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(FindUserResponse)]
#[error(mogh_error::Error)]
pub struct FindUser {
  /// Id or username
  #[serde(alias = "id", alias = "username")]
  pub user: String,
}

#[typeshare]
pub type FindUserResponse = User;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ListUsers",
  description = "**Admin only.** Gets list of Komodo users.",
  request_body(content = ListUsers),
  responses(
    (status = 200, description = "The list of users", body = [User]),
  ),
)]
pub fn list_users() {}

/// **Admin only.**
/// Gets list of Komodo users.
/// Response: [ListUsersResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(ListUsersResponse)]
#[error(mogh_error::Error)]
pub struct ListUsers {
  /// Service user query options:
  ///   - Include (default)
  ///   - Exclude
  ///   - Only
  #[serde(default)]
  pub service_users: ServiceUserQueryBehavior,
}

#[typeshare]
pub type ListUsersResponse = Vec<User>;

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  Serialize,
  Deserialize,
  ValueEnum,
  Display,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
// Only strum serializes lowercase for clap compat.
#[strum(serialize_all = "lowercase")]
pub enum ServiceUserQueryBehavior {
  /// Include service users in results. Default.
  #[default]
  Include,
  /// Exclude service users from results.
  Exclude,
  /// Only include service users in results.
  Only,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GetUsername",
  description = "Gets the username of a specific user.",
  request_body(content = GetUsername),
  responses(
    (status = 200, description = "The username response", body = GetUsernameResponse),
  ),
)]
pub fn get_username() {}

/// Gets the username of a specific user.
/// Response: [GetUsernameResponse]
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[empty_traits(KomodoReadRequest)]
#[response(GetUsernameResponse)]
#[error(mogh_error::Error)]
pub struct GetUsername {
  /// The id of the user.
  pub user_id: String,
}

/// Response for [GetUsername].
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct GetUsernameResponse {
  /// The username of the user.
  pub username: String,
  /// An optional icon for the user.
  pub avatar: Option<String>,
}
