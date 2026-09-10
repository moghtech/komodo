use std::{collections::HashMap, sync::OnceLock};

use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  swarm::{Swarm, SwarmState},
};

use crate::{
  helpers::maintenance::is_in_maintenance,
  monitor::alert::{
    AlertBuffer, SendAlerts, get_open_alerts, open_new_alerts,
    resolve_alerts, update_alerts,
  },
  state::swarm_status_cache,
};

/// Global alert buffer instance
fn alert_buffer() -> &'static AlertBuffer {
  static BUFFER: OnceLock<AlertBuffer> = OnceLock::new();
  BUFFER.get_or_init(AlertBuffer::new)
}

pub async fn alert_swarms(
  ts: i64,
  mut swarms: HashMap<String, Swarm>,
) {
  let swarm_statuses = swarm_status_cache().get_values().await;

  let open_alerts = match get_open_alerts().await {
    Ok(alerts) => alerts,
    Err(e) => {
      error!("{e:#}");
      return;
    }
  };

  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_update = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  let buffer = alert_buffer();

  for swarm_status in swarm_statuses {
    let Some(swarm) = swarms.remove(&swarm_status.id) else {
      continue;
    };
    let swarm_alerts = open_alerts
      .get(&ResourceTarget::Swarm(swarm_status.id.clone()));

    // Check if swarm is in maintenance mode
    let in_maintenance =
      is_in_maintenance(&swarm.config.maintenance_windows, ts);

    // ===================
    // SWARM HEALTH
    // ===================
    let health_alert = swarm_alerts.as_ref().and_then(|alerts| {
      alerts.get(&AlertDataVariant::SwarmUnhealthy)
    });
    match (
      swarm_status.state,
      health_alert,
      swarm.config.send_unhealthy_alerts,
    ) {
      (
        SwarmState::Unhealthy
        | SwarmState::Down
        | SwarmState::Unknown,
        None,
        false,
      ) => {}
      (
        SwarmState::Unhealthy
        | SwarmState::Down
        | SwarmState::Unknown,
        None,
        true,
      ) => {
        // Only open unhealthy alert if unhealthy alerts enabled and not in maintenance and buffer is ready
        if !in_maintenance
          && buffer.ready_to_open(
            swarm_status.id.clone(),
            AlertDataVariant::SwarmUnhealthy,
          )
        {
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: false,
            resolved_ts: None,
            level: SeverityLevel::Critical,
            target: ResourceTarget::Swarm(swarm_status.id.clone()),
            data: AlertData::SwarmUnhealthy {
              id: swarm_status.id.clone(),
              name: swarm.name.clone(),
              err: swarm_status.err.clone(),
            },
          };
          alerts_to_open
            .push((alert, swarm.config.send_unhealthy_alerts))
        }
      }
      (
        SwarmState::Unhealthy
        | SwarmState::Down
        | SwarmState::Unknown,
        Some(alert),
        true,
      ) => {
        // update alert err
        let mut alert = alert.clone();
        let (id, name) = match alert.data {
          AlertData::SwarmUnhealthy { id, name, .. } => (id, name),
          data => {
            error!(
              "got incorrect alert data in SwarmStatus handler. got {data:?}"
            );
            continue;
          }
        };
        alert.data = AlertData::SwarmUnhealthy {
          id,
          name,
          err: swarm_status.err.clone(),
        };

        // Never send this alert, severity is always 'Critical'
        alerts_to_update.push((alert, false));
      }

      (
        SwarmState::Unhealthy
        | SwarmState::Down
        | SwarmState::Unknown,
        Some(alert),
        false,
      ) => {
        alerts_to_close
          .push((alert.clone(), swarm.config.send_unhealthy_alerts));
      }

      // Close an open alert
      (SwarmState::Healthy, Some(alert), _) => {
        alerts_to_close
          .push((alert.clone(), swarm.config.send_unhealthy_alerts));
      }
      (SwarmState::Healthy, None, _) => buffer.reset(
        swarm_status.id.clone(),
        AlertDataVariant::SwarmUnhealthy,
      ),
    }
  }

  tokio::join!(
    open_new_alerts(&alerts_to_open),
    update_alerts(&alerts_to_update),
    resolve_alerts(&alerts_to_close),
  );
}
