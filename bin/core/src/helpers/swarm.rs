use anyhow::{Context as _, anyhow};
use komodo_client::entities::server::{Server, ServerState};
use mogh_resolver::HasResponse;
use periphery_client::api::{
  GetVersion,
  compose::{GetComposeContentsOnHost, WriteComposeContentsToHost},
  docker::GetLatestImageDigest,
  swarm::{
    CreateSwarmConfig, CreateSwarmSecret, CreateSwarmService,
    DeploySwarmStack, GetSwarmServiceLog, GetSwarmServiceLogSearch,
    InspectSwarmConfig, InspectSwarmNode, InspectSwarmSecret,
    InspectSwarmService, InspectSwarmStack, InspectSwarmTask,
    PollSwarmStatus, RemoveSwarmConfigs, RemoveSwarmNodes,
    RemoveSwarmSecrets, RemoveSwarmServices, RemoveSwarmStacks,
    RotateSwarmConfig, RotateSwarmSecret, UpdateSwarmNode,
  },
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
  helpers::{cancel::DeployCancels, periphery_client},
  resource,
  state::{
    all_resources_cache, periphery_connections, server_status_cache,
  },
};

/// A request [swarm_request] can send to a Swarm's managers.
pub trait SwarmRequest {
  /// Whether the request may go to the next manager after it reached
  /// one and failed there. True for reads, which change nothing.
  /// Anything else may have run on that manager (or still be running,
  /// eg. when the connection dropped while waiting for it), so it only
  /// goes to the next manager when it never reached the previous one.
  const RETRY_SAFE: bool;
}

macro_rules! swarm_requests {
  ($retry_safe:literal: $($request:ty),+ $(,)?) => {
    $(
      impl SwarmRequest for $request {
        const RETRY_SAFE: bool = $retry_safe;
      }
    )+
  };
}

swarm_requests!(true:
  PollSwarmStatus,
  GetVersion,
  InspectSwarmNode,
  InspectSwarmService,
  InspectSwarmTask,
  InspectSwarmStack,
  InspectSwarmSecret,
  InspectSwarmConfig,
  GetSwarmServiceLog,
  GetSwarmServiceLogSearch,
  GetLatestImageDigest,
  GetComposeContentsOnHost,
  // Writing the same contents again changes nothing.
  WriteComposeContentsToHost,
);

swarm_requests!(false:
  DeploySwarmStack,
  RemoveSwarmStacks,
  CreateSwarmService,
  RemoveSwarmServices,
  UpdateSwarmNode,
  RemoveSwarmNodes,
  CreateSwarmConfig,
  RotateSwarmConfig,
  RemoveSwarmConfigs,
  CreateSwarmSecret,
  RotateSwarmSecret,
  RemoveSwarmSecrets,
);

/// Sends the request to the Swarm's manager Servers in order,
/// returning the first success. Servers which aren't reachable are
/// skipped. When none succeeds, the error names what went wrong
/// with each Server.
///
/// A request which isn't [SwarmRequest::RETRY_SAFE] only goes on to
/// the next Server while it provably never reached one: the Server is
/// unreachable, disabled or not connected. Once it reached one and
/// failed, it's not sent again, as it may have run there.
pub async fn swarm_request<T>(
  server_ids: &[String],
  request: T,
) -> anyhow::Result<T::Response>
where
  T: std::fmt::Debug + Clone + Serialize + HasResponse + SwarmRequest,
  T::Response: DeserializeOwned,
{
  send_swarm_request(server_ids, request, None).await
}

/// [swarm_request] of a deploy, which is sent along with its
/// `cancels`: they go to the manager the deploy went to, and stop it
/// there ([DeployCancels::request]).
pub async fn swarm_deploy_request<T>(
  server_ids: &[String],
  request: T,
  cancels: &mut DeployCancels,
) -> anyhow::Result<T::Response>
where
  T: std::fmt::Debug + Clone + Serialize + HasResponse + SwarmRequest,
  T::Response: DeserializeOwned,
{
  send_swarm_request(server_ids, request, Some(cancels)).await
}

async fn send_swarm_request<T>(
  server_ids: &[String],
  request: T,
  mut cancels: Option<&mut DeployCancels>,
) -> anyhow::Result<T::Response>
where
  T: std::fmt::Debug + Clone + Serialize + HasResponse + SwarmRequest,
  T::Response: DeserializeOwned,
{
  if server_ids.is_empty() {
    return Err(anyhow!(
      "The Swarm has no manager Servers configured"
    ));
  }
  let status_cache = server_status_cache();
  let mut errors = Vec::<String>::new();
  for server_id in server_ids {
    let state = status_cache
      .get(server_id)
      .await
      .map(|status| status.state)
      .unwrap_or_default();
    let unavailable = match state {
      ServerState::Ok => None,
      ServerState::NotOk => Some("unreachable"),
      ServerState::Disabled => Some("disabled"),
    };
    if let Some(unavailable) = unavailable {
      errors.push(format!(
        "{}: Server is {unavailable}",
        server_label(server_id)
      ));
      continue;
    }
    let server = match resource::get_stored::<Server>(server_id).await
    {
      Ok(server) => server,
      Err(e) => {
        errors.push(format!("{}: {e:#}", server_label(server_id)));
        continue;
      }
    };
    let periphery = match periphery_client(&server).await {
      Ok(periphery) => periphery,
      Err(e) => {
        errors.push(format!("{}: {e:#}", server.name));
        continue;
      }
    };
    // Checked before sending (the request checks it again), so a
    // Server which isn't connected is known not to have received it.
    if let Err(e) = wait_connected(&periphery.id).await {
      errors.push(format!("{}: {e:#}", server.name));
      continue;
    }
    let res = match cancels.as_deref_mut() {
      Some(cancels) => {
        cancels.request(&periphery, request.clone()).await
      }
      None => periphery.request(request.clone()).await,
    };
    match res {
      Ok(res) => return Ok(res),
      Err(e) => {
        errors.push(format!("{}: {e:#}", server.name));
        if !T::RETRY_SAFE {
          return Err(anyhow!("{}", errors.join(" | ")).context(
            "Failed to request from Swarm. Not sent to any other manager, as it may have run on this one",
          ));
        }
      }
    }
  }
  Err(
    anyhow!("{}", errors.join(" | "))
      .context("Failed to request from Swarm"),
  )
}

/// Errors if the connection to the Server isn't up,
/// after giving it a moment to reconnect.
async fn wait_connected(server_id: &String) -> anyhow::Result<()> {
  periphery_connections()
    .get(server_id)
    .await
    .context("Server is not connected")?
    .bail_if_not_connected()
    .await
}

/// The Server name for an error message, or the id
/// if it isn't in the resources cache.
fn server_label(server_id: &str) -> String {
  all_resources_cache()
    .load()
    .servers
    .get(server_id)
    .map(|server| server.name.clone())
    .unwrap_or_else(|| server_id.to_string())
}
