use std::cmp;

use anyhow::{Context, anyhow};
use komodo_client::{
  api::read::*,
  entities::{
    SwarmOrServer,
    docker::{
      container::Container, service::SwarmService, stack::SwarmStack,
    },
    permission::PermissionLevel,
    stack::{
      Stack, StackActionState, StackListItem, StackQuery,
      StackService, StackSortBy, StackState,
    },
    user::User,
  },
};
use mogh_error::{AddStatusCode as _, AddStatusCodeError as _};
use mogh_resolver::Resolve;
use periphery_client::api::{
  compose::{GetComposeLog, GetComposeLogSearch},
  container::InspectContainer,
};
use reqwest::StatusCode;

use crate::{
  helpers::{
    all_resources::AllResourcesById,
    log_search::periphery_log_search_terms,
    periphery_client,
    query::{get_all_tags, get_cached_stack_state, get_stack_state},
    status::NotFoundContext as _,
    swarm::swarm_request,
  },
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  stack::{ensure_own_project, setup_stack_execution},
  state::{action_states, all_resources_cache, stack_status_cache},
};

use super::{ReadArgs, deployment::MAX_LOG_LENGTH, list_limit};

impl Resolve<ReadArgs> for GetStack {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Stack> {
    let mut stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The secrets redacted, the environment and compose file masked
    // without Write.
    resource::secrets::open_or_redact_for_user::<Stack>(
      &mut stack, user,
    )
    .await?;
    // The cached files can hold secrets: masked with Inspect only,
    // removed without it.
    crate::stack::mask::mask_stack_for_user(&mut stack, user).await?;
    Ok(stack)
  }
}

impl Resolve<ReadArgs> for ListStacks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<StackListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let only_update_available = self.query.specific.update_available;
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<StackListItem> =
      match self.sort_by {
        StackSortBy::Name => resource::ListItemSort::Name,
        StackSortBy::Source => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .files_on_host
              .cmp(&b.info.files_on_host)
              .then_with(|| {
                a.info.linked_repo_name.cmp(&b.info.linked_repo_name)
              })
              .then_with(|| a.info.repo.cmp(&b.info.repo))
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
        StackSortBy::Host => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            let host_a = if a.info.swarm_id.is_empty() {
              &a.info.server_name
            } else {
              &a.info.swarm_name
            };
            let host_b = if b.info.swarm_id.is_empty() {
              &b.info.server_name
            } else {
              &b.info.swarm_name
            };
            host_a.cmp(host_b).then_with(|| a.name.cmp(&b.name))
          }))
        }
        StackSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| {
                // Use ! with update available to order 'true' first
                (!a.info.update_available())
                  .cmp(&!b.info.update_available())
              })
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    let stacks = resource::list_items_for_user::<Stack>(
      self.query,
      resource::ListItemsQueryOptions {
        limit,
        page: self.page,
        sort_desc: self.sort_desc,
        sort_by,
      },
      user,
      PermissionLevel::Read.into(),
      &all_tags,
      |stack| {
        (!only_update_available
          || stack
            .info
            .services
            .iter()
            .any(|service| service.update_available))
          && (states.is_empty() || states.contains(&stack.info.state))
      },
    )
    .await?;
    Ok(stacks)
  }
}

impl Resolve<ReadArgs> for ListFullStacks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullStacksResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let mut resources =
      resource::list_full_for_user_filtered::<Stack, _>(
        self.query,
        limit,
        self.page,
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |stack| {
          let states = states.clone();
          async move {
            if states.is_empty()
              || states
                .contains(&get_cached_stack_state(&stack).await)
            {
              Some(stack)
            } else {
              None
            }
          }
        },
      )
      .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Stack>(
      &mut resources,
      user,
    );
    // The cached files as they are for admins and Write, masked with
    // Inspect, removed for everyone else.
    crate::stack::mask::mask_stack_list_for_user(
      &mut resources,
      user,
    )
    .await?;
    // The environment and compose file masked without Write.
    resource::contents::config_contents_list_for_user::<Stack>(
      &mut resources,
      user,
    )
    .await?;
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for ListStackServices {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListStackServicesResponse> {
    let stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let services = stack_status_cache()
      .get(&stack.id)
      .await
      .unwrap_or_default()
      .curr
      .services
      .clone();

    Ok(services)
  }
}

