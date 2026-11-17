use std::{collections::HashMap, sync::OnceLock};

use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  deployment::{Deployment, DeploymentState},
  optional_string,
};

use crate::{
  config::unhealthy_alert_dwell_ms,
  helpers::all_resources::AllResourcesById,
  monitor::{
    alert::{
      ContainerHealthState, DwellBuffer, InMaintenance,
      LifecycleAlerts, OpenAlerts, SendAlerts, StateChangeAlert,
      StateChanges, cached, deployment_health_state, open_new_alerts,
      resolve_alerts, send_state_change_alerts, state_change_alerts,
    },
    deployment_status_cache,
  },
  state::{action_states, all_resources_cache},
};

/// Deployment unhealthy dwell buffer instance
fn dwell_buffer() -> &'static DwellBuffer {
  static BUFFER: OnceLock<DwellBuffer> = OnceLock::new();
  BUFFER.get_or_init(DwellBuffer::new)
}

/// The Deployment lifecycle state changes not yet alerted.
static STATE_CHANGES: StateChanges<DeploymentState> =
  StateChanges::new();

impl LifecycleAlerts for Deployment {
  type State = DeploymentState;

  const UNKNOWN: DeploymentState = DeploymentState::Unknown;

  fn state_changes() -> &'static StateChanges<DeploymentState> {
    &STATE_CHANGES
  }

  fn cache(all: &AllResourcesById) -> &HashMap<String, Deployment> {
    &all.deployments
  }

  async fn deploying(id: &String) -> bool {
    let state = action_states().deployment.get(id).await;
    state
      .and_then(|s| s.get().ok())
      .is_some_and(|s| s.deploying)
  }

  fn send_alerts(deployment: &Deployment) -> bool {
    deployment.config.send_alerts
  }

  fn host(deployment: &Deployment) -> (&str, &str) {
    (&deployment.config.swarm_id, &deployment.config.server_id)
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
    }: StateChangeAlert<DeploymentState>,
  ) -> AlertData {
    AlertData::ContainerStateChange {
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

pub async fn alert_deployments(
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
  let state_change_alerts = state_change_alerts::<Deployment>(
    ts,
    swarm_names,
    server_names,
    in_maintenance,
    &all,
  )
  .await;

  let Some(open_alerts) = open_alerts else {
    send_state_change_alerts::<Deployment>(state_change_alerts).await;
    return;
  };

  let dwell = dwell_buffer();
  let dwell_ms = unhealthy_alert_dwell_ms();

  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  for status in deployment_status_cache().get_values().await {
    // Don't alert if deploying
    if Deployment::deploying(&status.curr.id).await {
      continue;
    }

    // Don't touch alerts while the state is Unknown: the Server /
    // Swarm unreachable, or the Server reached but its Docker not
    // listing the containers. The ServerUnreachable, SwarmUnhealthy and
    // ServerDockerUnavailable alerts cover those.
    if status.curr.lifecycle_state == DeploymentState::Unknown {
      continue;
    }

    // ==========================
    // HEALTHCHECK (sticky)
    // ==========================
    let health_alert = open_alerts.get(
      &ResourceTarget::Deployment(status.curr.id.clone()),
      AlertDataVariant::ContainerUnhealthy,
    );
    let health = deployment_health_state(&status.curr);

    match (health, health_alert) {
      (ContainerHealthState::Unhealthy, None) => {
        // Only open once the container has been unhealthy for the dwell time.
        if !dwell.ready_to_open(
          status.curr.id.clone(),
          AlertDataVariant::ContainerUnhealthy,
          ts,
          dwell_ms,
        ) {
          continue;
        }
        let Some(deployment) =
          cached::<Deployment>(&all.deployments, &status.curr.id)
            .await
        else {
          continue;
        };
        // In maintenance, it opens after the window if still unhealthy.
        if !deployment.config.send_unhealthy_alerts
          || in_maintenance.host(
            &deployment.config.swarm_id,
            &deployment.config.server_id,
          )
        {
          continue;
        }
        let alert = Alert {
          id: Default::default(),
          ts,
          resolved: false,
          resolved_ts: None,
          level: SeverityLevel::Critical,
          target: deployment.as_ref().into(),
          data: AlertData::ContainerUnhealthy {
            id: status.curr.id.clone(),
            name: deployment.name.clone(),
            swarm_name: swarm_names
              .get(&deployment.config.swarm_id)
              .cloned(),
            swarm_id: optional_string(&deployment.config.swarm_id),
            server_name: server_names
              .get(&deployment.config.server_id)
              .cloned(),
            server_id: optional_string(&deployment.config.server_id),
          },
        };
        alerts_to_open.push((alert, true));
      }
      (
        ContainerHealthState::Unhealthy
        | ContainerHealthState::Starting,
        Some(alert),
      ) => {
        // Still unhealthy, or restarted and not yet past the healthcheck
        // start period: keep the alert open. Close it silently if
        // alerts were disabled for the deployment in the meantime.
        let Some(deployment) =
          cached::<Deployment>(&all.deployments, &status.curr.id)
            .await
        else {
          continue;
        };
        if !deployment.config.send_unhealthy_alerts {
          alerts_to_close.push((alert.clone(), false));
        }
      }
      (ContainerHealthState::Healthy, Some(alert)) => {
        // Healthcheck passing again, resolve and notify.
        let Some(deployment) =
          cached::<Deployment>(&all.deployments, &status.curr.id)
            .await
        else {
          continue;
        };
        alerts_to_close.push((
          alert.clone(),
          deployment.config.send_unhealthy_alerts,
        ));
      }
      (ContainerHealthState::NotRunning, Some(alert)) => {
        // The container stopped or was removed. That is covered
        // by the state change alert, so resolve silently.
        alerts_to_close.push((alert.clone(), false));
      }
      // Hold the dwell across a restart (healthcheck start period).
      (ContainerHealthState::Starting, None) => {}
      (
        ContainerHealthState::Healthy
        | ContainerHealthState::NotRunning,
        None,
      ) => dwell.reset(
        status.curr.id.clone(),
        AlertDataVariant::ContainerUnhealthy,
      ),
    }
  }

  tokio::join!(
    send_state_change_alerts::<Deployment>(state_change_alerts),
    open_new_alerts(&alerts_to_open),
    resolve_alerts(&alerts_to_close),
  );
}
