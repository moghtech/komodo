use std::{collections::HashSet, sync::OnceLock, time::Duration};

use async_timing_util::{
  Timelength, get_timelength_in_ms, wait_until_timelength,
};
use futures_util::{
  StreamExt as _,
  stream::{self, FuturesUnordered},
};
use komodo_client::entities::{
  deployment::Deployment,
  docker::DockerLists,
  komodo_timestamp, optional_string,
  repo::Repo,
  server::{Server, ServerState},
  stack::Stack,
  stats::SystemStats,
};
use mogh_cache::{CacheEntry, TimeoutCache};
use mogh_error::Serror;
use periphery_client::api::{
  self, git::GetLatestCommit, poll::PollStatusResponse,
};
use tokio::{sync::OwnedMutexGuard, time::Instant};

use crate::{
  config::monitoring_interval,
  helpers::periphery_client,
  monitor::{alert::check_alerts, record::record_server_stats},
  periphery::PeripheryClient,
  resource,
  state::{
    CachedRepoStatus, deployment_status_cache, periphery_connections,
    repo_status_cache,
  },
};

use self::{
  helpers::{
    insert_deployments_status_unknown, insert_server_status,
    insert_stacks_status_unknown,
  },
  hosted::HostedResources,
};

mod alert;
mod helpers;
mod hosted;
mod record;
mod resources;
mod swarm;

pub use hosted::read_hosted_stacks;
pub use swarm::{forget_swarm, refresh_swarm_cache};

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
/// Servers refreshed in time.
async fn refresh_all_server_cache(
  deadline: Duration,
) -> HashSet<String> {
  let servers = match resource::list_all_resources_skipping_invalid::<
    Server,
  >(None)
  .await
  {
    Ok(servers) => servers,
    Err(e) => {
      error!(
        "Failed to get server list (refresh server cache) | {e:#}"
      );
      return HashSet::new();
    }
  };
  // What the refreshes read of the Stacks / Deployments / Repos, for
  // every Server at once.
  let mut hosted = HostedResources::of_every_server().await;
  refresh_all("Server", servers, deadline, |server| {
    let hosted = hosted.remove(&server.id).unwrap_or_default();
    async move {
      refresh_server_cache_with(&server, false, Some(hosted))
        .await
        .then_some(server.id)
    }
  })
  .await
}

/// Refreshes each of the `items` (Servers / Swarms) in a task of its
/// own, waiting up to `deadline`, so that one slow one (eg. a hung
/// Docker daemon) doesn't hold up the rest. Returns the ids `refresh`
/// returned in time: of those it refreshed rather than skipped. The
/// ones still refreshing go on in the background, and the next ticks
/// skip them until they finish (they hold their [RefreshGate]).
async fn refresh_all<T, F>(
  what: &str,
  items: Vec<T>,
  deadline: Duration,
  mut refresh: impl FnMut(T) -> F,
) -> HashSet<String>
where
  F: Future<Output = Option<String>> + Send + 'static,
{
  let mut refreshes = items
    .into_iter()
    .map(|item| tokio::spawn(refresh(item)))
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
      "{what} monitoring | {} {what}(s) still refreshing after {deadline:?}, moving on",
      refreshes.len()
    );
  }
  refreshed
}

/// Keeps the status refreshes of each Server (or Swarm) one at a
/// time, and the background ones to one a second: the monitoring
/// loop skips a Server whose refresh is in progress or started less
/// than a second ago, while a forced refresh (eg. right after a
/// deploy) waits for the one in progress. All those waiting then
/// share one refresh.
pub struct RefreshGate(TimeoutCache<String, ()>);

/// Held for the length of a refresh, see [RefreshGate::enter].
pub type RefreshGuard = OwnedMutexGuard<CacheEntry<()>>;

impl RefreshGate {
  fn new() -> RefreshGate {
    RefreshGate(TimeoutCache::new(Duration::from_secs(1)))
  }

