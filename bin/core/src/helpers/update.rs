use std::time::Duration;

use anyhow::Context;
use database::mungos::{
  by_id::{find_one_by_id, update_one_by_id},
  mongodb::bson::to_document,
};
use formatting::format_serror;
use komodo_client::entities::{
  Operation, ResourceTarget,
  action::Action,
  alerter::Alerter,
  build::Build,
  deployment::Deployment,
  komodo_timestamp,
  permission::PermissionLevel,
  procedure::Procedure,
  repo::Repo,
  server::Server,
  stack::Stack,
  swarm::Swarm,
  sync::ResourceSync,
  update::{Log, Update, UpdateListItem, UpdateStatus},
  user::User,
};

use crate::{
  api::execute::ExecuteRequest,
  helpers::status::forbidden,
  permission::get_check_permissions,
  stack::mask::{SecretMasker, mask_stack_logs},
  state::db_client,
};

use super::channel::update_channel;

pub fn make_update(
  target: impl Into<ResourceTarget>,
  operation: Operation,
  user: &User,
) -> Update {
  Update {
    start_ts: komodo_timestamp(),
    target: target.into(),
    operation,
    operator: user.id.clone(),
    success: true,
    ..Default::default()
  }
}

pub async fn add_update(
  mut update: Update,
) -> anyhow::Result<String> {
  fit_update_size(&mut update);
  update.id = db_client()
    .updates
    .insert_one(&update)
    .await
    .context("failed to insert update into db")?
    .inserted_id
    .as_object_id()
    .context("inserted_id is not object id")?
    .to_string();
  let id = update.id.clone();
  let update = update_list_item(update).await?;
  let _ = send_update(update).await;
  Ok(id)
}

pub async fn add_update_without_send(
  update: &Update,
) -> anyhow::Result<String> {
  let mut update = update.clone();
  fit_update_size(&mut update);
  let update = &update;
  let id = db_client()
    .updates
    .insert_one(update)
    .await
    .context("failed to insert update into db")?
    .inserted_id
    .as_object_id()
    .context("inserted_id is not object id")?
    .to_string();
  Ok(id)
}

pub async fn update_update(mut update: Update) -> anyhow::Result<()> {
  fit_update_size(&mut update);
  update_one_by_id(&db_client().updates, &update.id, database::mungos::update::Update::Set(to_document(&update)?), None)
    .await
    .context("failed to update the update on db. the update build process was deleted")?;
  let update = update_list_item(update).await?;
  let _ = send_update(update).await;
  Ok(())
}

/// MongoDB (and the compatible backends) refuse documents over
/// 16 MiB. This leaves room for the rest of the write command.
const MAX_UPDATE_BYTES: usize = 15 * 1024 * 1024;

/// Command output is not limited in size. An Update which would be
/// too large to store (eg. a build logging tens of MB) has its largest
/// log outputs shortened, keeping the start and end of each, rather
/// than failing the write (and with it, the execution).
fn fit_update_size(update: &mut Update) {
  // Cheap upper bound first: most Updates are far below the limit.
  let approx = update
    .logs
    .iter()
    .map(|log| {
      log.stage.len()
        + log.command.len()
        + log.stdout.len()
        + log.stderr.len()
        + 128
    })
    .sum::<usize>()
    + update.prev_toml.len()
    + update.current_toml.len()
    + 4096;
  if approx <= MAX_UPDATE_BYTES {
    return;
  }
  loop {
    let Ok(bytes) = database::bson::to_vec(&*update) else {
      return;
    };
    if bytes.len() <= MAX_UPDATE_BYTES {
      return;
    }
    let excess = bytes.len() - MAX_UPDATE_BYTES;
    let Some(largest) = update
      .logs
      .iter_mut()
      .flat_map(|log| [&mut log.stdout, &mut log.stderr])
      .max_by_key(|output| output.len())
    else {
      return;
    };
    // Nothing worth cutting left, the write fails as it would have.
    if largest.len() <= 64 * 1024 {
      return;
    }
    // Cut a bit more than the excess, for the note left in its place.
    let keep =
      largest.len().saturating_sub(excess + 4096).max(32 * 1024);
    shorten_middle(largest, keep);
  }
}

/// Keeps about `keep` bytes of `output`, half from its start and
/// half from its end, noting how much was removed in between.
fn shorten_middle(output: &mut String, keep: usize) {
  let mut head_end = (keep / 2).min(output.len());
  while !output.is_char_boundary(head_end) {
    head_end -= 1;
  }
  let mut tail_start =
    output.len().saturating_sub(keep / 2).max(head_end);
  while !output.is_char_boundary(tail_start) {
    tail_start += 1;
  }
  let removed = tail_start - head_end;
  if removed == 0 {
    return;
  }
  *output = format!(
    "{}\n\n... {removed} bytes of output removed: too large to store ...\n\n{}",
    &output[..head_end],
    &output[tail_start..]
  );
}

