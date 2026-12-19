use std::{collections::HashMap, sync::OnceLock};

use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  optional_string,
  server::{Server, ServerState},
};

use crate::{
  helpers::maintenance::is_in_maintenance,
  monitor::alert::{
    AlertBuffer, OpenAlerts, SendAlerts, open_new_alerts,
    resolve_alerts, update_alerts, with_error,
  },
  state::{CachedServerStatus, server_status_cache},
};

/// Server alert buffer instance
fn alert_buffer() -> &'static AlertBuffer {
  static BUFFER: OnceLock<AlertBuffer> = OnceLock::new();
  BUFFER.get_or_init(AlertBuffer::new)
}

/// What a tick does with the ServerDockerUnavailable alert of a
/// Server ([docker_alert_step]).
#[derive(Debug)]
enum DockerAlertStep {
  /// Nothing to write.
  None,
  /// Opened, and sent.
  Open(Alert),
  /// The open alert with its new error: written, never sent.
  Update(Alert),
  /// Resolved, and sent when `true`.
  Close(Alert, SendAlerts),
}

/// The ServerDockerUnavailable alert of `server` this tick (K-B-6).
///
/// The alert is about what it breaks: the Server reached (`Ok`)
/// without Docker lists (Periphery answered, but Docker didn't list
/// the containers, a `docker_error`, or Periphery has no Docker
/// client), which left at least one Stack or Deployment on it Unknown
/// ([CachedServerStatus::docker_unknown]). Their state change alerts
/// skip Unknown, so without this alert nothing would tell that
/// Docker is down. A Server with no Stack or Deployment on it (eg. a
/// Periphery run without Docker on purpose, for Repos or terminals)
/// never opens it. It opens once the condition held over the open
/// buffer ServerUnreachable uses (two ticks in a row, so a dockerd
/// restart doesn't alert), outside maintenance windows, and follows
/// the Server's `send_unreachable_alerts`.
///
/// It closes when Docker lists again (sent, as "lists the containers
/// again"); silently when the last Stack / Deployment it was about
/// goes away, and when the Server is no longer reached (NotOk:
/// ServerUnreachable takes over; Disabled: nothing is watched). As
/// ServerUnreachable only opens for a NotOk Server, the two are never
/// open together.
fn docker_alert_step(
  ts: i64,
  server: &Server,
  status: &CachedServerStatus,
  open: Option<&Alert>,
  in_maintenance: bool,
  buffer: &AlertBuffer,
) -> DockerAlertStep {
  let variant = AlertDataVariant::ServerDockerUnavailable;
  let send = server.config.send_unreachable_alerts;
  let reached = status.state == ServerState::Ok;
  let unavailable =
    reached && status.docker.is_none() && status.docker_unknown > 0;
  match (unavailable, open) {
    (true, None) => {
      if !send {
        buffer.reset(status.id.clone(), variant);
        return DockerAlertStep::None;
      }
      if in_maintenance
        || !buffer.ready_to_open(status.id.clone(), variant)
      {
        return DockerAlertStep::None;
      }
      DockerAlertStep::Open(Alert {
        id: Default::default(),
        ts,
        resolved: false,
        resolved_ts: None,
        level: SeverityLevel::Critical,
        target: ResourceTarget::Server(status.id.clone()),
        data: AlertData::ServerDockerUnavailable {
          id: status.id.clone(),
          name: server.name.clone(),
          region: optional_string(&server.config.region),
          err: status.err.clone(),
        },
      })
    }
    // Rewritten only when the error changed, never sent.
    (true, Some(alert)) if send => {
      match with_error(alert, status.err.as_ref()) {
        Some(alert) => DockerAlertStep::Update(alert),
        None => DockerAlertStep::None,
      }
    }
    // The alerts were turned off.
    (true, Some(alert)) => {
      DockerAlertStep::Close(alert.clone(), false)
    }
    // Sent only for Docker listing again, not for the last resource
    // gone or the Server no longer reached.
    (false, Some(alert)) => DockerAlertStep::Close(
      alert.clone(),
      send && reached && status.docker.is_some(),
    ),
    (false, None) => {
      buffer.reset(status.id.clone(), variant);
      DockerAlertStep::None
    }
  }
}

