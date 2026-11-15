use anyhow::{Context as _, anyhow};
use komodo_client::{
  api::terminal::InitTerminal,
  entities::{
    deployment::Deployment,
    permission::PermissionLevel,
    server::Server,
    stack::Stack,
    terminal::{ContainerTerminalMode, Terminal, TerminalTarget},
    user::User,
  },
};
use periphery_client::api;

use crate::{
  helpers::{
    reachable_periphery_client,
    status::{NotFoundContext as _, bad_request},
  },
  periphery::PeripheryClient,
  permission::get_check_permissions,
  resource,
  state::stack_status_cache,
};

pub async fn setup_target_for_user(
  target: TerminalTarget,
  terminal: Option<String>,
  init: Option<InitTerminal>,
  user: &User,
) -> anyhow::Result<(TerminalTarget, String, PeripheryClient)> {
  match target {
    TerminalTarget::Server { server } => {
      setup_server_target_for_user(
        server.ok_or_else(|| {
          bad_request("Missing 'target.params.server'")
        })?,
        terminal,
        init,
        user,
      )
      .await
    }
    TerminalTarget::Container { server, container } => {
      setup_container_target_for_user(
        server, container, terminal, init, user,
      )
      .await
    }
    TerminalTarget::Stack { stack, service } => {
      setup_stack_service_target_for_user(
        stack,
        service.ok_or_else(|| {
          bad_request("Missing 'target.params.service'")
        })?,
        terminal,
        init,
        user,
      )
      .await
    }
    TerminalTarget::Deployment { deployment } => {
      setup_deployment_target_for_user(
        deployment, terminal, init, user,
      )
      .await
    }
  }
}

