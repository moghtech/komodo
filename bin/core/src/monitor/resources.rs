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
  monitor::helpers::{insert_deployment_status, insert_stack_status},
  stack::{
    services::{CurrentService, current_stack_services},
    state::{
      StackStates, compose_container_matches,
      get_stack_state_from_service_containers,
      get_stack_state_from_swarm_services,
    },
  },
  state::{CachedDeploymentStatus, CachedStackStatus},
};

pub async fn update_swarm_stack_cache(
  stacks: Vec<Stack>,
  swarm_stacks: &[SwarmStackListItem],
  swarm_services: &[SwarmServiceListItem],
) {
  for stack in stacks {
    let project_name = stack.project_name(false);
    let service_prefix = format!("{project_name}_");
    // The services are named like {stackname_servicename}.
    // If they don't match this pattern, they aren't part of stack.
    let is_service = |swarm_service: &SwarmServiceListItem,
                      service_name: &str| {
      swarm_service
        .name
        .as_deref()
        .and_then(|name| name.strip_prefix(&service_prefix))
        .is_some_and(|name| name == service_name)
    };
    // Nothing tells which Stack a Swarm service is of but its name,
    // and service `b_c` of Stack `a` is named like service `c` of
    // Stack `a_b`. As for the containers of a Stack on a Server
    // ([update_server_stack_cache]), one is taken for a service a
    // deploy recorded, and for one the files declare only before
    // Komodo ever deployed the Stack.
    let deployed_before = stack.info.deployed_project_name.is_some();
    let is_swarm_service =
      |names: &StackServiceNames,
       declared: bool,
       swarm_service: &SwarmServiceListItem| {
        (!declared || !deployed_before)
          && is_service(swarm_service, &names.service_name)
      };
    let services =
      current_stack_services(&stack, |names, declared| {
        swarm_services.iter().any(|swarm_service| {
          is_swarm_service(names, declared, swarm_service)
        })
      });

    let mut services_with_swarm_services = services
      .iter()
      .map(
        |CurrentService {
           names, declared, ..
         }| {
          let StackServiceNames {
            service_name,
            image,
            ..
          } = names;
          let swarm_service = swarm_services
            .iter()
            .find(|service| {
              is_swarm_service(names, *declared, service)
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
              // The image the files declare, if any (a service
              // only built declares none).
              if image.is_empty() || image.contains(':') {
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
          // The stack exists, but none of its services want a task
          // (eg. all scaled to 0, or jobs which completed). It's still
          // deployed, so Destroy / deleting the Stack must remove it.
          Some(SwarmState::Down) => StackState::Stopped,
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
      // The services which don't count for it are left out as the
      // ignored ones are.
      let left_out = services
        .iter()
        .filter(|service| !service.counts)
        .map(|service| service.names.service_name.clone())
        .chain(stack.config.ignore_services.iter().cloned())
        .collect::<Vec<_>>();
      get_stack_state_from_swarm_services(
        &left_out,
        &services_with_swarm_services,
      )
    };

    insert_stack_status(CachedStackStatus {
      id: stack.id,
      state: current_state,
      lifecycle_state,
      services: services_with_swarm_services,
    })
    .await;
  }
}

pub async fn update_server_stack_cache(
  stacks: Vec<Stack>,
  containers: &[ContainerListItem],
  images: &[ImageListItem],
) {
  for stack in stacks {
    // A container is taken for a service a deploy recorded, by its
    // name. Not for a service the files declare: nothing but the
    // name tells which Stack a container is of, and anyone editing
    // the files can declare a service named like the container of
    // another Stack, which this Stack would then list, and let its
    // users inspect. A deploy records what it brings up, so the
    // record is what Komodo knows to be of the Stack.
    //
    // Before Komodo ever deployed the Stack there is no record, and
    // the names its files declare are all there is to find a Stack
    // deployed without it (eg. before it was added to Komodo).
    let deployed_before = stack.info.deployed_project_name.is_some();
    let is_container =
      |names: &StackServiceNames,
       declared: bool,
       container: &ContainerListItem| {
        (!declared || !deployed_before)
          && compose_container_matches(
            &names.container_name,
            &container.name,
          )
      };
    let services =
      current_stack_services(&stack, |names, declared| {
        containers
          .iter()
          .any(|container| is_container(names, declared, container))
      });
    let mut services_with_containers = services
      .iter()
      .map(
        |CurrentService {
           names, declared, ..
         }| {
          let StackServiceNames {
            service_name,
            image,
            ..
          } = names;
          // Get the container associated with service.
          let container = containers
            .iter()
            .find(|container| {
              is_container(names, *declared, container)
            })
            .cloned();

          let (image, image_digests) = container
            .as_ref()
            .and_then(|container| container.image_id.as_ref())
            .and_then(|image_id| {
              images.iter().find(|image| &image.id == image_id)
            })
            .map(|image| {
              (
                image.name.clone(),
                Some(ImageDigest::vec(&image.digests)),
              )
            })
            .unwrap_or((
              // The image the files declare, if any (a service
              // only built declares none).
              if image.is_empty() || image.contains(':') {
                image.to_string()
              } else {
                format!("{image}:latest")
              },
              None,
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
        },
      )
      .collect::<Vec<_>>();

    let StackStates {
      state: current_state,
      lifecycle_state,
    } = get_stack_state_from_service_containers(
      services
        .iter()
        .filter(|service| {
          service.counts
            && !stack
              .config
              .ignore_services
              .contains(&service.names.service_name)
        })
        .map(|service| {
          containers.iter().filter(|container| {
            is_container(&service.names, service.declared, container)
          })
        }),
    );

    services_with_containers
      .sort_by(|a, b| a.service.cmp(&b.service));

    insert_stack_status(CachedStackStatus {
      id: stack.id,
      state: current_state,
      lifecycle_state,
      services: services_with_containers,
    })
    .await;
  }
}

pub async fn update_swarm_deployment_cache(
  deployments: Vec<Deployment>,
  swarm_services: &[SwarmServiceListItem],
) {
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

    let current_state = service
      .as_ref()
      .map(|service| match service.state {
        SwarmState::Healthy => DeploymentState::Running,
        SwarmState::Unhealthy => DeploymentState::Unhealthy,
        // The service exists, but wants no tasks (scaled to 0, or a
        // job which completed). It's still deployed, so Destroy /
        // deleting the Deployment must remove it.
        SwarmState::Down => DeploymentState::Exited,
        SwarmState::Unknown => DeploymentState::Unknown,
      })
      .unwrap_or(DeploymentState::NotDeployed);

    insert_deployment_status(CachedDeploymentStatus {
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
    })
    .await;
  }
}

pub async fn update_server_deployment_cache(
  deployments: Vec<Deployment>,
  containers: &[ContainerListItem],
  images: &[ImageListItem],
) {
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

    let current_state = container
      .as_ref()
      .map(DeploymentState::from)
      .unwrap_or(DeploymentState::NotDeployed);
    // Ignoring healthcheck results
    let lifecycle_state = container
      .as_ref()
      .map(|container| container.state.into())
      .unwrap_or(DeploymentState::NotDeployed);

    insert_deployment_status(CachedDeploymentStatus {
      id: deployment.id,
      state: current_state,
      lifecycle_state,
      container,
      service: None,
      image_digests,
    })
    .await;
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    docker::container::ContainerStateStatusEnum,
    stack::{StackConfig, StackInfo},
  };

  use crate::state::stack_status_cache;

  use super::*;

  fn service(project: &str, name: &str) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("{project}-{name}"),
      ..Default::default()
    }
  }

  fn services(names: &[&str]) -> Vec<StackServiceNames> {
    names.iter().map(|name| service("app", name)).collect()
  }

  /// A Stack deployed as `deployed` (on project `app`), whose files
  /// now declare `latest`. Each check takes a Stack of its own (by
  /// `id`), so none is a state change of another.
  fn stack(id: &str, deployed: &[&str], latest: &[&str]) -> Stack {
    Stack {
      id: format!("monitor-resources-{id}"),
      name: String::from("app"),
      info: StackInfo {
        deployed_project_name: Some(String::from("app")),
        deployed_services: Some(services(deployed)),
        latest_services: services(latest),
        ..Default::default()
      },
      ..Default::default()
    }
  }

  fn container(
    name: &str,
    state: ContainerStateStatusEnum,
  ) -> ContainerListItem {
    ContainerListItem {
      name: name.to_string(),
      state,
      ..Default::default()
    }
  }

  fn running(name: &str) -> ContainerListItem {
    container(name, ContainerStateStatusEnum::Running)
  }

  /// The cached state of the Stack, and its services with whether a
  /// container / Swarm service was found for each.
  async fn cached(id: &str) -> (StackState, Vec<(String, bool)>) {
    let status = stack_status_cache().get(&id.to_string()).await;
    let status = status.expect("no status cached for the Stack");
    let services = status
      .curr
      .services
      .iter()
      .map(|service| {
        (
          service.service.clone(),
          service.container.is_some()
            || service.swarm_service.is_some(),
        )
      })
      .collect();
    (status.curr.state, services)
  }

  async fn on_server(
    stack: Stack,
    containers: &[ContainerListItem],
  ) -> (StackState, Vec<(String, bool)>) {
    let id = stack.id.clone();
    update_server_stack_cache(vec![stack], containers, &[]).await;
    cached(&id).await
  }

  fn listed(services: &[(&str, bool)]) -> Vec<(String, bool)> {
    services
      .iter()
      .map(|(service, found)| (service.to_string(), *found))
      .collect()
  }

  /// A service added to the files (`c`) is listed before it is
  /// deployed, and isn't missing: the Stack stays running.
  #[tokio::test]
  async fn service_added_to_the_files_is_listed_and_not_missing() {
    let stack = stack("added", &["a", "b"], &["a", "b", "c"]);
    let containers = [running("app-a-1"), running("app-b-1")];
    assert_eq!(
      on_server(stack, &containers).await,
      (
        StackState::Running,
        listed(&[("a", true), ("b", true), ("c", false)])
      )
    );
  }

  /// A deployed service without its container (`b`) is missing.
  #[tokio::test]
  async fn deployed_service_without_container_is_missing() {
    let stack = stack("missing", &["a", "b"], &["a", "b", "c"]);
    let containers = [running("app-a-1")];
    assert_eq!(
      on_server(stack, &containers).await,
      (
        StackState::Unhealthy,
        listed(&[("a", true), ("b", false), ("c", false)])
      )
    );
  }

  /// A service removed from the files (`b`) stays listed while its
  /// container is there. Without it, it shows as missing: Core can't
  /// tell that it was removed (it may be declared where Core doesn't
  /// read, eg. an `include`d file), until Komodo destroys it itself.
  #[tokio::test]
  async fn service_removed_from_the_files_stays_listed() {
    let containers = [running("app-a-1"), running("app-b-1")];
    assert_eq!(
      on_server(
        stack("removed-up", &["a", "b"], &["a"]),
        &containers
      )
      .await,
      (StackState::Running, listed(&[("a", true), ("b", true)]))
    );
    let containers = [running("app-a-1")];
    assert_eq!(
      on_server(
        stack("removed-gone", &["a", "b"], &["a"]),
        &containers
      )
      .await,
      (StackState::Unhealthy, listed(&[("a", true), ("b", false)]))
    );
  }

  /// Taken down, the Stack lists what its files declare now: the
  /// service added to them (`c`), not the one removed (`b`). Before,
  /// it kept listing the services of its last deploy until the next.
  #[tokio::test]
  async fn stack_taken_down_lists_its_latest_services() {
    let stack = stack("down", &["a", "b"], &["a", "c"]);
    // The containers of another Stack on the Server.
    let containers = [running("other-a-1"), running("app-ab-1")];
    assert_eq!(
      on_server(stack, &containers).await,
      (StackState::Down, listed(&[("a", false), ("c", false)]))
    );
  }

  /// A service no deploy recorded is listed, but no container is
  /// taken for it, and it doesn't count for the state of the Stack.
  /// Not `job` either, a service of an inactive profile which
  /// something else runs from time to time, and which has exited:
  /// the Stack stays running, as when such services weren't listed.
  #[tokio::test]
  async fn service_no_deploy_recorded_doesnt_count() {
    let stack = stack("unrecorded", &["a"], &["a", "job", "e"]);
    let containers = [
      running("app-a-1"),
      container("app-job-1", ContainerStateStatusEnum::Exited),
    ];
    assert_eq!(
      on_server(stack, &containers).await,
      (
        StackState::Running,
        listed(&[("a", true), ("e", false), ("job", false)])
      )
    );
  }

  /// Declaring a service by the name of a container doesn't make it
  /// one of the Stack: no container is taken for a service the
  /// files declare (`proxy`) which no deploy recorded. Listed for
  /// it, the inspect and terminal of the Stack would reach the
  /// container of another one.
  #[tokio::test]
  async fn declared_service_doesnt_take_the_container_of_another() {
    let mut stack = stack("claim", &["a"], &["a"]);
    stack.info.latest_services.push(StackServiceNames {
      service_name: String::from("proxy"),
      container_name: String::from("traefik"),
      ..Default::default()
    });
    let containers = [running("app-a-1"), running("traefik")];
    assert_eq!(
      on_server(stack, &containers).await,
      (
        StackState::Running,
        listed(&[("a", true), ("proxy", false)])
      )
    );
  }

  /// Neither for a Stack Komodo deployed which is left without
  /// deployed services (each was destroyed, and forgotten): it is
  /// read from its files, where a container by the name of one of
  /// its services isn't known to be its own.
  #[tokio::test]
  async fn stack_without_record_doesnt_take_the_container_of_another()
  {
    let mut stack = stack("forgotten", &[], &["a"]);
    stack.info.deployed_services = None;
    let containers = [running("app-a-1")];
    assert_eq!(
      on_server(stack, &containers).await,
      (StackState::Down, listed(&[("a", false)]))
    );
  }

  /// A destroyed Stack keeps its deployed services. Should some of
  /// its containers come back without a deploy by Komodo completing
  /// (eg. one which fails midway), they are found by them.
  #[tokio::test]
  async fn destroyed_stack_finds_its_containers_again() {
    let latest = ["a", "b", "c"];
    assert_eq!(
      on_server(stack("destroyed", &["a", "b"], &latest), &[]).await,
      (
        StackState::Down,
        listed(&[("a", false), ("b", false), ("c", false)])
      )
    );
    let containers = [running("app-a-1")];
    assert_eq!(
      on_server(
        stack("destroyed-back", &["a", "b"], &latest),
        &containers
      )
      .await,
      (
        StackState::Unhealthy,
        listed(&[("a", true), ("b", false), ("c", false)])
      )
    );
  }

  /// A Stack Komodo never deployed is found by the names its files
  /// declare, as it always was (eg. one deployed before it was added
  /// to Komodo).
  #[tokio::test]
  async fn stack_never_deployed_is_found_by_name() {
    let mut stack = stack("never", &[], &["a", "b"]);
    stack.info.deployed_services = None;
    stack.info.deployed_project_name = None;
    let containers = [running("app-a-1")];
    assert_eq!(
      on_server(stack, &containers).await,
      (StackState::Unhealthy, listed(&[("a", true), ("b", false)]))
    );
  }

  fn swarm_service(name: &str) -> SwarmServiceListItem {
    SwarmServiceListItem {
      name: Some(name.to_string()),
      state: SwarmState::Healthy,
      ..Default::default()
    }
  }

  async fn on_swarm(
    mut stack: Stack,
    ignore_services: &[&str],
    swarm_services: &[SwarmServiceListItem],
  ) -> (StackState, Vec<(String, bool)>) {
    stack.config = StackConfig {
      swarm_id: String::from("swarm"),
      ignore_services: ignore_services
        .iter()
        .map(|service| service.to_string())
        .collect(),
      ..Default::default()
    };
    let id = stack.id.clone();
    let swarm_stacks = if swarm_services.is_empty() {
      Vec::new()
    } else {
      vec![SwarmStackListItem {
        name: Some(String::from("app")),
        state: Some(SwarmState::Healthy),
        ..Default::default()
      }]
    };
    update_swarm_stack_cache(
      vec![stack],
      &swarm_stacks,
      swarm_services,
    )
    .await;
    cached(&id).await
  }

  /// The same in Swarm mode, by the Swarm services of the Stack.
  #[tokio::test]
  async fn swarm_stack_lists_what_is_declared_and_what_was_deployed()
  {
    let latest = ["a", "c"];
    let swarm_services = [
      swarm_service("app_a"),
      swarm_service("app_b"),
      // Of another Stack.
      swarm_service("app2_c"),
    ];
    assert_eq!(
      on_swarm(
        stack("swarm-up", &["a", "b"], &latest),
        &[],
        &swarm_services
      )
      .await,
      (
        StackState::Running,
        listed(&[("a", true), ("b", true), ("c", false)])
      )
    );
    assert_eq!(
      on_swarm(
        stack("swarm-removed", &["a", "b"], &latest),
        &[],
        &[]
      )
      .await,
      (StackState::Down, listed(&[("a", false), ("c", false)]))
    );
  }

  /// With services to ignore, Core derives the state of a Swarm mode
  /// Stack from its services itself: the one only added to the files
  /// (`c`) isn't missing there either.
  #[tokio::test]
  async fn swarm_stack_with_ignored_services_isnt_missing_the_added()
  {
    let stack =
      stack("swarm-ignore", &["a", "init"], &["a", "init", "c"]);
    assert_eq!(
      on_swarm(stack, &["init"], &[swarm_service("app_a")]).await,
      (
        StackState::Running,
        listed(&[("a", true), ("c", false), ("init", false)])
      )
    );
  }

  /// A Swarm service is known by its name alone, and service `b_c`
  /// of Stack `app` is named like service `c` of Stack `app_b`: a
  /// service the files of a deployed Stack declare doesn't take one.
  /// Only a Stack Komodo never deployed is found by those names.
  #[tokio::test]
  async fn swarm_stack_takes_no_service_for_a_declared_one() {
    let swarm_services =
      [swarm_service("app_a"), swarm_service("app_b_c")];
    assert_eq!(
      on_swarm(
        stack("swarm-claim", &["a"], &["a", "b_c"]),
        &[],
        &swarm_services
      )
      .await,
      (StackState::Running, listed(&[("a", true), ("b_c", false)]))
    );
    let mut never = stack("swarm-never", &[], &["a", "b_c"]);
    never.info.deployed_services = None;
    never.info.deployed_project_name = None;
    assert_eq!(
      on_swarm(never, &[], &swarm_services).await,
      (StackState::Running, listed(&[("a", true), ("b_c", true)]))
    );
  }
}
