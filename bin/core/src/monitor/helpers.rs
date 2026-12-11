use komodo_client::entities::{
  alert::SeverityLevel,
  deployment::{Deployment, DeploymentState},
  docker::DockerLists,
  repo::Repo,
  server::{
    PeripheryInformation, Server, ServerConfig, ServerHealth,
    ServerHealthState, ServerState,
  },
  stack::{Stack, StackState},
  stats::{SingleDiskUsage, SystemInformation, SystemStats},
};
use mogh_error::Serror;

use crate::{
  monitor::alert::{
    record_deployment_state_change, record_stack_state_change,
  },
  state::{
    CachedDeploymentStatus, CachedRepoStatus, CachedServerStatus,
    CachedStackStatus, History, deployment_status_cache,
    repo_status_cache, server_status_cache, stack_status_cache,
  },
};

/// Writes the Server status to the cache. `docker_unknown`: the
/// Stacks and Deployments on it left Unknown for want of Docker lists
/// ([CachedServerStatus::docker_unknown]), 0 when it isn't reached or
/// Docker listed the containers.
#[allow(clippy::too_many_arguments)]
pub async fn insert_server_status(
  server: &Server,
  state: ServerState,
  periphery_info: Option<PeripheryInformation>,
  system_info: Option<SystemInformation>,
  system_stats: Option<SystemStats>,
  docker: Option<DockerLists>,
  err: impl Into<Option<Serror>>,
  docker_unknown: usize,
) {
  let health =
    system_stats.as_ref().map(|s| get_server_health(server, s));
  server_status_cache()
    .insert(
      server.id.clone(),
      CachedServerStatus {
        id: server.id.clone(),
        state,
        periphery_info,
        system_info,
        system_stats,
        health,
        docker,
        err: err.into(),
        docker_unknown,
      }
      .into(),
    )
    .await;
}

/// Writes the Stack status to the cache, with the previous lifecycle
/// state, queueing the change between them for the state change alert.
pub async fn insert_stack_status(curr: CachedStackStatus) {
  let status_cache = stack_status_cache();
  let prev = status_cache
    .get(&curr.id)
    .await
    .map(|s| s.curr.lifecycle_state);
  let history = History { curr, prev };
  record_stack_state_change(&history).await;
  status_cache
    .insert(history.curr.id.clone(), history.into())
    .await;
}

/// Writes the Deployment status to the cache, with the previous
/// lifecycle state, queueing the change between them for the state
/// change alert.
pub async fn insert_deployment_status(curr: CachedDeploymentStatus) {
  let status_cache = deployment_status_cache();
  let prev = status_cache
    .get(&curr.id)
    .await
    .map(|s| s.curr.lifecycle_state);
  let history = History { curr, prev };
  record_deployment_state_change(&history).await;
  status_cache
    .insert(history.curr.id.clone(), history.into())
    .await;
}

pub async fn insert_stacks_status_unknown(stacks: Vec<Stack>) {
  for stack in stacks {
    insert_stack_status(CachedStackStatus {
      id: stack.id,
      state: StackState::Unknown,
      lifecycle_state: StackState::Unknown,
      services: Vec::new(),
    })
    .await;
  }
}

pub async fn insert_deployments_status_unknown(
  deployments: Vec<Deployment>,
) {
  for deployment in deployments {
    insert_deployment_status(CachedDeploymentStatus {
      id: deployment.id,
      state: DeploymentState::Unknown,
      lifecycle_state: DeploymentState::Unknown,
      container: None,
      service: None,
      image_digests: None,
    })
    .await;
  }
}

pub async fn insert_repos_status_unknown(repos: Vec<Repo>) {
  let status_cache = repo_status_cache();
  for repo in repos {
    status_cache
      .insert(repo.id.clone(), CachedRepoStatus::default().into())
      .await;
  }
}

const ALERT_PERCENTAGE_THRESHOLD: f32 = 5.0;

fn get_server_health(
  server: &Server,
  SystemStats {
    cpu_perc,
    mem_used_gb,
    mem_total_gb,
    disks,
    ..
  }: &SystemStats,
) -> ServerHealth {
  let ServerConfig {
    cpu_warning,
    cpu_critical,
    mem_warning,
    mem_critical,
    disk_warning,
    disk_critical,
    ..
  } = &server.config;
  let mut health = ServerHealth::default();

  if cpu_perc >= cpu_critical {
    health.cpu.level = SeverityLevel::Critical;
  } else if cpu_perc >= cpu_warning {
    health.cpu.level = SeverityLevel::Warning
  } else if *cpu_perc < cpu_warning - ALERT_PERCENTAGE_THRESHOLD {
    health.cpu.should_close_alert = true
  }

  let mem_perc = 100.0 * mem_used_gb / mem_total_gb;
  if mem_perc >= *mem_critical {
    health.mem.level = SeverityLevel::Critical
  } else if mem_perc >= *mem_warning {
    health.mem.level = SeverityLevel::Warning
  } else if mem_perc
    < mem_warning - (ALERT_PERCENTAGE_THRESHOLD as f64)
  {
    health.mem.should_close_alert = true
  }

  for SingleDiskUsage {
    mount,
    used_gb,
    total_gb,
    ..
  } in disks
  {
    let perc = 100.0 * used_gb / total_gb;
    let mut state = ServerHealthState::default();
    if perc >= *disk_critical {
      state.level = SeverityLevel::Critical;
    } else if perc >= *disk_warning {
      state.level = SeverityLevel::Warning;
    } else if perc
      < disk_warning - (ALERT_PERCENTAGE_THRESHOLD as f64)
    {
      state.should_close_alert = true;
    };
    health.disks.insert(mount.clone(), state);
  }

  health
}
