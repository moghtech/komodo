use std::cmp;

use anyhow::{Context, anyhow};
use komodo_client::{
  api::read::*,
  entities::{
    SwarmOrServer,
    deployment::{
      Deployment, DeploymentActionState, DeploymentListItem,
      DeploymentSortBy, DeploymentState,
    },
    docker::{
      container::{Container, ContainerStats},
      service::SwarmService,
    },
    permission::PermissionLevel,
    server::Server,
    update::Log,
  },
};
use mogh_error::AddStatusCodeError as _;
use mogh_resolver::Resolve;
use periphery_client::api::{self, container::InspectContainer};
use reqwest::StatusCode;

use crate::{
  helpers::{
    log_search::periphery_log_search_terms,
    periphery_client,
    query::{
      check_server_reachable, get_all_tags,
      get_cached_deployment_state, get_deployment_state,
    },
    swarm::swarm_request,
  },
  permission::{cached_resources_for_user, get_check_permissions},
  resource::{self, setup_deployment_execution},
  state::{
    action_states, all_resources_cache, deployment_status_cache,
  },
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetDeployment {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Deployment> {
    let mut deployment = get_check_permissions::<Deployment>(
      &self.deployment,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The environment masked without Write.
    resource::contents::config_contents_for_user::<Deployment>(
      &mut deployment,
      user,
    )
    .await?;
    Ok(deployment)
  }
}

impl Resolve<ReadArgs> for ListDeployments {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<DeploymentListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let only_update_available = self.query.specific.update_available;
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<DeploymentListItem> =
      match self.sort_by {
        DeploymentSortBy::Name => resource::ListItemSort::Name,
        DeploymentSortBy::Image => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .image
              .cmp(&b.info.image)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
        DeploymentSortBy::Host => {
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
        DeploymentSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| {
                // Use ! with update available to order 'true' first
                (!a.info.update_available)
                  .cmp(&!b.info.update_available)
              })
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    let deployments = resource::list_items_for_user::<Deployment>(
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
      |deployment| {
        (!only_update_available || deployment.info.update_available)
          && (states.is_empty()
            || states.contains(&deployment.info.state))
      },
    )
    .await?;
    Ok(deployments)
  }
}

impl Resolve<ReadArgs> for ListFullDeployments {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullDeploymentsResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let mut deployments =
      resource::list_full_for_user_filtered::<Deployment, _>(
        self.query,
        limit,
        self.page,
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |deployment| {
          let states = states.clone();
          async move {
            if states.is_empty()
              || states.contains(
                &get_deployment_state(&deployment)
                  .await
                  .unwrap_or_default(),
              )
            {
              Some(deployment)
            } else {
              None
            }
          }
        },
      )
      .await?;
    // The environments masked without Write.
    resource::contents::config_contents_list_for_user::<Deployment>(
      &mut deployments,
      user,
    )
    .await?;
    Ok(deployments)
  }
}

impl Resolve<ReadArgs> for GetDeploymentContainer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetDeploymentContainerResponse> {
    let deployment = get_check_permissions::<Deployment>(
      &self.deployment,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let status = deployment_status_cache()
      .get(&deployment.id)
      .await
      .unwrap_or_default();
    let response = GetDeploymentContainerResponse {
      state: status.curr.state,
      container: status.curr.container.clone(),
    };
    Ok(response)
  }
}

/// The most log lines a log read returns ("Max: 5000" in the API).
/// The lines of a large log can add up to more than the Core /
/// Periphery connection carries in one message.
pub(super) const MAX_LOG_LENGTH: u64 = 5000;

impl Resolve<ReadArgs> for GetDeploymentLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Log> {
    let GetDeploymentLog {
      deployment,
      tail,
      timestamps,
    } = self;

    let (deployment, swarm_or_server) = setup_deployment_execution(
      &deployment,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;

    let log = match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => swarm_request(
        &swarm.config.server_ids,
        periphery_client::api::swarm::GetSwarmServiceLog {
          service: deployment.deployed_name().to_string(),
          tail: cmp::min(tail, MAX_LOG_LENGTH),
          timestamps,
          no_task_ids: false,
          no_resolve: false,
          details: false,
        },
      )
      .await
      .context("Failed to get service log from swarm")?,
      SwarmOrServer::Server(server) => periphery_client(&server)
        .await?
        .request(api::container::GetContainerLog {
          name: deployment.deployed_name().to_string(),
          tail: cmp::min(tail, MAX_LOG_LENGTH),
          timestamps,
        })
        .await
        .context("failed at call to periphery")?,
    };

    Ok(log)
  }
}

impl Resolve<ReadArgs> for SearchDeploymentLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Log> {
    let SearchDeploymentLog {
      deployment,
      terms,
      combinator,
      invert,
      timestamps,
    } = self;
    let terms = periphery_log_search_terms(terms, combinator);

