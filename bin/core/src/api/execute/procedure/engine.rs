use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use formatting::{Color, bold, colored, muted};
use futures_util::{
  FutureExt as _, StreamExt as _, stream::FuturesUnordered,
};
use komodo_client::{
  api::execute::*,
  entities::{
    action::Action, build::Build, deployment::Deployment,
    permission::PermissionLevel, procedure::Procedure, repo::Repo,
    resource::ResourceQuery, stack::Stack, update::Update,
    user::procedure_user,
  },
};
use mogh_resolver::Resolve;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{
  api::{
    execute::{ExecuteRequest, run_inline},
    write::WriteArgs,
  },
  config::core_config,
  helpers::{query::get_all_tags, update::update_update},
  resource::{
    KomodoResource, list_full_for_user_using_pattern, refused_stage,
  },
};

pub async fn execute_procedure(
  procedure: &Procedure,
  update: &Mutex<Update>,
  cancel: CancellationToken,
) -> anyhow::Result<()> {
  // A Procedure saved before its stages were checked can still
  // hold a refused one. Nothing runs, rather than stopping half
  // way, and the stage isn't logged: its config holds secret data.
  if let Some(reason) = procedure
    .config
    .stages
    .iter()
    .filter(|stage| stage.enabled)
    .flat_map(|stage| &stage.executions)
    .filter(|item| item.enabled)
    .find_map(|item| refused_stage(&item.execution))
  {
    return Err(anyhow!(reason));
  }
  for stage in &procedure.config.stages {
    if cancel.is_cancelled() {
      add_line_to_update(
        update,
        &format!(
          "{}: Cancelled before stage: '{}'",
          muted("ERROR"),
          bold(&stage.name)
        ),
      )
      .await;
      return Err(anyhow!("Procedure cancelled before completion"));
    }
    if !stage.enabled {
      continue;
    }
    add_line_to_update(
      update,
      &format!(
        "{}: Executing stage: '{}'",
        muted("INFO"),
        bold(&stage.name)
      ),
    )
    .await;
    let timer = Instant::now();
    execute_procedure_stage(
      stage
        .executions
        .iter()
        .filter(|item| item.enabled)
        .map(|item| item.execution.clone())
        .collect(),
      &procedure.id,
      &procedure.name,
      update,
      &cancel,
    )
    .await
    .with_context(|| {
      format!(
        "Failed stage '{}' execution after {:?}",
        bold(&stage.name),
        timer.elapsed(),
      )
    })?;
    add_line_to_update(
      update,
      &format!(
        "{}: {} stage '{}' execution in {:?}",
        muted("INFO"),
        colored("Finished", Color::Green),
        bold(&stage.name),
        timer.elapsed()
      ),
    )
    .await;
  }

  Ok(())
}