  /// Enters the refresh of `id`, for as long as the guard is held.
  /// `None` when not `force`d and its refresh is in progress, or
  /// started less than a second ago. When `force`d, `None` once a
  /// refresh which started after this call is done.
  pub async fn enter(
    &self,
    id: &str,
    force: bool,
  ) -> Option<RefreshGuard> {
    let asked = Instant::now();
    let entry = self.0.get_lock(id.to_string()).await;
    let mut guard = match entry.clone().try_lock_owned() {
      Ok(guard) => guard,
      Err(_) if force => entry.lock_owned().await,
      Err(_) => return None,
    };
    let done = if force {
      guard.last_set().is_some_and(|started| started > asked)
    } else {
      guard.is_fresh()
    };
    if done {
      return None;
    }
    // From its start: the next background refresh
    // goes ahead a second after this one started.
    guard.set(&Ok(()));
    Some(guard)
  }

  /// Forgets a deleted Server / Swarm. One whose refresh is still in
  /// progress is pruned once its result is stale.
  pub async fn forget(&self, id: &str) {
    if !self.0.remove(&id.to_string()).await {
      self.0.prune().await;
    }
  }
}

fn server_refresh_gate() -> &'static RefreshGate {
  static GATE: OnceLock<RefreshGate> = OnceLock::new();
  GATE.get_or_init(RefreshGate::new)
}

/// Forgets a deleted Server's refreshes.
pub async fn forget_server(id: &str) {
  server_refresh_gate().forget(id).await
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
  refresh_server_cache_with(server, force, None)
}

/// [refresh_server_cache], with the Stacks / Deployments / Repos of
/// the Server `hosted` already read for the monitoring tick, or `None`
/// to read them.
#[allow(clippy::manual_async_fn)]
fn refresh_server_cache_with(
  server: &Server,
  force: bool,
  hosted: Option<HostedResources>,
) -> impl Future<Output = bool> + Send + '_ {
  async move {
    let Some(_gate) =
      server_refresh_gate().enter(&server.id, force).await
    else {
      return false;
    };

    // As stored now: an edit may share this refresh.
    let stored = if force {
      crate::resource::get::<Server>(&server.id).await.ok()
    } else {
      None
    };
    let server = stored.as_ref().unwrap_or(server);

    let now = komodo_timestamp();

    let resources = match hosted {
      Some(hosted) => hosted,
      None => HostedResources::of_server(server).await,
    };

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
        0,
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
          0,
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
      docker_error,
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
          0,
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

    let docker_unknown = update_hosted_status(
      resources.stacks,
      resources.deployments,
      docker.as_ref(),
    )
    .await;

    // Reached, but its Docker didn't list the containers: shown on
    // the Server, which stays Ok (its stats and the rest still work).
    let docker_error = docker_error.map(|e| {
      Serror::from(
        &anyhow::Error::msg(e)
          .context("Periphery failed to list the Docker containers"),
      )
    });

    insert_server_status(
      server,
      ServerState::Ok,
      Some(periphery_info),
      Some(system_info),
      system_stats.map(|stats| filter_volumes(server, stats)),
      docker,
      docker_error,
      docker_unknown,
    )
    .await;

    refresh_repo_commits(&periphery, resources.repos, now).await;

    true
  }
}

/// Writes the status of a reached Server's Stacks and Deployments
/// from its Docker lists. Without them (Periphery couldn't list the
/// containers, or has no Docker) what runs isn't known: they are
/// Unknown, which state change alerts skip and deletes don't take
/// for "nothing to tear down", rather than the Down / NotDeployed an
/// empty list gives. Returns how many it left Unknown so, which the
/// ServerDockerUnavailable alert is about
/// ([CachedServerStatus::docker_unknown]).
///
/// [CachedServerStatus::docker_unknown]: crate::state::CachedServerStatus::docker_unknown
async fn update_hosted_status(
  stacks: Vec<Stack>,
  deployments: Vec<Deployment>,
  docker: Option<&DockerLists>,
) -> usize {
  let Some(docker) = docker else {
    let unknown = stacks.len() + deployments.len();
    tokio::join!(
      insert_stacks_status_unknown(stacks),
      insert_deployments_status_unknown(deployments),
    );
    return unknown;
  };
  tokio::join!(
    resources::update_server_stack_cache(
      stacks,
      &docker.containers,
      &docker.images,
    ),
    resources::update_server_deployment_cache(
      deployments,
      &docker.containers,
      &docker.images,
    ),
  );
  0
}

/// How often the commit of a Repo's clone is read again when Komodo
/// didn't Clone / Pull it since, to see changes made on the host.
const REPO_COMMIT_RECHECK_MS: i64 = 5 * 60 * 1_000;

