//! What an execution is about, checked before it runs: its
//! [Operation] and [ResourceTarget], the permission the user needs on
//! it, and the in progress Update made for it.

use komodo_client::entities::{
  Operation, ResourceTarget, action::Action, alerter::Alerter,
  build::Build, deployment::Deployment, permission::PermissionLevel,
  procedure::Procedure, repo::Repo, server::Server, stack::Stack,
  swarm::Swarm, sync::ResourceSync, update::Update, user::User,
};

use crate::{
  helpers::{
    status::forbidden,
    update::{add_update_without_send, make_update},
  },
  permission::get_check_permissions,
};

use super::{ExecuteRequest, validate_request};

pub async fn init_execution_update(
  request: &ExecuteRequest,
  user: &User,
) -> anyhow::Result<Update> {
  let target = check_execution_target(request, user).await?;
  validate_request(request, user).await?;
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
      (CancelDeploy, Deployment, deployment),
      (PullDeployment, Deployment, deployment),
      (StartDeployment, Deployment, deployment),
      (RestartDeployment, Deployment, deployment),
      (PauseDeployment, Deployment, deployment),
      (UnpauseDeployment, Deployment, deployment),
      (StopDeployment, Deployment, deployment),
      (DestroyDeployment, Deployment, deployment),
      // Stack
      (CancelStackDeploy, Stack, stack),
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
    // Needs no permission on a resource: validate_request checks
    // it has Alerters to send to, which the user may Execute.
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
