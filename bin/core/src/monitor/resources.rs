use komodo_client::entities::{
  ImageDigest,
  deployment::{Deployment, DeploymentState},
  docker::{
    container::ContainerListItem, image::ImageListItem,
    service::SwarmServiceListItem, stack::SwarmStackListItem,
  },
  stack::{
    ComposeResolutionState, Stack, StackService, StackServiceNames,
    StackServiceState, StackState,
  },
  swarm::SwarmState,
};

use crate::{
  monitor::helpers::{insert_deployment_status, insert_stack_status},
  stack::{
    project_of_another_stack,
    services::{CurrentService, current_stack_services},
    state::{
      StackStates, get_stack_state_from_service_containers,
      get_stack_state_from_swarm_services, service_container_matches,
    },
  },
  state::{CachedDeploymentStatus, CachedStackStatus},
};

/// What tells whether a container (or a Swarm service) named like a
/// service of a Stack is of that Stack.
struct OwnProject {
  /// The compose project (Swarm stack) of the Stack.
  project_name: String,
  /// Whether Komodo deployed the Stack before.
  deployed_before: bool,
  /// Whether the project is one Komodo deployed for another Stack
  /// on the same Server (Swarm), while it never deployed this one.
  of_another_stack: bool,
}

impl OwnProject {
  /// `host_stacks`: the Stacks on the Server (Swarm) of `stack`.
  fn of(stack: &Stack, host_stacks: &[Stack]) -> OwnProject {
    let project_name = stack.project_name(false);
    OwnProject {
      deployed_before: stack.info.deployed_project_name.is_some(),
      of_another_stack: project_of_another_stack(
        stack,
        &project_name,
        host_stacks,
      ),
      project_name,
    }
  }

  /// Whether a container (Swarm service) named like a service the
  /// files of the Stack declare is taken for it. `project`: the
  /// compose project (Swarm stack) Periphery tells it is of, empty
  /// for none, or None when it doesn't tell (before v2.4).
  ///
  /// It has to be of the project of the Stack. Which a Stack Komodo
  /// never deployed can't share with one it did deploy: its project
  /// is whatever its config names, and naming the project of another
  /// Stack doesn't make the containers of that one its own.
  ///
  /// When Periphery doesn't tell, the name is all there is. That is
  /// taken, as it always was, for a Stack Komodo never deployed (one
  /// deployed without it is only found by the names its files
  /// declare), and not for one it did: what it brought up for that
  /// one is recorded.
  fn declared_is_own(&self, project: Option<&str>) -> bool {
    if self.of_another_stack {
      return false;
    }
    match project {
      Some(project) => project == self.project_name,
      None => !self.deployed_before,
    }
  }

  /// Whether a container (Swarm service) named like a service a
  /// deploy recorded is taken for it. `project` as for
  /// [OwnProject::declared_is_own].
  ///
  /// Komodo brought up the containers of the record in the project
  /// of the Stack, so one Periphery tells is of another project is
  /// another's, whatever its name: a container `postgres-2` of
  /// another Stack next to a recorded `postgres`, or the Swarm
  /// service `app_b_c` of Stack `app_b`, named like the recorded
  /// service `b_c` of Stack `app` once that one was removed. When
  /// Periphery doesn't tell (before v2.4), the name is all there is
  /// ([service_container_matches]).
  fn recorded_is_own(&self, project: Option<&str>) -> bool {
    project.is_none_or(|project| project == self.project_name)
  }

  /// [OwnProject::declared_is_own] for a service taken as the latest
  /// files declare it, else [OwnProject::recorded_is_own].
  fn is_own(&self, declared: bool, project: Option<&str>) -> bool {
    if declared {
      self.declared_is_own(project)
    } else {
      self.recorded_is_own(project)
    }
  }
}

