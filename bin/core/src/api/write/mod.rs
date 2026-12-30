use anyhow::Context;
use axum::{Extension, Router, extract::Path, routing::post};
use komodo_client::{api::write::*, entities::user::User};
use mogh_auth_server::{
  AuthImpl,
  middleware::{AuthenticatedAt, require_recent_login},
};
use mogh_error::{Json, Response, Variant};
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use strum::Display;
use strum::EnumDiscriminants;
use typeshare::typeshare;
use uuid::Uuid;

use crate::{
  auth::{KomodoAuthImpl, authenticated},
  helpers::status::marked_status,
};

mod action;
mod alert;
mod alerter;
mod build;
mod builder;
mod credential;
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
  stack::{
    check_stack_for_update_inner, clear_stack_alert_sent_cache,
  },
};

pub struct WriteArgs {
  pub user: User,
  /// When the user logged in, for a request made with a login token
  /// (the auth server's [AuthenticatedAt]). `None` for the
  /// credentials without a login: api keys, signing keys, Action
  /// runs, and the writes Core makes itself (a sync, a webhook). The
  /// writes which widen what a credential or an account lets in need
  /// a recent one (`UpdateApiKey` / `UpdateSigningKey` enabling a key
  /// again, or widening its whitelist; `UpdateUserAdmin` making a
  /// user an admin; `UpdateUserBasePermissions` enabling a disabled
  /// user: [require_recent_login], judged on the stored state), as
  /// the dispatcher asks of the writes minting credentials
  /// ([check_recent_login]).
  pub authenticated_at: Option<u64>,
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
  CreateSigningKeyForServiceUser(CreateSigningKeyForServiceUser),
  DeleteSigningKeyForServiceUser(DeleteSigningKeyForServiceUser),

  // ==== CREDENTIAL ====
  UpdateApiKey(UpdateApiKey),
  UpdateSigningKey(UpdateSigningKey),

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
  authenticated_at: AuthenticatedAt,
  Path(Variant { variant }): Path<Variant>,
  Json(params): Json<serde_json::Value>,
) -> mogh_error::Result<axum::response::Response> {
  // An unknown method (or alias of one) or params which don't
  // parse: 422, naming the field, never a value of the params.
  let req: WriteRequest =
    mogh_error::variant_request(&variant, params)?;
  handler(user, authenticated_at, Json(req)).await
}

async fn handler(
  Extension(user): Extension<User>,
  AuthenticatedAt(authenticated_at): AuthenticatedAt,
  Json(request): Json<WriteRequest>,
) -> mogh_error::Result<axum::response::Response> {
  check_recent_login(&KomodoAuthImpl, &request, authenticated_at)?;
  let res = tokio::spawn(task(request, user, authenticated_at))
    .await
    .context("failure in spawned task");

  res?
}

/// The writes which mint credentials outliving the session which
/// makes them: a service user and its api keys and signing keys, a
/// local user with a password, an onboarding key.
fn mints_credentials(request: &WriteRequest) -> bool {
  matches!(
    request,
    WriteRequest::CreateServiceUser(_)
      | WriteRequest::CreateApiKeyForServiceUser(_)
      | WriteRequest::CreateSigningKeyForServiceUser(_)
      | WriteRequest::CreateLocalUser(_)
      | WriteRequest::CreateOnboardingKey(_)
  )
}

/// Made with a login token (a session), the writes which mint
/// credentials need a login within `reauthentication_window_seconds`,
/// like the account requests of the auth api (D16, K1-1): a stolen or
/// forgotten session can't mint a credential which outlives it. The
/// refusal is the auth api's `403 Reauthentication required ...`
/// (`isReauthenticationRequired` in the typescript client). Api keys,
/// signing keys and Action runs have no login (`authenticated_at` is
/// `None`): they make these as before, as the automation they are.
fn check_recent_login<I: AuthImpl>(
  auth: &I,
  request: &WriteRequest,
  authenticated_at: Option<u64>,
) -> mogh_error::Result<()> {
  if mints_credentials(request) {
    require_recent_login(auth, authenticated_at)
  } else {
    Ok(())
  }
}

