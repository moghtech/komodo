use std::time::Duration;

use async_timing_util::{Timelength, get_timelength_in_ms};
use komodo_client::entities::{
  build::Build, repo::Repo, resource::Resource, stack::Stack,
  sync::ResourceSync,
};
use tokio::time::{Interval, MissedTickBehavior};

use crate::{
  config::core_config, helpers::all_resources::AllResourcesById,
  state::all_resources_cache,
};

use super::KomodoResource;

mod build;
mod repo;
mod stack;
mod sync;

pub use build::{refresh_build_cache, with_on_host_periphery};
pub use repo::refresh_repo_cache;
pub use stack::refresh_stack_cache;
pub use sync::refresh_sync_pending;

pub fn spawn_all_resources_cache_refresh_loop() {
  tokio::spawn(async move {
    let mut interval = poll_interval(Duration::from_secs(15));
    loop {
      interval.tick().await;
      refresh_all_resources_cache().await;
    }
  });
}

/// An interval for a polling loop. A pass which takes longer than
/// the period is followed by the next one a full period later, not
/// by back to back passes making up for the missed ticks.
fn poll_interval(period: Duration) -> Interval {
  let mut interval = tokio::time::interval(period);
  interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
  interval
}

/// The longest the refresh of one resource may hold up the loop,
/// which refreshes them one after another. Core's git commands
/// which reach the remote are capped at 5 min each
/// ([git::set_network_timeout]) and abort a stalled transfer,
/// this catches anything else.
const RESOURCE_REFRESH_TIMEOUT: Duration =
  Duration::from_secs(15 * 60);

/// Runs the refresh of one resource, giving up on it after `timeout`
/// so the loop goes on to the next.
async fn refresh_within(
  timeout: Duration,
  resource: &str,
  name: &str,
  refresh: impl Future<Output = ()>,
) {
  if tokio::time::timeout(timeout, refresh).await.is_err() {
    warn!(
      "Refresh task | {resource} {name} took over {timeout:?} to refresh, moving on"
    );
  }
}

pub async fn refresh_all_resources_cache() {
  let all = match AllResourcesById::load().await {
    Ok(all) => all,
    Err(e) => {
      error!("Failed to load all resources by id cache | {e:#}");
      return;
    }
  };
  all_resources_cache().store(all.into());
  crate::permission::refresh_readable_tags_cache().await;
}

pub fn spawn_resource_refresh_loop() {
  let interval: Timelength = core_config()
    .resource_poll_interval
    .try_into()
    .expect("Invalid resource poll interval");
  tokio::spawn(async move {
    let mut interval = poll_interval(Duration::from_millis(
      get_timelength_in_ms(interval) as u64,
    ));
    loop {
      interval.tick().await;
      refresh_all().await;
    }
  });
}

async fn refresh_all() {
  refresh_all_of::<Stack, _, _>(refresh_stack_cache).await;
  refresh_all_of::<Build, _, _>(refresh_build_cache).await;
  refresh_all_of::<Repo, _, _>(refresh_repo_cache).await;
  refresh_all_of::<ResourceSync, _, _>(refresh_sync_pending).await;
}

/// Refreshes every resource of the type, one after another, each
/// bounded by [RESOURCE_REFRESH_TIMEOUT].
async fn refresh_all_of<T, F, R>(
  refresh: impl Fn(Resource<T::Config, T::Info>) -> F,
) where
  T: KomodoResource,
  F: Future<Output = anyhow::Result<R>>,
{
  let resource_type = T::resource_type();
  let Ok(resources) =
    super::list_all_resources_skipping_invalid::<T>(None)
      .await
      .inspect_err(|e| {
        warn!(
          "Failed to get {resource_type}s from database in refresh task | {e:#}"
        )
      })
  else {
    return;
  };
  for resource in resources {
    let refresh = async {
      // Read again: the pass may have taken a while since the list.
      let res = match super::get::<T>(&resource.id).await {
        Ok(resource) => refresh(resource).await.map(|_| ()),
        Err(e) => Err(e),
      };
      if let Err(e) = res {
        warn!(
          "Failed to refresh {resource_type} cache in refresh task | {resource_type}: {} | {e:#}",
          resource.name
        )
      }
    };
    refresh_within(
      RESOURCE_REFRESH_TIMEOUT,
      resource_type.as_ref(),
      &resource.name,
      refresh,
    )
    .await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn polling_loops_skip_missed_ticks() {
    let interval = poll_interval(Duration::from_secs(15));
    assert_eq!(
      interval.missed_tick_behavior(),
      MissedTickBehavior::Delay
    );
  }

  #[tokio::test]
  async fn a_stuck_refresh_is_given_up_on() {
    let timeout = Duration::from_millis(50);
    let started = std::time::Instant::now();
    refresh_within(timeout, "Stack", "stuck", std::future::pending())
      .await;
    let elapsed = started.elapsed();
    assert!(
      elapsed >= timeout && elapsed < Duration::from_secs(5),
      "{elapsed:?}"
    );
    // A refresh within the time runs to its end.
    let mut done = false;
    refresh_within(timeout, "Stack", "quick", async { done = true })
      .await;
    assert!(done);
  }
}