/// Runs the executions of a stage concurrently, each in a task of
/// its own. A cancel of the Procedure stops the waiting: the
/// executions still running go on to their end in the background,
/// their own Updates recording them (stopping one half way would
/// leave its Update In Progress and its work half done), while a
/// Sleep stops at once.
#[instrument("ExecuteProcedureStage", skip_all)]
async fn execute_procedure_stage(
  _executions: Vec<Execution>,
  parent_id: &str,
  parent_name: &str,
  update: &Mutex<Update>,
  cancel: &CancellationToken,
) -> anyhow::Result<()> {
  let mut executions = Vec::with_capacity(_executions.capacity());
  // Expands the batch executions into their matching
  // single executions, and passes through the rest.
  macro_rules! expand_batch_executions {
    ($($Variant:ident),* $(,)?) => {
      for execution in _executions {
        match execution {
          $(
            Execution::$Variant(exec) => {
              extend_batch_execution(
                &exec,
                &exec.pattern,
                &exec.tags,
                &mut executions,
              )
              .await?;
            }
          )*
          execution => executions.push(execution),
        }
      }
    };
  }
  expand_batch_executions!(
    BatchRunAction,
    BatchRunProcedure,
    BatchRunBuild,
    BatchCloneRepo,
    BatchPullRepo,
    BatchBuildRepo,
    BatchDeploy,
    BatchDestroyDeployment,
    BatchDeployStack,
    BatchDeployStackIfChanged,
    BatchPullStack,
    BatchDestroyStack,
  );

  // The Update (with its whole log) is written once for the stage's
  // starts, and once per batch of executions found finished: a batch
  // stage over 50 Stacks wrote it 100 times, each a full rewrite and a
  // broadcast every client refetches on.
  let mut running = FuturesUnordered::new();
  let mut started = Vec::with_capacity(executions.len());
  for (index, execution) in executions.into_iter().enumerate() {
    started
      .push(format!("{}: Executing: {execution:?}", muted("INFO")));
    let now = Instant::now();
    let task = tokio::spawn(execute_execution(
      execution.clone(),
      parent_id.to_string(),
      parent_name.to_string(),
      cancel.clone(),
    ));
    running.push(async move { (index, execution, now, task.await) });
  }
  add_lines_to_update(update, started).await;

  let mut results = Vec::with_capacity(running.len());
  loop {
    let next = tokio::select! {
      next = running.next() => match next {
        Some(finished) => finished,
        None => break,
      },
      _ = cancel.cancelled() => {
        return Err(anyhow!(
          "Procedure cancelled during the stage. The {} execution(s) still running go on to their end, see their Updates.",
          running.len()
        ));
      }
    };
    // With the others finished by now, in the same write.
    let mut finished = vec![next];
    while let Some(Some(next)) = running.next().now_or_never() {
      finished.push(next);
    }
    let mut lines = Vec::with_capacity(finished.len());
    for (index, execution, now, res) in finished {
      lines.push(format!(
        "{}: {} execution in {:?}: {execution:?}",
        muted("INFO"),
        colored("Finished", Color::Green),
        now.elapsed()
      ));
      let res = res
        .context("Execution task panicked")
        .and_then(|res| res)
        .with_context(|| {
          format!(
            "{}: Failed on {execution:?}",
            colored("ERROR", Color::Red)
          )
        });
      results.push((index, res));
    }
    add_lines_to_update(update, lines).await;
  }

  // The first failure in stage order.
  results.sort_by_key(|(index, _)| *index);
  results.into_iter().try_for_each(|(_, res)| res)
}