async fn update_list_item(
  update: Update,
) -> anyhow::Result<UpdateListItem> {
  let username = if User::is_service_user(&update.operator) {
    update.operator.clone()
  } else {
    find_one_by_id(&db_client().users, &update.operator)
      .await
      .context("failed to query mongo for user")?
      .with_context(|| {
        format!("no user found with id {}", update.operator)
      })?
      .username
  };
  let update = UpdateListItem {
    id: update.id,
    operation: update.operation,
    start_ts: update.start_ts,
    success: update.success,
    operator: update.operator,
    target: update.target,
    status: update.status,
    version: update.version,
    other_data: update.other_data,
    username,
  };
  Ok(update)
}

async fn send_update(update: UpdateListItem) -> anyhow::Result<()> {
  update_channel().sender.lock().await.send(update)?;
  Ok(())
}

pub async fn init_execution_update(
  request: &ExecuteRequest,
  user: &User,
) -> anyhow::Result<Update> {
  let target = check_execution_target(request, user).await?;
  create_execution_update(target, user).await
}

/// The [Operation] and [ResourceTarget] of an execution, `None` for
/// the batch executions (they have no Update of their own).
///
/// Checks the user may run it: `Execute` on the target resource
/// (and `Terminal` for RunStackService), or admin for the
/// maintenance executions. The execution checks this itself too,
/// but only after its Update is created, and the caller of
/// `/execute` only ever sees that Update. Checking first answers
/// the caller with `403` and leaves no failed Update behind.
pub async fn check_execution_target(
  request: &ExecuteRequest,
  user: &User,
) -> anyhow::Result<Option<(Operation, ResourceTarget)>> {
  macro_rules! init_execution_match {
    (
      resource: [$(($Variant:ident, $ResType:ident, $field:ident)),* $(,)?],
      batch: [$($BatchVariant:ident),* $(,)?],
      stack_service: [$(($StackVariant:ident, $ServiceOp:ident)),* $(,)?],
      system: [$($SysVariant:ident),* $(,)?],
      admin: [$($AdminVariant:ident),* $(,)?],
    ) => {
      match &request {
        $(
          ExecuteRequest::$Variant(data) => (
            Operation::$Variant,
            ResourceTarget::$ResType(
              get_check_permissions::<$ResType>(
                &data.$field,
                user,
                PermissionLevel::Execute.into(),
              )
              .await?
              .id,
            ),
          ),
        )*
        $(
          ExecuteRequest::$BatchVariant(_data) => {
            return Ok(None);
          }
        )*
        $(
          ExecuteRequest::$StackVariant(data) => (
            if !data.services.is_empty() {
              Operation::$ServiceOp
            } else {
              Operation::$StackVariant
            },
            ResourceTarget::Stack(
              get_check_permissions::<Stack>(
                &data.stack,
                user,
                PermissionLevel::Execute.into(),
              )
              .await?
              .id,
            ),
          ),
        )*
        // DeployStackIfChanged doesn't have a service variant
        ExecuteRequest::DeployStackIfChanged(data) => (
          Operation::DeployStack,
          ResourceTarget::Stack(
            get_check_permissions::<Stack>(
              &data.stack,
              user,
              PermissionLevel::Execute.into(),
            )
            .await?
            .id,
          ),
        ),
        // RunStackService runs a command in the container,
        // it needs Terminal too.
        ExecuteRequest::RunStackService(data) => (
          Operation::RunStackService,
          ResourceTarget::Stack(
            get_check_permissions::<Stack>(
              &data.stack,
              user,
              PermissionLevel::Execute.terminal(),
            )
            .await?
            .id,
          ),
        ),
        $(
          ExecuteRequest::$SysVariant(_data) => {
            (Operation::$SysVariant, ResourceTarget::system())
          }
        )*
        $(
          ExecuteRequest::$AdminVariant(_data) => {
            if !user.admin {
              return Err(forbidden("This method is admin only."));
            }
            (Operation::$AdminVariant, ResourceTarget::system())
          }
        )*
      }
    };
  }

  let (operation, target) = init_execution_match!(
    resource: [
      // Swarm
      (RemoveSwarmNodes, Swarm, swarm),
      (UpdateSwarmNode, Swarm, swarm),
      (RemoveSwarmStacks, Swarm, swarm),
      (RemoveSwarmServices, Swarm, swarm),
      (CreateSwarmConfig, Swarm, swarm),
      (RotateSwarmConfig, Swarm, swarm),
      (RemoveSwarmConfigs, Swarm, swarm),
      (CreateSwarmSecret, Swarm, swarm),
      (RotateSwarmSecret, Swarm, swarm),
      (RemoveSwarmSecrets, Swarm, swarm),
      // Server
      (StartContainer, Server, server),
      (RestartContainer, Server, server),
      (PauseContainer, Server, server),
      (UnpauseContainer, Server, server),
      (StopContainer, Server, server),
      (DestroyContainer, Server, server),
      (StartAllContainers, Server, server),
      (RestartAllContainers, Server, server),
      (PauseAllContainers, Server, server),
      (UnpauseAllContainers, Server, server),
      (StopAllContainers, Server, server),
      (PruneContainers, Server, server),
      (DeleteNetwork, Server, server),
      (PruneNetworks, Server, server),
      (DeleteImage, Server, server),
      (PruneImages, Server, server),
      (DeleteVolume, Server, server),
      (PruneVolumes, Server, server),
      (PruneDockerBuilders, Server, server),
      (PruneBuildx, Server, server),
      (PruneSystem, Server, server),
      // Deployment
      (Deploy, Deployment, deployment),
      (PullDeployment, Deployment, deployment),
      (StartDeployment, Deployment, deployment),
      (RestartDeployment, Deployment, deployment),
      (PauseDeployment, Deployment, deployment),
      (UnpauseDeployment, Deployment, deployment),
      (StopDeployment, Deployment, deployment),
      (DestroyDeployment, Deployment, deployment),
      // Build
      (RunBuild, Build, build),
      (CancelBuild, Build, build),
      // Repo
      (CloneRepo, Repo, repo),
      (PullRepo, Repo, repo),
      (BuildRepo, Repo, repo),
      (CancelRepoBuild, Repo, repo),
      // Procedure
      (RunProcedure, Procedure, procedure),
      (CancelProcedure, Procedure, procedure),
      // Action
      (RunAction, Action, action),
      (CancelAction, Action, action),
      // Resource Sync
      (RunSync, ResourceSync, sync),
      // Alerter
      (TestAlerter, Alerter, alerter),
    ],
    batch: [
      BatchDeploy,
      BatchDestroyDeployment,
      BatchRunBuild,
      BatchCloneRepo,
      BatchPullRepo,
      BatchBuildRepo,
      BatchRunProcedure,
      BatchRunAction,
      BatchDeployStack,
      BatchDeployStackIfChanged,
      BatchPullStack,
      BatchDestroyStack,
    ],
    stack_service: [
      (DeployStack, DeployStackService),
      (PullStack, PullStackService),
      (StartStack, StartStackService),
      (RestartStack, RestartStackService),
      (PauseStack, PauseStackService),
      (UnpauseStack, UnpauseStackService),
      (StopStack, StopStackService),
      (DestroyStack, DestroyStackService),
    ],
    // Checks its alerters itself, it may run with none.
    system: [SendAlert],
    admin: [
      ClearRepoCache,
      BackupCoreDatabase,
      GlobalAutoUpdate,
      RotateAllServerKeys,
      RotateCoreKeys,
      RotateEncryptionKey,
    ],
  );

  Ok(Some((operation, target)))
}

