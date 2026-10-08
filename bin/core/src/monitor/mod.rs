use std::{
  collections::HashSet,
  sync::{Arc, OnceLock},
  time::Duration,
};

use async_timing_util::{
  Timelength, get_timelength_in_ms, wait_until_timelength,
};
use database::mungos::{find::find_collect, mongodb::bson::doc};
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use helpers::insert_stacks_status_unknown;
use komodo_client::entities::{
  deployment::Deployment,
  komodo_timestamp, optional_string,
  repo::Repo,
  server::{Server, ServerState},
  stack::Stack,
  stats::SystemStats,
  swarm::Swarm,
};
use mogh_cache::CloneCache;
use mogh_error::Serror;
use periphery_client::api::{
  self, git::GetLatestCommit, poll::PollStatusResponse,
};
use tokio::sync::Mutex;

use crate::{
  config::monitoring_interval,
  helpers::periphery_client,
  monitor::{alert::check_alerts, record::record_server_stats},
  state::{
    CachedRepoStatus, db_client, deployment_status_cache,
    periphery_connections, repo_status_cache,
  },
};

use self::helpers::{
  insert_deployments_status_unknown, insert_repos_status_unknown,
  insert_server_status,
};

mod alert;
mod helpers;
mod record;
mod resources;
mod swarm;

pub use swarm::refresh_swarm_cache;

const ADDITIONAL_MS: u128 = 500;

pub fn spawn_monitoring_loops() {
  spawn_server_monitoring_loop();
  swarm::spawn_swarm_monitoring_loop();
}

/// How long a monitoring tick waits for the Servers / Swarms to
/// refresh, so one slow one (eg. a hung Docker daemon) doesn't hold up
/// the rest. Leaves time before the next tick.
fn refresh_deadline(interval: Timelength) -> Duration {
  Duration::from_millis(
    (get_timelength_in_ms(interval) as u64)
      .saturating_sub(2_000)
      .max(1_000),
  )
}

fn spawn_server_monitoring_loop() {
  tokio::spawn(async move {
    let interval = monitoring_interval();
    // Each tick waits up to this for the Servers,
    // then checks alerts and records stats.
    let deadline = refresh_deadline(interval);
    refresh_all_server_cache(deadline).await;
    loop {
      let ts = (wait_until_timelength(interval, ADDITIONAL_MS).await
        - ADDITIONAL_MS) as i64;
      let refreshed = refresh_all_server_cache(deadline).await;
      tokio::join!(
        check_alerts(ts),
        record_server_stats(ts, &refreshed)
      );
    }
  });
}

/// Refreshes every Server, waiting up to `deadline`. Returns the
/// Servers refreshed in time. The ones still refreshing go on in the
/// background, and the next ticks skip them until they finish.
async fn refresh_all_server_cache(
  deadline: Duration,
) -> HashSet<String> {
  let servers =
    match find_collect(&db_client().servers, None, None).await {
      Ok(servers) => servers,
      Err(e) => {
        error!(
          "Failed to get server list (refresh server cache) | {e:#}"
        );
        return HashSet::new();
      }
    };
  let mut refreshes = servers
    .into_iter()
    .map(|server| {
      tokio::spawn(async move {
        refresh_server_cache(&server, false)
          .await
          .then_some(server.id)
      })
    })
    .collect::<FuturesUnordered<_>>();
  let mut refreshed = HashSet::new();
  let all = async {
    while let Some(res) = refreshes.next().await {
      if let Ok(Some(id)) = res {
        refreshed.insert(id);
      }
    }
  };
  if tokio::time::timeout(deadline, all).await.is_err() {
    warn!(
      "Server monitoring | {} Server(s) still refreshing after {deadline:?}, checking the others",
      refreshes.len()
    );
  }
  refreshed
}

/// Makes sure cache for server doesn't update too frequently / simultaneously.
/// If forced, will still block against simultaneous update.
fn refresh_server_cache_controller()
-> &'static CloneCache<String, Arc<Mutex<i64>>> {
  static CACHE: OnceLock<CloneCache<String, Arc<Mutex<i64>>>> =
    OnceLock::new();
  CACHE.get_or_init(Default::default)
}

