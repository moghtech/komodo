use std::time::Duration;

use anyhow::anyhow;
use database::encryption::FieldId;
use database::mungos::mongodb::Collection;
use futures_util::{TryStreamExt, stream::FuturesUnordered};
use komodo_client::{
  api::execute::{Execution, SendAlert},
  entities::{
    Operation, ResourceTarget, ResourceTargetVariant,
    action::Action,
    alerter::Alerter,
    build::Build,
    deployment::Deployment,
    permission::{PermissionLevel, PermissionLevelAndSpecifics},
    procedure::{
      PartialProcedureConfig, Procedure, ProcedureConfig,
      ProcedureConfigDiff, ProcedureListItem, ProcedureListItemInfo,
      ProcedureQuerySpecifics, ProcedureState,
    },
    repo::Repo,
    resource::Resource,
    server::Server,
    stack::Stack,
    swarm::Swarm,
    sync::ResourceSync,
    update::Update,
    user::User,
  },
};

use crate::{
  config::core_config,
  encryption::PROCEDURE_WEBHOOK_SECRET,
  helpers::{
    query::{StateRuns, get_last_run_at, get_procedure_state},
    status::{bad_request, forbidden},
    update::UpdateRun,
  },
  schedule::{
    cancel_schedule, get_schedule_item_info, update_schedule,
    validate_update_schedule,
  },
  state::{action_states, db_client, procedure_state_cache},
};

use super::build::resource_ids;

impl super::KomodoResource for Procedure {
  type Config = ProcedureConfig;
  type PartialConfig = PartialProcedureConfig;
  type ConfigDiff = ProcedureConfigDiff;
  type Info = ();
  type ListItem = ProcedureListItem;
  type QuerySpecifics = ProcedureQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Procedure
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Procedure(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(PROCEDURE_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (PROCEDURE_WEBHOOK_SECRET, secret))
      .collect()
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().procedures
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.procedures
  }

  async fn to_list_item(
    procedure: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let (state, last_run_at) = tokio::join!(
      get_procedure_state(&procedure.id),
      get_last_run_at(&PROCEDURE_LAST_RUNS, &procedure.id)
    );
    let (next_scheduled_run, schedule_error) = get_schedule_item_info(
      &ResourceTarget::Procedure(procedure.id.clone()),
    );
    ProcedureListItem {
      name: procedure.name,
      id: procedure.id,
      template: procedure.template,
      tags: procedure.tags,
      resource_type: ResourceTargetVariant::Procedure,
      info: ProcedureListItemInfo {
        stages: procedure.config.stages.len() as i64,
        state,
        last_run_at: last_run_at.unwrap_or(None),
        next_scheduled_run,
        schedule_error,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .procedure
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateProcedure
  }

  fn user_can_create(user: &User) -> bool {
    user.admin || !core_config().disable_non_admin_create
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user, None).await
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    update_schedule(created);
    refresh_procedure_state(&created.id).await;
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateProcedure
  }

  async fn validate_update_config(
    id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user, Some(id)).await?;
    if config.schedule.is_some() || config.schedule_format.is_some() {
      let current = super::get::<Procedure>(id).await?;
      validate_update_schedule(
        config.schedule.as_deref(),
        config.schedule_format,
        &current.config.schedule,
        current.config.schedule_format,
      )?;
    }
    Ok(())
  }

  async fn post_update(
    updated: &Self,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    Self::post_create(updated, update).await
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameProcedure
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteProcedure
  }

  async fn pre_delete(
    _resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    cancel_schedule(&ResourceTarget::Procedure(resource.id.clone()));
    procedure_state_cache().remove(&resource.id).await;
    Ok(())
  }
}

