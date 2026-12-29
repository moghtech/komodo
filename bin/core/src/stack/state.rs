//! A Stack's state, derived from its containers (compose) or its
//! Swarm services: what the monitor stores for each Stack on every
//! tick, and the lifecycle state a redeploy / auto update decides on.

use komodo_client::entities::{
  docker::container::{ContainerListItem, ContainerStateStatusEnum},
  stack::{StackService, StackServiceNames, StackState},
  swarm::SwarmState,
};

/// The states of a Stack, derived from its containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StackStates {
  /// The state considering healthcheck results.
  /// A running container whose healthcheck reports `unhealthy`
  /// makes the stack `Unhealthy`.
  pub state: StackState,
  /// The state derived from the container lifecycle states only,
  /// ignoring healthcheck results. Used to decide whether
  /// a redeploy / update would change anything.
  pub lifecycle_state: StackState,
}

impl StackStates {
  fn both(state: StackState) -> Self {
    Self {
      state,
      lifecycle_state: state,
    }
  }
}

/// Whether the container named `name` belongs to the compose service
/// whose containers are named `container_name`: compose names them
/// `{container_name}` or `{container_name}-{n}` (older compose
/// versions `{container_name}{n}`). The same as matching
/// `^{container_name}-?[0-9]*$`, without building a regex: the server
/// monitor matches every service against every container of its
/// Server, on every tick.
pub fn compose_container_matches(
  container_name: &str,
  name: &str,
) -> bool {
  let Some(rest) = name.strip_prefix(container_name) else {
    return false;
  };
  let rest = rest.strip_prefix('-').unwrap_or(rest);
  rest.bytes().all(|b| b.is_ascii_digit())
}

/// Whether the container named `name` is one of the containers of
/// the compose `service`, by its name. A service compose names
/// itself (`{project}-{service}`) has its containers named so with
/// the replica number ([compose_container_matches]). A service with
/// a `container_name` has the one container of exactly that name:
/// compose doesn't scale such a service, so a container named like
/// it with a number (`postgres16` next to `postgres`) is another
/// one, eg. of another Stack or Deployment, which the Stack's
/// terminal and inspect must not reach.
pub fn service_container_matches(
  service: &StackServiceNames,
  name: &str,
) -> bool {
  if named_by_compose(service) {
    compose_container_matches(&service.container_name, name)
  } else {
    service.container_name == name
  }
}

/// Whether the containers of `service` are named as compose names
/// them without a `container_name`: `{project}-{service}`, which is
/// how Core and Periphery list such a service. Told by the name
/// alone: a record made before the project was renamed has the old
/// project as its prefix.
fn named_by_compose(service: &StackServiceNames) -> bool {
  service
    .container_name
    .strip_suffix(&service.service_name)
    .is_some_and(|project| {
      project.len() > 1 && project.ends_with('-')
    })
}

/// The states of a Stack, from the containers of each of the
/// services which count for it (not the ones it ignores, nor the
/// ones never deployed, see `current_stack_services`). The monitor
/// passes the containers it takes for each
/// ([service_container_matches]), of all those on the Server.
pub fn get_stack_state_from_service_containers<'a, C>(
  services: impl IntoIterator<Item = C>,
) -> StackStates
where
  C: IntoIterator<Item = &'a ContainerListItem>,
{
  // Collect the containers matching each service. A service can have
  // multiple containers (replicas), so they can't just be counted.
  let mut matched_containers = Vec::<&ContainerListItem>::new();
  // A service with no containers isn't deployed.
  let mut any_missing = false;
  for containers in services {
    let before = matched_containers.len();
    matched_containers.extend(containers);
    if matched_containers.len() == before {
      any_missing = true;
    }
  }
  if matched_containers.is_empty() {
    return StackStates::both(StackState::Down);
  }
  if any_missing {
    // Some, but not all, of the services are deployed.
    return StackStates::both(StackState::Unhealthy);
  }
  let lifecycle_state = stack_lifecycle_state(&matched_containers);
  let state = if lifecycle_state == StackState::Running
    && matched_containers
      .iter()
      .any(|container| container.is_unhealthy())
  {
    StackState::Unhealthy
  } else {
    lifecycle_state
  };
  StackStates {
    state,
    lifecycle_state,
  }
}

/// The stack state from the container lifecycle states only.
fn stack_lifecycle_state(
  containers: &[&ContainerListItem],
) -> StackState {
  let all = |state: ContainerStateStatusEnum| {
    containers.iter().all(|container| container.state == state)
  };
  if all(ContainerStateStatusEnum::Running) {
    StackState::Running
  } else if all(ContainerStateStatusEnum::Paused) {
    StackState::Paused
  } else if all(ContainerStateStatusEnum::Exited) {
    StackState::Stopped
  } else if all(ContainerStateStatusEnum::Restarting) {
    StackState::Restarting
  } else if all(ContainerStateStatusEnum::Dead) {
    StackState::Dead
  } else if all(ContainerStateStatusEnum::Removing) {
    StackState::Removing
  } else {
    // Mix of states
    StackState::Unhealthy
  }
}

