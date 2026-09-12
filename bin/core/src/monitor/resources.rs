use anyhow::Context;
use komodo_client::entities::{
  ImageDigest,
  deployment::{Deployment, DeploymentState},
  docker::{
    container::ContainerListItem, image::ImageListItem,
    service::SwarmServiceListItem, stack::SwarmStackListItem,
  },
  stack::{
    Stack, StackService, StackServiceNames, StackServiceState,
    StackState,
  },
  swarm::SwarmState,
};

use crate::{
  helpers::query::{
    StackStates, get_stack_state_from_containers,
    get_stack_state_from_swarm_services,
  },
  stack::{
    compose_container_match_regex,
    services::extract_services_from_stack,
  },
  state::{
    CachedDeploymentStatus, CachedStackStatus, History,
    deployment_status_cache, stack_status_cache,
  },
};

pub async fn update_swarm_stack_cache(
  stacks: Vec<Stack>,
  swarm_stacks: &[SwarmStackListItem],
  swarm_services: &[SwarmServiceListItem],
) {
  let stack_status_cache = stack_status_cache();
  for stack in stacks {
    let project_name = stack.project_name(false);
    let services = extract_services_from_stack(&stack);
    let service_prefix = format!("{project_name}_");

    let mut services_with_swarm_services = services
      .iter()
      .map(
        |StackServiceNames {
           service_name,
           image,
           ..
         }| {
          let swarm_service = swarm_services
            .iter()
            .find(|service| {
              service
                .name
                .as_ref()
                .map(|name| {
                  // The services are named like {stackname_servicename}.
                  // If they don't match this pattern, they aren't part of stack.
                  let Some(name) = name.strip_prefix(&service_prefix)
                  else {
                    return false;
                  };
                  name == service_name
                })
                .unwrap_or_default()
            })
            .cloned();

          let (image, image_digests) = swarm_service
            .as_ref()
            .and_then(|swarm_service| swarm_service.image.as_ref())
            .map(|image| {
              (
                image.clone(),
                ImageDigest::parse(image).map(|d| vec![d]),
              )
            })
            .unwrap_or((
              if image.contains(':') {
                image.to_string()
              } else {
                format!("{image}:latest")
              },
              None,
            ));

          let state = swarm_service
            .as_ref()
            .map(|c| c.state.into())
            .unwrap_or(StackServiceState::Unknown);

          StackService {
            stack_id: stack.id.clone(),
            stack_name: stack.name.clone(),
            service: service_name.clone(),
            container: None,
            swarm_service,
            state,
            image,
            image_digests,
          }
        },
      )
      .collect::<Vec<_>>();

    services_with_swarm_services
      .sort_by(|a, b| a.service.cmp(&b.service));

    let StackStates {
      state: current_state,
      lifecycle_state,
    } = if stack.config.ignore_services.is_empty() {
      // Periphery derives this from every service in the Stack's
      // Swarm namespace, including any not declared in the compose file.
      let state = swarm_stacks
        .iter()
        .find(|stack| {
          stack
            .name
            .as_ref()
            .map(|name| name == &project_name)
            .unwrap_or_default()
        })
        .map(|stack| match stack.state {
          Some(SwarmState::Healthy) => StackState::Running,
          Some(SwarmState::Unhealthy) => StackState::Unhealthy,
          Some(SwarmState::Down) => StackState::Down,
          Some(SwarmState::Unknown) | None => StackState::Unknown,
        })
        .unwrap_or(StackState::Down);
      StackStates {
        state,
        // Unhealthy (tasks not matching desired state) is the Swarm
        // equivalent of a failing healthcheck, so the lifecycle state is Running.
        lifecycle_state: match state {
          StackState::Unhealthy => StackState::Running,
          state => state,
        },
      }
    } else {
      // Periphery can't account for `ignore_services`,
      // so derive the state from the Stack's own services instead.
      get_stack_state_from_swarm_services(
        &stack.config.ignore_services,
        &services_with_swarm_services,
      )
    };

    let prev_state = stack_status_cache
      .get(&stack.id)
      .await
      .map(|s| s.curr.lifecycle_state);

    let status = CachedStackStatus {
      id: stack.id.clone(),
      state: current_state,
      lifecycle_state,
      services: services_with_swarm_services,
    };

    stack_status_cache
      .insert(
        stack.id,
        History {
          curr: status,
          prev: prev_state,
        }
        .into(),
      )
      .await;
  }
}

