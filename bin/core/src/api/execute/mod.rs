use std::pin::Pin;

use anyhow::{Context, anyhow};
use axum::{Extension, Router, extract::Path, routing::post};
use axum_extra::{TypedHeader, headers::ContentType};
use database::mungos::by_id::find_one_by_id;
use formatting::format_serror;
use futures_util::future::join_all;
use komodo_client::{
  api::execute::*,
  entities::{
    Operation, permission::PermissionLevel, resource::ResourceQuery,
    update::Update, user::User,
  },
};
use mogh_error::Json;
use mogh_error::JsonString;
use mogh_error::{AddStatusCodeError, StatusCode};
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use serde_json::json;
use strum::{Display, EnumDiscriminants};
use typeshare::typeshare;
use uuid::Uuid;

use crate::{
  auth::authenticated,
  helpers::{
    query::get_all_tags,
    status::marked_status,
    update::{
      check_execution_target, create_execution_update, mask_secrets,
      push_masked_error_log, update_update,
    },
  },
  resource::{KomodoResource, list_full_for_user_using_pattern},
  stack::mask::SecretMasker,
  state::db_client,
};

mod action;
mod alerter;
mod build;
mod deployment;
mod maintenance;
mod procedure;
mod repo;
mod server;
mod stack;
mod swarm;
mod sync;

use super::Variant;

pub struct ExecuteArgs {
  /// The task id.
  /// Unique for every '/execute' call.
  pub task_id: Uuid,
  pub user: User,
  pub update: Update,
}

#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Resolve, EnumDiscriminants,
)]
#[strum_discriminants(
  name(ExecuteRequestMethod),
  derive(Display, Deserialize)
)]
#[args(ExecuteArgs)]
#[response(JsonString)]
#[error(mogh_error::Error)]
#[serde(tag = "type", content = "params")]
pub enum ExecuteRequest {
  // ==== STACK ====
  DeployStack(DeployStack),
  BatchDeployStack(BatchDeployStack),
  DeployStackIfChanged(DeployStackIfChanged),
  BatchDeployStackIfChanged(BatchDeployStackIfChanged),
  PullStack(PullStack),
  BatchPullStack(BatchPullStack),
  StartStack(StartStack),
  RestartStack(RestartStack),
  StopStack(StopStack),
  PauseStack(PauseStack),
  UnpauseStack(UnpauseStack),
  DestroyStack(DestroyStack),
  BatchDestroyStack(BatchDestroyStack),
  RunStackService(RunStackService),

  // ==== DEPLOYMENT ====
  Deploy(Deploy),
  BatchDeploy(BatchDeploy),
  PullDeployment(PullDeployment),
  StartDeployment(StartDeployment),
  RestartDeployment(RestartDeployment),
  PauseDeployment(PauseDeployment),
  UnpauseDeployment(UnpauseDeployment),
  StopDeployment(StopDeployment),
  DestroyDeployment(DestroyDeployment),
  BatchDestroyDeployment(BatchDestroyDeployment),

  // ==== BUILD ====
  RunBuild(RunBuild),
  BatchRunBuild(BatchRunBuild),
  CancelBuild(CancelBuild),

  // ==== REPO ====
  CloneRepo(CloneRepo),
  BatchCloneRepo(BatchCloneRepo),
  PullRepo(PullRepo),
  BatchPullRepo(BatchPullRepo),
  BuildRepo(BuildRepo),
  BatchBuildRepo(BatchBuildRepo),
  CancelRepoBuild(CancelRepoBuild),

  // ==== PROCEDURE ====
  RunProcedure(RunProcedure),
  BatchRunProcedure(BatchRunProcedure),
  CancelProcedure(CancelProcedure),

  // ==== ACTION ====
  RunAction(RunAction),
  BatchRunAction(BatchRunAction),
  CancelAction(CancelAction),

  // ==== SYNC ====
  RunSync(RunSync),

  // ==== ALERTER ====
  TestAlerter(TestAlerter),
  SendAlert(SendAlert),