/// The background loop will call this with force: false,
/// which exits early if the lock is busy or it was completed too recently.
/// If force is true, it will wait on simultaneous calls, and will
/// ignore the restriction on being completed too recently.
///
/// Returns impl Future for explicit Send bound, as this function
/// calls `periphery_client` which in some paths calls back this function `refresh_server_cache`.
/// While infinite recursion is prevented, the compiler needs some help to know the Send bound.
///
/// Clippy is not aware of this requirement, so the `manual_async_fn` lint is allowed here.
#[allow(clippy::manual_async_fn)]
/// Returns whether it refreshed the status, rather than returning
/// early.
pub fn refresh_server_cache(
  server: &Server,
  force: bool,
) -> impl Future<Output = bool> + Send + '_ {
  async move {
    // Concurrency controller to ensure it isn't done too often
    // when it happens in other contexts.
    let controller = refresh_server_cache_controller()
      .get_or_insert_default(&server.id)
      .await;
    let mut lock = match controller.try_lock() {
      Ok(lock) => lock,
      Err(_) if force => controller.lock().await,
      Err(_) => return false,
    };

    let now = komodo_timestamp();

    // early return if called again sooner than 1s.
    if !force && *lock > now - 1_000 {
      return false;
    }

    *lock = now;

    let resources = RefreshCacheResources::load_server(server).await;

    // Handle server disabled
    if !server.config.enabled {
      resources.insert_status_unknown().await;
      insert_server_status(
        server,
        ServerState::Disabled,
        None,
        None,
        None,
        None,
        None,
      )
      .await;
      periphery_connections().remove(&server.id).await;
      return true;
    }

    let periphery = match periphery_client(server).await {
      Ok(periphery) => periphery,
      Err(e) => {
        resources.insert_status_unknown().await;
        insert_server_status(
          server,
          ServerState::NotOk,
          None,
          None,
          None,
          None,
          Serror::from(&e),
        )
        .await;
        return true;
      }
    };

    let PollStatusResponse {
      periphery_info,
      system_info,
      system_stats,
      mut docker,
    } = match periphery
      .request(api::poll::PollStatus {
        include_stats: server.config.stats_monitoring,
        include_docker: true,
      })
      .await
    {
      Ok(info) => info,
      Err(e) => {
        resources.insert_status_unknown().await;
        insert_server_status(
          server,
          ServerState::NotOk,
          None,
          None,
          None,
          None,
          Serror::from(&e),
        )
        .await;
        return true;
      }
    };

    if let Some(docker) = &mut docker {
      docker.containers.iter_mut().for_each(|container| {
        container.server_id = Some(server.id.clone());
        container.server_name = Some(server.name.clone());
      });
    }

    let containers = docker
      .as_ref()
      .map(|docker| docker.containers.as_slice())
      .unwrap_or(&[]);
    let images = docker
      .as_ref()
      .map(|docker| docker.images.as_slice())
      .unwrap_or(&[]);

    tokio::join!(
      resources::update_server_stack_cache(
        resources.stacks,
        containers,
        images
      ),
      resources::update_server_deployment_cache(
        resources.deployments,
        containers,
        images,
      ),
    );

    insert_server_status(
      server,
      ServerState::Ok,
      Some(periphery_info),
      Some(system_info),
      system_stats.map(|stats| filter_volumes(server, stats)),
      docker,
      None,
    )
    .await;

    let status_cache = repo_status_cache();
    for repo in resources.repos {
      let (latest_hash, latest_message) = periphery
        .request(GetLatestCommit {
          name: repo.name.clone(),
          path: optional_string(&repo.config.path),
        })
        .await
        .ok()
        .flatten()
        .map(|c| (c.hash, c.message))
        .unzip();
      status_cache
        .insert(
          repo.id,
          CachedRepoStatus {
            latest_hash,
            latest_message,
          }
          .into(),
        )
        .await;
    }
    true
  }
}

struct RefreshCacheResources {
  stacks: Vec<Stack>,
  deployments: Vec<Deployment>,
  repos: Vec<Repo>,
}

impl RefreshCacheResources {
  pub async fn load_server(server: &Server) -> Self {
    // A Stack / Deployment with a Swarm is in Swarm mode even if it
    // has a Server too: the Swarm's monitoring loop handles it.
    let not_swarm = || {
      doc! {
        "config.server_id": &server.id,
        "$or": [
          { "config.swarm_id": "" },
          { "config.swarm_id": { "$exists": false } },
        ],
      }
    };
    let (stacks, deployments, repos) = tokio::join!(
      find_collect(&db_client().stacks, not_swarm(), None),
      find_collect(&db_client().deployments, not_swarm(), None),
      find_collect(
        &db_client().repos,
        doc! { "config.server_id": &server.id },
        None,
      ),
    );

    let stacks = stacks.inspect_err(|e|  error!("Failed to get stacks list from db (update server status cache) | server: {} | {e:#}", server.name)).unwrap_or_default();
    let deployments =  deployments.inspect_err(|e| error!("Failed to get deployments list from db (update server status cache) | server : {} | {e:#}", server.name)).unwrap_or_default();
    let repos = repos.inspect_err(|e|  error!("Failed to get repos list from db (update server status cache) | server: {} | {e:#}", server.name)).unwrap_or_default();

    Self {
      stacks,
      deployments,
      repos,
    }
  }

  pub async fn load_swarm(swarm: &Swarm) -> Self {
    let (stacks, deployments) = tokio::join!(
      find_collect(
        &db_client().stacks,
        doc! { "config.swarm_id": &swarm.id },
        None,
      ),
      find_collect(
        &db_client().deployments,
        doc! { "config.swarm_id": &swarm.id },
        None,
      ),
    );

    let stacks = stacks.inspect_err(|e|  error!("Failed to get stacks list from db (update swarm status cache) | swarm: {} | {e:#}", swarm.name)).unwrap_or_default();
    let deployments =  deployments.inspect_err(|e| error!("Failed to get deployments list from db (update swarm status cache) | swarm : {} | {e:#}", swarm.name)).unwrap_or_default();

    Self {
      stacks,
      deployments,
      repos: Default::default(),
    }
  }

  pub async fn insert_status_unknown(self) {
    insert_stacks_status_unknown(self.stacks).await;
    insert_deployments_status_unknown(self.deployments).await;
    insert_repos_status_unknown(self.repos).await;
  }
}

fn filter_volumes(
  server: &Server,
  mut stats: SystemStats,
) -> SystemStats {
  stats.disks.retain(|disk| {
    // Always filter out volume mounts
    !disk.mount.starts_with("/var/lib/docker/volumes")
    // Filter out any that were declared to ignore in server config
      && !server
        .config
        .ignore_mounts
        .iter()
        .any(|mount| disk.mount.starts_with(mount))
  });
  stats
}
