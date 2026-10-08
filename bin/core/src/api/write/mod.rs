use anyhow::{Context, anyhow};
use axum::{Extension, Router, extract::Path, routing::post};
use komodo_client::{api::write::*, entities::user::User};
use mogh_error::Json;
use mogh_error::Response;
use mogh_error::{AddStatusCodeError, StatusCode};
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use serde_json::json;
use strum::Display;
use strum::EnumDiscriminants;
use typeshare::typeshare;
use uuid::Uuid;

use crate::{auth::authenticated, helpers::status::marked_status};

use super::Variant;

mod action;
mod alert;
mod alerter;
mod build;
mod builder;
mod deployment;
mod onboarding;
mod permissions;
mod procedure;
mod provider;
mod repo;
mod resource;
mod server;
mod service_user;
mod stack;
mod swarm;
mod sync;
mod tag;
mod terminal;
mod user;
mod user_group;
mod variable;

pub use {
  deployment::check_deployment_for_update_inner,
  stack::check_stack_for_update_inner,
};

pub struct WriteArgs {
  pub user: User,
}

#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Resolve, EnumDiscriminants,
)]
#[strum_discriminants(
  name(WriteRequestMethod),
  derive(Display, Deserialize)
)]
#[args(WriteArgs)]
#[response(Response)]
#[error(mogh_error::Error)]
#[serde(tag = "type", content = "params")]
pub enum WriteRequest {
  // ==== RESOURCE ====
  UpdateResourceMeta(UpdateResourceMeta),

  // ==== SWARM ====
  CreateSwarm(CreateSwarm),
  CopySwarm(CopySwarm),
  DeleteSwarm(DeleteSwarm),
  UpdateSwarm(UpdateSwarm),
  RenameSwarm(RenameSwarm),

  // ==== SERVER ====
  CreateServer(CreateServer),
  CopyServer(CopyServer),
  DeleteServer(DeleteServer),
  UpdateServer(UpdateServer),
  RenameServer(RenameServer),
  CreateNetwork(CreateNetwork),
  UpdateServerPublicKey(UpdateServerPublicKey),
  RotateServerKeys(RotateServerKeys),

  // ==== TERMINAL ====
  CreateTerminal(CreateTerminal),
  DeleteTerminal(DeleteTerminal),
  DeleteAllTerminals(DeleteAllTerminals),
  BatchDeleteAllTerminals(BatchDeleteAllTerminals),

  // ==== STACK ====
  CreateStack(CreateStack),
  CopyStack(CopyStack),
  DeleteStack(DeleteStack),
  UpdateStack(UpdateStack),
  RenameStack(RenameStack),
  WriteStackFileContents(WriteStackFileContents),
  RefreshStackCache(RefreshStackCache),
  CheckStackForUpdate(CheckStackForUpdate),
  BatchCheckStackForUpdate(BatchCheckStackForUpdate),

  // ==== DEPLOYMENT ====
  CreateDeployment(CreateDeployment),
  CopyDeployment(CopyDeployment),
  CreateDeploymentFromContainer(CreateDeploymentFromContainer),
  DeleteDeployment(DeleteDeployment),
  UpdateDeployment(UpdateDeployment),
  RenameDeployment(RenameDeployment),
  CheckDeploymentForUpdate(CheckDeploymentForUpdate),
  BatchCheckDeploymentForUpdate(BatchCheckDeploymentForUpdate),

  // ==== BUILD ====
  CreateBuild(CreateBuild),
  CopyBuild(CopyBuild),
  DeleteBuild(DeleteBuild),
  UpdateBuild(UpdateBuild),
  RenameBuild(RenameBuild),
  WriteBuildFileContents(WriteBuildFileContents),
  RefreshBuildCache(RefreshBuildCache),

  // ==== REPO ====
  CreateRepo(CreateRepo),
  CopyRepo(CopyRepo),
  DeleteRepo(DeleteRepo),
  UpdateRepo(UpdateRepo),
  RenameRepo(RenameRepo),
  RefreshRepoCache(RefreshRepoCache),

  // ==== PROCEDURE ====
  CreateProcedure(CreateProcedure),
  CopyProcedure(CopyProcedure),
  DeleteProcedure(DeleteProcedure),
  UpdateProcedure(UpdateProcedure),
  RenameProcedure(RenameProcedure),

  // ==== ACTION ====
  CreateAction(CreateAction),
  CopyAction(CopyAction),
  DeleteAction(DeleteAction),
  UpdateAction(UpdateAction),
  RenameAction(RenameAction),

  // ==== SYNC ====
  CreateResourceSync(CreateResourceSync),
  CopyResourceSync(CopyResourceSync),
  DeleteResourceSync(DeleteResourceSync),
  UpdateResourceSync(UpdateResourceSync),
  RenameResourceSync(RenameResourceSync),
  WriteSyncFileContents(WriteSyncFileContents),
  CommitSync(CommitSync),
  RefreshResourceSyncPending(RefreshResourceSyncPending),

  // ==== BUILDER ====
  CreateBuilder(CreateBuilder),
  CopyBuilder(CopyBuilder),
  DeleteBuilder(DeleteBuilder),
  UpdateBuilder(UpdateBuilder),
  RenameBuilder(RenameBuilder),

  // ==== ALERTER ====
  CreateAlerter(CreateAlerter),
  CopyAlerter(CopyAlerter),
  DeleteAlerter(DeleteAlerter),
  UpdateAlerter(UpdateAlerter),
  RenameAlerter(RenameAlerter),

  // ==== ONBOARDING KEY ====
  CreateOnboardingKey(CreateOnboardingKey),
  UpdateOnboardingKey(UpdateOnboardingKey),
  DeleteOnboardingKey(DeleteOnboardingKey),

