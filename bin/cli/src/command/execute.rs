use std::time::Duration;

use anyhow::anyhow;
use colored::Colorize;
use komodo_client::{
  DEFAULT_POLL_TIMEOUT,
  api::execute::{
    BatchExecutionResponse, BatchExecutionResponseItem,
    CreateSwarmSecret, Execution, RotateSwarmSecret, RunStackService,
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
  // (`--secret -`), the swarm secret data and a run env may come
  // from it.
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
      CancelDeploy,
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
      CancelStackDeploy,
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
/// driver) is sent as it is. The same for the run env of
/// `run-stack-service --env -` / `--env file:/path` ([read_run_env]).
fn read_secret_data(execution: &mut Execution) -> anyhow::Result<()> {
  let data = match execution {
    Execution::CreateSwarmSecret(CreateSwarmSecret {
      data, ..
    })
    | Execution::RotateSwarmSecret(RotateSwarmSecret {
      data, ..
    }) => data,
    Execution::RunStackService(run) => return read_run_env(run),
    _ => return Ok(()),
  };
  if !data.is_empty() {
    *data = crate::secret::read_secret(data, "secret data", true)?;
  }
  Ok(())
}

/// Replaces the source `--env` names (`-` or `file:/path/to/env`,
/// [RunStackService::env_source]) with the KEY=VALUE lines read there:
/// env file syntax (`#` comments, quoted values, `export ` allowed),
/// each name at most once. The errors name a line, never a value.
fn read_run_env(run: &mut RunStackService) -> anyhow::Result<()> {
  let Some(source) = run.env_source() else {
    return Ok(());
  };
  let contents = zeroize::Zeroizing::new(crate::secret::read_secret(
    source, "run env", false,
  )?);
  let entries = mogh_env_parser::parse_env_file(&contents)
    .map_err(|e| anyhow!("Invalid run env: {e}"))?;
  run.env = Some(
    entries
      .into_iter()
      .map(|entry| (entry.name, entry.value))
      .collect(),
  );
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
  use std::collections::HashMap;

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

  /// `km x run-stack-service <stack> <service> --env ..` as km
  /// parses it.
  fn run_stack_service(env: &str) -> Execution {
    use clap::Parser as _;
    use komodo_client::entities::config::cli::args::{
      CliArgs, Command,
    };
    let args = CliArgs::try_parse_from([
      "km",
      "x",
      "run-stack-service",
      "app",
      "migrate",
      "--env",
      env,
    ])
    .unwrap();
    let Command::Execute(execute) = args.command else {
      panic!("not an execution: {:?}", args.command);
    };
    execute.execution
  }

  fn run_env(execution: &Execution) -> HashMap<String, String> {
    let Execution::RunStackService(run) = execution else {
      panic!("not a RunStackService: {execution:?}");
    };
    run.env.clone().unwrap()
  }

  /// The run env of `--env file:` is read from the file (env file
  /// lines), like the other secrets km takes; an inline env is sent
  /// as given; a file which doesn't parse is an error without its
  /// values.
  #[test]
  fn run_env_is_read_from_its_source() {
    let path = std::env::temp_dir()
      .join(format!("km-run-env-test-{}", std::process::id()));
    std::fs::write(
      &path,
      "# the database\nDB_PASSWORD=hunter2\nexport MODE='a b'\n\nQUOTED=\"line 1\\nline 2\"\n",
    )
    .unwrap();
    let mut execution =
      run_stack_service(&format!("file:{}", path.display()));
    let res = read_secret_data(&mut execution);
    std::fs::remove_file(&path).unwrap();
    res.unwrap();
    assert_eq!(
      run_env(&execution),
      HashMap::from(
        [
          ("DB_PASSWORD", "hunter2"),
          ("MODE", "a b"),
          ("QUOTED", "line 1\nline 2")
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
      )
    );

    let mut inline = run_stack_service("LOG_LEVEL=debug");
    read_secret_data(&mut inline).unwrap();
    assert_eq!(
      run_env(&inline),
      HashMap::from([(
        String::from("LOG_LEVEL"),
        String::from("debug")
      )])
    );

    std::fs::write(&path, "DB_PASSWORD=\"hunter2\nMODE=x\n").unwrap();
    let mut broken =
      run_stack_service(&format!("file:{}", path.display()));
    let res = read_secret_data(&mut broken);
    std::fs::remove_file(&path).unwrap();
    let e = format!("{:#}", res.unwrap_err());
    assert!(e.contains("line 1"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
  }
}