#[instrument("ValidateProcedureConfig", skip_all)]
async fn validate_config(
  config: &mut PartialProcedureConfig,
  user: &User,
  id: Option<&str>,
) -> anyhow::Result<()> {
  let Some(stages) = &mut config.stages else {
    return Ok(());
  };
  for stage in stages {
    for exec in &mut stage.executions {
      if let Some(reason) = refused_stage(&exec.execution) {
        return Err(bad_request(reason));
      }
      // Each stage runs as the admin Procedure user, so the
      // permission the request itself needs is only checked here.
      let required = stage_permission(&exec.execution);
      macro_rules! check_execution_perms {
        (
          execute: [$(($Variant:ident, $Type:ident, $field:ident)),* $(,)?],
          batch_admin: [$($BatchVariant:ident),* $(,)?],
          admin_only: [$(($AdminVariant:ident, $msg:literal)),* $(,)?],
        ) => {
          match &mut exec.execution {
            $(
              Execution::$Variant(params) => {
                let resource = super::get_check_permissions::<$Type>(
                  &params.$field,
                  user,
                  required.clone(),
                )
                .await?;
                params.$field = resource.id;
              }
            )*
            $(
              Execution::$BatchVariant(_params) => {
                if !user.admin {
                  return Err(forbidden(
                    "Non admin user cannot configure Batch executions"
                  ));
                }
              }
            )*
            $(
              Execution::$AdminVariant(_params) => {
                if !user.admin {
                  return Err(forbidden($msg));
                }
              }
            )*
            // Special: self-referential procedure check
            Execution::RunProcedure(params) => {
              let procedure = super::get_check_permissions::<Procedure>(
                &params.procedure,
                user,
                PermissionLevel::Execute.into(),
              )
              .await?;
              match id {
                Some(id) if procedure.id == id => {
                  return Err(anyhow!(
                    "Cannot have self-referential procedure"
                  ));
                }
                _ => {}
              }
              params.procedure = procedure.id;
            }
            // Special: CommitSync uses Write permission
            Execution::CommitSync(params) => {
              let sync = super::get_check_permissions::<ResourceSync>(
                &params.sync,
                user,
                required.clone(),
              )
              .await?;
              params.sync = sync.id;
            }
            // Special: SendAlert checks a Vec of alerters
            Execution::SendAlert(params) => {
              if let Some(refusal) =
                send_alert_stage_refusal(params, user)
              {
                return Err(forbidden(refusal));
              }
              params.alerters = params
                .alerters
                .iter()
                .map(async |alerter| {
                  let id = super::get_check_permissions::<Alerter>(
                    alerter,
                    user,
                    PermissionLevel::Execute.into(),
                  )
                  .await?
                  .id;
                  anyhow::Ok(id)
                })
                .collect::<FuturesUnordered<_>>()
                .try_collect::<Vec<_>>()
                .await?;
            }
            Execution::None(_) | Execution::Sleep(_) => {}
            // Refused above
            Execution::CreateSwarmSecret(_)
            | Execution::RotateSwarmSecret(_) => {}
          }
        };
      }
      check_execution_perms!(
        execute: [
          // Action
          (RunAction, Action, action),
          (CancelAction, Action, action),
          // Procedure
          (CancelProcedure, Procedure, procedure),
          // Build
          (RunBuild, Build, build),
          (CancelBuild, Build, build),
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
          // Repo
          (CloneRepo, Repo, repo),
          (PullRepo, Repo, repo),
          (BuildRepo, Repo, repo),
          (CancelRepoBuild, Repo, repo),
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
          // Resource Sync
          (RunSync, ResourceSync, sync),
          // Stack
          (DeployStack, Stack, stack),
          (DeployStackIfChanged, Stack, stack),
          (CancelStackDeploy, Stack, stack),
          (PullStack, Stack, stack),
          (StartStack, Stack, stack),
          (RestartStack, Stack, stack),
          (PauseStack, Stack, stack),
          (UnpauseStack, Stack, stack),
          (StopStack, Stack, stack),
          (DestroyStack, Stack, stack),
          // Also needs Terminal, see stage_permission
          (RunStackService, Stack, stack),
          // Alerter
          (TestAlerter, Alerter, alerter),
          // Swarm
          (RemoveSwarmNodes, Swarm, swarm),
          (UpdateSwarmNode, Swarm, swarm),
          (RemoveSwarmStacks, Swarm, swarm),
          (RemoveSwarmServices, Swarm, swarm),
          (CreateSwarmConfig, Swarm, swarm),
          (RotateSwarmConfig, Swarm, swarm),
          (RemoveSwarmConfigs, Swarm, swarm),
          (RemoveSwarmSecrets, Swarm, swarm),
        ],
        batch_admin: [
          BatchRunProcedure,
          BatchRunAction,
          BatchRunBuild,
          BatchDeploy,
          BatchDestroyDeployment,
          BatchCloneRepo,
          BatchPullRepo,
          BatchBuildRepo,
          BatchDeployStack,
          BatchDeployStackIfChanged,
          BatchPullStack,
          BatchDestroyStack,
        ],
        admin_only: [
          (ClearRepoCache, "Non admin user cannot clear repo cache"),
          (BackupCoreDatabase, "Non admin user cannot trigger core database backup"),
          (GlobalAutoUpdate, "Non admin user cannot trigger global auto update"),
          (RotateAllServerKeys, "Non admin user cannot trigger rotate all server keys"),
          (RotateCoreKeys, "Non admin user cannot trigger rotate core keys"),
          (RotateEncryptionKey, "Non admin user cannot trigger rotate encryption key"),
        ],
      );
    }
  }

  Ok(())
}