impl Resolve<ReadArgs> for ListAllStackServices {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListStackServicesResponse> {
    let all_tags = if self.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let stacks = resource::list_for_user::<Stack>(
      StackQuery::builder()
        .names(self.stacks.clone())
        .tags(self.tags)
        .build(),
      None,
      None,
      user,
      PermissionLevel::Read.into(),
      &all_tags,
    )
    .await?;

    let mut services = Vec::<StackService>::new();
    let mut skipped = 0;
    let limit = list_limit(self.limit);
    let limit_usize = limit as usize;
    // Eg. page 1 skips until after 100 services, page 2 after 200.
    let skip = limit.saturating_mul(self.page);
    // Match terms case insensitively.
    let terms = self
      .terms
      .iter()
      .map(|term| term.to_lowercase())
      .collect::<Vec<_>>();

    for stack in stacks {
      let cache =
        stack_status_cache().get_or_insert_default(&stack.id).await;
      let more = cache.curr.services
        .iter()
        .filter(|service| {
          // Apply state filter if defined.
          (self.state.is_empty() || self.state.contains(&service.state)) &&
          // Apply terms filter if defined
          (terms.is_empty()
            // Match when all terms contained within a name.
            || {
              let name = service.service.to_lowercase();
              terms.iter().all(|term| name.contains(term))
            })
        });
      for service in more {
        if skipped < skip {
          skipped += 1;
        } else {
          // push and maybe early return
          services.push(service.clone());
          if limit > 0 && services.len() >= limit_usize {
            return Ok(services);
          }
        }
      }
    }

    Ok(services)
  }
}

impl Resolve<ReadArgs> for GetStackLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetStackLogResponse> {
    let GetStackLog {
      stack,
      mut services,
      tail,
      timestamps,
    } = self;
    let (stack, swarm_or_server) = setup_stack_execution(
      &stack,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;
    // The log is read by the project name of the Stack.
    ensure_own_project(&stack).await?;

    let log = match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => {
        let service = services
          .pop()
          .context(
            "Must pass single service for Swarm mode Stack logs",
          )
          .status_code(StatusCode::BAD_REQUEST)?;
        swarm_request(
          &swarm.config.server_ids,
          periphery_client::api::swarm::GetSwarmServiceLog {
            service: swarm_service_name(&stack, &service).await?,
            tail: cmp::min(tail, MAX_LOG_LENGTH),
            timestamps,
            no_task_ids: false,
            no_resolve: false,
            details: false,
          },
        )
        .await
        .context("Failed to get stack service log from swarm")?
      }
      SwarmOrServer::Server(server) => periphery_client(&server)
        .await?
        .request(GetComposeLog {
          project: stack.project_name(false),
          services,
          tail: cmp::min(tail, MAX_LOG_LENGTH),
          timestamps,
        })
        .await
        .context("Failed to get stack log from periphery")?,
    };

    Ok(log)
  }
}

impl Resolve<ReadArgs> for SearchStackLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SearchStackLogResponse> {
    let SearchStackLog {
      stack,
      mut services,
      terms,
      combinator,
      invert,
      timestamps,
    } = self;
    let terms = periphery_log_search_terms(terms, combinator);
    let (stack, swarm_or_server) = setup_stack_execution(
      &stack,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;
    // The log is read by the project name of the Stack.
    ensure_own_project(&stack).await?;

    let log = match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => {
        let service = services
          .pop()
          .context(
            "Must pass single service for Swarm mode Stack logs",
          )
          .status_code(StatusCode::BAD_REQUEST)?;
        swarm_request(
          &swarm.config.server_ids,
          periphery_client::api::swarm::GetSwarmServiceLogSearch {
            service: swarm_service_name(&stack, &service).await?,
            terms,
            combinator,
            invert,
            timestamps,
            no_task_ids: false,
            no_resolve: false,
            details: false,
          },
        )
        .await
        .context("Failed to get stack service log from swarm")?
      }
      SwarmOrServer::Server(server) => periphery_client(&server)
        .await?
        .request(GetComposeLogSearch {
          project: stack.project_name(false),
          services,
          terms,
          combinator,
          invert,
          timestamps,
        })
        .await
        .context("Failed to search stack log from periphery")?,
    };

    Ok(log)
  }
}

