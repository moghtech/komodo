use std::{borrow::Cow, cmp::Ordering};

use anyhow::Context as _;
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use komodo_client::{
  api::read::{ListTerminals, ListTerminalsResponse},
  entities::{
    deployment::Deployment,
    permission::PermissionLevel,
    server::Server,
    stack::Stack,
    terminal::{Terminal, TerminalSortBy, TerminalTarget},
    user::User,
  },
};
use mogh_error::AddStatusCode;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  helpers::{
    all_resources::AllResourcesById, periphery_client,
    terminal::terminal_server_id,
  },
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  state::all_resources_cache,
};

use super::{ReadArgs, list_limit};

//

impl Resolve<ReadArgs> for ListTerminals {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListTerminalsResponse> {
    let mut terminals = match self.target {
      None => {
        list_all_terminals_for_user(user, self.use_names).await?
      }
      Some(target) => match &target {
        TerminalTarget::Server { server } => {
          let server = server
            .as_ref()
            .context("Must provide 'target.params.server'")
            .status_code(StatusCode::BAD_REQUEST)?;
          let server = get_check_permissions::<Server>(
            server,
            user,
            PermissionLevel::Read.terminal(),
          )
          .await?;
          list_terminals_on_server(&server, Some(target)).await?
        }
        TerminalTarget::Container { server, .. } => {
          let server = get_check_permissions::<Server>(
            server,
            user,
            PermissionLevel::Read.terminal(),
          )
          .await?;
          list_terminals_on_server(&server, Some(target)).await?
        }
        TerminalTarget::Stack { stack, .. } => {
          let stack = get_check_permissions::<Stack>(
            stack,
            user,
            PermissionLevel::Read.terminal(),
          )
          .await?;
          let server =
            resource::get_stored::<Server>(terminal_server_id(
              "Stack",
              &stack.config.swarm_id,
              &stack.config.server_id,
            )?)
            .await?;
          list_terminals_on_server(&server, Some(target)).await?
        }
        TerminalTarget::Deployment { deployment } => {
          let deployment = get_check_permissions::<Deployment>(
            deployment,
            user,
            PermissionLevel::Read.terminal(),
          )
          .await?;
          let server =
            resource::get_stored::<Server>(terminal_server_id(
              "Deployment",
              &deployment.config.swarm_id,
              &deployment.config.server_id,
            )?)
            .await?;
          list_terminals_on_server(&server, Some(target)).await?
        }
      },
    };

    // The terminals come from Periphery agents rather than the db,
    // so the terms filter / sort / pagination are applied in memory.
    if !self.terms.is_empty() {
      let terms = self
        .terms
        .iter()
        .map(|term| term.to_lowercase())
        .collect::<Vec<_>>();
      terminals.retain(|terminal| {
        let name = terminal.name.to_lowercase();
        terms.iter().all(|term| name.contains(term))
      });
    }

    // All comparators fall back to name based sorting for equal
    // sort keys, inside `compare`, so descending sorts are fully
    // descending, matching the List<Resource> apis.
    let compare: fn(&Terminal, &Terminal) -> Ordering =
      match self.sort_by {
        TerminalSortBy::Name => |a, b| a.name.cmp(&b.name),
        TerminalSortBy::Target => |a, b| {
          a.target.cmp(&b.target).then_with(|| a.name.cmp(&b.name))
        },
        TerminalSortBy::Command => |a, b| {
          a.command.cmp(&b.command).then_with(|| a.name.cmp(&b.name))
        },
        TerminalSortBy::Size => |a, b| {
          a.stored_size_kb
            .total_cmp(&b.stored_size_kb)
            .then_with(|| a.name.cmp(&b.name))
        },
        TerminalSortBy::Created => |a, b| {
          a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.name.cmp(&b.name))
        },
      };
    if self.sort_desc {
      terminals.sort_by(|a, b| compare(b, a));
    } else {
      terminals.sort_by(compare);
    }

    let limit = list_limit(self.limit);
    let skip = limit.saturating_mul(self.page) as usize;
    let take = if limit == 0 {
      usize::MAX
    } else {
      limit as usize
    };
    Ok(terminals.into_iter().skip(skip).take(take).collect())
  }
}

