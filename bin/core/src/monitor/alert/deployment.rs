use std::{collections::HashMap, sync::OnceLock};

use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  deployment::{Deployment, DeploymentState},
  optional_string,
};

use crate::{
  alert::send_alerts,
  config::unhealthy_alert_dwell_ms,
  monitor::{
    alert::{
      ContainerHealthState, DwellBuffer, SendAlerts,
      deployment_health_state, get_open_alerts, open_new_alerts,
      resolve_alerts,
    },
    deployment_status_cache,
  },
  resource,
  state::{action_states, db_client},
};

/// Deployment unhealthy dwell buffer instance
fn dwell_buffer() -> &'static DwellBuffer {
  static BUFFER: OnceLock<DwellBuffer> = OnceLock::new();
  BUFFER.get_or_init(DwellBuffer::new)
}

pub async fn alert_deployments(
  ts: i64,
  swarm_names: &HashMap<String, String>,
  server_names: &HashMap<String, String>,
) {
  let open_alerts = match get_open_alerts().await {
    Ok(alerts) => alerts,
    Err(e) => {
      error!("{e:#}");
      return;
    }
  };

  let action_states = action_states();
  let dwell = dwell_buffer();
  let dwell_ms = unhealthy_alert_dwell_ms();

  let mut state_change_alerts = Vec::<Alert>::new();
  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  for status in deployment_status_cache().get_values().await {
    // Don't alert if deploying
    if action_states
      .deployment
      .get(&status.curr.id)
      .await
      .map(|s| s.get().map(|s| s.deploying))
      .transpose()
      .ok()
      .flatten()
      .unwrap_or_default()
    {
      continue;
    }

    // Don't touch alerts while the state is Unknown (server / swarm unreachable),
    // the ServerUnreachable / SwarmUnhealthy alerts cover that.
    if status.curr.lifecycle_state == DeploymentState::Unknown {
      continue;
    }

    // ==========================
    // STATE CHANGE (lifecycle)
    // ==========================
    // Compares the lifecycle state (ignoring healthcheck results).
    // Healthcheck failures are covered by the ContainerUnhealthy alert.
    // Don't alert if prev None, or if either prev or curr is Unknown.
    // Unknown will happen if server is unreachable, so this would be redundant.
    if let Some(prev) = status.prev
      && status.curr.lifecycle_state != prev
      && status.curr.lifecycle_state != DeploymentState::Unknown
      && prev != DeploymentState::Unknown
    {
      let Ok(deployment) =
        resource::get::<Deployment>(&status.curr.id)
          .await
          .inspect_err(|e| {
            error!("failed to get deployment from db | {e:#?}")
          })
      else {
        continue;
      };
      if deployment.config.send_alerts {
        let target: ResourceTarget = (&deployment).into();
        let data = AlertData::ContainerStateChange {
          id: status.curr.id.clone(),
          name: deployment.name,
          swarm_name: swarm_names
            .get(&deployment.config.swarm_id)
            .cloned(),
          swarm_id: optional_string(&deployment.config.swarm_id),
          server_name: server_names
            .get(&deployment.config.server_id)
            .cloned(),
          server_id: optional_string(&deployment.config.server_id),
          from: prev,
          to: status.curr.lifecycle_state,
        };
        state_change_alerts.push(Alert {
          id: Default::default(),
          level: SeverityLevel::Warning,
          resolved: true,
          resolved_ts: ts.into(),
          target,
          data,
          ts,
        });
      }
    }

    // ==========================
    // HEALTHCHECK (sticky)
    // ==========================
    let health_alert = open_alerts
      .get(&ResourceTarget::Deployment(status.curr.id.clone()))
      .and_then(|alerts| {
        alerts.get(&AlertDataVariant::ContainerUnhealthy)
      });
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
        let Ok(deployment) =
          resource::get::<Deployment>(&status.curr.id)
            .await
            .inspect_err(|e| {
              error!("failed to get deployment from db | {e:#?}")
            })
        else {
          continue;
        };
        if !deployment.config.send_unhealthy_alerts {
          continue;
        }
        let alert = Alert {
          id: Default::default(),
          ts,
          resolved: false,
          resolved_ts: None,
          level: SeverityLevel::Critical,
          target: (&deployment).into(),
          data: AlertData::ContainerUnhealthy {
            id: status.curr.id.clone(),
            name: deployment.name,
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
        let Ok(deployment) =
          resource::get::<Deployment>(&status.curr.id)
            .await
            .inspect_err(|e| {
              error!("failed to get deployment from db | {e:#?}")
            })
        else {
          continue;
        };
        if !deployment.config.send_unhealthy_alerts {
          alerts_to_close.push((alert.clone(), false));
        }
      }
      (ContainerHealthState::Healthy, Some(alert)) => {
        // Healthcheck passing again, resolve and notify.
        let Ok(deployment) =
          resource::get::<Deployment>(&status.curr.id)
            .await
            .inspect_err(|e| {
              error!("failed to get deployment from db | {e:#?}")
            })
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
    send_state_change_alerts(state_change_alerts),
    open_new_alerts(&alerts_to_open),
    resolve_alerts(&alerts_to_close),
  );
}

async fn send_state_change_alerts(alerts: Vec<Alert>) {
  if alerts.is_empty() {
    return;
  }
  send_alerts(&alerts).await;
  let res = db_client().alerts.insert_many(alerts).await;
  if let Err(e) = res {
    error!("failed to record deployment status alerts to db | {e:#}");
  }
}