/// How many Repos of a Server have their commit read at once.
const REPO_COMMIT_CONCURRENCY: usize = 8;

/// Reads the commit of each Repo's clone on the Server, a few at a
/// time, when [repo_commit_stale]. It changes when the Repo is cloned
/// or pulled, which Komodo records on the Repo, not on every tick:
/// each read is a round trip and two git processes on the host,
/// within the Server's refresh. A failed read keeps the last known
/// commit, and is tried again next tick.
async fn refresh_repo_commits(
  periphery: &PeripheryClient,
  repos: Vec<Repo>,
  now: i64,
) {
  let status_cache = repo_status_cache();
  stream::iter(repos)
    .for_each_concurrent(REPO_COMMIT_CONCURRENCY, |repo| async move {
      let cached = status_cache.get(&repo.id).await;
      if !repo_commit_stale(
        cached.as_deref(),
        repo.info.last_pulled_at,
        now,
      ) {
        return;
      }
      let commit = match periphery
        .request(GetLatestCommit {
          name: repo.name.clone(),
          path: optional_string(&repo.config.path),
        })
        .await
      {
        Ok(commit) => commit,
        Err(e) => {
          debug!(
            "Failed to get the latest commit of Repo {} | {e:#}",
            repo.name
          );
          return;
        }
      };
      let (latest_hash, latest_message) =
        commit.map(|c| (c.hash, c.message)).unzip();
      status_cache
        .insert(
          repo.id,
          CachedRepoStatus {
            latest_hash,
            latest_message,
            checked_at: now,
            pulled_at: repo.info.last_pulled_at,
          }
          .into(),
        )
        .await;
    })
    .await;
}

