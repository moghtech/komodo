use std::{sync::OnceLock, time::Duration};

use anyhow::anyhow;
use async_timing_util::wait_until_timelength;
use komodo_client::entities::{
  docker::node::NodeState,
  swarm::{Swarm, SwarmState},
};
use periphery_client::api::swarm::{
  PollSwarmStatus, PollSwarmStatusResponse,
};

use crate::{
  config::monitoring_interval,
  helpers::swarm::swarm_request,
  monitor::{
    RefreshGate,
    hosted::HostedResources,
    refresh_all, refresh_deadline,
    resources::{
      update_swarm_deployment_cache, update_swarm_stack_cache,
    },
  },
  resource,
  state::{CachedSwarmStatus, swarm_status_cache},
};

const ADDITIONAL_MS: u128 = 1000;

pub fn spawn_swarm_monitoring_loop() {
  tokio::spawn(async move {
    let interval = monitoring_interval();
    let deadline = refresh_deadline(interval);
    refresh_all_swarm_cache(deadline).await;
    loop {
      wait_until_timelength(interval, ADDITIONAL_MS).await;
      refresh_all_swarm_cache(deadline).await;
    }
  });
}

/// Refreshes every Swarm, waiting up to `deadline`, so one hung
/// manager (eg. its Docker daemon) doesn't hold up the other Swarms.
async fn refresh_all_swarm_cache(deadline: Duration) {
  let swarms = match resource::list_all_resources_skipping_invalid::<
    Swarm,
  >(None)
  .await
  {
    Ok(swarms) => swarms,
    Err(e) => {
      error!(
        "Failed to get swarm list (refresh swarm cache) | {e:#}"
      );
      return;
    }
  };
  // What the refreshes read of the Stacks / Deployments, for every
  // Swarm at once.
  let mut hosted = HostedResources::of_every_swarm().await;
  refresh_all("Swarm", swarms, deadline, |swarm| {
    let hosted = hosted.remove(&swarm.id).unwrap_or_default();
    async move {
      refresh_swarm_cache_with(&swarm, false, Some(hosted))
        .await
        .then_some(swarm.id)
    }
  })
  .await;
}

fn swarm_refresh_gate() -> &'static RefreshGate {
  static GATE: OnceLock<RefreshGate> = OnceLock::new();
  GATE.get_or_init(RefreshGate::new)
}

/// Forgets a deleted Swarm's refreshes.
pub async fn forget_swarm(id: &str) {
  swarm_refresh_gate().forget(id).await
}

/// The background loop will call this with force: false,
/// which exits early if the lock is busy or it was completed too recently.
/// If force is true, it will wait on simultaneous calls, and will
/// ignore the restriction on being completed too recently.
/// Returns whether it refreshed the status, rather than returning
/// early.
pub async fn refresh_swarm_cache(swarm: &Swarm, force: bool) -> bool {
  refresh_swarm_cache_with(swarm, force, None).await
}

/// [refresh_swarm_cache], with the Stacks / Deployments of the Swarm
/// `hosted` already read for the monitoring tick, or `None` to read
/// them.
async fn refresh_swarm_cache_with(
  swarm: &Swarm,
  force: bool,
  hosted: Option<HostedResources>,
) -> bool {
  let Some(_gate) =
    swarm_refresh_gate().enter(&swarm.id, force).await
  else {
    return false;
  };

  // As stored now: an edit may share this refresh.
  let stored = if force {
    crate::resource::get::<Swarm>(&swarm.id).await.ok()
  } else {
    None
  };
  let swarm = stored.as_ref().unwrap_or(swarm);

  let resources = match hosted {
    Some(hosted) => hosted,
    None => HostedResources::of_swarm(swarm).await,
  };

  if swarm.config.server_ids.is_empty() {
    resources.insert_status_unknown().await;
    swarm_status_cache()
      .insert(
        swarm.id.clone(),
        CachedSwarmStatus {
          id: swarm.id.clone(),
          state: SwarmState::Unknown,
          inspect: None,
          lists: None,
          err: Some(
            anyhow!("No servers configured as manager nodes").into(),
          ),
        }
        .into(),
      )
      .await;
    return true;
  }

  let res = swarm_request(&swarm.config.server_ids, PollSwarmStatus {})
    .await
    .and_then(|res| {
      // Periphery fails the poll on a Server which can't inspect the
      // swarm (eg. not an active manager). An older one answers without
      // the inspect instead, and empty lists, which aren't the Swarm's.
      if res.inspect.is_none() {
        Err(anyhow!(
          "Swarm inspect not available, the Server may not be an active manager"
        ))
      } else {
        Ok(res)
      }
    });
  let PollSwarmStatusResponse { inspect, lists } = match res {
    Ok(info) => info,
    Err(e) => {
      resources.insert_status_unknown().await;
      swarm_status_cache()
        .insert(
          swarm.id.clone(),
          CachedSwarmStatus {
            id: swarm.id.clone(),
            state: SwarmState::Unknown,
            inspect: None,
            lists: None,
            err: Some(e.into()),
          }
          .into(),
        )
        .await;
      return true;
    }
  };

  let mut state = SwarmState::Healthy;

  for node in &lists.nodes {
    if !matches!(node.state, Some(NodeState::READY)) {
      state = SwarmState::Unhealthy;
    }
  }

  tokio::join!(
    update_swarm_stack_cache(
      resources.stacks,
      &lists.stacks,
      &lists.services,
    ),
    update_swarm_deployment_cache(
      resources.deployments,
      &lists.services,
    )
  );

  swarm_status_cache()
    .insert(
      swarm.id.clone(),
      CachedSwarmStatus {
        id: swarm.id.clone(),
        state,
        inspect,
        lists: Some(lists),
        err: None,
      }
      .into(),
    )
    .await;
  true
}