pub async fn alert_servers(
  ts: i64,
  mut servers: HashMap<String, Server>,
  open_alerts: Option<&OpenAlerts>,
) {
  let Some(OpenAlerts {
    alerts: open_alerts,
    disks: open_disk_alerts,
  }) = open_alerts
  else {
    return;
  };

  let server_statuses = server_status_cache().get_values().await;

  let mut alerts_to_open = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_update = Vec::<(Alert, SendAlerts)>::new();
  let mut alerts_to_close = Vec::<(Alert, SendAlerts)>::new();

  let buffer = alert_buffer();

  for server_status in server_statuses {
    let Some(server) = servers.remove(&server_status.id) else {
      continue;
    };
    let server_alerts = open_alerts
      .get(&ResourceTarget::Server(server_status.id.clone()));

    // Check if server is in maintenance mode
    let in_maintenance =
      is_in_maintenance(&server.config.maintenance_windows, ts);

    // ===============
    //  SERVER HEALTH
    // ===============
    let health_alert = server_alerts.as_ref().and_then(|alerts| {
      alerts.get(&AlertDataVariant::ServerUnreachable)
    });
    match (
      server_status.state,
      health_alert,
      server.config.send_unreachable_alerts,
    ) {
      // Skip alerting if alerts disabled
      (ServerState::NotOk, None, false) => {}
      (ServerState::NotOk, None, true) => {
        // Only open unreachable alert if unreachable alerts enabled and not in maintenance and buffer is ready
        if !in_maintenance
          && buffer.ready_to_open(
            server_status.id.clone(),
            AlertDataVariant::ServerUnreachable,
          )
        {
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: false,
            resolved_ts: None,
            level: SeverityLevel::Critical,
            target: ResourceTarget::Server(server_status.id.clone()),
            data: AlertData::ServerUnreachable {
              id: server_status.id.clone(),
              name: server.name.clone(),
              region: optional_string(&server.config.region),
              err: server_status.err.clone(),
            },
          };
          alerts_to_open
            .push((alert, server.config.send_unreachable_alerts))
        }
      }
      (ServerState::NotOk, Some(alert), true) => {
        // Rewritten only when the error changed.
        if let Some(alert) =
          with_error(alert, server_status.err.as_ref())
        {
          // Never send this alert, severity is always 'Critical'
          alerts_to_update.push((alert, false));
        }
      }

      (ServerState::NotOk, Some(alert), false) => {
        alerts_to_close.push((
          alert.clone(),
          server.config.send_unreachable_alerts,
        ));
      }

      // Close an open alert
      (ServerState::Ok | ServerState::Disabled, Some(alert), _) => {
        alerts_to_close.push((
          alert.clone(),
          server.config.send_unreachable_alerts,
        ));
      }
      (ServerState::Ok | ServerState::Disabled, None, _) => buffer
        .reset(
          server_status.id.clone(),
          AlertDataVariant::ServerUnreachable,
        ),
    }

    // ===============
    //  SERVER DOCKER
    // ===============
    let docker_alert = server_alerts.as_ref().and_then(|alerts| {
      alerts.get(&AlertDataVariant::ServerDockerUnavailable)
    });
    match docker_alert_step(
      ts,
      &server,
      &server_status,
      docker_alert,
      in_maintenance,
      buffer,
    ) {
      DockerAlertStep::None => {}
      DockerAlertStep::Open(alert) => {
        alerts_to_open.push((alert, true))
      }
      DockerAlertStep::Update(alert) => {
        alerts_to_update.push((alert, false))
      }
      DockerAlertStep::Close(alert, send) => {
        alerts_to_close.push((alert, send))
      }
    }

    // ========================
    // SERVER VERSION MISMATCH
    // ========================
    let core_version = env!("CARGO_PKG_VERSION");
    let mismatched_server_version =
      if server_status.state != ServerState::Ok {
        None
      } else if let Some(version) =
        server_status.periphery_info.as_ref().map(|i| &i.version)
        && version != core_version
      {
        Some(version)
      } else {
        None
      };

    let version_alert = server_alerts.as_ref().and_then(|alerts| {
      alerts.get(&AlertDataVariant::ServerVersionMismatch)
    });

    match (
      mismatched_server_version,
      version_alert,
      server.config.send_version_mismatch_alerts,
    ) {
      (Some(_), None, false) => {}
      (Some(version), None, true) => {
        // Only open version mismatch alert if version mismatch alerts enabled and not in maintenance and buffer is ready
        if !in_maintenance
          && buffer.ready_to_open(
            server_status.id.clone(),
            AlertDataVariant::ServerVersionMismatch,
          )
        {
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: false,
            resolved_ts: None,
            level: SeverityLevel::Warning,
            target: ResourceTarget::Server(server_status.id.clone()),
            data: AlertData::ServerVersionMismatch {
              id: server_status.id.clone(),
              name: server.name.clone(),
              region: optional_string(&server.config.region),
              server_version: version.clone(),
              core_version: core_version.to_string(),
            },
          };
          // Use send_unreachable_alerts as a proxy for general server alerts
          alerts_to_open
            .push((alert, server.config.send_version_mismatch_alerts))
        }
      }
      (Some(version), Some(alert), true) => {
        // Update existing alert with current version info if changed
        let (alert_server_version, alert_core_version) =
          match &alert.data {
            AlertData::ServerVersionMismatch {
              server_version,
              core_version,
              ..
            } => (server_version, core_version),
            _ => unreachable!(),
          };

        if alert_server_version != version
          || alert_core_version != core_version
        {
          let mut alert = alert.clone();
          alert.data = AlertData::ServerVersionMismatch {
            id: server_status.id.clone(),
            name: server.name.clone(),
            region: optional_string(&server.config.region),
            server_version: version.clone(),
            core_version: core_version.to_string(),
          };
          // Don't send notification for updates
          alerts_to_update.push((alert, false));
        }
      }
      (Some(_), Some(alert), false) => {
        alerts_to_close.push((
          alert.clone(),
          server.config.send_version_mismatch_alerts,
        ));
      }
      (None, Some(alert), _)
        if matches!(
          server_status.state,
          ServerState::Ok | ServerState::Disabled
        ) =>
      {
        // Version is now correct (or server disabled), close the alert
        alerts_to_close.push((
          alert.clone(),
          server.config.send_version_mismatch_alerts,
        ));
      }
      (None, Some(_), _) => {
        // Server is unreachable, so the periphery version is unknown.
        // Leave the existing alert untouched rather than resolving it
        // with a "version now matches" notification.
      }
      (None, None, _) => {
        // Reset buffer state when no mismatch and no alert
        buffer.reset(
          server_status.id.clone(),
          AlertDataVariant::ServerVersionMismatch,
        )
      }
    }

    let Some(health) = &server_status.health else {
      // Health is unavailable when the server is disabled, unreachable,
      // or has stats monitoring turned off. Close any open stats alerts
      // when they can never resolve on their own (disabled / monitoring off),
      // leaving them open across transient unreachability.
      if server_status.state == ServerState::Disabled
        || !server.config.stats_monitoring
      {
        if let Some(alerts) = server_alerts.as_ref() {
          if let Some(alert) =
            alerts.get(&AlertDataVariant::ServerCpu)
          {
            alerts_to_close
              .push((alert.clone(), server.config.send_cpu_alerts));
          }
          if let Some(alert) =
            alerts.get(&AlertDataVariant::ServerMem)
          {
            alerts_to_close
              .push((alert.clone(), server.config.send_mem_alerts));
          }
        }
        if let Some(disk_alerts) = open_disk_alerts
          .get(&ResourceTarget::Server(server_status.id.clone()))
        {
          for alert in disk_alerts.values() {
            alerts_to_close
              .push((alert.clone(), server.config.send_disk_alerts));
          }
        }
      }
      continue;
    };

    // ===================
    // SERVER CPU
    // ===================
    let cpu_alert = server_alerts
      .as_ref()
      .and_then(|alerts| alerts.get(&AlertDataVariant::ServerCpu))
      .cloned();
    match (
      health.cpu.level,
      cpu_alert,
      health.cpu.should_close_alert,
      server.config.send_cpu_alerts,
    ) {
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        None,
        _,
        false,
      ) => {}
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        None,
        _,
        true,
      ) => {
        // Only open CPU alert if cpu alerts enabled and not in maintenance and buffer is ready
        if !in_maintenance
          && buffer.ready_to_open(
            server_status.id.clone(),
            AlertDataVariant::ServerCpu,
          )
        {
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: false,
            resolved_ts: None,
            level: health.cpu.level,
            target: ResourceTarget::Server(server_status.id.clone()),
            data: AlertData::ServerCpu {
              id: server_status.id.clone(),
              name: server.name.clone(),
              region: optional_string(&server.config.region),
              percentage: server_status
                .system_stats
                .as_ref()
                .map(|s| s.cpu_perc as f64)
                .unwrap_or(0.0),
            },
          };
          alerts_to_open.push((alert, server.config.send_cpu_alerts));
        }
      }
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        Some(mut alert),
        _,
        true,
      ) => {
        // modify alert level only if it has increased and not in maintenance
        if !in_maintenance && alert.level < health.cpu.level {
          alert.level = health.cpu.level;
          alert.data = AlertData::ServerCpu {
            id: server_status.id.clone(),
            name: server.name.clone(),
            region: optional_string(&server.config.region),
            percentage: server_status
              .system_stats
              .as_ref()
              .map(|s| s.cpu_perc as f64)
              .unwrap_or(0.0),
          };
          alerts_to_update
            .push((alert, server.config.send_cpu_alerts));
        }
      }
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        Some(alert),
        _,
        false,
      ) => {
        alerts_to_close.push((alert, server.config.send_cpu_alerts));
      }
      (SeverityLevel::Ok, Some(mut alert), true, _) => {
        alert.data = AlertData::ServerCpu {
          id: server_status.id.clone(),
          name: server.name.clone(),
          region: optional_string(&server.config.region),
          percentage: server_status
            .system_stats
            .as_ref()
            .map(|s| s.cpu_perc as f64)
            .unwrap_or(0.0),
        };
        alerts_to_close.push((alert, server.config.send_cpu_alerts))
      }
      (SeverityLevel::Ok, _, _, _) => buffer
        .reset(server_status.id.clone(), AlertDataVariant::ServerCpu),
    }

    // ===================
    // SERVER MEM
    // ===================
    let mem_alert = server_alerts
      .as_ref()
      .and_then(|alerts| alerts.get(&AlertDataVariant::ServerMem))
      .cloned();
    match (
      health.mem.level,
      mem_alert,
      health.mem.should_close_alert,
      server.config.send_mem_alerts,
    ) {
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        None,
        _,
        false,
      ) => {}
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        None,
        _,
        true,
      ) => {
        // Only open memory alert if memory alerts enabled and not in maintenance and buffer is ready
        if !in_maintenance
          && buffer.ready_to_open(
            server_status.id.clone(),
            AlertDataVariant::ServerMem,
          )
        {
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: false,
            resolved_ts: None,
            level: health.mem.level,
            target: ResourceTarget::Server(server_status.id.clone()),
            data: AlertData::ServerMem {
              id: server_status.id.clone(),
              name: server.name.clone(),
              region: optional_string(&server.config.region),
              total_gb: server_status
                .system_stats
                .as_ref()
                .map(|s| s.mem_total_gb)
                .unwrap_or(0.0),
              used_gb: server_status
                .system_stats
                .as_ref()
                .map(|s| s.mem_used_gb)
                .unwrap_or(0.0),
            },
          };
          alerts_to_open.push((alert, server.config.send_mem_alerts));
        }
      }
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        Some(mut alert),
        _,
        true,
      ) => {
        // modify alert level only if it has increased and not in maintenance
        if !in_maintenance && alert.level < health.mem.level {
          alert.level = health.mem.level;
          alert.data = AlertData::ServerMem {
            id: server_status.id.clone(),
            name: server.name.clone(),
            region: optional_string(&server.config.region),
            total_gb: server_status
              .system_stats
              .as_ref()
              .map(|s| s.mem_total_gb)
              .unwrap_or(0.0),
            used_gb: server_status
              .system_stats
              .as_ref()
              .map(|s| s.mem_used_gb)
              .unwrap_or(0.0),
          };
          alerts_to_update
            .push((alert, server.config.send_mem_alerts));
        }
      }
      (
        SeverityLevel::Warning | SeverityLevel::Critical,
        Some(alert),
        _,
        false,
      ) => {
        alerts_to_close
          .push((alert.clone(), server.config.send_mem_alerts));
      }
      (SeverityLevel::Ok, Some(alert), true, _) => {
        let mut alert = alert.clone();
        alert.data = AlertData::ServerMem {
          id: server_status.id.clone(),
          name: server.name.clone(),
          region: optional_string(&server.config.region),
          total_gb: server_status
            .system_stats
            .as_ref()
            .map(|s| s.mem_total_gb)
            .unwrap_or(0.0),
          used_gb: server_status
            .system_stats
            .as_ref()
            .map(|s| s.mem_used_gb)
            .unwrap_or(0.0),
        };
        alerts_to_close.push((alert, server.config.send_mem_alerts))
      }
      (SeverityLevel::Ok, _, _, _) => buffer
        .reset(server_status.id.clone(), AlertDataVariant::ServerMem),
    }

    // ===================
    // SERVER DISK
    // ===================

    let server_disk_alerts = open_disk_alerts
      .get(&ResourceTarget::Server(server_status.id.clone()));

    for (path, health) in &health.disks {
      let disk_alert = server_disk_alerts
        .as_ref()
        .and_then(|alerts| alerts.get(path))
        .cloned();
      match (
        health.level,
        disk_alert,
        health.should_close_alert,
        server.config.send_disk_alerts,
      ) {
        (
          SeverityLevel::Warning | SeverityLevel::Critical,
          None,
          _,
          false,
        ) => {}
        (
          SeverityLevel::Warning | SeverityLevel::Critical,
          None,
          _,
          true,
        ) => {
          // Only open disk alert if disk alerts enabled and not in maintenance and buffer is ready.
          // The buffer is keyed per disk path so one disk cannot
          // affect the debounce state of another.
          if !in_maintenance
            && buffer.ready_to_open(
              format!("{}|{}", server_status.id, path.display()),
              AlertDataVariant::ServerDisk,
            )
          {
            let disk =
              server_status.system_stats.as_ref().and_then(|stats| {
                stats.disks.iter().find(|disk| disk.mount == *path)
              });
            let alert = Alert {
              id: Default::default(),
              ts,
              resolved: false,
              resolved_ts: None,
              level: health.level,
              target: ResourceTarget::Server(
                server_status.id.clone(),
              ),
              data: AlertData::ServerDisk {
                id: server_status.id.clone(),
                name: server.name.clone(),
                region: optional_string(&server.config.region),
                path: path.to_owned(),
                total_gb: disk
                  .map(|d| d.total_gb)
                  .unwrap_or_default(),
                used_gb: disk.map(|d| d.used_gb).unwrap_or_default(),
              },
            };
            alerts_to_open
              .push((alert, server.config.send_disk_alerts));
          }
        }
        (
          SeverityLevel::Warning | SeverityLevel::Critical,
          Some(mut alert),
          _,
          true,
        ) => {
          // modify alert level only if it has increased and not in maintenance
          if !in_maintenance && alert.level < health.level {
            let disk =
              server_status.system_stats.as_ref().and_then(|stats| {
                stats.disks.iter().find(|disk| disk.mount == *path)
              });
            alert.level = health.level;
            alert.data = AlertData::ServerDisk {
              id: server_status.id.clone(),
              name: server.name.clone(),
              region: optional_string(&server.config.region),
              path: path.to_owned(),
              total_gb: disk.map(|d| d.total_gb).unwrap_or_default(),
              used_gb: disk.map(|d| d.used_gb).unwrap_or_default(),
            };
            alerts_to_update
              .push((alert, server.config.send_disk_alerts));
          }
        }
        (
          SeverityLevel::Warning | SeverityLevel::Critical,
          Some(alert),
          _,
          false,
        ) => {
          alerts_to_close
            .push((alert, server.config.send_disk_alerts));
        }
        (SeverityLevel::Ok, Some(mut alert), true, _) => {
          let disk =
            server_status.system_stats.as_ref().and_then(|stats| {
              stats.disks.iter().find(|disk| disk.mount == *path)
            });
          alert.level = health.level;
          alert.data = AlertData::ServerDisk {
            id: server_status.id.clone(),
            name: server.name.clone(),
            region: optional_string(&server.config.region),
            path: path.to_owned(),
            total_gb: disk.map(|d| d.total_gb).unwrap_or_default(),
            used_gb: disk.map(|d| d.used_gb).unwrap_or_default(),
          };
          alerts_to_close
            .push((alert, server.config.send_disk_alerts))
        }
        (SeverityLevel::Ok, _, _, _) => buffer.reset(
          format!("{}|{}", server_status.id, path.display()),
          AlertDataVariant::ServerDisk,
        ),
      }
    }

    // Need to close any open ones on disks no longer reported
    if let Some(disk_alerts) = server_disk_alerts {
      for (path, alert) in disk_alerts {
        if !health.disks.contains_key(path) {
          let mut alert = alert.clone();
          alert.level = SeverityLevel::Ok;
          alerts_to_close
            .push((alert, server.config.send_disk_alerts));
        }
      }
    }
  }

  tokio::join!(
    open_new_alerts(&alerts_to_open),
    update_alerts(&alerts_to_update),
    resolve_alerts(&alerts_to_close),
  );
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::docker::DockerLists;
  use mogh_error::Serror;

  use super::*;

  const TS: i64 = 1_700_000_000_000;

  fn server(send_unreachable_alerts: bool) -> Server {
    let mut server = Server {
      id: String::from("server-1"),
      name: String::from("web-1"),
      ..Default::default()
    };
    server.config.send_unreachable_alerts = send_unreachable_alerts;
    server
  }

  fn error(text: &str) -> Serror {
    Serror {
      error: String::from(text),
      trace: Vec::new(),
    }
  }

  /// The status of `web-1`, a Server with one Deployment: `state`,
  /// and the Docker lists when Docker listed the containers. Reached
  /// without them, the refresh left its Deployment Unknown.
  fn status(
    state: ServerState,
    docker: bool,
    err: Option<Serror>,
  ) -> CachedServerStatus {
    CachedServerStatus {
      id: String::from("server-1"),
      state,
      docker: docker.then(DockerLists::default),
      err,
      docker_unknown: usize::from(
        state == ServerState::Ok && !docker,
      ),
      ..Default::default()
    }
  }

  fn docker_down() -> CachedServerStatus {
    status(
      ServerState::Ok,
      false,
      Some(error("Periphery failed to list the Docker containers")),
    )
  }

  fn open_alert() -> Alert {
    Alert {
      id: String::from("alert-1"),
      level: SeverityLevel::Critical,
      target: ResourceTarget::Server(String::from("server-1")),
      data: AlertData::ServerDockerUnavailable {
        id: String::from("server-1"),
        name: String::from("web-1"),
        region: None,
        err: Some(error(
          "Periphery failed to list the Docker containers",
        )),
      },
      ..Default::default()
    }
  }

  /// K-B-6: a reached Server without Docker lists opens the alert
  /// once that held over the buffer (two ticks), not at the first: a
  /// dockerd restart between two ticks never alerts. The alert
  /// carries the Docker error.
  #[test]
  fn docker_unavailable_opens_after_the_buffer() {
    let buffer = AlertBuffer::new();
    let server = server(true);
    let step = |status: &CachedServerStatus| {
      docker_alert_step(TS, &server, status, None, false, &buffer)
    };
    assert!(matches!(step(&docker_down()), DockerAlertStep::None));
    let DockerAlertStep::Open(alert) = step(&docker_down()) else {
      panic!("expected the alert to open");
    };
    assert_eq!(alert.level, SeverityLevel::Critical);
    assert_eq!(
      alert.target,
      ResourceTarget::Server(String::from("server-1"))
    );
    let AlertData::ServerDockerUnavailable { name, err, .. } =
      alert.data
    else {
      panic!("expected ServerDockerUnavailable");
    };
    assert_eq!(name, "web-1");
    assert_eq!(
      err.unwrap().error,
      "Periphery failed to list the Docker containers"
    );

    // A restart: down one tick, listing the next, down again: the
    // buffer starts over.
    let buffer = AlertBuffer::new();
    let step = |status: &CachedServerStatus| {
      docker_alert_step(TS, &server, status, None, false, &buffer)
    };
    let listing = status(ServerState::Ok, true, None);
    for status in [docker_down(), listing, docker_down()] {
      assert!(matches!(step(&status), DockerAlertStep::None));
    }

    // Periphery without a Docker client (no error), with a
    // Deployment on the Server: opens after the buffer too.
    let buffer = AlertBuffer::new();
    let no_client = status(ServerState::Ok, false, None);
    let step = || {
      docker_alert_step(TS, &server, &no_client, None, false, &buffer)
    };
    assert!(matches!(step(), DockerAlertStep::None));
    assert!(matches!(step(), DockerAlertStep::Open(_)));
  }

  /// The alert is about the Stacks / Deployments Docker leaves
  /// Unknown: a Server with none on it (eg. a Periphery without
  /// Docker on purpose) never opens it, with or without a Docker
  /// error; an open one closes, unsent, once the last of them is
  /// gone.
  #[test]
  fn docker_unavailable_needs_a_resource_left_unknown() {
    let buffer = AlertBuffer::new();
    let server = server(true);
    for err in [None, Some(error("connection refused"))] {
      let nothing_hosted = CachedServerStatus {
        docker_unknown: 0,
        ..status(ServerState::Ok, false, err)
      };
      for _ in 0..3 {
        assert!(matches!(
          docker_alert_step(
            TS,
            &server,
            &nothing_hosted,
            None,
            false,
            &buffer
          ),
          DockerAlertStep::None
        ));
      }
      assert!(matches!(
        docker_alert_step(
          TS,
          &server,
          &nothing_hosted,
          Some(&open_alert()),
          false,
          &buffer
        ),
        DockerAlertStep::Close(_, false)
      ));
    }
  }

  /// The open alert closes, sent, when Docker lists again; silently
  /// when the Server is no longer reached (ServerUnreachable covers
  /// NotOk, nothing is watched on a Disabled one), and it never opens
  /// for a Server not reached: the two alerts are never open at once.
  #[test]
  fn docker_unavailable_closes_and_never_opens_unreached() {
    let buffer = AlertBuffer::new();
    let server = server(true);
    let alert = open_alert();
    let step = |status: &CachedServerStatus, open: Option<&Alert>| {
      docker_alert_step(TS, &server, status, open, false, &buffer)
    };
    let DockerAlertStep::Close(closed, send) =
      step(&status(ServerState::Ok, true, None), Some(&alert))
    else {
      panic!("expected the alert to close");
    };
    assert_eq!(closed.id, alert.id);
    assert!(send);
    for state in [ServerState::NotOk, ServerState::Disabled] {
      let unreached =
        status(state, false, Some(error("connection refused")));
      assert!(matches!(
        step(&unreached, Some(&alert)),
        DockerAlertStep::Close(_, false)
      ));
      // Never opened, however long it lasts.
      for _ in 0..3 {
        assert!(matches!(
          step(&unreached, None),
          DockerAlertStep::None
        ));
      }
    }
  }

  /// The error of an open alert is rewritten when it changes (never
  /// sent), not each tick.
  #[test]
  fn docker_unavailable_errors_are_updated_when_changed() {
    let buffer = AlertBuffer::new();
    let server = server(true);
    let alert = open_alert();
    assert!(matches!(
      docker_alert_step(
        TS,
        &server,
        &docker_down(),
        Some(&alert),
        false,
        &buffer
      ),
      DockerAlertStep::None
    ));
    let other = status(
      ServerState::Ok,
      false,
      Some(error("the docker daemon hangs")),
    );
    let DockerAlertStep::Update(updated) = docker_alert_step(
      TS,
      &server,
      &other,
      Some(&alert),
      false,
      &buffer,
    ) else {
      panic!("expected the alert to be updated");
    };
    let AlertData::ServerDockerUnavailable { err, .. } = updated.data
    else {
      panic!("expected ServerDockerUnavailable");
    };
    assert_eq!(err.unwrap().error, "the docker daemon hangs");
  }

  /// `send_unreachable_alerts` off: nothing opens, and an open alert
  /// closes without being sent. A maintenance window keeps it from
  /// opening too.
  #[test]
  fn docker_unavailable_follows_the_switch_and_maintenance() {
    let buffer = AlertBuffer::new();
    let off = server(false);
    for _ in 0..3 {
      assert!(matches!(
        docker_alert_step(
          TS,
          &off,
          &docker_down(),
          None,
          false,
          &buffer
        ),
        DockerAlertStep::None
      ));
    }
    assert!(matches!(
      docker_alert_step(
        TS,
        &off,
        &docker_down(),
        Some(&open_alert()),
        false,
        &buffer
      ),
      DockerAlertStep::Close(_, false)
    ));

    let buffer = AlertBuffer::new();
    let on = server(true);
    for _ in 0..3 {
      assert!(matches!(
        docker_alert_step(
          TS,
          &on,
          &docker_down(),
          None,
          true,
          &buffer
        ),
        DockerAlertStep::None
      ));
    }
  }
}
