use std::cmp;

use anyhow::Context as _;
use database::bson::doc;
use komodo_client::{
  api::read::*,
  entities::{
    ResourceTarget,
    deployment::Deployment,
    docker::{
      container::{
        Container, ContainerListItem, ContainerSortBy,
        ContainerStateStatusEnum,
      },
      image::{Image, ImageHistoryResponseItem},
      network::Network,
      volume::Volume,
    },
    permission::PermissionLevel,
    server::{Server, ServerQuery},
    stack::{Stack, StackServiceNames, StackState},
    update::Log,
  },
};
use mogh_resolver::Resolve;
use periphery_client::api as periphery;

use crate::{
  api::read::{ReadArgs, list_limit},
  helpers::{
    log_search::periphery_log_search_terms,
    periphery_client,
    query::{check_server_reachable, get_all_tags},
    reachable_periphery_client,
  },
  monitor::read_hosted_stacks,
  permission::{get_check_permissions, load_list_permits},
  resource,
  stack::state::service_container_matches,
  state::{db_client, server_status_cache, stack_status_cache},
};

impl Resolve<ReadArgs> for GetContainersSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetContainersSummaryResponse> {
    let servers = resource::list_full_for_user::<Server>(
      Default::default(),
      None,
      None,
      user,
      PermissionLevel::Read.into(),
      &[],
    )
    .await
    .context("failed to get servers from db")?;

    let mut res = GetContainersSummaryResponse::default();