impl Resolve<ReadArgs> for InspectStackContainer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Container> {
    let InspectStackContainer { stack, service } = self;
    let (stack, swarm_or_server) = setup_stack_execution(
      &stack,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;

    let SwarmOrServer::Server(server) = swarm_or_server else {
      return Err(
        anyhow!(
          "InspectStackContainer should not be called for Stack in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    let name = cached_service_name(&stack.id, &service, |s| {
      s.container.as_ref().map(|c| c.name.clone())
    })
    .await?;

    let res = periphery_client(&server)
      .await?
      .request(InspectContainer { name })
      .await
      .context("Failed to inspect container on server")?;

    // The environment as deployed: masked without Write.
    Ok(
      resource::contents::inspect_for_user::<Stack, _>(
        res, user, &stack.id,
      )
      .await?,
    )
  }
}

/// The name of the Swarm service of a service of the Stack: the one
/// the monitor attributed to it (`monitor::resources`), by the record
/// of the Stack's deploys, or, for a service only its files declare,
/// by the Swarm stack Periphery tells the Swarm service is of. Never
/// one built from the names, `{project}_{service}`: the name alone
/// doesn't tell Stacks apart (service `b_c` of Stack `app` is named
/// like service `c` of Stack `app_b`), and anyone editing the files of
/// a Stack Komodo never deployed can declare a service named so.
/// Errors as [cached_service_name].
async fn swarm_service_name(
  stack: &Stack,
  service: &str,
) -> anyhow::Result<String> {
  cached_service_name(&stack.id, service, |s| {
    s.swarm_service.as_ref().and_then(|s| s.name.clone())
  })
  .await
}

/// The `name` of the Stack service's container / swarm service,
/// from Core's cached Stack status. Only a service the cached status
/// doesn't have is not found (`404`), not one with nothing running,
/// or a Stack with no cached status yet.
async fn cached_service_name(
  stack_id: &String,
  service: &str,
  name: impl FnOnce(&StackService) -> Option<String>,
) -> anyhow::Result<String> {
  let message = || {
    format!(
      "No service found matching '{service}'. Was the stack last deployed manually?"
    )
  };
  let status = stack_status_cache()
    .get(stack_id)
    .await
    .with_context(message)?;
  let found = status
    .curr
    .services
    .iter()
    .find(|s| s.service == service)
    .with_not_found_context(message)?;
  name(found).with_context(message)
}

impl Resolve<ReadArgs> for InspectStackSwarmService {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SwarmService> {
    let InspectStackSwarmService { stack, service } = self;
    let (stack, swarm_or_server) = setup_stack_execution(
      &stack,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;

    let SwarmOrServer::Swarm(swarm) = swarm_or_server else {
      return Err(
        anyhow!(
          "InspectStackSwarmService should only be called for Stack in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    let service = swarm_service_name(&stack, &service).await?;

    let service = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmService { service },
    )
    .await
    .context("Failed to inspect service on swarm")?;
    // The environment as deployed: masked without Write.
    Ok(
      resource::contents::inspect_for_user::<Stack, _>(
        service, user, &stack.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for InspectStackSwarmInfo {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SwarmStack> {
    let (stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;

    let SwarmOrServer::Swarm(swarm) = swarm_or_server else {
      return Err(
        anyhow!(
          "InspectStackSwarmInfo should only be called for Stack in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    // The Swarm stack is inspected by the project name of the Stack.
    ensure_own_project(&stack).await?;

    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmStack {
        stack: stack.project_name(false),
      },
    )
    .await
    .context("Failed to inspect stack info on swarm")?;

    // Masked without Write, as the service inspect is.
    Ok(
      resource::contents::inspect_for_user::<Stack, _>(
        res, user, &stack.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListCommonStackExtraArgs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListCommonStackExtraArgsResponse> {
    Ok(
      super::list_common_config_strings::<Stack>(
        self.query,
        user,
        |config| config.extra_args,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListCommonStackBuildExtraArgs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListCommonStackBuildExtraArgsResponse> {
    Ok(
      super::list_common_config_strings::<Stack>(
        self.query,
        user,
        |config| config.build_extra_args,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for GetStackActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<StackActionState> {
    let stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .stack
      .get(&stack.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetStacksSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetStacksSummaryResponse> {
    Ok(
      stacks_summary(&all_resources_cache().load_full(), user)
        .await?,
    )
  }
}

/// The user's Stacks counted by state, from the all resources cache
/// and the status cache: the dashboard polls this every 10 s.
async fn stacks_summary(
  all: &AllResourcesById,
  user: &User,
) -> anyhow::Result<GetStacksSummaryResponse> {
  let mut res = GetStacksSummaryResponse::default();
  for stack in cached_resources_for_user::<Stack>(
    all,
    user,
    PermissionLevel::Read.into(),
  )
  .await?
  {
    res.total += 1;
    // As the list items show it (without the deploy in progress,
    // which has no count of its own).
    match get_stack_state(stack).await {
      StackState::Running => res.running += 1,
      StackState::Stopped | StackState::Paused => res.stopped += 1,
      StackState::Down => res.down += 1,
      StackState::Unknown => {
        if !stack.template {
          res.unknown += 1
        }
      }
      _ => res.unhealthy += 1,
    }
  }
  Ok(res)
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use komodo_client::entities::{
    docker::service::SwarmServiceListItem,
    stack::{StackConfig, StackInfo, StackServiceNames},
  };

  use crate::{
    helpers::status::marked_status,
    state::{CachedStackStatus, History},
  };

  use super::*;

  /// The summary counts the Stacks the user can read from the caches
  /// (there is no database in the tests), as the list items show them.
  #[tokio::test]
  async fn stacks_are_counted_from_the_caches() {
    let stack = |id: &str, server_id: &str, template: bool| {
      let stack = Stack {
        id: format!("stacks-summary-{id}"),
        template,
        config: StackConfig {
          server_id: server_id.to_string(),
          ..Default::default()
        },
        ..Default::default()
      };
      (stack.id.clone(), stack)
    };
    let all = AllResourcesById {
      stacks: HashMap::from([
        stack("running", "server", false),
        stack("unhealthy", "server", false),
        stack("unknown", "server", false),
        stack("template", "server", true),
        // Detached: Down whatever its last status.
        stack("detached", "", false),
      ]),
      ..Default::default()
    };
    for (id, state) in [
      ("running", StackState::Running),
      ("unhealthy", StackState::Unhealthy),
      ("unknown", StackState::Unknown),
      ("template", StackState::Unknown),
      ("detached", StackState::Running),
    ] {
      let id = format!("stacks-summary-{id}");
      stack_status_cache()
        .insert(
          id.clone(),
          History {
            curr: CachedStackStatus {
              id,
              state,
              ..Default::default()
            },
            prev: None,
          }
          .into(),
        )
        .await;
    }
    let admin = User {
      admin: true,
      ..Default::default()
    };
    let res = stacks_summary(&all, &admin).await.unwrap();
    assert_eq!(res.total, 5);
    assert_eq!(res.running, 1);
    assert_eq!(res.unhealthy, 1);
    assert_eq!(res.down, 1);
    // A template's unknown state isn't counted.
    assert_eq!(res.unknown, 1);
  }

  /// A Swarm Stack's log reaches only the Swarm service the monitor
  /// attributed to the service. Not one named like it: a Stack
  /// Komodo never deployed whose files declare `b_c` (project `app`)
  /// doesn't get the log of `app_b_c`, service `c` of Stack `app_b`,
  /// which the monitor didn't attribute to it (its Swarm stack is
  /// `app_b`).
  #[tokio::test]
  async fn swarm_log_reaches_only_the_attributed_service() {
    let names = |service: &str| StackServiceNames {
      service_name: service.to_string(),
      container_name: format!("app_{service}"),
      ..Default::default()
    };
    let stack = Stack {
      id: String::from("swarm-log-never-deployed"),
      name: String::from("app"),
      config: StackConfig {
        swarm_id: String::from("swarm"),
        ..Default::default()
      },
      info: StackInfo {
        latest_services: vec![names("a"), names("b_c")],
        ..Default::default()
      },
      ..Default::default()
    };
    let service =
      |service: &str, swarm_service: Option<&str>| StackService {
        stack_id: stack.id.clone(),
        service: service.to_string(),
        swarm_service: swarm_service.map(|name| {
          SwarmServiceListItem {
            name: Some(name.to_string()),
            stack: Some(String::from("app")),
            ..Default::default()
          }
        }),
        ..Default::default()
      };
    stack_status_cache()
      .insert(
        stack.id.clone(),
        History {
          curr: CachedStackStatus {
            id: stack.id.clone(),
            state: StackState::Running,
            services: vec![
              service("a", Some("app_a")),
              service("b_c", None),
            ],
            ..Default::default()
          },
          prev: None,
        }
        .into(),
      )
      .await;
    assert_eq!(
      swarm_service_name(&stack, "a").await.unwrap(),
      "app_a"
    );
    assert!(swarm_service_name(&stack, "b_c").await.is_err());
    // Not a service of the Stack at all.
    let e = swarm_service_name(&stack, "nope").await.unwrap_err();
    assert_eq!(marked_status(e.into()).status, StatusCode::NOT_FOUND);
  }
}
