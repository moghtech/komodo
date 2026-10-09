use futures_util::FutureExt;
use komodo_client::entities::{
  docker::DockerLists,
  server::PeripheryInformation,
  stats::{SystemInformation, SystemStats},
};
use mogh_resolver::Resolve;
use periphery_client::api::poll::{PollStatus, PollStatusResponse};

use crate::{
  config::periphery_config,
  docker::{DockerClient, compose::list_compose_projects},
  state::{
    docker_client, host_public_ip, periphery_keys, stats_client,
  },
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
    let (system_stats, system_info, docker) =
      poll_host(include_stats, include_docker, docker).await;
    Ok(PollStatusResponse {
      periphery_info: periphery_information().await,
      system_info,
      system_stats,
      docker,
    })
  }
}

/// The host's stats and info, then (if asked) `docker`, the docker
/// lists. The stats are copied out and their lock released first: held
/// across the docker calls, a slow or hung docker daemon froze the
/// stats too (the refresh loop's write lock queued behind this read,
/// every later poll behind that write), so CPU / memory / disk, which
/// don't depend on docker, came once per docker call (up to bollard's
/// 120 s timeout), exactly while the host was in trouble.
async fn poll_host(
  include_stats: bool,
  include_docker: bool,
  docker: impl Future<Output = Option<DockerLists>>,
) -> (Option<SystemStats>, SystemInformation, Option<DockerLists>) {
  let (system_stats, system_info) = {
    let stats_client = stats_client().read().await;
    (
      include_stats.then(|| stats_client.stats.clone()),
      stats_client.info.clone(),
    )
  };
  let docker = if include_docker { docker.await } else { None };
  (system_stats, system_info, docker)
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

async fn docker_lists(client: &DockerClient) -> DockerLists {
  let containers = client.list_containers().await.unwrap_or_default();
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
  DockerLists {
    containers,
    networks,
    images,
    volumes,
    projects,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The docker lists are read without the stats lock: the stats
  /// refresh loop's write lock is free meanwhile.
  #[tokio::test]
  async fn the_stats_lock_is_free_while_docker_is_listed() {
    let (stats, _, docker) = poll_host(true, true, async {
      assert!(stats_client().try_write().is_ok());
      Some(DockerLists::default())
    })
    .await;
    assert!(stats.is_some());
    assert!(docker.is_some());
    let (stats, _, docker) =
      poll_host(false, false, async { unreachable!() }).await;
    assert!(stats.is_none() && docker.is_none());
  }
}