/// The executions a Procedure refuses as a stage, with why.
/// Checked on save, and again before a run for the Procedures
/// saved before the check.
pub fn refused_stage(execution: &Execution) -> Option<&'static str> {
  match execution {
    Execution::CreateSwarmSecret(_)
    | Execution::RotateSwarmSecret(_) => Some(
      "A Procedure cannot create or rotate a Swarm secret: the secret data would be stored in plain text in the Procedure config, visible to every user with Read on the Procedure, and written to the logs of each run. Use CreateSwarmSecret / RotateSwarmSecret directly instead.",
    ),
    _ => None,
  }
}

/// A SendAlert stage the user may not save. The stage runs as the
/// admin Procedure user, for whom an empty Alerter list means every
/// Alerter taking Custom alerts, while a SendAlert of the user's own
/// only reaches the Alerters they may Execute. The listed Alerters
/// are checked one by one, so only an admin may leave it empty.
fn send_alert_stage_refusal(
  params: &SendAlert,
  user: &User,
) -> Option<&'static str> {
  (params.alerters.is_empty() && !user.admin).then_some(
    "A SendAlert stage must list the Alerters to send to. Left empty, it sends to every Alerter, which only an admin may configure.",
  )
}

/// The permission a user needs on the target of a stage to put it
/// in a Procedure: what running the execution directly needs. The
/// stage runs as the admin Procedure user, so nothing checks it later.
fn stage_permission(
  execution: &Execution,
) -> PermissionLevelAndSpecifics {
  match execution {
    // Runs a command in a new container of the service,
    // which the request gates like a terminal.
    Execution::RunStackService(_) => {
      PermissionLevel::Execute.terminal()
    }
    // Commits to the sync's file / repo.
    Execution::CommitSync(_) => PermissionLevel::Write.into(),
    _ => PermissionLevel::Execute.into(),
  }
}

pub fn spawn_procedure_state_refresh_loop() {
  tokio::spawn(async move {
    loop {
      refresh_procedure_state_cache().await;
      tokio::time::sleep(Duration::from_secs(60)).await;
    }
  });
}

pub async fn refresh_procedure_state_cache() {
  let _ = async {
    let ids = resource_ids(&db_client().procedures).await?;
    let cache = procedure_state_cache();
    for id in ids {
      let state = get_procedure_state_from_db(&id).await;
      cache.insert(id, state).await;
    }
    anyhow::Ok(())
  }
  .await
  .inspect_err(|e| {
    error!("Failed to refresh Procedure state cache | {e:#}")
  });
}

/// Reads the state of one Procedure back from its Updates.
pub async fn refresh_procedure_state(id: &str) {
  let state = get_procedure_state_from_db(id).await;
  procedure_state_cache().insert(id.to_string(), state).await;
}

