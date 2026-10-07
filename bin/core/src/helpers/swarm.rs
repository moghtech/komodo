use anyhow::anyhow;
use komodo_client::entities::server::{Server, ServerState};
use mogh_resolver::HasResponse;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
  helpers::periphery_client,
  resource,
  state::{all_resources_cache, server_status_cache},
};

/// Sends the request to the Swarm's manager Servers in order,
/// returning the first success. Servers which aren't reachable are
/// skipped. When none succeeds, the error names what went wrong
/// with each Server.
pub async fn swarm_request<T>(
  server_ids: &[String],
  request: T,
) -> anyhow::Result<T::Response>
where
  T: std::fmt::Debug + Clone + Serialize + HasResponse,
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
    match periphery.request(request.clone()).await {
      Ok(res) => return Ok(res),
      Err(e) => errors.push(format!("{}: {e:#}", server.name)),
    }
  }
  Err(
    anyhow!("{}", errors.join(" | "))
      .context("Failed to request from Swarm"),
  )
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