#[instrument(
  "ExecuteProcedureExecution",
  skip(parent_id, parent_name, cancel)
)]
async fn execute_execution(
  execution: Execution,
  // used to prevent recursive procedure
  parent_id: String,
  parent_name: String,
  cancel: CancellationToken,
) -> anyhow::Result<()> {
  let user = procedure_user().to_owned();
  // Each stage execution runs with an Update of its own.
  macro_rules! resolve_execute {
    ($Variant:ident, $req:expr) => {
      run_inline($req, ExecuteRequest::$Variant, &user).await?
    };
  }

  // Batch methods must be expanded in `execute_stage`.
  macro_rules! batch_not_implemented {
    ($Variant:ident) => {
      return Err(anyhow!(concat!(
        "Batch method ",
        stringify!($Variant),
        " not implemented correctly"
      )))
    };
  }

  let update = match execution {
    Execution::None(_) => return Ok(()),
    // Special: self-referential guard
    Execution::RunProcedure(req) => {
      if req.procedure == parent_id || req.procedure == parent_name {
        return Err(anyhow!("Self referential procedure detected"));
      }
      resolve_execute!(RunProcedure, req)
    }
    Execution::CancelProcedure(req) => {
      resolve_execute!(CancelProcedure, req)
    }
    // Special: write operation
    Execution::CommitSync(req) => req
      .resolve(&WriteArgs {
        user,
        authenticated_at: None,
      })
      .await
      .map_err(|e| e.error)
      .context("Failed at CommitSync")?,
    // Special: sleep
    Execution::Sleep(req) => {
      // A negative duration would wrap to centuries, it means no sleep.
      let duration = Duration::from_millis(
        u64::try_from(req.duration_ms).unwrap_or_default(),
      );
      tokio::select! {
        _ = tokio::time::sleep(duration) => {}
        _ = cancel.cancelled() => {
          return Err(anyhow!("Sleep cancelled with the Procedure"));
        }
      }
      Update {
        success: true,
        ..Default::default()
      }
    }
    // Batch variants
    Execution::BatchRunProcedure(_) => {
      batch_not_implemented!(BatchRunProcedure)
    }
    Execution::BatchRunAction(_) => {
      batch_not_implemented!(BatchRunAction)
    }
    Execution::BatchRunBuild(_) => {
      batch_not_implemented!(BatchRunBuild)
    }
    Execution::BatchDeploy(_) => batch_not_implemented!(BatchDeploy),
    Execution::BatchDestroyDeployment(_) => {
      batch_not_implemented!(BatchDestroyDeployment)
    }
    Execution::BatchCloneRepo(_) => {
      batch_not_implemented!(BatchCloneRepo)
    }
    Execution::BatchPullRepo(_) => {
      batch_not_implemented!(BatchPullRepo)
    }
    Execution::BatchBuildRepo(_) => {
      batch_not_implemented!(BatchBuildRepo)
    }
    Execution::BatchDeployStack(_) => {
      batch_not_implemented!(BatchDeployStack)
    }
    Execution::BatchDeployStackIfChanged(_) => {
      batch_not_implemented!(BatchDeployStackIfChanged)
    }
    Execution::BatchPullStack(_) => {
      batch_not_implemented!(BatchPullStack)
    }
    Execution::BatchDestroyStack(_) => {
      batch_not_implemented!(BatchDestroyStack)
    }
    // Standard executions
    Execution::RunAction(req) => resolve_execute!(RunAction, req),
    Execution::CancelAction(req) => {
      resolve_execute!(CancelAction, req)
    }
    Execution::RunBuild(req) => resolve_execute!(RunBuild, req),
    Execution::CancelBuild(req) => resolve_execute!(CancelBuild, req),
    Execution::Deploy(req) => resolve_execute!(Deploy, req),
    Execution::PullDeployment(req) => {
      resolve_execute!(PullDeployment, req)
    }
    Execution::StartDeployment(req) => {
      resolve_execute!(StartDeployment, req)
    }
    Execution::RestartDeployment(req) => {
      resolve_execute!(RestartDeployment, req)
    }
    Execution::PauseDeployment(req) => {
      resolve_execute!(PauseDeployment, req)
    }
    Execution::UnpauseDeployment(req) => {
      resolve_execute!(UnpauseDeployment, req)
    }
    Execution::StopDeployment(req) => {
      resolve_execute!(StopDeployment, req)
    }
    Execution::DestroyDeployment(req) => {
      resolve_execute!(DestroyDeployment, req)
    }
    Execution::CloneRepo(req) => resolve_execute!(CloneRepo, req),
    Execution::PullRepo(req) => resolve_execute!(PullRepo, req),
    Execution::BuildRepo(req) => resolve_execute!(BuildRepo, req),
    Execution::CancelRepoBuild(req) => {
      resolve_execute!(CancelRepoBuild, req)
    }
    Execution::StartContainer(req) => {
      resolve_execute!(StartContainer, req)
    }
    Execution::RestartContainer(req) => {
      resolve_execute!(RestartContainer, req)
    }
    Execution::PauseContainer(req) => {
      resolve_execute!(PauseContainer, req)
    }
    Execution::UnpauseContainer(req) => {
      resolve_execute!(UnpauseContainer, req)
    }
    Execution::StopContainer(req) => {
      resolve_execute!(StopContainer, req)
    }
    Execution::DestroyContainer(req) => {
      resolve_execute!(DestroyContainer, req)
    }
    Execution::StartAllContainers(req) => {
      resolve_execute!(StartAllContainers, req)
    }
    Execution::RestartAllContainers(req) => {
      resolve_execute!(RestartAllContainers, req)
    }
    Execution::PauseAllContainers(req) => {
      resolve_execute!(PauseAllContainers, req)
    }
    Execution::UnpauseAllContainers(req) => {
      resolve_execute!(UnpauseAllContainers, req)
    }
    Execution::StopAllContainers(req) => {
      resolve_execute!(StopAllContainers, req)
    }
    Execution::PruneContainers(req) => {
      resolve_execute!(PruneContainers, req)
    }
    Execution::DeleteNetwork(req) => {
      resolve_execute!(DeleteNetwork, req)
    }
    Execution::PruneNetworks(req) => {
      resolve_execute!(PruneNetworks, req)
    }
    Execution::DeleteImage(req) => resolve_execute!(DeleteImage, req),
    Execution::PruneImages(req) => resolve_execute!(PruneImages, req),
    Execution::DeleteVolume(req) => {
      resolve_execute!(DeleteVolume, req)
    }
    Execution::PruneVolumes(req) => {
      resolve_execute!(PruneVolumes, req)
    }
    Execution::PruneDockerBuilders(req) => {
      resolve_execute!(PruneDockerBuilders, req)
    }
    Execution::PruneBuildx(req) => resolve_execute!(PruneBuildx, req),
    Execution::PruneSystem(req) => resolve_execute!(PruneSystem, req),
    Execution::RunSync(req) => resolve_execute!(RunSync, req),
    Execution::DeployStack(req) => resolve_execute!(DeployStack, req),
    Execution::DeployStackIfChanged(req) => {
      resolve_execute!(DeployStackIfChanged, req)
    }
    Execution::PullStack(req) => resolve_execute!(PullStack, req),
    Execution::StartStack(req) => resolve_execute!(StartStack, req),
    Execution::RestartStack(req) => {
      resolve_execute!(RestartStack, req)
    }
    Execution::PauseStack(req) => resolve_execute!(PauseStack, req),
    Execution::UnpauseStack(req) => {
      resolve_execute!(UnpauseStack, req)
    }
    Execution::StopStack(req) => resolve_execute!(StopStack, req),
    Execution::DestroyStack(req) => {
      resolve_execute!(DestroyStack, req)
    }
    Execution::RunStackService(req) => {
      resolve_execute!(RunStackService, req)
    }
    Execution::TestAlerter(req) => resolve_execute!(TestAlerter, req),
    Execution::SendAlert(req) => resolve_execute!(SendAlert, req),
    Execution::RemoveSwarmNodes(req) => {
      resolve_execute!(RemoveSwarmNodes, req)
    }
    Execution::UpdateSwarmNode(req) => {
      resolve_execute!(UpdateSwarmNode, req)
    }
    Execution::RemoveSwarmStacks(req) => {
      resolve_execute!(RemoveSwarmStacks, req)
    }
    Execution::RemoveSwarmServices(req) => {
      resolve_execute!(RemoveSwarmServices, req)
    }
    Execution::CreateSwarmConfig(req) => {
      resolve_execute!(CreateSwarmConfig, req)
    }
    Execution::RotateSwarmConfig(req) => {
      resolve_execute!(RotateSwarmConfig, req)
    }
    Execution::RemoveSwarmConfigs(req) => {
      resolve_execute!(RemoveSwarmConfigs, req)
    }
    Execution::CreateSwarmSecret(req) => {
      resolve_execute!(CreateSwarmSecret, req)
    }
    Execution::RotateSwarmSecret(req) => {
      resolve_execute!(RotateSwarmSecret, req)
    }
    Execution::RemoveSwarmSecrets(req) => {
      resolve_execute!(RemoveSwarmSecrets, req)
    }
    Execution::ClearRepoCache(req) => {
      resolve_execute!(ClearRepoCache, req)
    }
    Execution::BackupCoreDatabase(req) => {
      resolve_execute!(BackupCoreDatabase, req)
    }
    Execution::GlobalAutoUpdate(req) => {
      resolve_execute!(GlobalAutoUpdate, req)
    }
    Execution::RotateAllServerKeys(req) => {
      resolve_execute!(RotateAllServerKeys, req)
    }
    Execution::RotateCoreKeys(req) => {
      resolve_execute!(RotateCoreKeys, req)
    }
    Execution::RotateEncryptionKey(req) => {
      resolve_execute!(RotateEncryptionKey, req)
    }
  };

  if update.success {
    Ok(())
  } else {
    Err(anyhow!(
      "{}: Execution not successful, see update: '{}/updates/{}'",
      colored("ERROR", Color::Red),
      core_config().host,
      update.id,
    ))
  }
}