/// Records the state a finished RunProcedure leaves its Procedure
/// in: its result, known from its finalized Update without a query.
/// Called before the Update's final broadcast (clients requery the
/// state on it).
pub async fn set_procedure_state(id: &str, finished: &Update) {
  procedure_state_cache()
    .insert(
      id.to_string(),
      procedure_state(Some(&UpdateRun::from(finished))),
    )
    .await;
}

/// The state the latest run gives a Procedure.
fn procedure_state(latest_run: Option<&UpdateRun>) -> ProcedureState {
  match latest_run {
    Some(run) if !run.success => ProcedureState::Failed,
    _ => ProcedureState::Ok,
  }
}

/// The run a Procedure's state is read from: its latest one.
pub const PROCEDURE_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Procedure,
  operations: &[Operation::RunProcedure],
  latest: 1,
  complete_only: false,
};

/// The run a Procedure's last run time is read from: its latest
/// completed one.
pub const PROCEDURE_LAST_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Procedure,
  operations: &[Operation::RunProcedure],
  latest: 1,
  complete_only: true,
};

async fn get_procedure_state_from_db(id: &str) -> ProcedureState {
  async {
    let runs = PROCEDURE_RUNS.read(id).await?;
    anyhow::Ok(procedure_state(runs.first()))
  }
  .await
  .inspect_err(|e| {
    warn!("Failed to get Procedure state for {id} | {e:#}")
  })
  .unwrap_or(ProcedureState::Unknown)
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::permission::SpecificPermission;

  use super::*;

  fn execution(json: serde_json::Value) -> Execution {
    serde_json::from_value(json).unwrap()
  }

  #[test]
  fn empty_send_alert_stage_is_admin_only() {
    let send = |alerters: &[&str]| SendAlert {
      level: Default::default(),
      message: String::from("deployed"),
      details: String::new(),
      alerters: alerters.iter().map(|a| a.to_string()).collect(),
    };
    let user = User::default();
    let admin = User {
      admin: true,
      ..Default::default()
    };
    assert!(send_alert_stage_refusal(&send(&[]), &user).is_some());
    assert!(
      send_alert_stage_refusal(&send(&["ops"]), &user).is_none()
    );
    assert!(send_alert_stage_refusal(&send(&[]), &admin).is_none());
  }

  #[test]
  fn run_stack_service_stage_needs_terminal() {
    let run = execution(serde_json::json!({
      "type": "RunStackService",
      "params": { "stack": "db", "service": "migrate" }
    }));
    let required = stage_permission(&run);
    assert_eq!(required.level, PermissionLevel::Execute);
    assert!(
      required.specific.contains(&SpecificPermission::Terminal)
    );

    // The other Stack executions need Execute alone.
    let deploy = execution(serde_json::json!({
      "type": "DeployStack",
      "params": { "stack": "db" }
    }));
    let required = stage_permission(&deploy);
    assert_eq!(required.level, PermissionLevel::Execute);
    assert!(required.specific.is_empty());

    let commit = execution(serde_json::json!({
      "type": "CommitSync",
      "params": { "sync": "prod" }
    }));
    assert_eq!(
      stage_permission(&commit).level,
      PermissionLevel::Write
    );
  }

  #[test]
  fn swarm_secret_data_stages_are_refused() {
    let create = execution(serde_json::json!({
      "type": "CreateSwarmSecret",
      "params": { "swarm": "prod", "name": "db_password", "data": "S3cr3t!" }
    }));
    let rotate = execution(serde_json::json!({
      "type": "RotateSwarmSecret",
      "params": { "swarm": "prod", "secret": "db_password", "data": "S3cr3t!" }
    }));
    assert!(refused_stage(&create).is_some());
    assert!(refused_stage(&rotate).is_some());

    // Removing secrets, or the Swarm configs, carry no secret data.
    let remove = execution(serde_json::json!({
      "type": "RemoveSwarmSecrets",
      "params": { "swarm": "prod", "secrets": ["db_password"] }
    }));
    let config = execution(serde_json::json!({
      "type": "RotateSwarmConfig",
      "params": { "swarm": "prod", "config": "app", "data": "a = 1" }
    }));
    assert!(refused_stage(&remove).is_none());
    assert!(refused_stage(&config).is_none());
  }
}