/// Creates the in progress Update of an execution checked with
/// [check_execution_target]. A default (empty) Update for the batch
/// executions.
pub async fn create_execution_update(
  target: Option<(Operation, ResourceTarget)>,
  user: &User,
) -> anyhow::Result<Update> {
  let Some((operation, target)) = target else {
    return Ok(Default::default());
  };

  let mut update = make_update(target, operation, user);
  update.in_progress();

  // Don't actually send it here, let the handlers send it after they can set action state.
  update.id = add_update_without_send(&update).await?;

  Ok(update)
}

pub async fn poll_update_until_complete(
  update_id: &str,
) -> anyhow::Result<Update> {
  loop {
    tokio::time::sleep(Duration::from_secs(1)).await;
    let update = find_one_by_id(&db_client().updates, update_id)
      .await?
      .context("No update found at given ID")?;
    if matches!(update.status, UpdateStatus::Complete) {
      return Ok(update);
    }
  }
}

/// If the call to .resolve returns Err, the update may not be closed.
/// This will ensure it is closed with error log attached.
pub(crate) async fn handle_resolve_result(
  res: anyhow::Result<Update>,
  update_id: &str,
) -> anyhow::Result<Update> {
  match res {
    Ok(res) => Ok(res),
    Err(e) => finalize_update_with_error(update_id, &e).await,
  }
}

