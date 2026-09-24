use anyhow::Context;
use komodo_client::entities::{
  SwarmOrServer, permission::PermissionLevelAndSpecifics,
  stack::Stack, user::User,
};
use regex::Regex;

use crate::{
  helpers::query::get_swarm_or_server,
  permission::get_check_permissions,
};

pub mod execute;
pub mod mask;
pub mod remote;
pub mod services;

pub async fn setup_stack_execution(
  stack: &str,
  user: &User,
  permissions: PermissionLevelAndSpecifics,
) -> anyhow::Result<(Stack, SwarmOrServer)> {
  let stack =
    get_check_permissions::<Stack>(stack, user, permissions).await?;

  let swarm_or_server = get_swarm_or_server(
    &stack.config.swarm_id,
    &stack.config.server_id,
  )
  .await?;

  Ok((stack, swarm_or_server))
}

pub fn compose_container_match_regex(
  container_name: &str,
) -> anyhow::Result<Regex> {
  // Container names can contain regex special characters, like '.'
  let regex = format!("^{}-?[0-9]*$", regex::escape(container_name));
  Regex::new(&regex).with_context(|| {
    format!("failed to construct valid regex from {regex}")
  })
}