/// ASSUMES FIRST LOG IS ALREADY CREATED
async fn add_line_to_update(update: &Mutex<Update>, line: &str) {
  add_lines_to_update(update, [line.to_string()]).await
}

/// Adds the `lines` to the Procedure's log, and writes its Update
/// once for them. ASSUMES FIRST LOG IS ALREADY CREATED.
async fn add_lines_to_update(
  update: &Mutex<Update>,
  lines: impl IntoIterator<Item = String>,
) {
  write_lines(update, lines, async |update| {
    update_update(update).await
  })
  .await
}

/// [add_lines_to_update], writing with `write`. The lock is held
/// across the write, so the snapshots are written in the order they
/// were taken: the stored log never loses a line to an older
/// snapshot written last.
async fn write_lines(
  update: &Mutex<Update>,
  lines: impl IntoIterator<Item = String>,
  write: impl AsyncFnOnce(Update) -> anyhow::Result<()>,
) {
  let mut lock = update.lock().await;
  let mut lines = lines.into_iter().peekable();
  if lines.peek().is_none() {
    return;
  }
  let log = &mut lock.logs[0];
  for line in lines {
    log.stdout.push('\n');
    log.stdout.push_str(&line);
  }
  if let Err(e) = write(lock.clone()).await {
    error!("Failed to update an update during procedure | {e:#}");
  };
}

