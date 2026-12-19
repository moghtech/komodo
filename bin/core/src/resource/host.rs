//! What Stacks and Deployments share as resources attached to a
//! Swarm (which takes precedence) or a Server.

use anyhow::Context as _;
use indexmap::IndexSet;
use komodo_client::entities::{
  ResourceTarget, ResourceTargetVariant, SwarmOrServer,
  permission::{PermissionLevel, SpecificPermission},
  server::{Server, ServerState},
  swarm::Swarm,
  user::User,
};

use crate::{
  helpers::query::get_swarm_or_server,
  monitor::{refresh_server_cache, refresh_swarm_cache},
  permission::get_check_permissions,
  state::server_status_cache,
};

/// The specific permissions the creator of a Stack / Deployment gets
/// on it, with full access: the ones it otherwise inherits from its
/// Swarm / Server ([host_target]).
pub fn host_creator_permissions() -> IndexSet<SpecificPermission> {
  [
    SpecificPermission::Inspect,
    SpecificPermission::Logs,
    SpecificPermission::Terminal,
  ]
  .into_iter()
  .collect()
}

/// The Swarm (it takes precedence) or Server a Stack / Deployment is
/// attached to, which it inherits its specific permissions (Logs,
/// Inspect, Terminal) from.
pub fn host_target(
  swarm_id: &str,
  server_id: &str,
) -> Option<ResourceTarget> {
  if !swarm_id.is_empty() {
    Some(ResourceTarget::Swarm(swarm_id.to_string()))
  } else if !server_id.is_empty() {
    Some(ResourceTarget::Server(server_id.to_string()))
  } else {
    None
  }
}