/// Pass the Stack services with their matched Swarm services attached.
/// Services in `ignore_services` are excluded.
///
/// Mirrors Periphery's `state_from_services`, which computes the state of every
/// service in the Stack's Swarm namespace, and so can't account for
/// `ignore_services` (Core side config).
pub fn get_stack_state_from_swarm_services(
  ignore_services: &[String],
  services: &[StackService],
) -> StackStates {
  let mut state = None::<SwarmState>;
  // A declared service with no Swarm service isn't deployed.
  let mut any_missing = false;
  let mut unhealthy = false;
  for service in services
    .iter()
    .filter(|service| !ignore_services.contains(&service.service))
  {
    let Some(swarm_service) = &service.swarm_service else {
      any_missing = true;
      continue;
    };
    if matches!(swarm_service.state, SwarmState::Unhealthy) {
      unhealthy = true;
    }
    match state {
      None => state = Some(swarm_service.state),
      // Mix of states
      Some(state) if state != swarm_service.state => unhealthy = true,
      _ => {}
    }
  }
  // None of the services are deployed, ie down.
  let Some(swarm_state) = state else {
    return StackStates::both(StackState::Down);
  };
  if any_missing {
    // Some, but not all, of the services are deployed.
    // A redeploy would fix it, so the lifecycle state is Unhealthy too.
    return StackStates::both(StackState::Unhealthy);
  }
  let state = if unhealthy {
    StackState::Unhealthy
  } else {
    match swarm_state {
      SwarmState::Healthy => StackState::Running,
      SwarmState::Unhealthy => StackState::Unhealthy,
      // The services exist, but want no tasks (eg. scaled to 0, or jobs
      // which completed). Still deployed, so not Down.
      SwarmState::Down => StackState::Stopped,
      SwarmState::Unknown => StackState::Unknown,
    }
  };
  StackStates {
    state,
    // Unhealthy (tasks not matching desired state) is the Swarm
    // equivalent of a failing healthcheck, so the lifecycle state is Running.
    lifecycle_state: match state {
      StackState::Unhealthy => StackState::Running,
      state => state,
    },
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::docker::{
    container::HealthStatusEnum, service::SwarmServiceListItem,
  };

  use super::*;

  fn service(name: &str) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("stack-{name}"),
      ..Default::default()
    }
  }

  fn container(
    name: &str,
    state: ContainerStateStatusEnum,
    health: HealthStatusEnum,
  ) -> ContainerListItem {
    ContainerListItem {
      name: name.to_string(),
      state,
      health,
      ..Default::default()
    }
  }

  /// The states of a Stack of `services`, without the ones in
  /// `ignore_services`, given all the `containers` on its Server.
  fn states(
    ignore_services: &[String],
    services: &[StackServiceNames],
    containers: &[ContainerListItem],
  ) -> (StackState, StackState) {
    let StackStates {
      state,
      lifecycle_state,
    } = get_stack_state_from_service_containers(
      services
        .iter()
        .filter(|service| {
          !ignore_services.contains(&service.service_name)
        })
        .map(|StackServiceNames { container_name, .. }| {
          containers.iter().filter(move |container| {
            compose_container_matches(container_name, &container.name)
          })
        }),
    );
    (state, lifecycle_state)
  }

  /// How containers were matched to compose services before
  /// [compose_container_matches]: by this regex.
  fn compose_container_match_regex(
    container_name: &str,
  ) -> regex::Regex {
    // Container names can contain regex special characters, like '.'
    regex::Regex::new(&format!(
      "^{}-?[0-9]*$",
      regex::escape(container_name)
    ))
    .unwrap()
  }

  #[test]
  fn compose_container_names_match_like_the_regex() {
    for container_name in ["stack-web", "a.b", "x+y", "db"] {
      let regex = compose_container_match_regex(container_name);
      for suffix in [
        "", "-1", "1", "-12", "-", "--1", "-1a", "x", "-x", ".1",
        "_1", "-١",
      ] {
        let name = format!("{container_name}{suffix}");
        assert_eq!(
          compose_container_matches(container_name, &name),
          regex.is_match(&name),
          "{name}"
        );
      }
      // Other prefixes, eg. the '.' a regex would take as any char.
      for name in ["axb", "other-1", "", "stack"] {
        assert_eq!(
          compose_container_matches(container_name, name),
          regex.is_match(name),
          "{container_name} {name}"
        );
      }
    }
  }

  #[test]
  fn all_running_healthy_is_running() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      // No healthcheck configured
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn running_unhealthy_container_is_unhealthy_but_lifecycle_running()
  {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Unhealthy,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_ignored_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [service("web"), service("init")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-init-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Unhealthy,
      ),
    ];
    assert_eq!(
      states(&ignore_services, &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  /// Existing behavior: ignored services' container state is also excluded.
  #[test]
  fn exited_ignored_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [service("web"), service("init")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-init-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&ignore_services, &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn starting_health_is_running() {
    let services = [service("web")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Starting,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn empty_health_from_older_periphery_is_running() {
    let services = [service("web")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Empty,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn missing_service_container_is_unhealthy() {
    let services = [service("web"), service("db")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Healthy,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn mixed_states_is_unhealthy_in_both() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn all_exited_is_stopped() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Stopped, StackState::Stopped)
    );
  }

  /// The service container counts can't just be compared,
  /// a scaled service has multiple containers.
  #[test]
  fn scaled_service_doesnt_mask_a_missing_service() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-web-2",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn all_scaled_service_containers_running_is_running() {
    let services = [service("web")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-web-2",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  /// Container names can contain regex special characters.
  #[test]
  fn container_name_special_characters_dont_match_other_containers() {
    let services = [StackServiceNames {
      service_name: String::from("web"),
      container_name: String::from("my.app"),
      ..Default::default()
    }];
    let containers = [container(
      "myXapp-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Healthy,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Down, StackState::Down)
    );
  }

  /// A service compose names itself takes its replicas. One with a
  /// `container_name` takes only the container of that name: one
  /// named like it with a number is another container.
  #[test]
  fn container_name_is_matched_exactly() {
    let named = |service: &str, container: &str| StackServiceNames {
      service_name: service.to_string(),
      container_name: container.to_string(),
      ..Default::default()
    };
    let matches = |service: &StackServiceNames, names: &[&str]| {
      names
        .iter()
        .filter(|name| service_container_matches(service, name))
        .map(|name| name.to_string())
        .collect::<Vec<_>>()
    };
    let names = [
      "app-web",
      "app-web-1",
      "app-web-2",
      "app-web12",
      "app-web-x",
      "postgres",
      "postgres16",
      "postgres-2",
    ];
    assert_eq!(
      matches(&named("web", "app-web"), &names),
      ["app-web", "app-web-1", "app-web-2", "app-web12"]
    );
    assert_eq!(
      matches(&named("db", "postgres"), &names),
      ["postgres"]
    );
    // A replica recorded as a service by a Periphery before v2.4.
    assert_eq!(
      matches(&named("web-1", "app-web-1"), &names),
      ["app-web-1"]
    );
    // Neither a bare service name nor a prefix without the project
    // is a name compose gives.
    assert_eq!(
      matches(&named("web", "web"), &["web", "web-1"]),
      ["web"]
    );
    assert_eq!(
      matches(&named("web", "-web"), &["-web", "-web-1"]),
      ["-web"]
    );
  }

  #[test]
  fn no_containers_is_down() {
    let services = [service("web")];
    assert_eq!(
      states(&[], &services, &[]),
      (StackState::Down, StackState::Down)
    );
  }

  fn swarm_service(name: &str, state: SwarmState) -> StackService {
    StackService {
      service: name.to_string(),
      swarm_service: Some(SwarmServiceListItem {
        name: Some(format!("stack_{name}")),
        state,
        ..Default::default()
      }),
      ..Default::default()
    }
  }

  /// A declared service which isn't deployed to the Swarm.
  fn missing_swarm_service(name: &str) -> StackService {
    StackService {
      service: name.to_string(),
      swarm_service: None,
      ..Default::default()
    }
  }

  fn swarm_states(
    ignore_services: &[String],
    services: &[StackService],
  ) -> (StackState, StackState) {
    let StackStates {
      state,
      lifecycle_state,
    } =
      get_stack_state_from_swarm_services(ignore_services, services);
    (state, lifecycle_state)
  }

  #[test]
  fn all_swarm_services_healthy_is_running() {
    let services = [
      swarm_service("web", SwarmState::Healthy),
      swarm_service("db", SwarmState::Healthy),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_swarm_service_is_unhealthy_but_lifecycle_running() {
    let services = [
      swarm_service("web", SwarmState::Unhealthy),
      swarm_service("db", SwarmState::Healthy),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Unhealthy, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_ignored_swarm_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Healthy),
      swarm_service("init", SwarmState::Unhealthy),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Running, StackState::Running)
    );
  }

  /// An init service which ran to completion is removed from the Swarm.
  #[test]
  fn missing_ignored_swarm_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Healthy),
      missing_swarm_service("init"),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Running, StackState::Running)
    );
  }

  /// A redeploy would fix it, so the lifecycle state is Unhealthy too.
  #[test]
  fn missing_swarm_service_is_unhealthy() {
    let services = [
      swarm_service("web", SwarmState::Healthy),
      missing_swarm_service("db"),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn no_swarm_services_is_down() {
    let services = [missing_swarm_service("web")];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Down, StackState::Down)
    );
    assert_eq!(
      swarm_states(&[], &[]),
      (StackState::Down, StackState::Down)
    );
  }

  /// All the non-ignored services exist, but want no tasks (eg. scaled
  /// to 0). The Stack is still deployed, so it's Stopped, not Down.
  #[test]
  fn down_swarm_services_with_ignored_service_is_stopped() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Down),
      swarm_service("init", SwarmState::Unhealthy),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Stopped, StackState::Stopped)
    );
  }
}