async fn extend_batch_execution<E: ExtendBatch>(
  batch: &E,
  pattern: &str,
  tags: &[String],
  executions: &mut Vec<Execution>,
) -> anyhow::Result<()> {
  let all_tags = if tags.is_empty() {
    Vec::new()
  } else {
    get_all_tags(None).await?
  };
  let more = list_full_for_user_using_pattern::<E::Resource>(
    pattern,
    ResourceQuery {
      tags: tags.to_vec(),
      ..Default::default()
    },
    None,
    None,
    procedure_user(),
    PermissionLevel::Read.into(),
    &all_tags,
  )
  .await?
  .into_iter()
  .map(|resource| batch.single_execution(resource.name));
  executions.extend(more);
  Ok(())
}

trait ExtendBatch {
  type Resource: KomodoResource;
  /// Takes `&self` so the batch execution can pass any
  /// per run overrides down to the single executions.
  fn single_execution(&self, name: String) -> Execution;
}

impl ExtendBatch for BatchRunProcedure {
  type Resource = Procedure;
  fn single_execution(&self, procedure: String) -> Execution {
    Execution::RunProcedure(RunProcedure { procedure })
  }
}

impl ExtendBatch for BatchRunAction {
  type Resource = Action;
  fn single_execution(&self, action: String) -> Execution {
    Execution::RunAction(RunAction {
      action,
      args: Default::default(),
    })
  }
}

impl ExtendBatch for BatchRunBuild {
  type Resource = Build;
  fn single_execution(&self, build: String) -> Execution {
    Execution::RunBuild(RunBuild { build })
  }
}

impl ExtendBatch for BatchCloneRepo {
  type Resource = Repo;
  fn single_execution(&self, repo: String) -> Execution {
    Execution::CloneRepo(CloneRepo { repo })
  }
}

impl ExtendBatch for BatchPullRepo {
  type Resource = Repo;
  fn single_execution(&self, repo: String) -> Execution {
    Execution::PullRepo(PullRepo { repo })
  }
}

