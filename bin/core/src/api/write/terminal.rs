use anyhow::Context as _;
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use komodo_client::{
  api::{terminal::InitTerminal, write::*},
  entities::{
    NoData,
    permission::PermissionLevel,
    server::Server,
    terminal::{Terminal, TerminalTarget},
    user::User,
  },
};
use mogh_error::AddStatusCode;
use mogh_resolver::Resolve;
use periphery_client::api;
use reqwest::StatusCode;

use crate::{
  helpers::{
    query::get_all_tags,
    reachable_periphery_client,
    terminal::{
      create_container_terminal_inner,
      get_deployment_periphery_container,
      get_stack_service_periphery_container, target_by_id,
      terminal_host,
    },
  },
  permission::get_check_permissions,
  resource,
};

use super::WriteArgs;

//

impl Resolve<WriteArgs> for CreateTerminal {
  #[instrument(
    "CreateTerminal",
    skip_all,
    fields(
      operator = user.id,
      terminal = self.name,
      target = format!("{:?}", self.target),
      command = self.command,
      mode = format!("{:?}", self.mode),
      recreate = format!("{:?}", self.recreate),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Terminal> {
    match self.target.clone() {
      TerminalTarget::Server { server } => {
        let server = server
          .context("Must provide 'target.params.server'")
          .status_code(StatusCode::BAD_REQUEST)?;
        create_server_terminal(self, server, user)
          .await
          .map_err(Into::into)
      }
      TerminalTarget::Container { server, container } => {
        create_container_terminal(self, server, container, user)
          .await
          .map_err(Into::into)
      }
      TerminalTarget::Stack { stack, service } => {
        let service = service
          .context("Must provide 'target.params.service'")
          .status_code(StatusCode::BAD_REQUEST)?;
        create_stack_service_terminal(self, stack, service, user)
          .await
          .map_err(Into::into)
      }
      TerminalTarget::Deployment { deployment } => {
        create_deployment_terminal(self, deployment, user)
          .await
          .map_err(Into::into)
      }
    }
  }
}

async fn create_server_terminal(
  CreateTerminal {
    name,
    command,
    recreate,
    target: _,
    mode: _,
  }: CreateTerminal,
  server: String,
  user: &User,
) -> anyhow::Result<Terminal> {
  let server = get_check_permissions::<Server>(
    &server,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;

  let periphery =
    reachable_periphery_client(&server, "create a terminal").await?;

  let mut terminal = periphery
    .request(api::terminal::CreateServerTerminal {
      name,
      command,
      recreate,
    })
    .await
    .context("Failed to create Server Terminal on Periphery")?;

  // Fix server terminal target with server id
  terminal.target = TerminalTarget::Server {
    server: Some(server.id),
  };

  Ok(terminal)
}

async fn create_container_terminal(
  req: CreateTerminal,
  server: String,
  container: String,
  user: &User,
) -> anyhow::Result<Terminal> {
  let server = get_check_permissions::<Server>(
    &server,
    user,
    PermissionLevel::Read.terminal(),
  )
  .await?;
  let periphery =
    reachable_periphery_client(&server, "create a terminal").await?;
  let target = target_by_id(req.target.clone(), server.id);
  let (name, init) = name_and_init(req);
  create_container_terminal_inner(
    target, container, name, init, &periphery,
  )
  .await
}

async fn create_stack_service_terminal(
  req: CreateTerminal,
  stack: String,
  service: String,
  user: &User,
) -> anyhow::Result<Terminal> {
  let (target, periphery, container) =
    get_stack_service_periphery_container(&stack, &service, user)
      .await?;
  let (name, init) = name_and_init(req);
  create_container_terminal_inner(
    target, container, name, init, &periphery,
  )
  .await
}

async fn create_deployment_terminal(
  req: CreateTerminal,
  deployment: String,
  user: &User,
) -> anyhow::Result<Terminal> {
  let (target, periphery, container) =
    get_deployment_periphery_container(&deployment, user).await?;
  let (name, init) = name_and_init(req);
  create_container_terminal_inner(
    target, container, name, init, &periphery,
  )
  .await
}

/// The name and the start of a container terminal of the request.
/// Its target is left out: Periphery gets the resolved one (by the
/// resource ids, see [create_container_terminal_inner]).
fn name_and_init(
  CreateTerminal {
    name,
    command,
    mode,
    recreate,
    target: _,
  }: CreateTerminal,
) -> (Option<String>, InitTerminal) {
  (
    name,
    InitTerminal {
      command,
      recreate,
      mode,
    },
  )
}

//

impl Resolve<WriteArgs> for DeleteTerminal {
  #[instrument(
    "DeleteTerminal",
    skip_all,
    fields(
      operator = user.id,
      target = format!("{:?}", self.target),
      terminal = self.terminal,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<NoData> {
    // The target by the ids, as Periphery keys the terminals,
    // whatever the request named.
    let (target, server) = terminal_host(self.target, user).await?;

    let periphery =
      reachable_periphery_client(&server, "delete a terminal")
        .await?;

    periphery
      .request(api::terminal::DeleteTerminal {
        target,
        terminal: self.terminal,
      })
      .await
      .context("Failed to delete terminal on Periphery")?;

    Ok(NoData {})
  }
}

//

impl Resolve<WriteArgs> for DeleteAllTerminals {
  #[instrument(
    "DeleteAllTerminals",
    skip_all,
    fields(
      operator = user.id,
      server = self.server,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<NoData> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.terminal(),
    )
    .await?;

    let periphery =
      reachable_periphery_client(&server, "delete terminals").await?;

    periphery
      .request(api::terminal::DeleteAllTerminals {})
      .await
      .context("Failed to delete all terminals on Periphery")?;

    Ok(NoData {})
  }
}

//

impl Resolve<WriteArgs> for BatchDeleteAllTerminals {
  #[instrument(
    "BatchDeleteAllTerminals",
    skip_all,
    fields(
      operator = user.id,
      query = format!("{:?}", self.query),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };

    resource::list_full_for_user::<Server>(
      self.query,
      None,
      None,
      user,
      PermissionLevel::Read.terminal(),
      &all_tags,
    )
    .await?
    .into_iter()
    .map(|server| async move {
      let res = async {
        let periphery =
          reachable_periphery_client(&server, "delete terminals")
            .await?;

        periphery
          .request(api::terminal::DeleteAllTerminals {})
          .await
          .context("Failed to delete all terminals on Periphery")?;

        anyhow::Ok(())
      }
      .await;
      if let Err(e) = res {
        warn!(
          "Failed to delete all terminals on {} ({}) | {e:#}",
          server.name, server.id
        )
      }
    })
    .collect::<FuturesUnordered<_>>()
    .collect::<Vec<_>>()
    .await;

    Ok(NoData {})
  }
}