/// Resolves the Swarm / Server of a Stack / Deployment config (given
/// by id or name) to their ids, refusing the ones the user may not
/// attach to (Read with Attach).
pub async fn validate_host_attach(
  swarm_id: &mut Option<String>,
  server_id: &mut Option<String>,
  user: &User,
  resource_type: ResourceTargetVariant,
) -> anyhow::Result<()> {
  if let Some(id) = swarm_id.as_deref()
    && !id.is_empty()
  {
    let swarm = get_check_permissions::<Swarm>(
      id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .with_context(|| {
      format!("Cannot attach {resource_type} to this Swarm")
    })?;
    *swarm_id = Some(swarm.id);
  }
  if let Some(id) = server_id.as_deref()
    && !id.is_empty()
  {
    let server = get_check_permissions::<Server>(
      id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .with_context(|| {
      format!("Cannot attach {resource_type} to this Server")
    })?;
    *server_id = Some(server.id);
  }
  Ok(())
}

/// After a Stack / Deployment is created on (or updated onto) a
/// Swarm / Server, refreshes the host's status so its state shows
/// right away. A host which can't be reached is left to the monitor.
pub async fn refresh_host_cache(
  swarm_id: &str,
  server_id: &str,
  target: &ResourceTarget,
) {
  if swarm_id.is_empty() && server_id.is_empty() {
    return;
  }
  match get_swarm_or_server(swarm_id, server_id).await {
    Ok(SwarmOrServer::Swarm(swarm)) => {
      refresh_swarm_cache(&swarm, true).await;
    }
    Ok(SwarmOrServer::Server(server)) => {
      refresh_server_cache(&server, true).await;
    }
    Ok(SwarmOrServer::None) => {}
    Err(e) => {
      let (variant, id) = target.extract_variant_id();
      warn!(
        "Failed to get Swarm or Server for {variant} {id} | {e:#}"
      )
    }
  }
}

/// After a Stack / Deployment update: when it's attached to no Swarm
/// or Server any more, clears its status ([clear_detached_status]),
/// else refreshes its host's ([refresh_host_cache]).
///
/// [clear_detached_status]: super::clear_detached_status
pub async fn after_host_update(
  swarm_id: &str,
  server_id: &str,
  target: ResourceTarget,
) {
  if swarm_id.is_empty() && server_id.is_empty() {
    super::clear_detached_status(target).await;
  } else {
    refresh_host_cache(swarm_id, server_id, &target).await;
  }
}

/// Polls the Swarm (it takes precedence) or Server now, forced, so
/// the cached states of what is attached to it are current. Not
/// checked for reachability first: an unreachable host is polled too
/// (which marks it so), and right after a Core restart a host which
/// wasn't polled yet reads as unreachable.
pub async fn poll_host(swarm_id: &str, server_id: &str) {
  if !swarm_id.is_empty() {
    match super::get::<Swarm>(swarm_id).await {
      Ok(swarm) => {
        refresh_swarm_cache(&swarm, true).await;
      }
      Err(e) => {
        warn!("Failed to get Swarm {swarm_id} to poll | {e:#}")
      }
    }
  } else if !server_id.is_empty() {
    match super::get::<Server>(server_id).await {
      Ok(server) => {
        refresh_server_cache(&server, true).await;
      }
      Err(e) => {
        warn!("Failed to get Server {server_id} to poll | {e:#}")
      }
    }
  }
}

/// The state of a Stack / Deployment which decides its teardown
/// before a delete. The cached state is `unknown` until its Swarm /
/// Server is polled after a Core restart, and while that can't be
/// reached: then the host is polled (`poll_host`, see [poll_host])
/// and the state read again, rather than skipping a teardown which
/// may be needed, which would leave its containers / services
/// running with no resource left to manage them.
pub async fn state_for_teardown<S, F>(
  unknown: S,
  state: impl Fn() -> F,
  poll_host: impl Future<Output = ()>,
) -> anyhow::Result<S>
where
  S: Copy + PartialEq,
  F: Future<Output = anyhow::Result<S>>,
{
  let current = state().await?;
  if current != unknown {
    return Ok(current);
  }
  poll_host.await;
  state().await
}

/// Whether the host is a disabled Server (without a Swarm), which
/// can't tear anything down until it's enabled again.
pub async fn on_disabled_server(
  swarm_id: &str,
  server_id: &str,
) -> bool {
  swarm_id.is_empty()
    && !server_id.is_empty()
    && server_status_cache()
      .get(&server_id.to_string())
      .await
      .is_some_and(|status| status.state == ServerState::Disabled)
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicUsize, Ordering};

  use komodo_client::entities::stack::StackState;

  use super::*;

  #[test]
  fn the_swarm_takes_precedence_as_host() {
    assert_eq!(
      host_target("swarm", "server"),
      Some(ResourceTarget::Swarm(String::from("swarm")))
    );
    assert_eq!(
      host_target("", "server"),
      Some(ResourceTarget::Server(String::from("server")))
    );
    assert_eq!(host_target("", ""), None);
  }

  #[tokio::test]
  async fn an_unknown_state_polls_the_host_first() {
    let reads = &AtomicUsize::new(0);
    let polled = &AtomicUsize::new(0);
    // Unknown until the host is polled, then Running.
    let state = move || async move {
      reads.fetch_add(1, Ordering::SeqCst);
      anyhow::Ok(if polled.load(Ordering::SeqCst) == 0 {
        StackState::Unknown
      } else {
        StackState::Running
      })
    };
    let poll = async {
      polled.fetch_add(1, Ordering::SeqCst);
    };
    let current =
      state_for_teardown(StackState::Unknown, state, poll)
        .await
        .unwrap();
    assert_eq!(current, StackState::Running);
    assert_eq!(polled.load(Ordering::SeqCst), 1);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
  }

  #[tokio::test]
  async fn a_known_state_does_not_poll() {
    let polled = AtomicUsize::new(0);
    let current = state_for_teardown(
      StackState::Unknown,
      || async { anyhow::Ok(StackState::Down) },
      async {
        polled.fetch_add(1, Ordering::SeqCst);
      },
    )
    .await
    .unwrap();
    assert_eq!(current, StackState::Down);
    assert_eq!(polled.load(Ordering::SeqCst), 0);
  }
}