impl ExtendBatch for BatchBuildRepo {
  type Resource = Repo;
  fn single_execution(&self, repo: String) -> Execution {
    Execution::BuildRepo(BuildRepo { repo })
  }
}

impl ExtendBatch for BatchDeploy {
  type Resource = Deployment;
  fn single_execution(&self, deployment: String) -> Execution {
    Execution::Deploy(Deploy {
      deployment,
      stop_signal: None,
      stop_time: None,
    })
  }
}

impl ExtendBatch for BatchDestroyDeployment {
  type Resource = Deployment;
  fn single_execution(&self, deployment: String) -> Execution {
    Execution::DestroyDeployment(DestroyDeployment {
      deployment,
      signal: None,
      time: None,
    })
  }
}

impl ExtendBatch for BatchDeployStack {
  type Resource = Stack;
  fn single_execution(&self, stack: String) -> Execution {
    Execution::DeployStack(DeployStack {
      stack,
      services: Vec::new(),
      stop_time: None,
      auto_pull: self.auto_pull,
      force_recreate: self.force_recreate,
      destroy_before_deploy: self.destroy_before_deploy,
    })
  }
}

impl ExtendBatch for BatchDeployStackIfChanged {
  type Resource = Stack;
  fn single_execution(&self, stack: String) -> Execution {
    Execution::DeployStackIfChanged(DeployStackIfChanged {
      stack,
      stop_time: None,
      auto_pull: self.auto_pull,
      force_recreate: self.force_recreate,
      destroy_before_deploy: self.destroy_before_deploy,
    })
  }
}

impl ExtendBatch for BatchPullStack {
  type Resource = Stack;
  fn single_execution(&self, stack: String) -> Execution {
    Execution::PullStack(PullStack {
      stack,
      services: Vec::new(),
    })
  }
}

impl ExtendBatch for BatchDestroyStack {
  type Resource = Stack;
  fn single_execution(&self, stack: String) -> Execution {
    Execution::DestroyStack(DestroyStack {
      stack,
      services: Vec::new(),
      remove_orphans: false,
      stop_time: None,
    })
  }
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use komodo_client::api::execute::Sleep;

  use super::*;

  /// Lines are written in batches, and in the order they were added
  /// even when the writes overlap: a write holds the log until its
  /// snapshot is stored.
  #[tokio::test]
  async fn lines_are_written_in_batches_in_order() {
    use komodo_client::entities::update::Log;
    let update = Mutex::new(Update {
      logs: vec![Log::simple(
        "Execute procedure",
        String::from("start"),
      )],
      ..Default::default()
    });
    let stored = Mutex::new(Vec::<String>::new());
    let write = |delay: u64| {
      let stored = &stored;
      async move |update: Update| {
        // The first write is the slowest to store.
        tokio::time::sleep(Duration::from_millis(delay)).await;
        stored.lock().await.push(update.logs[0].stdout.clone());
        anyhow::Ok(())
      }
    };
    tokio::join!(
      write_lines(
        &update,
        [String::from("a"), String::from("b")],
        write(50)
      ),
      async {
        tokio::time::sleep(Duration::from_millis(5)).await;
        write_lines(&update, [String::from("c")], write(0)).await
      },
      // Nothing to add: no write.
      write_lines(&update, [], write(0)),
    );
    assert_eq!(
      *stored.lock().await,
      ["start\na\nb", "start\na\nb\nc"]
    );
  }

  /// CancelProcedure stops a Sleep stage at once.
  #[tokio::test]
  async fn a_cancel_stops_a_sleep() {
    let cancel = CancellationToken::new();
    let sleep = tokio::spawn(execute_execution(
      Execution::Sleep(Sleep {
        duration_ms: 3_600_000,
      }),
      String::from("procedure-id"),
      String::from("procedure"),
      cancel.clone(),
    ));
    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(5), sleep)
      .await
      .expect("the sleep wasn't cancelled")
      .unwrap();
    assert!(res.is_err());
  }
}
