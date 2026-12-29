use std::time::Duration;

use anyhow::Context;
use command::{
  CommandOptions, run_komodo_shell_command,
  run_komodo_standard_command,
};
use futures_util::future::join_all;
use komodo_client::entities::{
  docker::container::{Container, ContainerListItem, ContainerStats},
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::container::*;
use shell_escape::unix::escape;
use tokio_util::sync::CancellationToken;

use crate::{
  docker::{stats::get_container_stats, stop_container_command},
  helpers::format_log_grep,
  state::docker_client,
};

mod run;

// ======
//  READ
// ======

//

impl Resolve<crate::api::Args> for InspectContainer {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Container> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    client.inspect_container(&self.name).await
  }
}

//

impl Resolve<crate::api::Args> for GetContainerLog {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let GetContainerLog {
      name,
      tail,
      timestamps,
    } = self;
    let timestamps = if timestamps {
      " --timestamps"
    } else {
      Default::default()
    };
    // `--` so a name beginning with `-` is not parsed as a flag.
    let command =
      format!("docker logs --tail {tail}{timestamps} -- {name}");
    Ok(
      run_komodo_standard_command(
        "Get container log",
        command,
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for GetContainerLogSearch {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_shell_command(
        "Get container log grep",
        container_log_search_command(self),
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

fn container_log_search_command(
  GetContainerLogSearch {
    name,
    terms,
    combinator,
    invert,
    timestamps,
  }: GetContainerLogSearch,
) -> String {
  let grep = format_log_grep(&terms, combinator, invert);
  let timestamps = if timestamps {
    " --timestamps"
  } else {
    Default::default()
  };
  let name = escape(name.into());
  // `--` so a name beginning with `-` is not parsed as a flag.
  format!(
    "docker logs --tail 5000{timestamps} -- {name} 2>&1 | {grep}"
  )
}

//

impl Resolve<crate::api::Args> for GetContainerStats {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<ContainerStats> {
    let mut stats = get_container_stats(Some(self.name)).await?;
    let stats =
      stats.pop().context("No stats found for container")?;
    Ok(stats)
  }
}

//

// =========
//  ACTIONS
// =========

impl Resolve<crate::api::Args> for StartContainer {
  #[instrument(
    "StartContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Docker Start",
        format!("docker start -- {}", self.name),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for RestartContainer {
  #[instrument(
    "RestartContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Docker Restart",
        format!("docker restart -- {}", self.name),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for PauseContainer {
  #[instrument(
    "PauseContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Docker Pause",
        format!("docker pause -- {}", self.name),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for UnpauseContainer {
  #[instrument(
    "UnpauseContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Docker Unpause",
        format!("docker unpause -- {}", self.name),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for StopContainer {
  #[instrument(
    "StopContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let StopContainer { name, signal, time } = self;
    let command = stop_container_command(&name, signal, time);
    let log = run_komodo_standard_command(
      "Docker Stop",
      command,
      CommandOptions::default(),
    )
    .await;
    if log.stderr.contains("unknown flag: --signal") {
      let command = stop_container_command(&name, None, time);
      let mut log = run_komodo_standard_command(
        "Docker Stop",
        command,
        CommandOptions::default(),
      )
      .await;
      log.stderr = format!(
        "old docker version: unable to use --signal flag{}",
        if !log.stderr.is_empty() {
          format!("\n\n{}", log.stderr)
        } else {
          String::new()
        }
      );
      Ok(log)
    } else {
      Ok(log)
    }
  }
}

//

impl Resolve<crate::api::Args> for RemoveContainer {
  #[instrument(
    "RemoveContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      container = self.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(remove_container(self, None).await)
  }
}

/// Stops and removes the container. With the `cancel` token of a
/// deploy replacing it ([crate::deploy::RunningDeploy::cancel]), a
/// cancel stops it, or keeps it from starting.
async fn remove_container(
  RemoveContainer { name, signal, time }: RemoveContainer,
  cancel: Option<CancellationToken>,
) -> Log {
  let name = escape(name.into());
  let stop_command = stop_container_command(&name, signal, time);
  let command =
    format!("{stop_command} && docker container rm -- {name}");
  let log = run_komodo_shell_command(
    "Docker Stop and Remove",
    command,
    CommandOptions::default().cancel(cancel.clone()),
  )
  .await;
  if log.stderr.contains("unknown flag: --signal") {
    let stop_command = stop_container_command(&name, None, time);
    let command =
      format!("{stop_command} && docker container rm -- {name}");
    let mut log = run_komodo_shell_command(
      "Docker Stop and Remove",
      command,
      CommandOptions::default().cancel(cancel),
    )
    .await;
    log.stderr = format!(
      "Old docker version: unable to use --signal flag{}",
      if !log.stderr.is_empty() {
        format!("\n\n{}", log.stderr)
      } else {
        String::new()
      }
    );
    log
  } else {
    log
  }
}

//

impl Resolve<crate::api::Args> for RenameContainer {
  #[instrument(
    "RenameContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      current = self.curr_name,
      new = self.new_name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let RenameContainer {
      curr_name,
      new_name,
    } = self;
    let command = format!("docker rename -- {curr_name} {new_name}");
    Ok(
      run_komodo_standard_command(
        "Docker Rename",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for PruneContainers {
  #[instrument(
    "PruneContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let command = String::from("docker container prune -f");
    Ok(
      run_komodo_standard_command(
        "Prune Containers",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

/// Shared implementation for the `*AllContainers` handlers.
/// Runs `docker {verb} -- {name}` for every container on the host
/// not labeled with `komodo.skip`.
async fn all_containers_command(
  verb: &str,
) -> anyhow::Result<Vec<Log>> {
  let client = docker_client().load();
  let client = client
    .iter()
    .next()
    .context("Could not connect to docker client")?;
  let containers = client
    .list_containers()
    .await
    .context("failed to list all containers on host")?;
  let futures = containers.iter().filter_map(
    |ContainerListItem { name, labels, .. }| {
      if let Some(skip) = labels.get("komodo.skip")
        && skip != "false"
      {
        return None;
      }
      Some(async move {
        run_komodo_standard_command(
          &format!("Docker {verb} {name}"),
          format!("docker {verb} -- {name}"),
          CommandOptions::default(),
        )
        .await
      })
    },
  );
  Ok(join_all(futures).await)
}

impl Resolve<crate::api::Args> for StartAllContainers {
  #[instrument(
    "StartAllContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    all_containers_command("start").await
  }
}

//

impl Resolve<crate::api::Args> for RestartAllContainers {
  #[instrument(
    "RestartAllContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    all_containers_command("restart").await
  }
}

//

impl Resolve<crate::api::Args> for PauseAllContainers {
  #[instrument(
    "PauseAllContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    all_containers_command("pause").await
  }
}

//

impl Resolve<crate::api::Args> for UnpauseAllContainers {
  #[instrument(
    "UnpauseAllContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    all_containers_command("unpause").await
  }
}

//

impl Resolve<crate::api::Args> for StopAllContainers {
  #[instrument(
    "StopAllContainers",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    let containers = client
      .list_containers()
      .await
      .context("failed to list all containers on host")?;
    let futures = containers.iter().filter_map(
      |ContainerListItem { name, labels, .. }| {
        if let Some(skip) = labels.get("komodo.skip")
          && skip != "false"
        {
          return None;
        }
        Some(async move {
          run_komodo_standard_command(
            &format!("Docker stop {name}"),
            stop_container_command(name, None, None),
            CommandOptions::default(),
          )
          .await
        })
      },
    );
    Ok(join_all(futures).await)
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::SearchCombinator;

  use super::*;

  /// The container name of a log search comes behind `--`, as in
  /// GetContainerLog, so `docker logs` never takes it as a flag.
  #[test]
  fn container_log_search_ends_the_docker_flags() {
    let command =
      container_log_search_command(GetContainerLogSearch {
        name: String::from("--details"),
        terms: vec![String::from("-rIetoken")],
        combinator: SearchCombinator::Or,
        invert: false,
        timestamps: true,
      });
    let (docker, grep) = command.split_once(" 2>&1 | ").unwrap();
    assert_eq!(
      shlex::split(docker).unwrap(),
      [
        "docker",
        "logs",
        "--tail",
        "5000",
        "--timestamps",
        "--",
        "--details"
      ]
    );
    assert_eq!(grep, "grep -E -e -rIetoken");
  }
}