/// Whether the cached commit of a Repo's clone is to be read again:
/// never read, Cloned / Pulled by Komodo since, or read over
/// [REPO_COMMIT_RECHECK_MS] ago.
fn repo_commit_stale(
  cached: Option<&CachedRepoStatus>,
  last_pulled_at: i64,
  now: i64,
) -> bool {
  let Some(cached) = cached else {
    return true;
  };
  cached.checked_at == 0
    || cached.pulled_at != last_pulled_at
    || now - cached.checked_at >= REPO_COMMIT_RECHECK_MS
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

#[cfg(test)]
mod tests {
  use database::mungos::mongodb::bson::oid::ObjectId;
  use komodo_client::entities::{
    deployment::DeploymentState, stack::StackState,
  };

  use crate::state::stack_status_cache;

  use super::*;

  async fn hosted_states(
    docker: Option<&DockerLists>,
  ) -> (StackState, DeploymentState, usize) {
    let stack = Stack {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    let deployment = Deployment {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    let (stack_id, deployment_id) =
      (stack.id.clone(), deployment.id.clone());
    let unknown =
      update_hosted_status(vec![stack], vec![deployment], docker)
        .await;
    let stack = stack_status_cache().get(&stack_id).await.unwrap();
    let deployment =
      deployment_status_cache().get(&deployment_id).await.unwrap();
    assert_eq!(stack.curr.state, stack.curr.lifecycle_state);
    assert_eq!(
      deployment.curr.state,
      deployment.curr.lifecycle_state
    );
    (stack.curr.state, deployment.curr.state, unknown)
  }

  /// No Docker lists (Periphery failed to list the containers) is
  /// not "no containers": the hosted Stacks / Deployments are
  /// Unknown, not Down / NotDeployed, and counted for the
  /// ServerDockerUnavailable alert.
  #[tokio::test]
  async fn missing_docker_lists_leave_hosted_resources_unknown() {
    assert_eq!(
      hosted_states(None).await,
      (StackState::Unknown, DeploymentState::Unknown, 2)
    );
    // An answered empty list is the truth: nothing runs.
    assert_eq!(
      hosted_states(Some(&DockerLists::default())).await,
      (StackState::Down, DeploymentState::NotDeployed, 0)
    );
    // Nothing hosted: nothing left Unknown.
    assert_eq!(
      update_hosted_status(Vec::new(), Vec::new(), None).await,
      0
    );
  }

  /// A Periphery before v2.4 answers no `docker_error`.
  #[test]
  fn poll_answers_without_a_docker_error_are_read() {
    let answer = PollStatusResponse {
      periphery_info: Default::default(),
      system_info: Default::default(),
      system_stats: None,
      docker: Some(DockerLists::default()),
      docker_error: Some(String::from("connection refused")),
    };
    let mut json = serde_json::to_value(&answer).unwrap();
    json
      .as_object_mut()
      .unwrap()
      .remove("docker_error")
      .unwrap();
    let answer: PollStatusResponse =
      serde_json::from_value(json).unwrap();
    assert!(answer.docker.is_some());
    assert!(answer.docker_error.is_none());
  }

  /// A Server's refreshes go one at a time, the background ones at
  /// most once a second, while forced ones wait for the one in
  /// progress and then go ahead.
  #[tokio::test(start_paused = true)]
  async fn refreshes_go_one_at_a_time_and_once_a_second() {
    let gate = RefreshGate::new();
    let first = gate.enter("s", false).await;
    assert!(first.is_some());
    // In progress: the loop skips it, other Servers go on.
    assert!(gate.enter("s", false).await.is_none());
    assert!(gate.enter("other", false).await.is_some());
    // A forced refresh waits for it.
    assert!(
      tokio::time::timeout(
        Duration::from_millis(100),
        gate.enter("s", true)
      )
      .await
      .is_err()
    );
    drop(first);
    // Started less than a second ago: skipped, unless forced.
    assert!(gate.enter("s", false).await.is_none());
    assert!(gate.enter("s", true).await.is_some());
    tokio::time::advance(Duration::from_millis(1_001)).await;
    assert!(gate.enter("s", false).await.is_some());
  }

  /// However many forced refreshes wait for the one in progress, one
  /// more follows, and none of them returns before it is done.
  #[tokio::test(start_paused = true)]
  async fn waiting_forced_refreshes_share_one() {
    let gate = RefreshGate::new();
    let in_progress = gate.enter("s", true).await;
    tokio::time::advance(Duration::from_millis(1)).await;
    let refresh = Duration::from_millis(10);
    let waiting =
      futures_util::future::join_all((0..100).map(|_| async {
        let entered = gate.enter("s", true).await;
        if entered.is_some() {
          tokio::time::sleep(refresh).await;
        }
        (entered.is_some(), Instant::now())
      }));
    let (waiting, released) = tokio::join!(waiting, async {
      tokio::time::sleep(refresh).await;
      drop(in_progress);
      Instant::now()
    });
    assert_eq!(waiting.iter().filter(|(own, _)| *own).count(), 1);
    assert!(
      waiting.iter().all(|(_, done)| *done >= released + refresh)
    );
    // Nothing in progress: always one of its own.
    assert!(gate.enter("s", true).await.is_some());
    assert!(gate.enter("s", true).await.is_some());
  }

  /// A deleted Server / Swarm leaves nothing behind, also when its
  /// refresh was in progress at the delete.
  #[tokio::test(start_paused = true)]
  async fn deleted_servers_are_forgotten() {
    let gate = RefreshGate::new();
    drop(gate.enter("deleted", false).await);
    assert_eq!(gate.0.len().await, 1);
    gate.forget("deleted").await;
    assert!(gate.0.is_empty().await);

    let refreshing = gate.enter("busy", false).await;
    gate.forget("busy").await;
    assert_eq!(gate.0.len().await, 1);
    drop(refreshing);
    tokio::time::advance(Duration::from_millis(1_001)).await;
    gate.forget("busy").await;
    assert!(gate.0.is_empty().await);
  }

  #[test]
  fn repo_commits_are_read_again_only_when_stale() {
    let now = 10 * REPO_COMMIT_RECHECK_MS;
    let read = |checked_at, pulled_at| CachedRepoStatus {
      latest_hash: Some(String::from("abc123")),
      checked_at,
      pulled_at,
      ..Default::default()
    };
    // Never read, or unknown (the Server was unreachable).
    assert!(repo_commit_stale(None, 0, now));
    assert!(repo_commit_stale(
      Some(&CachedRepoStatus::default()),
      0,
      now
    ));
    // Read on the last tick, not pulled since.
    assert!(!repo_commit_stale(Some(&read(now - 15_000, 7)), 7, now));
    // Cloned / Pulled by Komodo since.
    assert!(repo_commit_stale(Some(&read(now - 15_000, 7)), 8, now));
    // Due for the recheck.
    assert!(repo_commit_stale(
      Some(&read(now - REPO_COMMIT_RECHECK_MS, 7)),
      7,
      now
    ));
  }
}
