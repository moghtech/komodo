use std::time::Duration;

use anyhow::anyhow;
use colored::Colorize;
use komodo_client::{
  DEFAULT_POLL_TIMEOUT,
  api::execute::{
    BatchExecutionResponse, BatchExecutionResponseItem,
    CreateSwarmSecret, Execution, RotateSwarmSecret,
  },
  entities::update::Update,
};

use crate::config::cli_config;

enum ExecutionResult {
  Single(Box<Update>),
  Batch(BatchExecutionResponse),
}

pub async fn handle(
  execution: &Execution,
  yes: bool,
) -> anyhow::Result<()> {
  if matches!(execution, Execution::None(_)) {
    println!("Got 'none' execution. Doing nothing...");
    tokio::time::sleep(Duration::from_secs(3)).await;
    println!("Finished doing nothing. Exiting...");
    std::process::exit(0);
  }

  println!("\n{}: Execution", "Mode".dimmed());

  // Before the confirmation, which reads stdin too: the api secret
  // (`--secret -`) and the swarm secret data may come from it.
  let client = crate::command::komodo_client().await?;
  let mut execution = execution.clone();
  read_secret_data(&mut execution)?;
  let execution = &execution;

  macro_rules! handle_execution {
    (
      execute: [$($ExecVariant:ident),* $(,)?],
      batch: [$($BatchVariant:ident),* $(,)?],
    ) => {{
      // Print data
      match execution {
        $(Execution::$ExecVariant(data) => println!("{}: {data:?}", "Data".dimmed()),)*
        $(Execution::$BatchVariant(data) => println!("{}: {data:?}", "Data".dimmed()),)*
        Execution::CommitSync(data) => println!("{}: {data:?}", "Data".dimmed()),
        Execution::Sleep(data) => println!("{}: {data:?}", "Data".dimmed()),
        Execution::None(data) => println!("{}: {data:?}", "Data".dimmed()),
      }

      $crate::command::wait_for_enter("run execution", yes)?;

      info!("Running Execution...");

      // Execute and get result
      match execution.clone() {
        $(
          Execution::$ExecVariant(request) => client
            .execute(request)
            .await
            .map(|u| ExecutionResult::Single(u.into())),
        )*
        $(
          Execution::$BatchVariant(request) => {
            client.execute(request).await.map(ExecutionResult::Batch)
          }
        )*
        Execution::CommitSync(request) => client
          .write(request)
          .await
          .map(|u| ExecutionResult::Single(u.into())),
        Execution::Sleep(request) => {
          let duration =
            Duration::from_millis(request.duration_ms as u64);
          tokio::time::sleep(duration).await;
          println!("Finished sleeping!");
          std::process::exit(0)
        }
        Execution::None(_) => unreachable!(),
      }
    }};
  }

  let res = handle_execution!(
    execute: [
      RunAction,
      CancelAction,
      RunProcedure,
      CancelProcedure,
      RunBuild,
      CancelBuild,
      Deploy,
      PullDeployment,
      StartDeployment,
      RestartDeployment,
      PauseDeployment,
      UnpauseDeployment,
      StopDeployment,
      DestroyDeployment,
      CloneRepo,
      PullRepo,
      BuildRepo,
      CancelRepoBuild,
      StartContainer,
      RestartContainer,
      PauseContainer,
      UnpauseContainer,
      StopContainer,
      DestroyContainer,
      StartAllContainers,
      RestartAllContainers,
      PauseAllContainers,
      UnpauseAllContainers,
      StopAllContainers,
      PruneContainers,
      DeleteNetwork,
      PruneNetworks,
      DeleteImage,
      PruneImages,
      DeleteVolume,
      PruneVolumes,
      PruneDockerBuilders,
      PruneBuildx,
      PruneSystem,
      RunSync,
      DeployStack,
      DeployStackIfChanged,
      PullStack,
      StartStack,
      RestartStack,
      PauseStack,
      UnpauseStack,
      StopStack,
      DestroyStack,
      RunStackService,
      TestAlerter,
      SendAlert,
      RemoveSwarmNodes,
      UpdateSwarmNode,
      RemoveSwarmStacks,
      RemoveSwarmServices,
      CreateSwarmConfig,
      RotateSwarmConfig,
      RemoveSwarmConfigs,
      CreateSwarmSecret,
      RotateSwarmSecret,
      RemoveSwarmSecrets,
      ClearRepoCache,
      BackupCoreDatabase,
      GlobalAutoUpdate,
      RotateAllServerKeys,
      RotateCoreKeys,
      RotateEncryptionKey,
    ],
    batch: [
      BatchRunAction,
      BatchRunProcedure,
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
  );

  if res.is_ok() {
    crate::unfinished(
      "The execution keeps running on Core: km only stopped following it.",
    );
  }

  // A failed execution is an error, so `km` exits non-zero
  // and scripts / CI can tell.
  match res {
    Ok(ExecutionResult::Single(update)) => {
      if poll_update_until_complete(&update).await? {
        Ok(())
      } else {
        Err(anyhow!("Execution failed"))
      }
    }
    Ok(ExecutionResult::Batch(updates)) => {
      let total = updates.len();
      let failed = follow_batch(updates).await?;
      if failed == 0 {
        Ok(())
      } else {
        Err(anyhow!("{failed} of {total} executions failed"))
      }
    }
    Err(e) => {
      error!("{e:#?}");
      Err(anyhow!("Execution request failed"))
    }
  }
}

/// Reads the data of a swarm secret from where its argument points
/// (`-` or `file:/path`, see [crate::secret]): km never takes the
/// secret itself from the command line. Empty data (a secret with a
/// driver) is sent as it is.
fn read_secret_data(execution: &mut Execution) -> anyhow::Result<()> {
  let data = match execution {
    Execution::CreateSwarmSecret(CreateSwarmSecret {
      data, ..
    })
    | Execution::RotateSwarmSecret(RotateSwarmSecret {
      data, ..
    }) => data,
    _ => return Ok(()),
  };
  if !data.is_empty() {
    *data = crate::secret::read_secret(data, "secret data", true)?;
  }
  Ok(())
}

/// Follows the Updates of a batch execution until each is complete,
/// with one request a poll for all of them (each request costs Core an
/// api key check). Returns how many failed, those which didn't start
/// included.
async fn follow_batch(
  updates: BatchExecutionResponse,
) -> anyhow::Result<usize> {
  let mut failed = 0;
  let mut ids = Vec::new();
  for update in updates {
    match update {
      BatchExecutionResponseItem::Ok(update) => {
        println!("Link: '{}'", update_link(&update.id).bold());
        ids.push(update.id);
      }
      BatchExecutionResponseItem::Err(e) => {
        error!("{e:#?}");
        failed += 1;
      }
    }
  }
  if ids.is_empty() {
    return Ok(failed);
  }

  let client = super::komodo_client().await?;
  let timer = tokio::time::Instant::now();
  let mut done = 0;
  let res = client
    .poll_updates_until_complete(
      &ids,
      DEFAULT_POLL_TIMEOUT,
      |id, res| {
        done += 1;
        let elapsed = format!("{:.1?}", timer.elapsed());
        match res {
          Ok(update) if update.success => println!(
            "FINISHED in {}: {} | {}",
            elapsed.bold(),
            "EXECUTION SUCCESSFUL".green(),
            update_link(id)
          ),
          Ok(_) => {
            failed += 1;
            eprintln!(
              "FINISHED in {}: {} | {}",
              elapsed.bold(),
              "EXECUTION FAILED".red(),
              update_link(id)
            );
          }
          Err(e) => {
            failed += 1;
            error!("{e:#}");
          }
        }
      },
    )
    .await;
  if let Err(e) = res {
    error!("{e:#}");
    // The ones not followed to the end may still be running.
    failed += ids.len() - done;
  }
  Ok(failed)
}

fn update_link(id: &str) -> String {
  format!("{}/updates/{id}", cli_config().host)
}

/// Whether the execution succeeded.
async fn poll_update_until_complete(
  update: &Update,
) -> anyhow::Result<bool> {
  println!("Link: '{}'", update_link(&update.id).bold());

  let client = super::komodo_client().await?;

  let timer = tokio::time::Instant::now();
  let update = client.poll_update_until_complete(&update.id).await?;
  if update.success {
    println!(
      "FINISHED in {}: {}",
      format!("{:.1?}", timer.elapsed()).bold(),
      "EXECUTION SUCCESSFUL".green(),
    );
  } else {
    eprintln!(
      "FINISHED in {}: {}",
      format!("{:.1?}", timer.elapsed()).bold(),
      "EXECUTION FAILED".red(),
    );
  }
  Ok(update.success)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The data of a swarm secret is never taken from the
  /// command line: it says where to read it from.
  #[test]
  fn swarm_secret_data_is_read_from_its_source() {
    let path = std::env::temp_dir()
      .join(format!("km-swarm-secret-test-{}", std::process::id()));
    std::fs::write(&path, "from-file\n").unwrap();
    let mut execution =
      Execution::RotateSwarmSecret(RotateSwarmSecret {
        swarm: String::from("swarm"),
        secret: String::from("db_password"),
        data: format!("file:{}", path.display()),
      });
    let res = read_secret_data(&mut execution);
    std::fs::remove_file(&path).unwrap();
    res.unwrap();
    let Execution::RotateSwarmSecret(request) = &execution else {
      unreachable!()
    };
    assert_eq!(request.data, "from-file");

    let mut inline =
      Execution::CreateSwarmSecret(CreateSwarmSecret {
        swarm: String::from("swarm"),
        name: String::from("db_password"),
        data: String::from("hunter2"),
        driver: None,
        labels: Vec::new(),
        template_driver: None,
      });
    let e = read_secret_data(&mut inline).unwrap_err().to_string();
    assert!(!e.contains("hunter2"), "{e}");

    // A secret with a driver has no data.
    let mut driver =
      Execution::CreateSwarmSecret(CreateSwarmSecret {
        swarm: String::from("swarm"),
        name: String::from("db_password"),
        data: String::new(),
        driver: Some(String::from("vault")),
        labels: Vec::new(),
        template_driver: None,
      });
    read_secret_data(&mut driver).unwrap();
  }
}
