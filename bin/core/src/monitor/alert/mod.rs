use std::{collections::HashMap, str::FromStr, sync::Mutex};

use anyhow::Context;
use database::mongo_indexed::Indexed;
use database::mungos::{
  bulk_update::{self, BulkUpdate},
  find::find_collect,
  mongodb::bson::{doc, oid::ObjectId, to_bson},
};
use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertDataVariant, SeverityLevel},
  docker::{
    container::{
      ContainerListItem, ContainerStateStatusEnum, HealthStatusEnum,
    },
    service::SwarmServiceListItem,
  },
  komodo_timestamp,
  permission::PermissionLevel,
  resource::ResourceQuery,
  server::Server,
  stack::StackService,
  swarm::{Swarm, SwarmState},
  user::system_user,
};

use crate::{
  alert::send_alerts,
  resource,
  state::{CachedDeploymentStatus, db_client},
};

mod deployment;
mod server;
mod stack;
mod swarm;

// called after cache update
pub async fn check_alerts(ts: i64) {
  let (swarm, server) =
    tokio::join!(get_all_swarms_map(), get_all_servers_map(),);

  let (swarms, swarm_names) =
    swarm.inspect_err(|e| error!("{e:#}")).unwrap_or_default();
  let (servers, server_names) =
    server.inspect_err(|e| error!("{e:#}")).unwrap_or_default();

  tokio::join!(
    swarm::alert_swarms(ts, swarms),
    server::alert_servers(ts, servers),
    deployment::alert_deployments(ts, &swarm_names, &server_names),
    stack::alert_stacks(ts, &swarm_names, &server_names)
  );
}

async fn get_all_swarms_map()
-> anyhow::Result<(HashMap<String, Swarm>, HashMap<String, String>)> {
  let swarms = resource::list_full_for_user::<Swarm>(
    ResourceQuery::default(),
    None,
    None,
    system_user(),
    PermissionLevel::Read.into(),
    &[],
  )
  .await
  .context("failed to get swarms from db (in alert_swarms)")?;

  let swarms = swarms
    .into_iter()
    .map(|swarm| (swarm.id.clone(), swarm))
    .collect::<HashMap<_, _>>();

  let swarm_names = swarms
    .iter()
    .map(|(id, swarm)| (id.clone(), swarm.name.clone()))
    .collect::<HashMap<_, _>>();

  Ok((swarms, swarm_names))
}

async fn get_all_servers_map()
-> anyhow::Result<(HashMap<String, Server>, HashMap<String, String>)>
{
  let servers = resource::list_full_for_user::<Server>(
    ResourceQuery::default(),
    None,
    None,
    system_user(),
    PermissionLevel::Read.into(),
    &[],
  )
  .await
  .context("failed to get servers from db (in alert_servers)")?;

  let servers = servers
    .into_iter()
    .map(|server| (server.id.clone(), server))
    .collect::<HashMap<_, _>>();

  let server_names = servers
    .iter()
    .map(|(id, server)| (id.clone(), server.name.clone()))
    .collect::<HashMap<_, _>>();

  Ok((servers, server_names))
}

/// Alert buffer to prevent immediate alerts on transient issues
struct AlertBuffer {
  buffer: Mutex<HashMap<(String, AlertDataVariant), bool>>,
}

impl AlertBuffer {
  fn new() -> Self {
    Self {
      buffer: Mutex::new(HashMap::new()),
    }
  }

  /// Check if alert should be opened. Requires two consecutive calls to return true.
  fn ready_to_open(
    &self,
    server_id: String,
    variant: AlertDataVariant,
  ) -> bool {
    let mut lock = self.buffer.lock().unwrap();
    let ready = lock.entry((server_id, variant)).or_default();
    if *ready {
      *ready = false;
      true
    } else {
      *ready = true;
      false
    }
  }

  /// Reset buffer state for a specific server/alert combination
  fn reset(&self, server_id: String, variant: AlertDataVariant) {
    let mut lock = self.buffer.lock().unwrap();
    lock.remove(&(server_id, variant));
  }
}

/// Tracks how long a condition has been continuously true,
/// to only open an alert after it has held for a dwell time.
struct DwellBuffer {
  first_seen: Mutex<HashMap<(String, AlertDataVariant), i64>>,
}

impl DwellBuffer {
  fn new() -> Self {
    Self {
      first_seen: Mutex::new(HashMap::new()),
    }
  }

  /// Records the condition as active at `ts`.
  /// Returns true once it has been continuously active
  /// for at least `dwell_ms`, and clears the entry so
  /// the dwell starts over after the alert is resolved.
  fn ready_to_open(
    &self,
    id: String,
    variant: AlertDataVariant,
    ts: i64,
    dwell_ms: i64,
  ) -> bool {
    let mut lock = self.first_seen.lock().unwrap();
    let first_seen = *lock.entry((id.clone(), variant)).or_insert(ts);
    if ts - first_seen >= dwell_ms {
      lock.remove(&(id, variant));
      true
    } else {
      false
    }
  }