    let (deployment, swarm_or_server) = setup_deployment_execution(
      &deployment,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;

    let log = match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => swarm_request(
        &swarm.config.server_ids,
        periphery_client::api::swarm::GetSwarmServiceLogSearch {
          service: deployment.deployed_name().to_string(),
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
      .context("Failed to search service log from swarm")?,
      SwarmOrServer::Server(server) => periphery_client(&server)
        .await?
        .request(api::container::GetContainerLogSearch {
          name: deployment.deployed_name().to_string(),
          terms,
          combinator,
          invert,
          timestamps,
        })
        .await
        .context("Failed to search container log from server")?,
    };

    Ok(log)
  }
}

impl Resolve<ReadArgs> for InspectDeploymentContainer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Container> {
    let InspectDeploymentContainer { deployment } = self;
    let (deployment, swarm_or_server) = setup_deployment_execution(
      &deployment,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;

    let SwarmOrServer::Server(server) = swarm_or_server else {
      return Err(
        anyhow!(
          "InspectDeploymentContainer should not be called for Deployment in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    check_server_reachable(&server, "inspect container").await?;

    let container = periphery_client(&server)
      .await?
      .request(InspectContainer {
        name: deployment.deployed_name().to_string(),
      })
      .await
      .context("Failed to inspect container on server")?;
    // The environment as deployed: masked without Write.
    Ok(
      resource::contents::inspect_for_user::<Deployment, _>(
        container,
        user,
        &deployment.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for InspectDeploymentSwarmService {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SwarmService> {
    let InspectDeploymentSwarmService { deployment } = self;
    let (deployment, swarm_or_server) = setup_deployment_execution(
      &deployment,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;

    let SwarmOrServer::Swarm(swarm) = swarm_or_server else {
      return Err(
        anyhow!(
          "InspectDeploymentSwarmService should only be called for Deployment in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    let service = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmService {
        service: deployment.deployed_name().to_string(),
      },
    )
    .await
    .context("Failed to inspect service on swarm")?;
    // The environment as deployed: masked without Write.
    Ok(
      resource::contents::inspect_for_user::<Deployment, _>(
        service,
        user,
        &deployment.id,
      )
      .await?,
    )
  }
}

/// The Server whose container GetDeploymentStats reads, found the way
/// the terminal paths find a Deployment's (`terminal_server_id`): in
/// Swarm mode there is none (the container is a Swarm task, on any
/// of the nodes, and a `server_id` kept from before Swarm mode is
/// stale), `400` then, or without a Server.
fn stats_server_id(
  deployment: &Deployment,
) -> mogh_error::Result<&str> {
  if !deployment.config.swarm_id.is_empty() {
    return Err(
      anyhow!(
        "GetDeploymentStats is not available for a Deployment in Swarm mode: its container is a Swarm task"
      )
      .status_code(StatusCode::BAD_REQUEST),
    );
  }
  if deployment.config.server_id.is_empty() {
    return Err(
      anyhow!("Deployment has no Server attached")
        .status_code(StatusCode::BAD_REQUEST),
    );
  }
  Ok(&deployment.config.server_id)
}

impl Resolve<ReadArgs> for GetDeploymentStats {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ContainerStats> {
    let deployment = get_check_permissions::<Deployment>(
      &self.deployment,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let server =
      resource::get_stored::<Server>(stats_server_id(&deployment)?)
        .await?;
    check_server_reachable(&server, "get container stats").await?;
    let res = periphery_client(&server)
      .await?
      .request(api::container::GetContainerStats {
        name: deployment.deployed_name().to_string(),
      })
      .await
      .context("failed to get stats from periphery")?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for GetDeploymentActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<DeploymentActionState> {
    let deployment = get_check_permissions::<Deployment>(
      &self.deployment,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .deployment
      .get(&deployment.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetDeploymentsSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetDeploymentsSummaryResponse> {
    let all = all_resources_cache().load_full();
    let deployments = cached_resources_for_user::<Deployment>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let mut res = GetDeploymentsSummaryResponse::default();
    for deployment in deployments {
      res.total += 1;
      // As the list items show it (without the deploy in progress,
      // which has no count of its own).
      match get_cached_deployment_state(deployment).await {
        DeploymentState::Running => {
          res.running += 1;
        }
        DeploymentState::Exited | DeploymentState::Paused => {
          res.stopped += 1;
        }
        DeploymentState::NotDeployed => {
          res.not_deployed += 1;
        }
        DeploymentState::Unknown => {
          if !deployment.template {
            res.unknown += 1;
          }
        }
        _ => {
          res.unhealthy += 1;
        }
      }
    }
    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListCommonDeploymentExtraArgs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListCommonDeploymentExtraArgsResponse> {
    Ok(
      super::list_common_config_strings::<Deployment>(
        self.query,
        user,
        |config| config.extra_args,
      )
      .await?,
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// GetDeploymentStats asks the Deployment's Server only outside
  /// Swarm mode: a Swarm mode Deployment with a stale `server_id` is
  /// refused (400), not sent to that Server.
  #[test]
  fn stats_are_read_from_the_server_outside_swarm_mode() {
    let deployment = |swarm_id: &str, server_id: &str| {
      let mut deployment = Deployment::default();
      deployment.config.swarm_id = swarm_id.to_string();
      deployment.config.server_id = server_id.to_string();
      deployment
    };
    assert_eq!(
      stats_server_id(&deployment("", "server-id")).unwrap(),
      "server-id"
    );
    for (swarm_id, server_id) in
      [("swarm-id", "stale-server-id"), ("swarm-id", ""), ("", "")]
    {
      let e = stats_server_id(&deployment(swarm_id, server_id))
        .unwrap_err();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{swarm_id}");
    }
  }
}