pub async fn update_swarm_stack_cache(
  stacks: Vec<Stack>,
  swarm_stacks: &[SwarmStackListItem],
  swarm_services: &[SwarmServiceListItem],
) {
  let owns = stacks
    .iter()
    .map(|stack| OwnProject::of(stack, &stacks))
    .collect::<Vec<_>>();
  for (stack, own) in stacks.into_iter().zip(owns) {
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
    // The name alone doesn't tell which Stack a Swarm service is of:
    // service `b_c` of Stack `a` is named like service `c` of Stack
    // `a_b`. As for the containers of a Stack on a Server
    // ([update_server_stack_cache]), one is taken only when it is of
    // the Swarm stack of this Stack, as Periphery tells
    // ([OwnProject::is_own]).
    let is_swarm_service =
      |names: &StackServiceNames,
       declared: bool,
       swarm_service: &SwarmServiceListItem| {
        is_service(swarm_service, &names.service_name)
          && own.is_own(declared, swarm_service.stack.as_deref())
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
           names,
           declared,
           counts,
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
            not_deployed: !counts,
          }
        },
      )
      .collect::<Vec<_>>();

    services_with_swarm_services
      .sort_by(|a, b| a.service.cmp(&b.service));

    let StackStates {
      state: current_state,
      lifecycle_state,
    } = if own.of_another_stack {
      // The Swarm stack by that name is the one of another Stack:
      // its state isn't the state of this one.
      StackStates {
        state: StackState::Down,
        lifecycle_state: StackState::Down,
      }
    } else if stack.config.ignore_services.is_empty() {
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
  let owns = stacks
    .iter()
    .map(|stack| OwnProject::of(stack, &stacks))
    .collect::<Vec<_>>();
  for (stack, own) in stacks.into_iter().zip(owns) {
    // A container is taken for a service by its name
    // ([service_container_matches]), and only when it is of the
    // compose project of the Stack ([OwnProject::is_own]). A name
    // doesn't make a container one of the Stack: anyone editing the
    // files can declare a service named like the container of
    // another Stack, and a container of another can be named like
    // one a deploy recorded. Listed for this Stack, its users would
    // reach it with the Stack's terminal and inspect.
    let is_container =
      |names: &StackServiceNames,
       declared: bool,
       container: &ContainerListItem| {
        service_container_matches(names, &container.name)
          && own
            .is_own(declared, container.compose_project.as_deref())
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
           names,
           declared,
           counts,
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
            not_deployed: !counts,
          }
        },
      )
      .collect::<Vec<_>>();

    let StackStates {
      state: mut current_state,
      mut lifecycle_state,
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
    if stack.info.deployed_services.is_none()
      && matches!(
        stack.info.resolution,
        Some(ComposeResolutionState::Failed { .. })
      )
    {
      current_state = StackState::Unknown;
      lifecycle_state = StackState::Unknown;
    }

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
mod compose_include_tests {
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

  /// A container of the compose project `project`: empty for one
  /// compose didn't create, None when Periphery doesn't tell.
  fn container(
    project: Option<&str>,
    name: &str,
    state: ContainerStateStatusEnum,
  ) -> ContainerListItem {
    ContainerListItem {
      name: name.to_string(),
      state,
      compose_project: project.map(str::to_string),
      ..Default::default()
    }
  }

  /// A running container of the project of the Stack, `app`.
  fn running(name: &str) -> ContainerListItem {
    running_of(Some("app"), name)
  }

  fn running_of(
    project: Option<&str>,
    name: &str,
  ) -> ContainerListItem {
    container(project, name, ContainerStateStatusEnum::Running)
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

  /// The cached state of the Stack, and the container taken for each
  /// of its services.
  async fn taken_on_server(
    stack: Stack,
    containers: &[ContainerListItem],
  ) -> (StackState, Vec<(String, Option<String>)>) {
    let id = stack.id.clone();
    update_server_stack_cache(vec![stack], containers, &[]).await;
    let status = stack_status_cache().get(&id).await;
    let status = status.expect("no status cached for the Stack");
    let services = status
      .curr
      .services
      .iter()
      .map(|service| {
        (
          service.service.clone(),
          service.container.as_ref().map(|c| c.name.clone()),
        )
      })
      .collect();
    (status.curr.state, services)
  }

  fn taken(
    services: &[(&str, Option<&str>)],
  ) -> Vec<(String, Option<String>)> {
    services
      .iter()
      .map(|(service, container)| {
        (service.to_string(), container.map(str::to_string))
      })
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
    let containers = [
      running_of(Some("other"), "other-a-1"),
      running_of(Some("app-ab"), "app-ab-1"),
    ];
    assert_eq!(
      on_server(stack, &containers).await,
      (StackState::Down, listed(&[("a", false), ("c", false)]))
    );
  }

  /// A service no deploy recorded is listed with its container when
  /// it has one, but doesn't count for the state of the Stack. Not
  /// `job`, a service of an inactive profile which something else
  /// runs from time to time, and which has exited: the Stack stays
  /// running, as when such services weren't listed. And it stays
  /// down when `job` is all there is of it on the host.
  #[tokio::test]
  async fn service_no_deploy_recorded_doesnt_count() {
    let latest = ["a", "job", "e"];
    let exited = ContainerStateStatusEnum::Exited;
    let job = container(Some("app"), "app-job-1", exited);
    let containers = [running("app-a-1"), job.clone()];
    assert_eq!(
      on_server(stack("unrecorded", &["a"], &latest), &containers)
        .await,
      (
        StackState::Running,
        listed(&[("a", true), ("e", false), ("job", true)])
      )
    );
    assert_eq!(
      on_server(stack("unrecorded-down", &["a"], &latest), &[job])
        .await,
      (
        StackState::Down,
        listed(&[("a", false), ("e", false), ("job", true)])
      )
    );
  }

  /// The services which don't count for the state are marked as not
  /// deployed, for the update check and auto update to leave them be
  /// (`service_update_available`): the ones only the latest files
  /// declare, on the host or not. Every service of a Stack Komodo
  /// never deployed counts, and none is marked.
  #[tokio::test]
  async fn services_no_deploy_brought_up_are_marked_not_deployed() {
    let not_deployed = |id: &str| {
      let id = id.to_string();
      async move {
        let status = stack_status_cache().get(&id).await;
        let status = status.expect("no status cached for the Stack");
        status
          .curr
          .services
          .iter()
          .map(|service| {
            (service.service.clone(), service.not_deployed)
          })
          .collect::<Vec<_>>()
      }
    };
    let marked = |services: &[(&str, bool)]| {
      services
        .iter()
        .map(|(service, marked)| (service.to_string(), *marked))
        .collect::<Vec<_>>()
    };
    let exited = ContainerStateStatusEnum::Exited;
    let containers = [
      running("app-a-1"),
      container(Some("app"), "app-job-1", exited),
    ];
    let deployed = stack("marked", &["a"], &["a", "job", "e"]);
    let id = deployed.id.clone();
    update_server_stack_cache(vec![deployed], &containers, &[]).await;
    assert_eq!(
      not_deployed(&id).await,
      marked(&[("a", false), ("e", true), ("job", true)])
    );
    // Taken down: the recorded ones still count.
    let down = stack("marked-down", &["a"], &["a", "c"]);
    let id = down.id.clone();
    update_server_stack_cache(vec![down], &[], &[]).await;
    assert_eq!(
      not_deployed(&id).await,
      marked(&[("a", false), ("c", true)])
    );
    // Never deployed (eg. imported).
    let mut never = stack("marked-never", &[], &["a", "b"]);
    never.info.deployed_services = None;
    never.info.deployed_project_name = None;
    let id = never.id.clone();
    update_server_stack_cache(vec![never], &containers, &[]).await;
    assert_eq!(
      not_deployed(&id).await,
      marked(&[("a", false), ("b", false)])
    );
  }

  /// Declaring a service by the name of a container doesn't make it
  /// one of the Stack: a container is only taken for a service the
  /// files declare (`proxy`, which no deploy recorded) when it is of
  /// the compose project of the Stack. Not one of another project,
  /// nor one compose didn't create: listed for it, the inspect and
  /// terminal of the Stack would reach it.
  #[tokio::test]
  async fn declared_service_only_takes_a_container_of_its_project() {
    let declares_proxy = |id: &str| {
      let mut stack = stack(id, &["a"], &["a"]);
      stack.info.latest_services.push(StackServiceNames {
        service_name: String::from("proxy"),
        container_name: String::from("traefik"),
        ..Default::default()
      });
      stack
    };
    for (id, project, taken) in [
      ("claim-other", Some("infra"), false),
      ("claim-none", Some(""), false),
      ("claim-own", Some("app"), true),
      // A Periphery before v2.4 doesn't tell: what Komodo brought
      // up for a Stack it deployed is recorded.
      ("claim-untold", None, false),
    ] {
      let containers =
        [running("app-a-1"), running_of(project, "traefik")];
      assert_eq!(
        on_server(declares_proxy(id), &containers).await,
        (
          StackState::Running,
          listed(&[("a", true), ("proxy", taken)])
        ),
        "{id}"
      );
    }
  }

  /// The same for a Stack Komodo deployed which is left without
  /// deployed services (each was destroyed, and forgotten), read
  /// from its files: only the containers of its project are its own.
  #[tokio::test]
  async fn stack_without_record_only_takes_containers_of_its_project()
  {
    let forgotten = |id: &str| {
      let mut stack = stack(id, &[], &["a"]);
      stack.info.deployed_services = None;
      stack
    };
    for (id, project, state) in [
      ("forgotten-other", Some("other"), StackState::Down),
      ("forgotten-own", Some("app"), StackState::Running),
      ("forgotten-untold", None, StackState::Down),
    ] {
      let containers = [running_of(project, "app-a-1")];
      assert_eq!(
        on_server(forgotten(id), &containers).await,
        (state, listed(&[("a", state == StackState::Running)])),
        "{id}"
      );
    }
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

  /// A Stack Komodo never deployed (eg. one deployed before it was
  /// added to Komodo) is found by the names its files declare, among
  /// the containers of its project. Or among all of them when
  /// Periphery doesn't tell the project (before v2.4), as it always
  /// was.
  #[tokio::test]
  async fn stack_never_deployed_is_found_in_its_project() {
    let never = |id: &str| {
      let mut stack = stack(id, &[], &["a", "b"]);
      stack.info.deployed_services = None;
      stack.info.deployed_project_name = None;
      stack
    };
    for (id, project, found) in [
      ("never-own", Some("app"), true),
      ("never-other", Some("other"), false),
      ("never-none", Some(""), false),
      ("never-untold", None, true),
    ] {
      let containers = [running_of(project, "app-a-1")];
      let state = if found {
        StackState::Unhealthy
      } else {
        StackState::Down
      };
      assert_eq!(
        on_server(never(id), &containers).await,
        (state, listed(&[("a", found), ("b", false)])),
        "{id}"
      );
    }
  }

  /// Naming the project of another Stack doesn't make its containers
  /// those of a Stack Komodo never deployed: the project is the one
  /// Komodo deployed for the other.
  #[tokio::test]
  async fn stack_never_deployed_cant_take_the_project_of_another() {
    let owner = stack("project-owner", &["a"], &["a"]);
    let mut claimer = stack("project-claimer", &[], &["a"]);
    claimer.name = String::from("claimer");
    claimer.config.project_name = String::from("app");
    claimer.info.deployed_services = None;
    claimer.info.deployed_project_name = None;
    let (owner_id, claimer_id) =
      (owner.id.clone(), claimer.id.clone());
    for containers in
      [[running("app-a-1")], [running_of(None, "app-a-1")]]
    {
      update_server_stack_cache(
        vec![claimer.clone(), owner.clone()],
        &containers,
        &[],
      )
      .await;
      assert_eq!(
        cached(&owner_id).await,
        (StackState::Running, listed(&[("a", true)]))
      );
      assert_eq!(
        cached(&claimer_id).await,
        (StackState::Down, listed(&[("a", false)]))
      );
    }
  }

  /// A service a deploy recorded takes a container only of the
  /// project of the Stack, as Periphery tells. One with a
  /// `container_name` takes only the container of that exact name,
  /// also when Periphery doesn't tell the project (before v2.4):
  /// `postgres16` next to it is another container, eg. of another
  /// Stack, which the Stack's terminal and inspect must not reach.
  #[tokio::test]
  async fn recorded_service_only_takes_its_own_containers() {
    // Deployed as `a`, and `db` with `container_name: postgres`.
    let with_db = |id: &str| {
      let mut stack = stack(id, &["a"], &["a"]);
      let db = StackServiceNames {
        service_name: String::from("db"),
        container_name: String::from("postgres"),
        ..Default::default()
      };
      if let Some(deployed) = stack.info.deployed_services.as_mut() {
        deployed.push(db.clone());
      }
      stack.info.latest_services.push(db);
      stack
    };
    let exited = ContainerStateStatusEnum::Exited;
    for (id, own, other) in [
      ("recorded-told", Some("app"), Some("other")),
      ("recorded-untold", None, None),
    ] {
      // Its own `postgres` stopped: the other `postgres16` runs, and
      // Periphery lists running containers first.
      let containers = [
        running_of(own, "app-a-1"),
        running_of(other, "postgres16"),
        container(own, "postgres", exited),
      ];
      assert_eq!(
        taken_on_server(
          with_db(&format!("{id}-stopped")),
          &containers
        )
        .await,
        (
          StackState::Unhealthy,
          taken(&[("a", Some("app-a-1")), ("db", Some("postgres"))])
        ),
        "{id}"
      );
      // The other one stopped doesn't make the Stack unhealthy.
      let containers = [
        running_of(own, "app-a-1"),
        running_of(own, "postgres"),
        container(other, "postgres16", exited),
      ];
      assert_eq!(
        taken_on_server(
          with_db(&format!("{id}-running")),
          &containers
        )
        .await,
        (
          StackState::Running,
          taken(&[("a", Some("app-a-1")), ("db", Some("postgres"))])
        ),
        "{id}"
      );
    }
    // The replicas of a service compose names itself are taken. One
    // named like them which Periphery tells is of another project is
    // not.
    let containers = [
      container(Some("other"), "app-a-0", exited),
      running("app-a-1"),
      running("app-a-2"),
    ];
    assert_eq!(
      taken_on_server(
        stack("recorded-replicas", &["a"], &["a"]),
        &containers
      )
      .await,
      (StackState::Running, taken(&[("a", Some("app-a-1"))]))
    );
  }

  /// A service of the Swarm stack `app`.
  fn swarm_service(name: &str) -> SwarmServiceListItem {
    swarm_service_of(Some("app"), name)
  }

  /// A service of the Swarm stack `stack`: empty for one which is
  /// of none, None when Periphery doesn't tell.
  fn swarm_service_of(
    stack: Option<&str>,
    name: &str,
  ) -> SwarmServiceListItem {
    SwarmServiceListItem {
      name: Some(name.to_string()),
      stack: stack.map(str::to_string),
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

  /// A Stack Komodo never deployed which names the Swarm stack of
  /// another Stack takes neither its services nor its state.
  #[tokio::test]
  async fn swarm_stack_never_deployed_cant_take_the_stack_of_another()
  {
    let swarm = |mut stack: Stack| {
      stack.config.swarm_id = String::from("swarm");
      stack
    };
    let owner = swarm(stack("swarm-owner", &["a"], &["a"]));
    let mut claimer = swarm(stack("swarm-claimer", &[], &["a"]));
    claimer.name = String::from("claimer");
    claimer.config.project_name = String::from("app");
    claimer.info.deployed_services = None;
    claimer.info.deployed_project_name = None;
    let (owner_id, claimer_id) =
      (owner.id.clone(), claimer.id.clone());
    let swarm_stacks = [SwarmStackListItem {
      name: Some(String::from("app")),
      state: Some(SwarmState::Healthy),
      ..Default::default()
    }];
    for swarm_services in
      [[swarm_service("app_a")], [swarm_service_of(None, "app_a")]]
    {
      update_swarm_stack_cache(
        vec![claimer.clone(), owner.clone()],
        &swarm_stacks,
        &swarm_services,
      )
      .await;
      assert_eq!(
        cached(&owner_id).await,
        (StackState::Running, listed(&[("a", true)]))
      );
      assert_eq!(
        cached(&claimer_id).await,
        (StackState::Down, listed(&[("a", false)]))
      );
    }
  }

  /// The name of a Swarm service doesn't tell the Stack it is of:
  /// service `b_c` of Stack `app` is named like service `c` of Stack
  /// `app_b`. One is only taken for a service the files declare when
  /// it is of the Swarm stack of the Stack.
  #[tokio::test]
  async fn swarm_stack_only_takes_a_declared_service_of_its_own() {
    let declares = |id: &str| stack(id, &["a"], &["a", "b_c"]);
    for (id, of, taken) in [
      ("swarm-claim-other", Some("app_b"), false),
      ("swarm-claim-own", Some("app"), true),
      // A Periphery before v2.4 doesn't tell: what Komodo brought
      // up for a Stack it deployed is recorded.
      ("swarm-claim-untold", None, false),
    ] {
      let swarm_services =
        [swarm_service("app_a"), swarm_service_of(of, "app_b_c")];
      assert_eq!(
        on_swarm(declares(id), &[], &swarm_services).await,
        (StackState::Running, listed(&[("a", true), ("b_c", taken)])),
        "{id}"
      );
    }
    // A Stack Komodo never deployed: found by the names its files
    // declare in its Swarm stack, or by the names alone when
    // Periphery doesn't tell, as it always was.
    let never = |id: &str| {
      let mut stack = stack(id, &[], &["a", "b_c"]);
      stack.info.deployed_services = None;
      stack.info.deployed_project_name = None;
      stack
    };
    for (id, of, taken) in [
      ("swarm-never-other", Some("app_b"), false),
      ("swarm-never-untold", None, true),
    ] {
      let swarm_services =
        [swarm_service("app_a"), swarm_service_of(of, "app_b_c")];
      assert_eq!(
        on_swarm(never(id), &[], &swarm_services).await,
        (StackState::Running, listed(&[("a", true), ("b_c", taken)])),
        "{id}"
      );
    }
  }

  /// The same for a service a deploy recorded: `b_c` of Stack `app`,
  /// removed since, is named like service `c` of Stack `app_b`,
  /// which isn't taken for it when Periphery tells its Swarm stack.
  /// By the name alone when Periphery doesn't tell (before v2.4).
  #[tokio::test]
  async fn swarm_stack_only_takes_a_recorded_service_of_its_own() {
    for (id, of, taken) in [
      ("swarm-recorded-other", Some("app_b"), false),
      ("swarm-recorded-own", Some("app"), true),
      ("swarm-recorded-untold", None, true),
    ] {
      let swarm_services =
        [swarm_service("app_a"), swarm_service_of(of, "app_b_c")];
      let recorded = stack(id, &["a", "b_c"], &["a", "b_c"]);
      assert_eq!(
        on_swarm(recorded, &[], &swarm_services).await,
        (StackState::Running, listed(&[("a", true), ("b_c", taken)])),
        "{id}"
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::state::stack_status_cache;
  use komodo_client::entities::{
    docker::container::ContainerStateStatusEnum,
    stack::resolution::{
      ComposeResolutionError, ComposeResolutionErrorKind,
      ComposeResolutionStage, ComposeResolutionState,
    },
  };

  #[tokio::test]
  async fn compose_include_failure_keeps_unknown_stack_state() {
    let mut stack = Stack::default();
    stack.id = "compose-include-monitor-failed".into();
    stack.info.resolution = Some(ComposeResolutionState::Failed {
      source_identity: None,
      error: ComposeResolutionError::new(
        ComposeResolutionErrorKind::UnsupportedCapability,
        ComposeResolutionStage::Config,
      ),
    });
    let container = ContainerListItem {
      name: "test-app-1".into(),
      state: ContainerStateStatusEnum::Running,
      ..Default::default()
    };

    update_server_stack_cache(
      vec![stack.clone()],
      std::slice::from_ref(&container),
      &[],
    )
    .await;
    assert_eq!(
      stack_status_cache()
        .get(&stack.id)
        .await
        .unwrap()
        .curr
        .state,
      StackState::Unknown
    );

    stack.info.deployed_services = Some(vec![StackServiceNames {
      service_name: "app".into(),
      container_name: "test-app".into(),
      image: "synthetic/app".into(),
      image_digest: None,
    }]);
    update_server_stack_cache(vec![stack.clone()], &[container], &[])
      .await;
    assert_eq!(
      stack_status_cache()
        .get(&stack.id)
        .await
        .unwrap()
        .curr
        .state,
      StackState::Running
    );

    stack.info.resolution = None;
    stack.info.deployed_services = None;
    update_server_stack_cache(vec![stack.clone()], &[], &[]).await;
    assert_eq!(
      stack_status_cache()
        .get(&stack.id)
        .await
        .unwrap()
        .curr
        .state,
      StackState::Down
    );
    stack_status_cache().remove(&stack.id).await;
  }
}