  // ==== USER ====
  PushRecentlyViewed(PushRecentlyViewed),
  SetLastSeenUpdate(SetLastSeenUpdate),
  CreateLocalUser(CreateLocalUser),
  EndUserSessions(EndUserSessions),
  DeleteUser(DeleteUser),

  // ==== SERVICE USER ====
  CreateServiceUser(CreateServiceUser),
  UpdateServiceUserDescription(UpdateServiceUserDescription),
  CreateApiKeyForServiceUser(CreateApiKeyForServiceUser),
  DeleteApiKeyForServiceUser(DeleteApiKeyForServiceUser),

  // ==== USER GROUP ====
  CreateUserGroup(CreateUserGroup),
  RenameUserGroup(RenameUserGroup),
  DeleteUserGroup(DeleteUserGroup),
  AddUserToUserGroup(AddUserToUserGroup),
  RemoveUserFromUserGroup(RemoveUserFromUserGroup),
  SetUsersInUserGroup(SetUsersInUserGroup),
  SetEveryoneUserGroup(SetEveryoneUserGroup),

  // ==== PERMISSIONS ====
  UpdateUserAdmin(UpdateUserAdmin),
  UpdateUserBasePermissions(UpdateUserBasePermissions),
  UpdatePermissionOnResourceType(UpdatePermissionOnResourceType),
  UpdatePermissionOnTarget(UpdatePermissionOnTarget),

  // ==== TAG ====
  CreateTag(CreateTag),
  DeleteTag(DeleteTag),
  RenameTag(RenameTag),
  UpdateTagColor(UpdateTagColor),

  // ==== VARIABLE ====
  CreateVariable(CreateVariable),
  UpdateVariableValue(UpdateVariableValue),
  UpdateVariableDescription(UpdateVariableDescription),
  UpdateVariableIsSecret(UpdateVariableIsSecret),
  DeleteVariable(DeleteVariable),

  // ==== PROVIDER ====
  CreateGitProviderAccount(CreateGitProviderAccount),
  UpdateGitProviderAccount(UpdateGitProviderAccount),
  DeleteGitProviderAccount(DeleteGitProviderAccount),
  #[serde(alias = "CreateDockerRegistryAccount")]
  #[strum_discriminants(serde(
    alias = "CreateDockerRegistryAccount"
  ))]
  CreateImageRegistryAccount(CreateImageRegistryAccount),
  #[serde(alias = "UpdateDockerRegistryAccount")]
  #[strum_discriminants(serde(
    alias = "UpdateDockerRegistryAccount"
  ))]
  UpdateImageRegistryAccount(UpdateImageRegistryAccount),
  #[serde(alias = "DeleteDockerRegistryAccount")]
  #[strum_discriminants(serde(
    alias = "DeleteDockerRegistryAccount"
  ))]
  DeleteImageRegistryAccount(DeleteImageRegistryAccount),

  // ==== ALERT ====
  CloseAlert(CloseAlert),
}

pub fn router() -> Router {
  authenticated::<true>(
    Router::new()
      .route("/", post(handler))
      .route("/{variant}", post(variant_handler)),
  )
}

async fn variant_handler(
  user: Extension<User>,
  Path(Variant { variant }): Path<Variant>,
  Json(params): Json<serde_json::Value>,
) -> mogh_error::Result<axum::response::Response> {
  let req: WriteRequest = serde_json::from_value(json!({
    "type": variant,
    "params": params,
  }))
  .map_err(|e| {
    // No such method (nor alias of one, the discriminants mirror
    // the serde aliases): 404. Else its params don't parse: 400.
    if serde_json::from_value::<WriteRequestMethod>(json!(variant))
      .is_err()
    {
      anyhow!("Unknown write method '{variant}'")
        .status_code(StatusCode::NOT_FOUND)
    } else {
      anyhow::Error::new(e)
        .context("Invalid request")
        .status_code(StatusCode::BAD_REQUEST)
    }
  })?;
  handler(user, Json(req)).await
}

async fn handler(
  Extension(user): Extension<User>,
  Json(request): Json<WriteRequest>,
) -> mogh_error::Result<axum::response::Response> {
  let res = tokio::spawn(task(request, user))
    .await
    .context("failure in spawned task");

  res?
}

async fn task(
  request: WriteRequest,
  user: User,
) -> mogh_error::Result<axum::response::Response> {
  let task_id = Uuid::new_v4();
  let method: WriteRequestMethod = (&request).into();

  let user_id = user.id.clone();
  let username = user.username.clone();

  if !matches!(
    request,
    WriteRequest::SetLastSeenUpdate(_)
      | WriteRequest::PushRecentlyViewed(_)
  ) {
    info!(
      task_id = task_id.to_string(),
      method = method.to_string(),
      user_id,
      username,
      "WRITE REQUEST",
    );
  }

  let res = request.resolve(&WriteArgs { user }).await;

  if let Err(e) = &res {
    warn!(
      task_id = task_id.to_string(),
      method = method.to_string(),
      user_id,
      username,
      "WRITE REQUEST | ERROR: {:#}",
      e.error
    );
  }

  res.map(|res| res.0).map_err(marked_status)
}

#[cfg(test)]
mod tests {
  use super::*;

  async fn variant_status(
    variant: &str,
    params: serde_json::Value,
  ) -> StatusCode {
    variant_handler(
      Extension(User::default()),
      Path(Variant {
        variant: variant.to_string(),
      }),
      Json(params),
    )
    .await
    .unwrap_err()
    .status
  }

  #[tokio::test]
  async fn unknown_methods_are_404_invalid_params_400() {
    let status = variant_status("CreateNothing", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let status = variant_status("CreateTag", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Aliases are methods too.
    let status =
      variant_status("DeleteDockerRegistryAccount", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
  }
}