  /// Clears the dwell for a specific resource / alert combination.
  fn reset(&self, id: String, variant: AlertDataVariant) {
    let mut lock = self.first_seen.lock().unwrap();
    lock.remove(&(id, variant));
  }
}

/// The healthcheck related state of a container,
/// as relevant to the unhealthy alerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerHealthState {
  /// Running, but failing its healthcheck.
  Unhealthy,
  /// Running, healthcheck still in its start period.
  Starting,
  /// Running and passing its healthcheck, or no healthcheck configured.
  Healthy,
  /// Not running, or no container.
  NotRunning,
}

fn container_health_state(
  container: Option<&ContainerListItem>,
) -> ContainerHealthState {
  let Some(container) = container else {
    return ContainerHealthState::NotRunning;
  };
  if container.state != ContainerStateStatusEnum::Running {
    return ContainerHealthState::NotRunning;
  }
  match container.health {
    HealthStatusEnum::Unhealthy => ContainerHealthState::Unhealthy,
    HealthStatusEnum::Starting => ContainerHealthState::Starting,
    HealthStatusEnum::Healthy
    | HealthStatusEnum::None
    | HealthStatusEnum::Empty => ContainerHealthState::Healthy,
  }
}

/// Swarm mode: the service task state stands in for the healthcheck.
/// Unhealthy means the tasks don't match their desired state.
fn swarm_health_state(
  service: Option<&SwarmServiceListItem>,
) -> ContainerHealthState {
  match service.map(|service| service.state) {
    Some(SwarmState::Unhealthy) => ContainerHealthState::Unhealthy,
    Some(SwarmState::Healthy) => ContainerHealthState::Healthy,
    Some(SwarmState::Down | SwarmState::Unknown) | None => {
      ContainerHealthState::NotRunning
    }
  }
}

/// Server mode uses the container healthcheck,
/// Swarm mode uses the service task state.
fn deployment_health_state(
  status: &CachedDeploymentStatus,
) -> ContainerHealthState {
  if status.service.is_some() {
    swarm_health_state(status.service.as_ref())
  } else {
    container_health_state(status.container.as_ref())
  }
}

/// Server mode uses the container healthcheck,
/// Swarm mode uses the service task state.
fn stack_service_health_state(
  service: &StackService,
) -> ContainerHealthState {
  if service.swarm_service.is_some() {
    swarm_health_state(service.swarm_service.as_ref())
  } else {
    container_health_state(service.container.as_ref())
  }
}

/// Whether the alert should be sent to Alerters,
/// in addition to being recorded in the database.
type SendAlerts = bool;
type OpenAlertMap<T = AlertDataVariant> =
  HashMap<ResourceTarget, HashMap<T, Alert>>;

/// All unresolved alerts, by target and alert type.
async fn get_open_alerts() -> anyhow::Result<OpenAlertMap> {
  let alerts = find_collect(
    &db_client().alerts,
    doc! { "resolved": false },
    None,
  )
  .await
  .context("failed to get open alerts from db")?;

  let mut map = OpenAlertMap::new();

  for alert in alerts {
    let inner = map.entry(alert.target.clone()).or_default();
    inner.insert((&alert.data).into(), alert);
  }

  Ok(map)
}

async fn open_new_alerts(alerts: &[(Alert, SendAlerts)]) {
  if alerts.is_empty() {
    return;
  }

  let db = db_client();

  let open = || async {
    let ids = db
      .alerts
      .insert_many(alerts.iter().map(|(alert, _)| alert))
      .await?
      .inserted_ids
      .into_iter()
      .filter_map(|(index, id)| {
        alerts.get(index)?.1.then(|| id.as_object_id())
      })
      .flatten()
      .collect::<Vec<_>>();
    anyhow::Ok(ids)
  };

  let ids_to_send = match open().await {
    Ok(ids) => ids,
    Err(e) => {
      error!("failed to open alerts on db | {e:?}");
      return;
    }
  };

  let alerts = match find_collect(
    &db.alerts,
    doc! { "_id": { "$in": ids_to_send } },
    None,
  )
  .await
  {
    Ok(alerts) => alerts,
    Err(e) => {
      error!("failed to pull created alerts from mongo | {e:?}");
      return;
    }
  };

  send_alerts(&alerts).await
}