  // ==== SERVER ====
  StartContainer(StartContainer),
  RestartContainer(RestartContainer),
  PauseContainer(PauseContainer),
  UnpauseContainer(UnpauseContainer),
  StopContainer(StopContainer),
  DestroyContainer(DestroyContainer),
  StartAllContainers(StartAllContainers),
  RestartAllContainers(RestartAllContainers),
  PauseAllContainers(PauseAllContainers),
  UnpauseAllContainers(UnpauseAllContainers),
  StopAllContainers(StopAllContainers),
  PruneContainers(PruneContainers),
  DeleteNetwork(DeleteNetwork),
  PruneNetworks(PruneNetworks),
  DeleteImage(DeleteImage),
  PruneImages(PruneImages),
  DeleteVolume(DeleteVolume),
  PruneVolumes(PruneVolumes),
  PruneDockerBuilders(PruneDockerBuilders),
  PruneBuildx(PruneBuildx),
  PruneSystem(PruneSystem),

  // ==== SWARM ====
  RemoveSwarmNodes(RemoveSwarmNodes),
  UpdateSwarmNode(UpdateSwarmNode),
  RemoveSwarmStacks(RemoveSwarmStacks),
  RemoveSwarmServices(RemoveSwarmServices),
  CreateSwarmConfig(CreateSwarmConfig),
  RotateSwarmConfig(RotateSwarmConfig),
  RemoveSwarmConfigs(RemoveSwarmConfigs),
  CreateSwarmSecret(CreateSwarmSecret),
  RotateSwarmSecret(RotateSwarmSecret),
  RemoveSwarmSecrets(RemoveSwarmSecrets),