    for server in servers {
      let cache = server_status_cache()
        .get_or_insert_default(&server.id)
        .await;

      if let Some(docker) = &cache.docker {
        for container in &docker.containers {
          res.total += 1;
          match container.state {
            ContainerStateStatusEnum::Created
            | ContainerStateStatusEnum::Paused
            | ContainerStateStatusEnum::Exited => res.stopped += 1,
            ContainerStateStatusEnum::Running
              if container.is_unhealthy() =>
            {
              res.unhealthy += 1
            }
            ContainerStateStatusEnum::Running => res.running += 1,
            ContainerStateStatusEnum::Empty => res.unknown += 1,
            _ => res.unhealthy += 1,
          }
        }
      }
    }

    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListAllContainers {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListAllContainersResponse> {
    let all_tags = if self.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let servers = resource::list_for_user::<Server>(
      ServerQuery::builder()
        .names(self.servers.clone())
        .tags(self.tags)
        .build(),
      None,
      None,
      user,
      PermissionLevel::Read.into(),
      &all_tags,
    )
    .await?;

    let mut containers = Vec::<ContainerListItem>::new();
    let limit = list_limit(self.limit);
    // Match terms case insensitively.
    let terms = self
      .terms
      .iter()
      .map(|term| term.to_lowercase())
      .collect::<Vec<_>>();

    for server in servers {
      let cache = server_status_cache()
        .get_or_insert_default(&server.id)
        .await;
      let Some(docker) = &cache.docker else {
        continue;
      };
      containers.extend(
        docker
          .containers
          .iter()
          .filter(|container| {
            // Apply state filter if defined.
            (self.state.is_empty() || self.state.contains(&container.state)) &&
            // Apply terms filter if defined
            (terms.is_empty()
              // Match when all terms contained within a name.
              || {
                let name = container.name.to_lowercase();
                terms.iter().all(|term| name.contains(term))
              })
          })
          .cloned(),
      );
    }

    // The containers all come from the in memory status cache,
    // so all matching containers are collected and sorted
    // before applying pagination.
    let compare = |a: &ContainerListItem, b: &ContainerListItem| {
      match self.sort_by {
        ContainerSortBy::Name => a.name.cmp(&b.name),
        ContainerSortBy::Server => a.server_name.cmp(&b.server_name),
        ContainerSortBy::State => a.state.cmp(&b.state),
        ContainerSortBy::Image => a.image.cmp(&b.image),
        ContainerSortBy::Networks => {
          a.networks.first().cmp(&b.networks.first())
        }
        ContainerSortBy::Ports => a
          .ports
          .first()
          .map(|port| port.private_port)
          .cmp(&b.ports.first().map(|port| port.private_port)),
        ContainerSortBy::Volumes => {
          a.volumes.first().cmp(&b.volumes.first())
        }
      }
      // Fall back to name based sorting for equal sort keys.
      // Inside `compare`, so descending sorts are fully descending,
      // matching the List<Resource> apis.
      .then_with(|| a.name.cmp(&b.name))
    };
    if self.sort_desc {
      containers.sort_by(|a, b| compare(b, a));
    } else {
      containers.sort_by(|a, b| compare(a, b));
    }

    let skip = limit.saturating_mul(self.page) as usize;
    let take = if limit == 0 {
      usize::MAX
    } else {
      limit as usize
    };
    Ok(containers.into_iter().skip(skip).take(take).collect())
  }
}

impl Resolve<ReadArgs> for ListContainers {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListContainersResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache = server_status_cache()
      .get_or_insert_default(&server.id)
      .await;
    if let Some(docker) = &cache.docker {
      Ok(docker.containers.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectContainer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Container> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    check_server_reachable(&server, "inspect container").await?;
    let res = periphery_client(&server)
      .await?
      .request(periphery::container::InspectContainer {
        name: self.container,
      })
      .await?;
    // Masked without Write on the Server.
    Ok(
      resource::contents::inspect_for_user::<Server, _>(
        res, user, &server.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for GetResourceMatchingContainer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetResourceMatchingContainerResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    // First check deployments with a matching deployed / custom container name.
    // The empty check is required to avoid matching
    // deployments with no custom name configured.
    if !self.container.is_empty()
      && let Ok(Some(deployment)) = db_client()
        .deployments
        .find_one(doc! {
          "config.server_id": &server.id,
          "$or": [
            { "info.deployed_name": &self.container },
            { "config.custom_name": &self.container },
          ]
        })
        .await
      // Only reveal deployments the user can read.
      && get_check_permissions::<Deployment>(
        &deployment.id,
        user,
        PermissionLevel::Read.into(),
      )
      .await
      .is_ok()
    {
      return Ok(GetResourceMatchingContainerResponse {
        resource: ResourceTarget::Deployment(deployment.id).into(),
      });
    }

    // Then check deployments matching by name
    if let Ok(deployment) = get_check_permissions::<Deployment>(
      &self.container,
      user,
      PermissionLevel::Read.into(),
    )
    .await
      && deployment.config.server_id == server.id
      && deployment.custom_name() == self.container
    {
      return Ok(GetResourceMatchingContainerResponse {
        resource: ResourceTarget::Deployment(deployment.id).into(),
      });
    }

    // Then check the services of the Stacks on the Server, read
    // without their contents (a container page polls this).
    let mut permits =
      load_list_permits::<Stack>(user, PermissionLevel::Read.into())
        .await?;
    let stacks =
      read_hosted_stacks(doc! { "config.server_id": &server.id })
        .await?;
    let mut permitted = Vec::new();
    for stack in stacks {
      if permits.permitted::<Stack>(&stack).await? {
        permitted.push(stack);
      }
    }

    Ok(GetResourceMatchingContainerResponse {
      resource: stack_of_container(&permitted, &self.container)
        .await
        .map(ResourceTarget::Stack),
    })
  }
}

/// The id of the Stack, of `stacks` (those on the Server the user may
/// read), which the container named `container` is of: the one the
/// monitor attributed the container to (`monitor::resources`, by its
/// name and its compose project), as the Stack's Services tab lists
/// it. Not one whose files merely declare a service named like it.
/// A Stack whose status isn't known (just after a Core start, or its
/// Server unreachable) is matched by the services its deploys
/// recorded, by name ([service_container_matches]), after the others.
async fn stack_of_container(
  stacks: &[Stack],
  container: &str,
) -> Option<String> {
  let mut by_record = None;
  for stack in stacks {
    let status = stack_status_cache()
      .get(&stack.id)
      .await
      .filter(|status| status.curr.state != StackState::Unknown);
    if let Some(status) = status {
      if status.curr.services.iter().any(|service| {
        service
          .container
          .as_ref()
          .is_some_and(|c| c.name == container)
      }) {
        return Some(stack.id.clone());
      }
    } else if by_record.is_none()
      && stack.info.deployed_services.as_deref().is_some_and(
        |services: &[StackServiceNames]| {
          services.iter().any(|service| {
            service_container_matches(service, container)
          })
        },
      )
    {
      by_record = Some(stack.id.clone());
    }
  }
  by_record
}

const MAX_LOG_LENGTH: u64 = 5000;

impl Resolve<ReadArgs> for GetContainerLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Log> {
    let GetContainerLog {
      server,
      container,
      tail,
      timestamps,
    } = self;
    let server = get_check_permissions::<Server>(
      &server,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;
    let res =
      reachable_periphery_client(&server, "get container log")
        .await?
        .request(periphery::container::GetContainerLog {
          name: container,
          tail: cmp::min(tail, MAX_LOG_LENGTH),
          timestamps,
        })
        .await
        .context("failed at call to periphery")?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for SearchContainerLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Log> {
    let SearchContainerLog {
      server,
      container,
      terms,
      combinator,
      invert,
      timestamps,
    } = self;
    let terms = periphery_log_search_terms(terms, combinator);
    let server = get_check_permissions::<Server>(
      &server,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;
    let res =
      reachable_periphery_client(&server, "search container log")
        .await?
        .request(periphery::container::GetContainerLogSearch {
          name: container,
          terms,
          combinator,
          invert,
          timestamps,
        })
        .await
        .context("failed at call to periphery")?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListComposeProjects {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListComposeProjectsResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache = server_status_cache()
      .get_or_insert_default(&server.id)
      .await;
    if let Some(docker) = &cache.docker {
      Ok(docker.projects.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for ListNetworks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListNetworksResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache = server_status_cache()
      .get_or_insert_default(&server.id)
      .await;
    if let Some(docker) = &cache.docker {
      Ok(docker.networks.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectNetwork {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Network> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    check_server_reachable(&server, "inspect network").await?;
    let res = periphery_client(&server)
      .await?
      .request(periphery::docker::InspectNetwork {
        name: self.network,
      })
      .await?;
    // Masked without Write on the Server.
    Ok(
      resource::contents::inspect_for_user::<Server, _>(
        res, user, &server.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListImages {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListImagesResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache = server_status_cache()
      .get_or_insert_default(&server.id)
      .await;
    if let Some(docker) = &cache.docker {
      Ok(docker.images.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectImage {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Image> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    check_server_reachable(&server, "inspect image").await?;
    let res = periphery_client(&server)
      .await?
      .request(periphery::docker::InspectImage { name: self.image })
      .await?;
    // Masked without Write on the Server.
    Ok(
      resource::contents::inspect_for_user::<Server, _>(
        res, user, &server.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListImageHistory {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<ImageHistoryResponseItem>> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    check_server_reachable(&server, "get image history").await?;
    let res = periphery_client(&server)
      .await?
      .request(periphery::docker::ImageHistory { name: self.image })
      .await?;
    // Masked without Write on the Server.
    Ok(
      resource::contents::inspect_for_user::<Server, _>(
        res, user, &server.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListVolumes {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListVolumesResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache = server_status_cache()
      .get_or_insert_default(&server.id)
      .await;
    if let Some(docker) = &cache.docker {
      Ok(docker.volumes.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectVolume {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Volume> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    check_server_reachable(&server, "inspect volume").await?;
    let res = periphery_client(&server)
      .await?
      .request(periphery::docker::InspectVolume { name: self.volume })
      .await?;
    // Masked without Write on the Server.
    Ok(
      resource::contents::inspect_for_user::<Server, _>(
        res, user, &server.id,
      )
      .await?,
    )
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::stack::{StackInfo, StackService};

  use crate::state::{CachedStackStatus, History};

  use super::*;

  /// A Stack whose files declare `proxy` with `container_name:
  /// traefik`, which a deploy recorded when `deployed_traefik`. Its
  /// status, written as the monitor would, is `state` (none when
  /// None), with the container `traefik` taken for `proxy` when
  /// `attributed`.
  async fn stack(
    id: &str,
    deployed_traefik: bool,
    state: Option<StackState>,
    attributed: bool,
  ) -> Stack {
    let stack = Stack {
      id: format!("matching-container-{id}"),
      info: StackInfo {
        deployed_services: deployed_traefik.then(|| {
          vec![StackServiceNames {
            service_name: String::from("proxy"),
            container_name: String::from("traefik"),
            ..Default::default()
          }]
        }),
        // Every one of them declares it.
        latest_services: vec![StackServiceNames {
          service_name: String::from("proxy"),
          container_name: String::from("traefik"),
          ..Default::default()
        }],
        ..Default::default()
      },
      ..Default::default()
    };
    if let Some(state) = state {
      stack_status_cache()
        .insert(
          stack.id.clone(),
          History {
            curr: CachedStackStatus {
              id: stack.id.clone(),
              state,
              lifecycle_state: state,
              services: vec![StackService {
                stack_id: stack.id.clone(),
                service: String::from("proxy"),
                container: attributed.then(|| ContainerListItem {
                  name: String::from("traefik"),
                  ..Default::default()
                }),
                ..Default::default()
              }],
            },
            prev: None,
          }
          .into(),
        )
        .await;
    }
    stack
  }

  /// A container is of the Stack the monitor attributed it to, as
  /// that Stack lists it. Not of one whose files merely declare a
  /// service named like it (eg. `container_name: traefik`, while
  /// `traefik` is of another compose project): the monitor doesn't
  /// list it for that one. Without a known status, by the record.
  #[tokio::test]
  async fn container_is_of_the_stack_the_monitor_attributed_it_to() {
    let running = Some(StackState::Running);
    let declares = stack("declares", false, running, false).await;
    let owner = stack("owner", true, running, true).await;
    let id = |stack: &Stack| Some(stack.id.clone());
    assert_eq!(
      stack_of_container(
        &[declares.clone(), owner.clone()],
        "traefik"
      )
      .await,
      id(&owner)
    );
    // Only declaring it isn't owning it.
    assert_eq!(
      stack_of_container(std::slice::from_ref(&declares), "traefik")
        .await,
      None
    );
    // Neither is recording it, when the monitor didn't take it.
    let not_taken = stack("not-taken", true, running, false).await;
    assert_eq!(
      stack_of_container(&[not_taken], "traefik").await,
      None
    );
    // Without a status, or an Unknown one: by the record.
    let unknown = Some(StackState::Unknown);
    for recorded in [
      stack("no-status", true, None, false).await,
      stack("unknown", true, unknown, false).await,
    ] {
      assert_eq!(
        stack_of_container(
          &[declares.clone(), recorded.clone()],
          "traefik"
        )
        .await,
        id(&recorded)
      );
    }
    // After a Stack the monitor attributed it to.
    let no_status = stack("no-status-later", true, None, false).await;
    assert_eq!(
      stack_of_container(&[no_status, owner.clone()], "traefik")
        .await,
      id(&owner)
    );
    // A container of a recorded `container_name` is matched exactly.
    let exact = stack("exact", true, None, false).await;
    assert_eq!(stack_of_container(&[exact], "traefik2").await, None);
  }
}