async fn setup_server_target_for_user(
  server: String,
  terminal: Option<String>,
  init: Option<InitTerminal>,
  user: &User,
) -> anyhow::Result<(TerminalTarget, String, PeripheryClient)> {
  let server = get_check_permissions::<Server>(
    &server,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;

  let terminal = terminal.unwrap_or_else(|| {
    init
      .as_ref()
      .and_then(|init| init.command.clone())
      .unwrap_or_else(|| String::from("term"))
  });

  let periphery =
    reachable_periphery_client(&server, "open a terminal").await?;

  if let Some(init) = init {
    periphery
      .request(api::terminal::CreateServerTerminal {
        name: Some(terminal.clone()),
        command: init.command,
        recreate: init.recreate,
      })
      .await
      .context("Failed to create Server Terminal on Periphery")?;
  }

  Ok((
    TerminalTarget::Server {
      server: Some(server.id),
    },
    terminal,
    periphery,
  ))
}

async fn setup_container_target_for_user(
  server: String,
  container: String,
  terminal: Option<String>,
  init: Option<InitTerminal>,
  user: &User,
) -> anyhow::Result<(TerminalTarget, String, PeripheryClient)> {
  let server = get_check_permissions::<Server>(
    &server,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;

  let terminal = default_container_terminal_name(
    terminal,
    &container,
    init.as_ref(),
  );

  let periphery =
    reachable_periphery_client(&server, "open a terminal").await?;

  let target = TerminalTarget::Container {
    server: server.id,
    container: container.clone(),
  };

  if let Some(init) = init {
    create_container_terminal_inner(
      target.clone(),
      container,
      Some(terminal.clone()),
      init,
      &periphery,
    )
    .await?;
  }

  Ok((target, terminal, periphery))
}

async fn setup_stack_service_target_for_user(
  stack: String,
  service: String,
  terminal: Option<String>,
  init: Option<InitTerminal>,
  user: &User,
) -> anyhow::Result<(TerminalTarget, String, PeripheryClient)> {
  let (target, periphery, container) =
    get_stack_service_periphery_container(&stack, &service, user)
      .await?;

  let terminal = default_container_terminal_name(
    terminal,
    &container,
    init.as_ref(),
  );

  if let Some(init) = init {
    create_container_terminal_inner(
      target.clone(),
      container,
      Some(terminal.clone()),
      init,
      &periphery,
    )
    .await?;
  }

  Ok((target, terminal, periphery))
}

async fn setup_deployment_target_for_user(
  deployment: String,
  terminal: Option<String>,
  init: Option<InitTerminal>,
  user: &User,
) -> anyhow::Result<(TerminalTarget, String, PeripheryClient)> {
  let (target, periphery, container) =
    get_deployment_periphery_container(&deployment, user).await?;

  let terminal = default_container_terminal_name(
    terminal,
    &container,
    init.as_ref(),
  );

  if let Some(init) = init {
    create_container_terminal_inner(
      target.clone(),
      container,
      Some(terminal.clone()),
      init,
      &periphery,
    )
    .await?;
  }

  Ok((target, terminal, periphery))
}

/// Checks the user still has terminal permission on a target
/// resolved by [setup_target_for_user], for a terminal kept open.
pub async fn check_target_permission(
  target: &TerminalTarget,
  user: &User,
) -> anyhow::Result<()> {
  let required = PermissionLevel::Read.terminal();
  match target {
    TerminalTarget::Server {
      server: Some(server),
    }
    | TerminalTarget::Container { server, .. } => {
      get_check_permissions::<Server>(server, user, required).await?;
    }
    TerminalTarget::Server { server: None } => {
      return Err(anyhow!("Missing 'target.params.server'"));
    }
    TerminalTarget::Stack { stack, .. } => {
      get_check_permissions::<Stack>(stack, user, required).await?;
    }
    TerminalTarget::Deployment { deployment } => {
      get_check_permissions::<Deployment>(deployment, user, required)
        .await?;
    }
  }
  Ok(())
}

/// The Server holding the terminals of `target`, and the target by
/// the ids of what it names ([target_by_id]), after the terminal
/// permission check: what DeleteTerminal and ListTerminals address
/// existing terminals by. The Server of a Stack / Deployment terminal
/// is found as for creating and connecting one
/// ([get_stack_service_periphery_container] /
/// [get_deployment_periphery_container]): [terminal_server_id], `400`
/// in Swarm mode or without a Server.
pub async fn terminal_host(
  target: TerminalTarget,
  user: &User,
) -> anyhow::Result<(TerminalTarget, Server)> {
  match &target {
    TerminalTarget::Server { server: None } => {
      Err(bad_request("Missing 'target.params.server'"))
    }
    TerminalTarget::Server {
      server: Some(server),
    }
    | TerminalTarget::Container { server, .. } => {
      let server = get_check_permissions::<Server>(
        server,
        user,
        PermissionLevel::Read.terminal(),
      )
      .await?;
      Ok((target_by_id(target, server.id.clone()), server))
    }
    TerminalTarget::Stack { stack, .. } => {
      let (stack, server) = stack_terminal_host(stack, user).await?;
      Ok((target_by_id(target, stack.id), server))
    }
    TerminalTarget::Deployment { deployment } => {
      let (deployment, server) =
        deployment_terminal_host(deployment, user).await?;
      Ok((target_by_id(target, deployment.id), server))
    }
  }
}

/// The Stack of a Stack terminal (id or name), after the terminal
/// permission check, and the Server its containers run on
/// ([terminal_server_id]).
async fn stack_terminal_host(
  stack: &str,
  user: &User,
) -> anyhow::Result<(Stack, Server)> {
  let stack = get_check_permissions::<Stack>(
    stack,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;
  let server = resource::get_stored::<Server>(terminal_server_id(
    "Stack",
    &stack.config.swarm_id,
    &stack.config.server_id,
  )?)
  .await?;
  Ok((stack, server))
}

/// [stack_terminal_host] for a Deployment terminal.
async fn deployment_terminal_host(
  deployment: &str,
  user: &User,
) -> anyhow::Result<(Deployment, Server)> {
  let deployment = get_check_permissions::<Deployment>(
    deployment,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;
  let server = resource::get_stored::<Server>(terminal_server_id(
    "Deployment",
    &deployment.config.swarm_id,
    &deployment.config.server_id,
  )?)
  .await?;
  Ok((deployment, server))
}

/// The Server whose containers a Stack / Deployment terminal runs
/// in. In Swarm mode there is none: the containers are Swarm tasks,
/// on any of the nodes.
fn terminal_server_id<'a>(
  resource_type: &str,
  swarm_id: &str,
  server_id: &'a str,
) -> anyhow::Result<&'a str> {
  if !swarm_id.is_empty() {
    return Err(bad_request(format!(
      "{resource_type} terminals are not available in Swarm mode"
    )));
  }
  if server_id.is_empty() {
    return Err(bad_request(format!(
      "{resource_type} has no Server attached"
    )));
  }
  Ok(server_id)
}

fn default_container_terminal_name(
  terminal: Option<String>,
  container: &str,
  init: Option<&InitTerminal>,
) -> String {
  terminal.unwrap_or_else(|| {
    init
      .as_ref()
      .map(|init| {
        init.command.clone().unwrap_or_else(|| {
          init.mode.unwrap_or_default().as_ref().to_string()
        })
      })
      .unwrap_or_else(|| container.to_string())
  })
}

/// Creates a container terminal named `name` on Periphery, keyed by
/// `target`: the target as resolved for the request (the ids of the
/// resources it names, as [get_stack_service_periphery_container] /
/// [get_deployment_periphery_container] / [target_by_id] give it),
/// never the request's own, which may name them. Connecting, listing
/// and deleting address a terminal by the ids, so a terminal keyed by
/// a name could never be found again.
pub async fn create_container_terminal_inner(
  target: TerminalTarget,
  container: String,
  name: Option<String>,
  init: InitTerminal,
  periphery: &PeripheryClient,
) -> anyhow::Result<Terminal> {
  match container_terminal_request(target, container, name, init) {
    ContainerTerminalRequest::Exec(request) => {
      periphery.request(request).await.context(
        "Failed to create Container Exec Terminal on Periphery",
      )
    }
    ContainerTerminalRequest::Attach(request) => {
      periphery.request(request).await.context(
        "Failed to create Container Attach Terminal on Periphery",
      )
    }
  }
}

/// The Periphery request creating a container terminal, by the
/// terminal mode ([create_container_terminal_inner]).
#[derive(Debug)]
enum ContainerTerminalRequest {
  Exec(api::terminal::CreateContainerExecTerminal),
  Attach(api::terminal::CreateContainerAttachTerminal),
}

fn container_terminal_request(
  target: TerminalTarget,
  container: String,
  name: Option<String>,
  InitTerminal {
    command,
    recreate,
    mode,
  }: InitTerminal,
) -> ContainerTerminalRequest {
  match mode.unwrap_or_default() {
    ContainerTerminalMode::Exec => ContainerTerminalRequest::Exec(
      api::terminal::CreateContainerExecTerminal {
        name,
        target,
        container,
        command,
        recreate,
      },
    ),
    ContainerTerminalMode::Attach => {
      ContainerTerminalRequest::Attach(
        api::terminal::CreateContainerAttachTerminal {
          name,
          target,
          container,
          recreate,
        },
      )
    }
  }
}

/// `target` with what it names replaced by `id`, the id of the
/// resource the name resolved to (the Server for a Server / Container
/// target, the Stack, the Deployment): Periphery keys terminals by
/// the ids, and the other parts (the container, the service) stay.
pub fn target_by_id(
  target: TerminalTarget,
  id: String,
) -> TerminalTarget {
  match target {
    TerminalTarget::Server { .. } => {
      TerminalTarget::Server { server: Some(id) }
    }
    TerminalTarget::Container { container, .. } => {
      TerminalTarget::Container {
        server: id,
        container,
      }
    }
    TerminalTarget::Stack { service, .. } => {
      TerminalTarget::Stack { stack: id, service }
    }
    TerminalTarget::Deployment { .. } => {
      TerminalTarget::Deployment { deployment: id }
    }
  }
}

pub async fn get_stack_service_periphery_container(
  stack: &str,
  service: &str,
  user: &User,
) -> anyhow::Result<(TerminalTarget, PeripheryClient, String)> {
  let (stack, server) = stack_terminal_host(stack, user).await?;

  let Some(status) = stack_status_cache().get(&stack.id).await else {
    return Err(anyhow!("Could not get Stack status"));
  };

  let container = status
    .curr
    .services
    .iter()
    .find(|s| s.service.as_str() == service)
    .with_not_found_context(|| {
      format!("Did not find Stack service matching {service}")
    })?
    .container
    .as_ref()
    .with_context(|| {
      format!("Did not find container for Stack service {service}")
    })?
    .name
    .clone();

  let periphery =
    reachable_periphery_client(&server, "open a terminal").await?;

  Ok((
    TerminalTarget::Stack {
      stack: stack.id,
      service: Some(service.to_string()),
    },
    periphery,
    container,
  ))
}

pub async fn get_deployment_periphery_container(
  deployment: &str,
  user: &User,
) -> anyhow::Result<(TerminalTarget, PeripheryClient, String)> {
  let (deployment, server) =
    deployment_terminal_host(deployment, user).await?;

  let periphery =
    reachable_periphery_client(&server, "open a terminal").await?;

  let container = deployment.deployed_name().to_string();

  Ok((
    TerminalTarget::Deployment {
      deployment: deployment.id,
    },
    periphery,
    container,
  ))
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::terminal::TerminalRecreateMode;

  use super::*;

  /// `target_by_id` replaces what the target names with the id it
  /// resolved to and keeps the container / service.
  #[test]
  fn targets_by_id_keep_the_container_and_service() {
    let id = || String::from("6750a1b2c3d4e5f6a7b8c9d0");
    assert_eq!(
      target_by_id(TerminalTarget::Server { server: None }, id()),
      TerminalTarget::Server { server: Some(id()) }
    );
    assert_eq!(
      target_by_id(
        TerminalTarget::Container {
          server: String::from("host"),
          container: String::from("web-1"),
        },
        id()
      ),
      TerminalTarget::Container {
        server: id(),
        container: String::from("web-1"),
      }
    );
    assert_eq!(
      target_by_id(
        TerminalTarget::Stack {
          stack: String::from("web"),
          service: Some(String::from("api")),
        },
        id()
      ),
      TerminalTarget::Stack {
        stack: id(),
        service: Some(String::from("api")),
      }
    );
    assert_eq!(
      target_by_id(
        TerminalTarget::Deployment {
          deployment: String::from("api"),
        },
        id()
      ),
      TerminalTarget::Deployment { deployment: id() }
    );
  }

  /// K2-5: the Server of a Stack / Deployment terminal, for every
  /// terminal path ([terminal_host], create, connect): none in Swarm
  /// mode or without a Server attached, a `400` naming why, never the
  /// lookup of an empty id.
  #[test]
  fn stack_and_deployment_terminals_run_on_their_server() {
    use crate::helpers::status::marked_status;
    use mogh_error::StatusCode;
    assert_eq!(
      terminal_server_id("Stack", "", "server-id").unwrap(),
      "server-id"
    );
    // A stale Server id next to the Swarm id: still Swarm mode.
    for (swarm_id, server_id, message) in [
      (
        "swarm-id",
        "server-id",
        "Stack terminals are not available in Swarm mode",
      ),
      (
        "swarm-id",
        "",
        "Stack terminals are not available in Swarm mode",
      ),
      ("", "", "Stack has no Server attached"),
    ] {
      let e =
        terminal_server_id("Stack", swarm_id, server_id).unwrap_err();
      assert_eq!(e.to_string(), message);
      assert_eq!(
        marked_status(e.into()).status,
        StatusCode::BAD_REQUEST
      );
    }
  }

  /// K2-9: a container terminal is created on Periphery under the
  /// resolved target (by the ids), whatever the request named, so the
  /// connect / list / delete paths, which address it by the ids, find
  /// it again. Keyed by a Stack / Deployment name, as before, they
  /// never did.
  #[test]
  fn container_terminals_are_created_under_the_resolved_target() {
    let named_targets = [
      (
        TerminalTarget::Container {
          server: String::from("host"),
          container: String::from("web-1"),
        },
        "server-id",
      ),
      (
        TerminalTarget::Stack {
          stack: String::from("web"),
          service: Some(String::from("api")),
        },
        "stack-id",
      ),
      (
        TerminalTarget::Deployment {
          deployment: String::from("api"),
        },
        "deployment-id",
      ),
    ];
    for (named, id) in named_targets {
      let resolved = target_by_id(named.clone(), id.to_string());
      for mode in
        [ContainerTerminalMode::Exec, ContainerTerminalMode::Attach]
      {
        let request = container_terminal_request(
          resolved.clone(),
          String::from("web-1"),
          Some(String::from("debug")),
          InitTerminal {
            command: Some(String::from("bash")),
            recreate: TerminalRecreateMode::Always,
            mode: Some(mode),
          },
        );
        let created = match request {
          ContainerTerminalRequest::Exec(request) => {
            assert!(matches!(mode, ContainerTerminalMode::Exec));
            assert_eq!(request.container, "web-1");
            assert_eq!(request.name.as_deref(), Some("debug"));
            assert_eq!(request.command.as_deref(), Some("bash"));
            request.target
          }
          ContainerTerminalRequest::Attach(request) => {
            assert!(matches!(mode, ContainerTerminalMode::Attach));
            assert_eq!(request.container, "web-1");
            request.target
          }
        };
        assert_eq!(created, resolved);
        // DeleteTerminal / ListTerminals / connect address it by the
        // id target.
        assert!(created.matches_on_server(&resolved));
        if !matches!(named, TerminalTarget::Container { .. }) {
          assert!(!named.matches_on_server(&resolved));
        }
      }
    }
  }
}