pub async fn update_server_stack_cache(
  stacks: Vec<Stack>,
  containers: &[ContainerListItem],
  images: &[ImageListItem],
) {
  let stack_status_cache = stack_status_cache();
  for stack in stacks {
    let services = extract_services_from_stack(&stack);
    let mut services_with_containers = services.iter().map(|StackServiceNames { service_name, container_name, image, .. }| {
      // Get the container associated with service.
      let container = containers.iter().find(|container| {
        match compose_container_match_regex(container_name)
          .with_context(|| format!("failed to construct container name matching regex for service {service_name}")) 
        {
          Ok(regex) => regex,
          Err(e) => {
            warn!("{e:#}");
            return false
          }
        }.is_match(&container.name)
      }).cloned();

      let (image, image_digests) = container
        .as_ref()
        .and_then(|container| container.image_id.as_ref())
        .and_then(|image_id| {
          images.iter().find(|image| {
            &image.id == image_id
          })
        })
        .map(|image| (
          image.name.clone(),
          Some(ImageDigest::vec(&image.digests)),
        ))
        .unwrap_or((
          if image.contains(':') {
            image.to_string()
          } else {
            format!("{image}:latest")
          },
          None
        ));

      let state = container
        .as_ref()
        .map(StackServiceState::from)
        .unwrap_or(StackServiceState::Unknown);

      StackService {
        stack_id: stack.id.clone(),
        stack_name: stack.name.clone(),
        service: service_name.clone(),
        image: image.clone(),
        container,
        swarm_service: None,
        state,
        image_digests,
      }
    }).collect::<Vec<_>>();

    let StackStates {
      state: current_state,
      lifecycle_state,
    } = get_stack_state_from_containers(
      &stack.config.ignore_services,
      &services,
      containers,
    );

    services_with_containers
      .sort_by(|a, b| a.service.cmp(&b.service));

    let prev_state = stack_status_cache
      .get(&stack.id)
      .await
      .map(|s| s.curr.lifecycle_state);

    stack_status_cache
      .insert(
        stack.id.clone(),
        History {
          curr: CachedStackStatus {
            id: stack.id,
            state: current_state,
            lifecycle_state,
            services: services_with_containers,
          },
          prev: prev_state,
        }
        .into(),
      )
      .await;
  }
}

pub async fn update_swarm_deployment_cache(
  deployments: Vec<Deployment>,
  swarm_services: &[SwarmServiceListItem],
) {
  let deployment_status_cache = deployment_status_cache();
  for deployment in deployments {
    let service = swarm_services
      .iter()
      .find(|service| {
        service
          .name
          .as_ref()
          .map(|name| name == deployment.deployed_name())
          .unwrap_or_default()
      })
      .cloned();

    let image_digests = service
      .as_ref()
      .and_then(|service| service.image.as_ref())
      .and_then(|image| ImageDigest::parse(image).map(|d| vec![d]));

    let prev_state = deployment_status_cache
      .get(&deployment.id)
      .await
      .map(|s| s.curr.lifecycle_state);

    let current_state = service
      .as_ref()
      .map(|service| match service.state {
        SwarmState::Healthy => DeploymentState::Running,
        SwarmState::Unhealthy => DeploymentState::Unhealthy,
        SwarmState::Down => DeploymentState::NotDeployed,
        SwarmState::Unknown => DeploymentState::Unknown,
      })
      .unwrap_or(DeploymentState::NotDeployed);

    deployment_status_cache
      .insert(
        deployment.id.clone(),
        History {
          curr: CachedDeploymentStatus {
            id: deployment.id,
            state: current_state,
            // Unhealthy (tasks not matching desired state) is the Swarm
            // equivalent of a failing healthcheck, so the lifecycle state is Running.
            lifecycle_state: match current_state {
              DeploymentState::Unhealthy => DeploymentState::Running,
              state => state,
            },
            container: None,
            service,
            image_digests,
          },
          prev: prev_state,
        }
        .into(),
      )
      .await;
  }
}

pub async fn update_server_deployment_cache(
  deployments: Vec<Deployment>,
  containers: &[ContainerListItem],
  images: &[ImageListItem],
) {
  let deployment_status_cache = deployment_status_cache();

  for deployment in deployments {
    let container = containers
      .iter()
      .find(|container| container.name == deployment.deployed_name())
      .cloned();

    let image_digests = container
      .as_ref()
      .and_then(|container| container.image_id.as_ref())
      .and_then(|image_id| {
        images.iter().find_map(|image| {
          if &image.id == image_id {
            Some(ImageDigest::vec(&image.digests))
          } else {
            None
          }
        })
      });

    let prev_state = deployment_status_cache
      .get(&deployment.id)
      .await
      .map(|s| s.curr.lifecycle_state);

    let current_state = container
      .as_ref()
      .map(DeploymentState::from)
      .unwrap_or(DeploymentState::NotDeployed);
    // Ignoring healthcheck results
    let lifecycle_state = container
      .as_ref()
      .map(|container| container.state.into())
      .unwrap_or(DeploymentState::NotDeployed);

    deployment_status_cache
      .insert(
        deployment.id.clone(),
        History {
          curr: CachedDeploymentStatus {
            id: deployment.id,
            state: current_state,
            lifecycle_state,
            container,
            service: None,
            image_digests,
          },
          prev: prev_state,
        }
        .into(),
      )
      .await;
  }
}
