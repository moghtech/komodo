use anyhow::Context as _;
use futures_util::FutureExt;
use komodo_client::entities::{
  docker::DockerLists,
  server::PeripheryInformation,
  stats::{SystemInformation, SystemStats},
};
use mogh_resolver::Resolve;
use periphery_client::api::poll::{PollStatus, PollStatusResponse};

use tokio::sync::RwLock;

use crate::{
  config::periphery_config,
  docker::{DockerClient, compose::list_compose_projects},
  state::{
    docker_client, host_public_ip, periphery_keys, stats_client,
  },
  stats::StatsClient,
};

impl Resolve<crate::api::Args> for PollStatus {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<PollStatusResponse> {
    let PollStatus {
      include_stats,
      include_docker,
    } = self;
    let docker = async {
      let client = docker_client().load();
      match client.iter().next() {
        Some(client) => Some(docker_lists(client).await),
        None => None,
      }
    };
    let (system_stats, system_info, (docker, docker_error)) =
      poll_host(
        stats_client(),
        include_stats,
        include_docker,
        docker,
      )
      .await;
    Ok(PollStatusResponse {
      periphery_info: periphery_information().await,
      system_info,
      system_stats,
      docker,
      docker_error,
    })
  }
}

/// The docker lists and the error which stopped them, as answered.
type DockerAnswer = (Option<DockerLists>, Option<String>);

/// The host's stats and info from `stats` (the [stats_client]), then
/// (if asked) `docker`, the docker lists. The stats are copied out and
/// their lock released first: held across the docker calls, a slow
/// or hung docker daemon froze the stats too (the refresh loop's
/// write lock queued behind this read, every later poll behind that
/// write), so CPU / memory / disk, which don't depend on docker, came
/// once per docker call (up to bollard's 120 s timeout), exactly
/// while the host was in trouble.
async fn poll_host(
  stats: &RwLock<StatsClient>,
  include_stats: bool,
  include_docker: bool,
  docker: impl Future<Output = Option<anyhow::Result<DockerLists>>>,
) -> (Option<SystemStats>, SystemInformation, DockerAnswer) {
  let (system_stats, system_info) = {
    let stats_client = stats.read().await;
    (
      include_stats.then(|| stats_client.stats.clone()),
      stats_client.info.clone(),
    )
  };
  let docker = if include_docker {
    docker_answer(docker.await)
  } else {
    (None, None)
  };
  (system_stats, system_info, docker)
}

/// The lists, or none with the error when they failed: an empty list
/// would tell Core that nothing runs.
fn docker_answer(
  lists: Option<anyhow::Result<DockerLists>>,
) -> DockerAnswer {
  match lists {
    Some(Ok(lists)) => (Some(lists), None),
    Some(Err(e)) => (None, Some(format!("{e:#}"))),
    None => (None, None),
  }
}

async fn periphery_information() -> PeripheryInformation {
  let config = periphery_config();
  PeripheryInformation {
    version: env!("CARGO_PKG_VERSION").to_string(),
    public_key: periphery_keys().load().public.to_string(),
    terminals_disabled: config.disable_terminals,
    container_terminals_disabled: config.disable_container_terminals,
    stats_polling_rate: config.stats_polling_rate,
    docker_connected: docker_client().load().is_some(),
    public_ip: host_public_ip().await.cloned(),
  }
}

/// The docker lists, failing when the containers can't be listed:
/// they are what the Stack / Deployment states come from. The other
/// lists are only shown, so a failed one is answered empty.
async fn docker_lists(
  client: &DockerClient,
) -> anyhow::Result<DockerLists> {
  let containers = client
    .list_containers()
    .await
    .context("Failed to list the Docker containers")?;
  let (networks, images, volumes, projects) = tokio::join!(
    client
      .list_networks(&containers)
      .map(Result::unwrap_or_default),
    client
      .list_images(&containers)
      .map(Result::unwrap_or_default),
    client
      .list_volumes(&containers)
      .map(Result::unwrap_or_default),
    list_compose_projects().map(Result::unwrap_or_default),
  );
  Ok(DockerLists {
    containers,
    networks,
    images,
    volumes,
    projects,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The docker lists are read without the stats lock: the stats
  /// refresh loop's write lock is free meanwhile. The lock is the
  /// test's own: the process wide one is also taken by other tests of
  /// the binary running at the same time (the GetSystemProcesses
  /// handler), which made this fail now and then.
  #[tokio::test]
  async fn the_stats_lock_is_free_while_docker_is_listed() {
    let lock = RwLock::new(StatsClient::default());
    let (stats, _, (docker, _)) =
      poll_host(&lock, true, true, async {
        assert!(lock.try_write().is_ok());
        Some(Ok(DockerLists::default()))
      })
      .await;
    assert!(stats.is_some());
    assert!(docker.is_some());
    let (stats, _, (docker, docker_error)) =
      poll_host(&lock, false, false, async { unreachable!() }).await;
    assert!(stats.is_none() && docker.is_none());
    assert!(docker_error.is_none());
  }

  /// Containers which couldn't be listed are no lists and the error,
  /// never an empty list (which Core would take as nothing running).
  #[tokio::test]
  async fn failed_container_lists_are_answered_as_an_error() {
    let (_, _, (docker, docker_error)) = poll_host(
      &RwLock::new(StatsClient::default()),
      false,
      true,
      async {
        Some(Err(
          anyhow::anyhow!("connection refused")
            .context("Failed to list the Docker containers"),
        ))
      },
    )
    .await;
    assert!(docker.is_none());
    assert_eq!(
      docker_error.as_deref(),
      Some(
        "Failed to list the Docker containers: connection refused"
      )
    );
    // No Docker client: nothing to list, no error either (the
    // Periphery info says `docker_connected: false`).
    assert_eq!(docker_answer(None), (None, None));
    let (docker, docker_error) =
      docker_answer(Some(Ok(DockerLists::default())));
    assert!(docker.is_some_and(|d| d.containers.is_empty()));
    assert!(docker_error.is_none());
  }
}