async fn update_alerts(alerts: &[(Alert, SendAlerts)]) {
  if alerts.is_empty() {
    return;
  }

  let open = || async {
    let updates = alerts.iter().map(|(alert, _)| {
        let update = BulkUpdate {
          query: doc! { "_id": ObjectId::from_str(&alert.id).context("failed to convert alert id to ObjectId")? },
          update: doc! { "$set": to_bson(alert).context("failed to convert alert to bson")? }
        };
        anyhow::Ok(update)
      })
      .filter_map(|update| match update {
        Ok(update) => Some(update),
        Err(e) => {
          warn!("failed to generate bulk update for alert | {e:#}");
          None
        }
      }).collect::<Vec<_>>();

    bulk_update::bulk_update(
      &db_client().db,
      Alert::default_collection_name(),
      &updates,
      false,
    )
    .await
    .context("failed to bulk update alerts")?;

    anyhow::Ok(())
  };

  let alerts = alerts
    .iter()
    .filter(|(_, send)| *send)
    .map(|(alert, _)| alert)
    .cloned()
    .collect::<Vec<_>>();

  let (res, _) = tokio::join!(open(), send_alerts(&alerts));

  if let Err(e) = res {
    error!("failed to create alerts on db | {e:#}");
  }
}

async fn resolve_alerts(alerts: &[(Alert, SendAlerts)]) {
  if alerts.is_empty() {
    return;
  }

  let close = || async move {
    let alert_ids = alerts
      .iter()
      .map(|(alert, _)| {
        ObjectId::from_str(&alert.id)
          .context("failed to convert alert id to ObjectId")
      })
      .collect::<anyhow::Result<Vec<_>>>()?;

    db_client()
      .alerts
      .update_many(
        doc! { "_id": { "$in": &alert_ids } },
        doc! {
          "$set": {
            "resolved": true,
            "resolved_ts": komodo_timestamp()
          }
        },
      )
      .await
      // Not resolved, so not notified: the next tick tries again.
      .context("failed to resolve alerts on db")?;

    let ts = komodo_timestamp();

    let closed = alerts
      .iter()
      .filter(|(_, send)| *send)
      .map(|(alert, _)| {
        let mut alert = alert.clone();

        alert.resolved = true;
        alert.resolved_ts = Some(ts);
        alert.level = SeverityLevel::Ok;

        alert
      })
      .collect::<Vec<_>>();

    send_alerts(&closed).await;

    anyhow::Ok(())
  };

  if let Err(e) = close().await {
    error!("failed to resolve alerts | {e:#?}");
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn dwell_buffer_opens_after_dwell_and_resets() {
    let buffer = DwellBuffer::new();
    let id = || String::from("id");
    let variant = AlertDataVariant::ContainerUnhealthy;
    // First seen at t=0, dwell 60s
    assert!(!buffer.ready_to_open(id(), variant, 0, 60_000));
    assert!(!buffer.ready_to_open(id(), variant, 30_000, 60_000));
    assert!(buffer.ready_to_open(id(), variant, 60_000, 60_000));
    // Entry cleared on open, so the dwell starts over
    assert!(!buffer.ready_to_open(id(), variant, 61_000, 60_000));
    assert!(buffer.ready_to_open(id(), variant, 121_000, 60_000));
    // Reset clears any accumulated dwell
    assert!(!buffer.ready_to_open(id(), variant, 200_000, 60_000));
    buffer.reset(id(), variant);
    assert!(!buffer.ready_to_open(id(), variant, 260_000, 60_000));
    assert!(buffer.ready_to_open(id(), variant, 320_000, 60_000));
  }

  #[test]
  fn swarm_health_state_from_service() {
    let service = |state| SwarmServiceListItem {
      state,
      ..Default::default()
    };
    assert_eq!(
      swarm_health_state(None),
      ContainerHealthState::NotRunning
    );
    assert_eq!(
      swarm_health_state(Some(&service(SwarmState::Unhealthy))),
      ContainerHealthState::Unhealthy
    );
    assert_eq!(
      swarm_health_state(Some(&service(SwarmState::Healthy))),
      ContainerHealthState::Healthy
    );
    assert_eq!(
      swarm_health_state(Some(&service(SwarmState::Down))),
      ContainerHealthState::NotRunning
    );
    assert_eq!(
      swarm_health_state(Some(&service(SwarmState::Unknown))),
      ContainerHealthState::NotRunning
    );
  }

  #[test]
  fn container_health_state_from_container() {
    let container = |state, health| ContainerListItem {
      state,
      health,
      ..Default::default()
    };
    assert_eq!(
      container_health_state(None),
      ContainerHealthState::NotRunning
    );
    assert_eq!(
      container_health_state(Some(&container(
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::Unhealthy
      ))),
      ContainerHealthState::NotRunning
    );
    assert_eq!(
      container_health_state(Some(&container(
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Unhealthy
      ))),
      ContainerHealthState::Unhealthy
    );
    assert_eq!(
      container_health_state(Some(&container(
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Starting
      ))),
      ContainerHealthState::Starting
    );
    for health in [
      HealthStatusEnum::Healthy,
      HealthStatusEnum::None,
      HealthStatusEnum::Empty,
    ] {
      assert_eq!(
        container_health_state(Some(&container(
          ContainerStateStatusEnum::Running,
          health
        ))),
        ContainerHealthState::Healthy,
        "health: {health:?}"
      );
    }
  }
}