async fn task(
  request: WriteRequest,
  user: User,
  authenticated_at: Option<u64>,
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

  let res = request
    .resolve(&WriteArgs {
      user,
      authenticated_at,
    })
    .await;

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
  use mogh_error::StatusCode;
  use serde_json::json;

  use super::*;

  async fn variant_error(
    variant: &str,
    params: serde_json::Value,
  ) -> mogh_error::Error {
    variant_handler(
      Extension(User::default()),
      AuthenticatedAt(None),
      Path(Variant {
        variant: variant.to_string(),
      }),
      Json(params),
    )
    .await
    .unwrap_err()
  }

  /// An unknown method and params which don't parse are both the
  /// caller's error, 422 (mogh_error::variant_request, as the tagged
  /// route answers them): it was 404 / 400 here. The error names the
  /// field, never a value of the params.
  #[tokio::test]
  async fn malformed_requests_are_422_without_their_values() {
    let e = variant_error("CreateNothing", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(format!("{:#}", e.error).contains("CreateNothing"));
    let e = variant_error("CreateTag", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    // Aliases are methods too.
    let e =
      variant_error("DeleteDockerRegistryAccount", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    let e = variant_error(
      "CreateVariable",
      json!({ "name": "DB_PASSWORD", "value": ["hunter2"] }),
    )
    .await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    let e = format!("{:#}", e.error);
    assert!(e.contains("value"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
  }

  /// An auth with the default 15 minute reauthentication window:
  /// the gating reads the window and the jwt validation's leeway.
  struct FifteenMinutes(mogh_auth_server::provider::jwt::JwtProvider);

  impl AuthImpl for FifteenMinutes {
    fn new() -> Self {
      FifteenMinutes(
        mogh_auth_server::provider::jwt::JwtProvider::try_new(
          &[7; 32], 60_000,
        )
        .unwrap(),
      )
    }
    fn get_user(
      &self,
      _user_id: String,
    ) -> mogh_auth_server::DynFuture<
      mogh_error::Result<mogh_auth_server::user::BoxAuthUser>,
    > {
      unimplemented!()
    }
    fn handle_request_authentication(
      &self,
      _auth: mogh_auth_server::RequestAuthentication,
      _ip: std::net::IpAddr,
      _require_user_enabled: bool,
      _req: axum::extract::Request,
    ) -> mogh_auth_server::DynFuture<
      mogh_error::Result<axum::extract::Request>,
    > {
      unimplemented!()
    }
    fn jwt_provider(
      &self,
    ) -> &mogh_auth_server::provider::jwt::JwtProvider {
      &self.0
    }
    fn reauthentication_window_secs(&self) -> u64 {
      900
    }
  }

  fn request(
    variant: &str,
    params: serde_json::Value,
  ) -> WriteRequest {
    mogh_error::variant_request(variant, params).unwrap()
  }

  /// A session (login token) whose login is older than the window
  /// can't mint a lasting credential, with the auth api's refusal; a
  /// fresh one can, and so can an api key or an Action run (no login).
  /// Other writes don't need a recent login (D16).
  #[test]
  fn minting_credentials_needs_a_recent_login() {
    let auth = FifteenMinutes::new();
    let now = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_secs();
    let stale = Some(now - 3_600);
    for minting in [
      request(
        "CreateServiceUser",
        json!({ "username": "ci", "description": "" }),
      ),
      request(
        "CreateApiKeyForServiceUser",
        json!({ "user_id": "ci", "name": "key", "expires": 0 }),
      ),
      request(
        "CreateSigningKeyForServiceUser",
        json!({ "user_id": "ci", "name": "key", "expires": 0 }),
      ),
      request(
        "CreateLocalUser",
        json!({ "username": "local", "password": "a-password" }),
      ),
      request("CreateOnboardingKey", json!({ "name": "onboard" })),
    ] {
      assert!(mints_credentials(&minting), "{minting:?}");
      let e = check_recent_login(&auth, &minting, stale).unwrap_err();
      assert_eq!(e.status, StatusCode::FORBIDDEN);
      assert!(
        e.error.to_string().starts_with("Reauthentication required"),
        "{:#}",
        e.error
      );
      check_recent_login(&auth, &minting, Some(now)).unwrap();
      check_recent_login(&auth, &minting, None).unwrap();
    }
    let other = request("CreateTag", json!({ "name": "tag" }));
    assert!(!mints_credentials(&other));
    check_recent_login(&auth, &other, stale).unwrap();
  }
}