/// Finalizes the stored Update of an execution whose `.resolve`
/// returned Err, with the error attached, so it isn't left
/// In Progress (see [handle_resolve_result]).
pub(crate) async fn finalize_update_with_error(
  update_id: &str,
  e: &anyhow::Error,
) -> anyhow::Result<Update> {
  let mut update = find_one_by_id(&db_client().updates, update_id)
    .await
    .context("Failed to query to db")?
    .context("no update exists with given id")?;
  push_masked_error_log(
    &mut update,
    &SecretMasker::load().await,
    "Execution error",
    format_serror(&e.into()),
  );
  update.finalize();
  update_update(update.clone()).await?;
  Ok(update)
}

/// Pushes the error log of a failed execution to its Update.
///
/// The error can quote what the execution worked on, which may hold
/// secret values in plaintext (eg. an error from Periphery about a
/// config Core interpolated), and the Update is readable by every
/// user with Read on its target. So the secrets Core knows are
/// masked, as in the Stack logs (see [mask_stack_logs]), which also
/// adds a warning when they failed to load (`masker`).
pub fn push_masked_error_log(
  update: &mut Update,
  masker: &anyhow::Result<SecretMasker>,
  stage: &str,
  error: String,
) {
  let mut logs = vec![Log::error(stage, error)];
  mask_stack_logs(masker, &mut logs);
  update.logs.extend(logs);
}

/// The text with the secrets Core knows masked (see
/// [push_masked_error_log]), as it is when they failed to load.
pub fn mask_secrets(
  masker: &anyhow::Result<SecretMasker>,
  text: &str,
) -> String {
  match masker {
    Ok(masker) => masker.mask(text),
    Err(_) => text.to_string(),
  }
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use anyhow::anyhow;

  use super::*;

  /// An error quoting a config Core interpolated
  /// is stored with the secret values masked.
  #[test]
  fn execution_error_logs_are_masked() {
    let secrets = HashMap::from([
      (String::from("DB_PASS"), String::from("Tq8[[vR2!")),
      (String::from("API_KEY"), String::from("sk_live_123")),
    ]);
    let error = format_serror(
      &(&anyhow!("DB_PASS=Tq8[[vR2!\nAPI_KEY=sk_live_123")
        .context("Failed to deploy"))
        .into(),
    );
    let mut update = Update::default();
    let masker = Ok(SecretMasker::new(&secrets));
    push_masked_error_log(&mut update, &masker, "Task Error", error);
    assert_eq!(update.logs.len(), 1);
    let log = &update.logs[0];
    assert!(!log.success);
    assert!(
      log.stderr.contains("DB_PASS=<DB_PASS>"),
      "{}",
      log.stderr
    );
    assert!(
      log.stderr.contains("API_KEY=<API_KEY>"),
      "{}",
      log.stderr
    );
    assert!(!log.stderr.contains("sk_live_123"), "{}", log.stderr);
    assert_eq!(
      mask_secrets(&masker, "key sk_live_123"),
      "key <API_KEY>"
    );

    // Without the secrets, the error is kept with a warning after it.
    let mut update = Update::default();
    let failed =
      Err(anyhow!("Failed to query database for variables"));
    push_masked_error_log(
      &mut update,
      &failed,
      "Task Error",
      String::from("error"),
    );
    assert_eq!(update.logs.len(), 2);
    assert_eq!(update.logs[0].stderr, "error");
    assert!(update.logs[1].stderr.contains("may show secret values"));
    assert_eq!(mask_secrets(&failed, "text"), "text");
  }

  #[test]
  fn oversized_update_logs_are_shortened_to_fit() {
    let mut update = Update {
      logs: vec![
        Log::simple("Small", String::from("ok")),
        Log::simple("Build", "é".repeat(10 * 1024 * 1024)),
        Log::error("Push", "x".repeat(2 * 1024 * 1024)),
      ],
      ..Default::default()
    };
    fit_update_size(&mut update);
    let size = database::bson::to_vec(&update).unwrap().len();
    assert!(size <= MAX_UPDATE_BYTES, "{size}");
    // The start and end of the big output are kept, with a note.
    let build = &update.logs[1].stdout;
    assert!(build.starts_with('é') && build.ends_with('é'));
    assert!(build.contains("bytes of output removed"));
    // Small outputs are untouched.
    assert_eq!(update.logs[0].stdout, "ok");

    // An Update under the limit is left as it is.
    let mut small = Update {
      logs: vec![Log::simple("Build", "x".repeat(1024 * 1024))],
      ..Default::default()
    };
    fit_update_size(&mut small);
    assert_eq!(small.logs[0].stdout.len(), 1024 * 1024);
  }
}