  // ==== MAINTENANCE ====
  ClearRepoCache(ClearRepoCache),
  BackupCoreDatabase(BackupCoreDatabase),
  GlobalAutoUpdate(GlobalAutoUpdate),
  RotateAllServerKeys(RotateAllServerKeys),
  RotateCoreKeys(RotateCoreKeys),
  RotateEncryptionKey(RotateEncryptionKey),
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
) -> mogh_error::Result<(TypedHeader<ContentType>, String)> {
  let req: ExecuteRequest = serde_json::from_value(json!({
    "type": variant,
    "params": params,
  }))
  .map_err(|e| {
    // No such method: 404. Else its params don't parse: 400.
    if serde_json::from_value::<ExecuteRequestMethod>(json!(variant))
      .is_err()
    {
      anyhow!("Unknown execute method '{variant}'")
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
  Json(request): Json<ExecuteRequest>,
) -> mogh_error::Result<(TypedHeader<ContentType>, String)> {
  let res = match inner_handler(request, user)
    .await
    .map_err(|e| marked_status(e.into()))?
  {
    ExecutionResult::Single(update) => serde_json::to_string(&update)
      .context("Failed to serialize Update")?,
    ExecutionResult::Batch(res) => res,
  };
  Ok((TypedHeader(ContentType::json()), res))
}

#[typeshare(serialized_as = "Update")]
type BoxUpdate = Box<Update>;

pub enum ExecutionResult {
  Single(BoxUpdate),
  /// The batch contents will be pre serialized here
  Batch(String),
}

pub fn inner_handler(
  request: ExecuteRequest,
  user: User,
) -> Pin<
  Box<
    dyn std::future::Future<Output = anyhow::Result<ExecutionResult>>
      + Send,
  >,
> {
  Box::pin(async move {
    let task_id = Uuid::new_v4();

    // Refuse the user before looking into, or recording, anything.
    let target = check_execution_target(&request, &user).await?;

    // Need to validate no cancel is active before any update is created.
    // This ensures no double update created if Cancel is called more than once for the same request.
    build::validate_cancel_build(&request).await?;
    repo::validate_cancel_repo_build(&request).await?;
    // An update_id to cancel must exist: 404, not a failed Update.
    action::validate_cancel_action(&request).await?;

    let update = create_execution_update(target, &user).await?;

    // This will be the case for the Batch exections,
    // they don't have their own updates.
    // The batch calls also call "inner_handler" themselves,
    // and in their case will spawn tasks, so that isn't necessary
    // here either.
    if update.operation == Operation::None {
      return Ok(ExecutionResult::Batch(
        task(task_id, request, user, update).await?,
      ));
    }

    // Spawn a task for the execution which continues
    // running after this method returns.
    let handle =
      tokio::spawn(task(task_id, request, user, update.clone()));

    // Spawns another task to monitor the first for failures,
    // and add the log to Update about it (which primary task can't do because it errored out)
    tokio::spawn({
      let update_id = update.id.clone();
      async move {
        let (warning, stage, error) = match handle.await {
          Ok(Err(e)) => (
            format!("/execute request task error: {e:#}"),
            "Task Error",
            format_serror(&e.into()),
          ),
          Err(e) => (
            format!("/execute request spawn error: {e:?}"),
            "Spawn Error",
            format!("{e:#?}"),
          ),
          _ => return,
        };
        // The error can quote secret values,
        // see [push_masked_error_log].
        let masker = SecretMasker::load().await;
        warn!(
          api = "Execute",
          task_id = task_id.to_string(),
          "{}",
          mask_secrets(&masker, &warning),
        );
        let res = async {
          // Nothing to do if update was never actually created,
          // which is the case when the id is empty.
          if update_id.is_empty() {
            return Ok(());
          }
          let mut update =
            find_one_by_id(&db_client().updates, &update_id)
              .await
              .context("Failed to query to db")?
              .context("No Update exists with given id")?;
          push_masked_error_log(&mut update, &masker, stage, error);
          update.finalize();
          update_update(update).await
        }
        .await;

        if let Err(e) = res {
          warn!(
            api = "Execute",
            task_id = task_id.to_string(),
            update_id,
            "Failed to modify Update with task error log | {e:#}"
          );
        }
      }
    });

    Ok(ExecutionResult::Single(update.into()))
  })
}

async fn task(
  id: Uuid,
  request: ExecuteRequest,
  user: User,
  update: Update,
) -> anyhow::Result<String> {
  let method: ExecuteRequestMethod = (&request).into();

  let user_id = user.id.clone();
  let username = user.username.clone();

  info!(
    api = "Execute",
    task_id = id.to_string(),
    method = method.to_string(),
    user_id,
    username,
    "EXECUTE REQUEST",
  );

  let res = match request
    .resolve(&ExecuteArgs {
      user,
      update,
      task_id: id,
    })
    .await
  {
    Err(e) => Err(e.error),
    Ok(JsonString::Err(e)) => Err(
      anyhow::Error::from(e).context("failed to serialize response"),
    ),
    Ok(JsonString::Ok(res)) => Ok(res),
  };

  if let Err(e) = &res {
    // The error can quote secret values,
    // see [push_masked_error_log].
    let error =
      mask_secrets(&SecretMasker::load().await, &format!("{e:#}"));
    warn!(
      api = "Execute",
      task_id = id.to_string(),
      method = method.to_string(),
      user_id,
      username,
      "EXECUTE REQUEST | ERROR: {error}"
    );
  }

  res
}

trait BatchExecute {
  type Resource: KomodoResource;
  /// Takes `&self` so the batch request can pass any
  /// per run overrides down to the single executions.
  fn single_request(&self, name: String) -> ExecuteRequest;
}

#[instrument("BatchExecute", skip(batch, user))]
async fn batch_execute<E: BatchExecute>(
  batch: &E,
  pattern: &str,
  tags: &[String],
  user: &User,
) -> anyhow::Result<BatchExecutionResponse> {
  let all_tags = if tags.is_empty() {
    vec![]
  } else {
    get_all_tags(None).await?
  };

  let resources = list_full_for_user_using_pattern::<E::Resource>(
    pattern,
    ResourceQuery {
      tags: tags.to_vec(),
      ..Default::default()
    },
    None,
    None,
    user,
    PermissionLevel::Execute.into(),
    &all_tags,
  )
  .await?;

  let futures = resources.into_iter().map(|resource| {
    let user = user.clone();
    let request = batch.single_request(resource.name.clone());
    async move {
      inner_handler(request, user)
        .await
        .map(|r| {
          let ExecutionResult::Single(update) = r else {
            unreachable!()
          };
          update
        })
        .map_err(|e| BatchExecutionResponseItemErr {
          name: resource.name,
          error: e.into(),
        })
        .into()
    }
  });
  Ok(join_all(futures).await)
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
    let status = variant_status("RunNothing", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let status = variant_status("RunAction", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
  }
}
