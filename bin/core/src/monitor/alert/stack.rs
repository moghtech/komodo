use std::{collections::HashMap, sync::OnceLock};

use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  optional_string,
  stack::{Stack, StackState},
};

use crate::{
  config::unhealthy_alert_dwell_ms,
  helpers::all_resources::AllResourcesById,
  monitor::alert::{
    ContainerHealthState, DwellBuffer, InMaintenance,
    LifecycleAlerts, OpenAlerts, SendAlerts, StateChangeAlert,
    StateChanges, cached, open_new_alerts, resolve_alerts,
    send_state_change_alerts, stack_service_health_state,
    state_change_alerts, update_alerts,
  },
  state::{action_states, all_resources_cache, stack_status_cache},
};

/// Stack unhealthy dwell buffer instance
fn dwell_buffer() -> &'static DwellBuffer {
  static BUFFER: OnceLock<DwellBuffer> = OnceLock::new();
  BUFFER.get_or_init(DwellBuffer::new)
}

/// The Stack lifecycle state changes not yet alerted.
static STATE_CHANGES: StateChanges<StackState> = StateChanges::new();

impl LifecycleAlerts for Stack {
  type State = StackState;

  const UNKNOWN: StackState = StackState::Unknown;

  fn state_changes() -> &'static StateChanges<StackState> {
    &STATE_CHANGES
  }

  fn cache(all: &AllResourcesById) -> &HashMap<String, Stack> {
    &all.stacks
  }

  async fn deploying(id: &String) -> bool {
    let state = action_states().stack.get(id).await;
    state
      .and_then(|s| s.get().ok())
      .is_some_and(|s| s.deploying)
  }

  fn send_alerts(stack: &Stack) -> bool {
    stack.config.send_alerts
  }

  fn host(stack: &Stack) -> (&str, &str) {
    (&stack.config.swarm_id, &stack.config.server_id)
  }

  fn state_change_data(
    StateChangeAlert {
      id,
      name,
      swarm_id,
      swarm_name,
      server_id,
      server_name,
      from,
      to,
    }: StateChangeAlert<StackState>,
  ) -> AlertData {
    AlertData::StackStateChange {
      id,
      name,
      swarm_id,
      swarm_name,
      server_id,
      server_name,
      from,
      to,
    }
  }
}

