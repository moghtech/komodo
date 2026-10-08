use std::{collections::HashMap, sync::OnceLock};

use komodo_client::{
  busy::Busy as _,
  entities::{
    ResourceTarget,
    alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
    optional_string,
    stack::{Stack, StackState},
  },
};

use crate::{
  alert::send_alerts,
  config::unhealthy_alert_dwell_ms,
  monitor::alert::{
    ContainerHealthState, DwellBuffer, InMaintenance, SendAlerts,
    StateChange, StateChanges, get_open_alerts, open_new_alerts,
    resolve_alerts, stack_service_health_state, state_change,
    update_alerts,
  },
  resource,
  state::{
    CachedStackStatus, History, action_states, db_client,
    stack_status_cache,
  },
};

/// Stack unhealthy dwell buffer instance
fn dwell_buffer() -> &'static DwellBuffer {
  static BUFFER: OnceLock<DwellBuffer> = OnceLock::new();
  BUFFER.get_or_init(DwellBuffer::new)
}

/// The Stack lifecycle state changes not yet alerted.
static STATE_CHANGES: StateChanges<StackState> = StateChanges::new();

/// Queues the lifecycle state change in `history` (if any) for the
/// state change alert. Called as `history` is written to the cache.
pub async fn record_state_change(
  history: &History<CachedStackStatus, StackState>,
) {
  let Some(change) = state_change(
    &history.curr.id,
    history.prev,
    history.curr.lifecycle_state,
    StackState::Unknown,
  ) else {
    return;
  };
  // A deploy takes the containers / services down and up again,
  // which isn't worth an alert.
  if busy(&history.curr.id).await {
    return;
  }
  STATE_CHANGES.push(change);
}

/// Whether the stack is being deployed.
async fn deploying(id: &String) -> bool {
  action_states()
    .stack
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.deploying))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// Whether an action Komodo runs on the stack is in progress.
async fn busy(id: &String) -> bool {
  action_states()
    .stack
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.busy()))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
}

pub async fn alert_stacks(
  ts: i64,
  swarm_names: &HashMap<String, String>,
  server_names: &HashMap<String, String>,
  in_maintenance: &InMaintenance,
) {
  // ==========================
  // STATE CHANGE (lifecycle)
  // ==========================
  // Taken off the queue, so sent even if the open alerts can't be loaded.
  let state_change_alerts = state_change_alerts(
    ts,
    swarm_names,
    server_names,
    in_maintenance,
  )
  .await;

  let open_alerts = match get_open_alerts().await {
    Ok(alerts) => alerts,
    Err(e) => {
      error!("{e:#}");
      send_state_change_alerts(state_change_alerts).await;
      return;
    }
  };

  let dwell = dwell_buffer();
  let dwell_ms = unhealthy_alert_dwell_ms();

  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_update = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  for status in stack_status_cache().get_values().await {
    // Don't alert if deploying
    if deploying(&status.curr.id).await {
      continue;
    }

    // Don't touch alerts while the state is Unknown (server / swarm unreachable),
    // the ServerUnreachable / SwarmUnhealthy alerts cover that.
    if status.curr.lifecycle_state == StackState::Unknown {
      continue;
    }

    // ==========================
    // HEALTHCHECK (sticky)
    // ==========================
    let health_alert = open_alerts
      .get(&ResourceTarget::Stack(status.curr.id.clone()))
      .and_then(|alerts| {
        alerts.get(&AlertDataVariant::StackUnhealthy)
      });

    // Cheap check before loading the stack config from the db.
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
    let Ok(stack) =
      resource::get::<Stack>(&status.curr.id).await.inspect_err(
        |e| error!("failed to get stack from db | {e:#?}"),
      )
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
          target: (&stack).into(),
          data: AlertData::StackUnhealthy {
            id: status.curr.id.clone(),
            name: stack.name,
            swarm_name: swarm_names
              .get(&stack.config.swarm_id)
              .cloned(),
            swarm_id: optional_string(stack.config.swarm_id),
            server_name: server_names
              .get(&stack.config.server_id)
              .cloned(),
            server_id: optional_string(stack.config.server_id),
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
    send_state_change_alerts(state_change_alerts),
    open_new_alerts(&alerts_to_open),
    update_alerts(&alerts_to_update),
    resolve_alerts(&alerts_to_close),
  );
}

/// The alerts for the queued lifecycle state changes. Compares the
/// lifecycle state (ignoring healthcheck results): healthcheck
/// failures are covered by the StackUnhealthy alert.
async fn state_change_alerts(
  ts: i64,
  swarm_names: &HashMap<String, String>,
  server_names: &HashMap<String, String>,
  in_maintenance: &InMaintenance,
) -> Vec<Alert> {
  let mut alerts = Vec::new();
  for StateChange { id, from, to } in STATE_CHANGES.take() {
    let Ok(stack) =
      resource::get::<Stack>(&id).await.inspect_err(|e| {
        error!("failed to get stack from db | {e:#?}")
      })
    else {
      continue;
    };
    if !stack.config.send_alerts
      || in_maintenance
        .host(&stack.config.swarm_id, &stack.config.server_id)
    {
      continue;
    }
    let target: ResourceTarget = (&stack).into();
    let data = AlertData::StackStateChange {
      id,
      name: stack.name,
      swarm_name: swarm_names.get(&stack.config.swarm_id).cloned(),
      swarm_id: optional_string(stack.config.swarm_id),
      server_name: server_names.get(&stack.config.server_id).cloned(),
      server_id: optional_string(stack.config.server_id),
      from,
      to,
    };
    alerts.push(Alert {
      id: Default::default(),
      level: SeverityLevel::Warning,
      resolved: true,
      resolved_ts: ts.into(),
      target,
      data,
      ts,
    });
  }
  alerts
}

async fn send_state_change_alerts(alerts: Vec<Alert>) {
  if alerts.is_empty() {
    return;
  }
  send_alerts(&alerts).await;
  let res = db_client().alerts.insert_many(alerts).await;
  if let Err(e) = res {
    error!("failed to record stack status alerts to db | {e:#}");
  }
}