/// The terminals of every Server, Stack and Deployment the user can
/// use the terminals of. Polled (eg. every 15 s while the omni search
/// is open), so the resources come from the all resources cache, not
/// their collections: only their names, hosts and permissions are
/// needed, which every resource write reloads.
async fn list_all_terminals_for_user(
  user: &User,
  use_names: bool,
) -> mogh_error::Result<Vec<Terminal>> {
  let all = all_resources_cache().load_full();
  let (servers, stacks, deployments) = tokio::try_join!(
    cached_resources_for_user::<Server>(
      &all,
      user,
      PermissionLevel::Read.terminal(),
    ),
    cached_resources_for_user::<Stack>(
      &all,
      user,
      PermissionLevel::Read.terminal(),
    ),
    cached_resources_for_user::<Deployment>(
      &all,
      user,
      PermissionLevel::Read.terminal(),
    ),
  )?;
  let servers =
    terminal_servers(&all, servers, &stacks, &deployments).await?;

  let terminals = servers
    .into_iter()
    .map(|(server, server_permission)| async move {
      (
        list_terminals_on_server(&server, None).await,
        (server.id.clone(), server.name.clone(), server_permission),
      )
    })
    .collect::<FuturesUnordered<_>>()
    .collect::<Vec<_>>()
    .await
    .into_iter()
    .flat_map(
      |(terminals, (server_id, server_name, server_permission))| {
        let terminals = terminals
          .ok()?
          .into_iter()
          .filter_map(|mut terminal| {
            // Only keep terminals with appropriate perms.
            match terminal.target.clone() {
              TerminalTarget::Server { .. } => server_permission
                .then(|| {
                  terminal.target = TerminalTarget::Server {
                    server: Some(if use_names {
                      server_name.clone()
                    } else {
                      server_id.clone()
                    }),
                  };
                  terminal.target_name = Some(server_name.clone());
                  terminal
                }),
              TerminalTarget::Container { container, .. } => {
                server_permission.then(|| {
                  terminal.target = TerminalTarget::Container {
                    server: if use_names {
                      server_name.clone()
                    } else {
                      server_id.clone()
                    },
                    container,
                  };
                  terminal.target_name = Some(server_name.clone());
                  terminal
                })
              }
              TerminalTarget::Stack { stack, service } => {
                stacks.iter().find(|s| s.id == stack).map(|s| {
                  terminal.target = TerminalTarget::Stack {
                    stack: if use_names {
                      s.name.clone()
                    } else {
                      s.id.clone()
                    },
                    service,
                  };
                  terminal.target_name = Some(s.name.clone());
                  terminal
                })
              }
              TerminalTarget::Deployment { deployment } => {
                deployments.iter().find(|d| d.id == deployment).map(
                  |d| {
                    terminal.target = TerminalTarget::Deployment {
                      deployment: if use_names {
                        d.name.clone()
                      } else {
                        d.id.clone()
                      },
                    };
                    terminal.target_name = Some(d.name.clone());
                    terminal
                  },
                )
              }
            }
          })
          .collect::<Vec<_>>();

        Some(terminals)
      },
    )
    .flatten()
    .collect::<Vec<_>>();

  Ok(terminals)
}

/// The Servers to list the terminals of: those the user can use the
/// terminals of (`true`), and the Servers of the Stacks / Deployments
/// they can (`false`: the Server's own terminals stay hidden). Stacks /
/// Deployments in Swarm mode have no container terminals.
async fn terminal_servers<'a>(
  all: &'a AllResourcesById,
  servers: Vec<&'a Server>,
  stacks: &[&Stack],
  deployments: &[&Deployment],
) -> anyhow::Result<Vec<(Cow<'a, Server>, bool)>> {
  let mut servers = servers
    .into_iter()
    .map(|server| (Cow::Borrowed(server), true))
    .collect::<Vec<_>>();
  let hosts = stacks
    .iter()
    .map(|stack| (&stack.config.swarm_id, &stack.config.server_id))
    .chain(deployments.iter().map(|deployment| {
      (&deployment.config.swarm_id, &deployment.config.server_id)
    }));
  for (swarm_id, server_id) in hosts {
    if swarm_id.is_empty()
      && !server_id.is_empty()
      && !servers.iter().any(|(server, _)| &server.id == server_id)
    {
      let server = match all.servers.get(server_id) {
        Some(server) => Cow::Borrowed(server),
        // Not in the cache yet (created meanwhile).
        None => {
          Cow::Owned(resource::get_stored::<Server>(server_id).await?)
        }
      };
      servers.push((server, false));
    }
  }
  Ok(servers)
}

async fn list_terminals_on_server(
  server: &Server,
  target: Option<TerminalTarget>,
) -> mogh_error::Result<Vec<Terminal>> {
  periphery_client(server)
    .await?
    .request(periphery_client::api::terminal::ListTerminals {
      target,
    })
    .await
    .with_context(|| {
      format!(
        "Failed to get Terminal list from Server {} ({})",
        server.name, server.id
      )
    })
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use komodo_client::entities::{
    deployment::DeploymentConfig, stack::StackConfig,
  };

  use super::*;

  /// The Servers of the user's Stacks / Deployments are asked too
  /// (their own terminals hidden), each once, from the cache.
  #[tokio::test]
  async fn the_servers_of_stacks_and_deployments_are_asked_too() {
    let server = |id: &str| Server {
      id: id.to_string(),
      name: format!("{id}-name"),
      ..Default::default()
    };
    let all = AllResourcesById {
      servers: HashMap::from(
        ["usable", "stack-host", "deployment-host"]
          .map(|id| (id.to_string(), server(id))),
      ),
      ..Default::default()
    };
    let stack = |swarm_id: &str, server_id: &str| Stack {
      config: StackConfig {
        swarm_id: swarm_id.to_string(),
        server_id: server_id.to_string(),
        ..Default::default()
      },
      ..Default::default()
    };
    let deployment = Deployment {
      config: DeploymentConfig {
        server_id: String::from("deployment-host"),
        ..Default::default()
      },
      ..Default::default()
    };
    let stacks = [
      stack("", "stack-host"),
      stack("", "stack-host"),
      stack("", "usable"),
      // Swarm mode: no container terminals.
      stack("swarm", "unknown"),
      stack("", ""),
    ];
    let servers = terminal_servers(
      &all,
      vec![&all.servers["usable"]],
      &stacks.iter().collect::<Vec<_>>(),
      &[&deployment],
    )
    .await
    .unwrap()
    .into_iter()
    .map(|(server, permission)| (server.id.clone(), permission))
    .collect::<Vec<_>>();
    assert_eq!(
      servers,
      [
        (String::from("usable"), true),
        (String::from("stack-host"), false),
        (String::from("deployment-host"), false),
      ]
    );
  }
}