pub async fn alert_stacks(
  ts: i64,
  swarm_names: &HashMap<String, String>,
  server_names: &HashMap<String, String>,
  in_maintenance: &InMaintenance,
  open_alerts: Option<&OpenAlerts>,
) {
  let all = all_resources_cache().load_full();

  // ==========================
  // STATE CHANGE (lifecycle)
  // ==========================
  // Taken off the queue, so sent even if the open alerts can't be loaded.
  let state_change_alerts = state_change_alerts::<Stack>(
    ts,
    swarm_names,
    server_names,
    in_maintenance,
    &all,
  )
  .await;

  let Some(open_alerts) = open_alerts else {
    send_state_change_alerts::<Stack>(state_change_alerts).await;
    return;
  };

  let dwell = dwell_buffer();
  let dwell_ms = unhealthy_alert_dwell_ms();

  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_update = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  for status in stack_status_cache().get_values().await {
    // Don't alert if deploying
    if Stack::deploying(&status.curr.id).await {
      continue;
    }

    // Don't touch alerts while the state is Unknown: the Server /
    // Swarm unreachable, or the Server reached but its Docker not
    // listing the containers. The ServerUnreachable, SwarmUnhealthy and
    // ServerDockerUnavailable alerts cover those.
    if status.curr.lifecycle_state == StackState::Unknown {
      continue;
    }

    // ==========================
    // HEALTHCHECK (sticky)
    // ==========================
    let health_alert = open_alerts.get(
      &ResourceTarget::Stack(status.curr.id.clone()),
      AlertDataVariant::StackUnhealthy,
    );

    // Cheap check before looking up the stack config.
    let any_unhealthy_or_starting =
      status.curr.services.iter().any(|service| {
        matches!(
          stack_service_health_state(service),
          ContainerHealthState::Unhealthy
            | ContainerHealthState::Starting
        )
      });
    if !any_unhealthy_or_starting && health_alert.is_none() {
      dwell.reset(
        status.curr.id.clone(),
        AlertDataVariant::StackUnhealthy,
      );
      continue;
    }

    // Need the config for `ignore_services` / `send_unhealthy_alerts`
    let Some(stack) =
      cached::<Stack>(&all.stacks, &status.curr.id).await
    else {
      continue;
    };

    let mut unhealthy_services = Vec::<String>::new();
    let mut starting = false;
    for service in &status.curr.services {
      if stack.config.ignore_services.contains(&service.service) {
        continue;
      }
      match stack_service_health_state(service) {
        ContainerHealthState::Unhealthy => {
          unhealthy_services.push(service.service.clone())
        }
        ContainerHealthState::Starting => starting = true,
        ContainerHealthState::Healthy
        | ContainerHealthState::NotRunning => {}
      }
    }

    match (unhealthy_services.is_empty(), starting, health_alert) {
      (false, _, None) => {
        // Only open once a service has been unhealthy for the dwell time.
        // In maintenance, it opens after the window if still unhealthy.
        if !stack.config.send_unhealthy_alerts
          || !dwell.ready_to_open(
            status.curr.id.clone(),
            AlertDataVariant::StackUnhealthy,
            ts,
            dwell_ms,
          )
          || in_maintenance
            .host(&stack.config.swarm_id, &stack.config.server_id)
        {
          continue;
        }
        let alert = Alert {
          id: Default::default(),
          ts,
          resolved: false,
          resolved_ts: None,
          level: SeverityLevel::Critical,
          target: stack.as_ref().into(),
          data: AlertData::StackUnhealthy {
            id: status.curr.id.clone(),
            name: stack.name.clone(),
            swarm_name: swarm_names
              .get(&stack.config.swarm_id)
              .cloned(),
            swarm_id: optional_string(&stack.config.swarm_id),
            server_name: server_names
              .get(&stack.config.server_id)
              .cloned(),
            server_id: optional_string(&stack.config.server_id),
            services: unhealthy_services,
          },
        };
        alerts_to_open.push((alert, true));
      }
      (false, _, Some(alert)) => {
        if !stack.config.send_unhealthy_alerts {
          // Alerts disabled in the meantime, close silently.
          alerts_to_close.push((alert.clone(), false));
          continue;
        }
        // Keep the unhealthy services list up to date, without re-sending.
        let mut alert = alert.clone();
        let (
          id,
          name,
          server_id,
          server_name,
          swarm_id,
          swarm_name,
          services,
        ) = match alert.data {
          AlertData::StackUnhealthy {
            id,
            name,
            server_id,
            server_name,
            swarm_id,
            swarm_name,
            services,
          } => (
            id,
            name,
            server_id,
            server_name,
            swarm_id,
            swarm_name,
            services,
          ),
          data => {
            error!(
              "got incorrect alert data in StackUnhealthy handler. got {data:?}"
            );
            continue;
          }
        };
        if services != unhealthy_services {
          alert.data = AlertData::StackUnhealthy {
            id,
            name,
            server_id,
            server_name,
            swarm_id,
            swarm_name,
            services: unhealthy_services,
          };
          alerts_to_update.push((alert, false));
        }
      }
      // Restarted and not yet past the healthcheck start period, hold.
      (true, true, Some(_)) => {}
      (true, false, Some(alert)) => {
        // Notify when the healthchecks pass again with all containers running.
        // Otherwise (containers stopped / removed) the state change alert
        // covers it, so resolve silently.
        let send = stack.config.send_unhealthy_alerts
          && status.curr.lifecycle_state == StackState::Running;
        alerts_to_close.push((alert.clone(), send));
      }
      // Hold the dwell across a restart (healthcheck start period).
      (true, true, None) => {}
      (true, false, None) => dwell.reset(
        status.curr.id.clone(),
        AlertDataVariant::StackUnhealthy,
      ),
    }
  }

  tokio::join!(
    send_state_change_alerts::<Stack>(state_change_alerts),
    open_new_alerts(&alerts_to_open),
    update_alerts(&alerts_to_update),
    resolve_alerts(&alerts_to_close),
  );
}
