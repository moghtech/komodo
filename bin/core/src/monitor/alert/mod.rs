use std::{
  borrow::Cow,
  collections::{HashMap, HashSet},
  path::PathBuf,
  str::FromStr,
  sync::Mutex,
};

use anyhow::Context;
use database::mongo_indexed::Indexed;
use database::mungos::{
  bulk_update::{self, BulkUpdate},
  find::find_collect,
  mongodb::bson::{doc, oid::ObjectId, to_bson},
};
use komodo_client::entities::{
  ResourceTarget,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  deployment::{Deployment, DeploymentState},
  docker::{
    container::{
      ContainerListItem, ContainerStateStatusEnum, HealthStatusEnum,
    },
    service::SwarmServiceListItem,
  },
  komodo_timestamp, optional_string,
  permission::PermissionLevel,
  resource::{Resource, ResourceQuery},
  server::Server,
  stack::{Stack, StackService, StackState},
  swarm::{Swarm, SwarmState},
  user::system_user,
};

use mogh_error::Serror;

use database::utils::check_bulk_write_result;

use crate::{
  alert::send_alerts,
  helpers::{
    all_resources::AllResourcesById, maintenance::is_in_maintenance,
  },
  resource::{self, KomodoResource},
  state::{
    CachedDeploymentStatus, CachedStackStatus, History, db_client,
  },
};

mod deployment;
mod server;
mod stack;
mod swarm;

// called after cache update
pub async fn check_alerts(ts: i64) {
  let (swarm, server, open_alerts) = tokio::join!(
    get_all_swarms_map(),
    get_all_servers_map(),
    get_open_alerts()
  );

  let (swarms, swarm_names) =
    swarm.inspect_err(|e| error!("{e:#}")).unwrap_or_default();
  let (servers, server_names) =
    server.inspect_err(|e| error!("{e:#}")).unwrap_or_default();
  // Read once for the four checks. Without them, the checks only
  // send the queued state change alerts.
  let open_alerts = open_alerts.inspect_err(|e| error!("{e:#}")).ok();
  let open_alerts = open_alerts.as_ref();

  let in_maintenance = InMaintenance::new(&servers, &swarms, ts);

  tokio::join!(
    swarm::alert_swarms(ts, swarms, open_alerts),
    server::alert_servers(ts, servers, open_alerts),
    deployment::alert_deployments(
      ts,
      &swarm_names,
      &server_names,
      &in_maintenance,
      open_alerts,
    ),
    stack::alert_stacks(
      ts,
      &swarm_names,
      &server_names,
      &in_maintenance,
      open_alerts,
    )
  );
}

/// The Servers and Swarms in one of their maintenance windows. Like
/// the Servers and Swarms themselves, the Deployments and Stacks on
/// them don't open new alerts meanwhile (state changes, unhealthy).
/// Open alerts still resolve.
#[derive(Default)]
pub struct InMaintenance {
  servers: HashSet<String>,
  swarms: HashSet<String>,
}

impl InMaintenance {
  fn new(
    servers: &HashMap<String, Server>,
    swarms: &HashMap<String, Swarm>,
    ts: i64,
  ) -> InMaintenance {
    InMaintenance {
      servers: servers
        .values()
        .filter(|server| {
          is_in_maintenance(&server.config.maintenance_windows, ts)
        })
        .map(|server| server.id.clone())
        .collect(),
      swarms: swarms
        .values()
        .filter(|swarm| {
          is_in_maintenance(&swarm.config.maintenance_windows, ts)
        })
        .map(|swarm| swarm.id.clone())
        .collect(),
    }
  }

  /// Whether the host of a Deployment or Stack is in maintenance:
  /// its Swarm when it has one (which takes precedence), else its
  /// Server.
  pub fn host(&self, swarm_id: &str, server_id: &str) -> bool {
    if swarm_id.is_empty() {
      self.servers.contains(server_id)
    } else {
      self.swarms.contains(swarm_id)
    }
  }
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

/// What the lifecycle state change alerts of Deployments and Stacks
/// differ in, for the shared [record_state_change],
/// [state_change_alerts] and [send_state_change_alerts]. The
/// healthcheck alerts stay per type.
trait LifecycleAlerts: KomodoResource {
  /// The lifecycle state.
  type State: Copy + PartialEq + Send + Sync + 'static;

  /// The state while the Server / Swarm is unreachable,
  /// which its own alert covers.
  const UNKNOWN: Self::State;

  /// The changes not alerted yet.
  fn state_changes() -> &'static StateChanges<Self::State>;

  /// The resources of the type in the all resources cache.
  fn cache(
    all: &AllResourcesById,
  ) -> &HashMap<String, Resource<Self::Config, Self::Info>>;

  /// Whether a deploy of it is in progress.
  #[allow(clippy::ptr_arg)]
  fn deploying(id: &String) -> impl Future<Output = bool> + Send;

  /// Whether it sends state change alerts.
  fn send_alerts(
    resource: &Resource<Self::Config, Self::Info>,
  ) -> bool;

  /// Its Swarm and Server ids.
  fn host(
    resource: &Resource<Self::Config, Self::Info>,
  ) -> (&str, &str);

  /// The alert of a state change.
  fn state_change_data(
    change: StateChangeAlert<Self::State>,
  ) -> AlertData;
}

/// A lifecycle state change, with what its alert shows.
struct StateChangeAlert<S> {
  id: String,
  name: String,
  swarm_id: Option<String>,
  swarm_name: Option<String>,
  server_id: Option<String>,
  server_name: Option<String>,
  from: S,
  to: S,
}

/// Queues the lifecycle state change from `prev` to `curr`, if any,
/// for the state change alert. Called as the status is written to
/// the cache.
async fn record_state_change<R: LifecycleAlerts>(
  id: &String,
  prev: Option<R::State>,
  curr: R::State,
) {
  let Some(change) = state_change(id, prev, curr, R::UNKNOWN) else {
    return;
  };
  // The changes caused by Komodo's own actions (a deploy taking the
  // containers / services down and up again, a Stop / Start /
  // Destroy run from Komodo) aren't worth an alert.
  if R::busy(id).await.unwrap_or_default() {
    return;
  }
  R::state_changes().push(change);
}

/// [record_state_change] for a Deployment status written to the cache.
pub async fn record_deployment_state_change(
  history: &History<CachedDeploymentStatus, DeploymentState>,
) {
  record_state_change::<Deployment>(
    &history.curr.id,
    history.prev,
    history.curr.lifecycle_state,
  )
  .await
}

/// [record_state_change] for a Stack status written to the cache.
pub async fn record_stack_state_change(
  history: &History<CachedStackStatus, StackState>,
) {
  record_state_change::<Stack>(
    &history.curr.id,
    history.prev,
    history.curr.lifecycle_state,
  )
  .await
}

/// The alerts for the queued lifecycle state changes, taken off the
/// queue. They compare the lifecycle state (ignoring healthcheck
/// results): healthcheck failures are covered by the unhealthy
/// alerts.
async fn state_change_alerts<R: LifecycleAlerts>(
  ts: i64,
  swarm_names: &HashMap<String, String>,
  server_names: &HashMap<String, String>,
  in_maintenance: &InMaintenance,
  all: &AllResourcesById,
) -> Vec<Alert> {
  let mut alerts = Vec::new();
  for StateChange { id, from, to } in R::state_changes().take() {
    let Some(resource) = cached::<R>(R::cache(all), &id).await else {
      continue;
    };
    let (swarm_id, server_id) = R::host(&resource);
    if !R::send_alerts(&resource)
      || in_maintenance.host(swarm_id, server_id)
    {
      continue;
    }
    let data = R::state_change_data(StateChangeAlert {
      swarm_name: swarm_names.get(swarm_id).cloned(),
      swarm_id: optional_string(swarm_id),
      server_name: server_names.get(server_id).cloned(),
      server_id: optional_string(server_id),
      id,
      name: resource.name.clone(),
      from,
      to,
    });
    alerts.push(Alert {
      id: Default::default(),
      level: SeverityLevel::Warning,
      resolved: true,
      resolved_ts: ts.into(),
      target: R::resource_target(resource.id.clone()),
      data,
      ts,
    });
  }
  alerts
}

/// Sends the state change alerts, and records them (resolved).
async fn send_state_change_alerts<R: LifecycleAlerts>(
  alerts: Vec<Alert>,
) {
  if alerts.is_empty() {
    return;
  }
  send_alerts(&alerts).await;
  if let Err(e) = db_client().alerts.insert_many(alerts).await {
    error!(
      "failed to record {} status alerts to db | {e:#}",
      R::resource_type()
    );
  }
}

/// A change of a Deployment / Stack lifecycle state.
#[derive(Debug, Clone, PartialEq)]
struct StateChange<S> {
  id: String,
  from: S,
  to: S,
}

/// The lifecycle state changes not yet alerted. A refresh queues the
/// change it writes to the status cache, and the alert check takes it
/// off, so each one is alerted exactly once: not again by a later
/// check which sees the same status (eg. while the next refresh of its
/// Server / Swarm is held up), and not missed when another refresh
/// writes over it before a check runs.
struct StateChanges<S> {
  changes: Mutex<Vec<StateChange<S>>>,
}

impl<S> StateChanges<S> {
  const fn new() -> Self {
    Self {
      changes: Mutex::new(Vec::new()),
    }
  }

  fn push(&self, change: StateChange<S>) {
    self.changes.lock().unwrap().push(change);
  }

  /// Takes every queued change, in the order they happened.
  fn take(&self) -> Vec<StateChange<S>> {
    std::mem::take(&mut *self.changes.lock().unwrap())
  }
}

/// The state change from `prev` to `curr` to alert on, if any. None
/// without a previous state, or when either is `unknown`: that happens
/// while the Server / Swarm is unreachable, which its own alert covers.
fn state_change<S: Copy + PartialEq>(
  id: &str,
  prev: Option<S>,
  curr: S,
  unknown: S,
) -> Option<StateChange<S>> {
  let prev = prev?;
  (prev != curr && prev != unknown && curr != unknown).then(|| {
    StateChange {
      id: id.to_string(),
      from: prev,
      to: curr,
    }
  })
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

/// Every unresolved alert, read once per [check_alerts] for the
/// four checks, which each look up the alerts of their own targets.
#[derive(Default)]
struct OpenAlerts {
  /// By target and alert type, but the Server disk alerts.
  alerts: OpenAlertMap,
  /// The Server disk alerts, by target and mount path.
  disks: OpenAlertMap<PathBuf>,
}

impl OpenAlerts {
  /// The open alert of the target of this type.
  fn get(
    &self,
    target: &ResourceTarget,
    variant: AlertDataVariant,
  ) -> Option<&Alert> {
    self.alerts.get(target)?.get(&variant)
  }
}

async fn get_open_alerts() -> anyhow::Result<OpenAlerts> {
  let alerts = find_collect(
    &db_client().alerts,
    doc! { "resolved": false },
    None,
  )
  .await
  .context("failed to get open alerts from db")?;

  let mut open = OpenAlerts::default();

  for alert in alerts {
    match &alert.data {
      AlertData::ServerDisk { path, .. } => {
        open
          .disks
          .entry(alert.target.clone())
          .or_default()
          .insert(path.to_owned(), alert);
      }
      _ => {
        open
          .alerts
          .entry(alert.target.clone())
          .or_default()
          .insert((&alert.data).into(), alert);
      }
    }
  }

  Ok(open)
}

/// Whether two errors read the same ([Serror] has no `PartialEq`).
fn same_error(a: Option<&Serror>, b: Option<&Serror>) -> bool {
  match (a, b) {
    (None, None) => true,
    (Some(a), Some(b)) => a.error == b.error && a.trace == b.trace,
    _ => false,
  }
}

/// The open ServerUnreachable / ServerDockerUnavailable /
/// SwarmUnhealthy alert with `err` as its error, or None when that is
/// already its error: while a Server / its Docker / a Swarm is down
/// it's the same error tick after tick, which isn't worth rewriting
/// the alert document each tick.
fn with_error(alert: &Alert, err: Option<&Serror>) -> Option<Alert> {
  let (AlertData::ServerUnreachable { err: current, .. }
  | AlertData::ServerDockerUnavailable { err: current, .. }
  | AlertData::SwarmUnhealthy { err: current, .. }) = &alert.data
  else {
    error!(
      "got incorrect alert data in an unreachable / unhealthy handler. got {:?}",
      alert.data
    );
    return None;
  };
  if same_error(current.as_ref(), err) {
    return None;
  }
  let mut alert = alert.clone();
  if let AlertData::ServerUnreachable { err: current, .. }
  | AlertData::ServerDockerUnavailable { err: current, .. }
  | AlertData::SwarmUnhealthy { err: current, .. } =
    &mut alert.data
  {
    *current = err.cloned();
  }
  Some(alert)
}

/// The Deployment / Stack from the all resources cache (reloaded
/// after every write, and every 15 s), or from the database when it
/// isn't cached yet. The checks only read its name and config flags,
/// every tick for each unhealthy one, which isn't worth a database
/// read each time.
async fn cached<'a, T: KomodoResource>(
  cache: &'a HashMap<String, Resource<T::Config, T::Info>>,
  id: &str,
) -> Option<Cow<'a, Resource<T::Config, T::Info>>> {
  if let Some(resource) = cache.get(id) {
    return Some(Cow::Borrowed(resource));
  }
  resource::get::<T>(id)
    .await
    .inspect_err(|e| {
      error!(
        "Failed to get {} {id} from db | {e:#}",
        T::resource_type()
      )
    })
    .ok()
    .map(Cow::Owned)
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
    let updates = alerts
      .iter()
      .map(|(alert, _)| alert_update(alert))
      .filter_map(|update| match update {
        Ok(update) => Some(update),
        Err(e) => {
          warn!("failed to generate bulk update for alert | {e:#}");
          None
        }
      })
      .collect::<Vec<_>>();

    let res = bulk_update::bulk_update(
      &db_client().db,
      Alert::default_collection_name(),
      &updates,
      false,
    )
    .await
    .context("failed to bulk update alerts")?;
    // The command succeeds with the refused updates listed in its
    // reply, which the driver returns as a success.
    check_bulk_write_result(&res)
      .context("failed to update some alerts")?;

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
    error!("failed to update alerts on db | {e:#}");
  }
}

/// The update of an open alert on a tick: its data and level, which
/// are all a tick changes. Not the whole alert, whose `_id` some
/// backends refuse to `$set`, even to the same value.
fn alert_update(alert: &Alert) -> anyhow::Result<BulkUpdate> {
  Ok(BulkUpdate {
    query: doc! {
      "_id": ObjectId::from_str(&alert.id)
        .context("failed to convert alert id to ObjectId")?
    },
    update: doc! {
      "$set": {
        "data": to_bson(&alert.data)
          .context("failed to convert alert data to bson")?,
        "level": to_bson(&alert.level)
          .context("failed to convert alert level to bson")?,
      }
    },
  })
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
  use komodo_client::entities::deployment::DeploymentState;

  use super::*;

  #[test]
  fn errors_compare_by_text_and_trace() {
    let e = |error: &str, trace: &[&str]| Serror {
      error: error.to_string(),
      trace: trace.iter().map(|t| t.to_string()).collect(),
    };
    let refused = e("Failed to connect", &["connection refused"]);
    assert!(same_error(None, None));
    assert!(same_error(Some(&refused), Some(&refused.clone())));
    assert!(!same_error(Some(&refused), None));
    assert!(!same_error(
      Some(&refused),
      Some(&e("Failed to connect", &["timed out"]))
    ));
    assert!(!same_error(
      Some(&refused),
      Some(&e("Failed to log in", &["connection refused"]))
    ));
  }

  #[test]
  fn unreachable_alerts_are_rewritten_only_for_a_new_error() {
    let refused = Serror {
      error: String::from("Failed to connect"),
      trace: vec![String::from("connection refused")],
    };
    let timed_out = Serror {
      error: String::from("Failed to connect"),
      trace: vec![String::from("timed out")],
    };
    let alert = Alert {
      data: AlertData::ServerUnreachable {
        id: String::from("server-id"),
        name: String::from("web-1"),
        region: None,
        err: Some(refused.clone()),
      },
      ..Default::default()
    };
    assert!(with_error(&alert, Some(&refused)).is_none());
    let updated = with_error(&alert, Some(&timed_out)).unwrap();
    let AlertData::ServerUnreachable { name, err, .. } = updated.data
    else {
      panic!("expected ServerUnreachable");
    };
    assert_eq!(name, "web-1");
    assert!(same_error(err.as_ref(), Some(&timed_out)));

    let alert = Alert {
      data: AlertData::SwarmUnhealthy {
        id: String::from("swarm-id"),
        name: String::from("prod"),
        err: None,
      },
      ..Default::default()
    };
    assert!(with_error(&alert, None).is_none());
    assert!(with_error(&alert, Some(&refused)).is_some());
  }

  /// On a real MongoDB: the tick's update applies, and a statement
  /// the server refuses comes back in the reply of a command which
  /// succeeds, which the check reports.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn refused_alert_updates_are_reported_on_mongodb() {
    let db =
      crate::helpers::index_use::live_database("alert_updates").await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let mut alert = Alert {
      level: SeverityLevel::Warning,
      data: AlertData::None {},
      ..Default::default()
    };
    alert.id = client
      .alerts
      .insert_one(&alert)
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap()
      .to_hex();
    let id = ObjectId::from_str(&alert.id).unwrap();
    alert.level = SeverityLevel::Critical;
    let res = bulk_update::bulk_update(
      &db,
      Alert::default_collection_name(),
      &[alert_update(&alert).unwrap()],
      false,
    )
    .await
    .unwrap();
    check_bulk_write_result(&res).unwrap();
    let stored =
      client.alerts.find_one(doc! { "_id": id }).await.unwrap();
    assert_eq!(stored.unwrap().level, SeverityLevel::Critical);

    let refused = BulkUpdate {
      query: doc! { "_id": id },
      update: doc! { "$set": { "_id": ObjectId::new() } },
    };
    let res = bulk_update::bulk_update(
      &db,
      Alert::default_collection_name(),
      &[refused],
      false,
    )
    .await
    .unwrap();
    assert!(check_bulk_write_result(&res).is_err(), "{res}");
    db.drop().await.unwrap();
  }

  /// A tick sets what it changes of an open alert: never its `_id`.
  #[test]
  fn alert_updates_set_the_data_and_level_only() {
    let alert = Alert {
      id: ObjectId::new().to_hex(),
      level: SeverityLevel::Critical,
      data: AlertData::None {},
      ..Default::default()
    };
    let update = alert_update(&alert).unwrap();
    assert_eq!(
      update.query,
      doc! { "_id": ObjectId::from_str(&alert.id).unwrap() }
    );
    let set = update.update.get_document("$set").unwrap();
    assert_eq!(set.keys().collect::<Vec<_>>(), ["data", "level"]);
    assert!(alert_update(&Alert::default()).is_err());
  }

  #[tokio::test]
  async fn cached_resources_are_borrowed() {
    use komodo_client::entities::stack::Stack;
    let stacks = HashMap::from([(
      String::from("stack-id"),
      Stack {
        id: String::from("stack-id"),
        ..Default::default()
      },
    )]);
    // No database read (there is no database in the tests).
    assert!(matches!(
      cached::<Stack>(&stacks, "stack-id").await,
      Some(Cow::Borrowed(stack)) if stack.id == "stack-id"
    ));
  }

  #[tokio::test]
  async fn deployment_state_changes_are_alerted_once() {
    use komodo_client::entities::deployment::DeploymentConfig;
    let id = String::from("state-change-deployment");
    let all = AllResourcesById {
      deployments: HashMap::from([(
        id.clone(),
        Deployment {
          id: id.clone(),
          name: String::from("api"),
          config: DeploymentConfig {
            server_id: String::from("server-id"),
            send_alerts: true,
            ..Default::default()
          },
          ..Default::default()
        },
      )]),
      ..Default::default()
    };
    let server_names = HashMap::from([(
      String::from("server-id"),
      String::from("web-1"),
    )]);
    let swarm_names = HashMap::new();
    let in_maintenance = InMaintenance::default();
    let alerts = || {
      state_change_alerts::<Deployment>(
        1,
        &swarm_names,
        &server_names,
        &in_maintenance,
        &all,
      )
    };

    record_state_change::<Deployment>(
      &id,
      Some(DeploymentState::Running),
      DeploymentState::Exited,
    )
    .await;
    // The Server became unreachable: its own alert covers it.
    record_state_change::<Deployment>(
      &id,
      Some(DeploymentState::Exited),
      DeploymentState::Unknown,
    )
    .await;

    let alerts_now = alerts().await;
    assert_eq!(alerts_now.len(), 1);
    assert_eq!(alerts_now[0].target, ResourceTarget::Deployment(id));
    let AlertData::ContainerStateChange {
      name,
      server_name,
      server_id,
      swarm_id,
      from,
      to,
      ..
    } = &alerts_now[0].data
    else {
      panic!("expected ContainerStateChange");
    };
    assert_eq!(name, "api");
    assert_eq!(server_name.as_deref(), Some("web-1"));
    assert_eq!(server_id.as_deref(), Some("server-id"));
    assert_eq!(swarm_id, &None);
    assert_eq!(
      (*from, *to),
      (DeploymentState::Running, DeploymentState::Exited)
    );
    // Taken off the queue.
    assert!(alerts().await.is_empty());
  }

  #[test]
  fn state_changes_skip_unknown_and_unchanged() {
    use DeploymentState::*;
    let change = |prev, curr| state_change("d", prev, curr, Unknown);
    assert_eq!(
      change(Some(Running), Exited),
      Some(StateChange {
        id: String::from("d"),
        from: Running,
        to: Exited,
      })
    );
    assert_eq!(change(None, Running), None);
    assert_eq!(change(Some(Running), Running), None);
    assert_eq!(change(Some(Unknown), Running), None);
    assert_eq!(change(Some(Running), Unknown), None);
  }

  #[test]
  fn state_changes_are_taken_once_in_order() {
    let changes = StateChanges::new();
    let change = |from, to| StateChange {
      id: String::from("d"),
      from,
      to,
    };
    changes.push(change(
      DeploymentState::Running,
      DeploymentState::Exited,
    ));
    changes.push(change(
      DeploymentState::Exited,
      DeploymentState::Running,
    ));
    assert_eq!(
      changes.take(),
      [
        change(DeploymentState::Running, DeploymentState::Exited),
        change(DeploymentState::Exited, DeploymentState::Running),
      ]
    );
    // Taken off, so a later check doesn't alert them again.
    assert!(changes.take().is_empty());
  }

  #[test]
  fn deployments_and_stacks_follow_their_hosts_maintenance() {
    use komodo_client::entities::{
      MaintenanceScheduleType, MaintenanceWindow,
      server::ServerConfig,
    };
    let always = MaintenanceWindow {
      name: String::from("always"),
      description: String::new(),
      schedule_type: MaintenanceScheduleType::Daily,
      day_of_week: String::new(),
      date: String::new(),
      hour: 0,
      minute: 0,
      duration_minutes: 24 * 60,
      timezone: String::from("UTC"),
      enabled: true,
    };
    let server = |id: &str, windows: Vec<MaintenanceWindow>| {
      (
        id.to_string(),
        Server {
          id: id.to_string(),
          config: ServerConfig {
            maintenance_windows: windows,
            ..Default::default()
          },
          ..Default::default()
        },
      )
    };
    let servers = HashMap::from([
      server("down", vec![always]),
      server("up", Vec::new()),
    ]);
    let in_maintenance = InMaintenance::new(
      &servers,
      &HashMap::new(),
      komodo_timestamp(),
    );
    assert!(in_maintenance.host("", "down"));
    assert!(!in_maintenance.host("", "up"));

    let in_maintenance = InMaintenance {
      servers: HashSet::from([String::from("server")]),
      swarms: HashSet::from([String::from("swarm")]),
    };
    assert!(in_maintenance.host("swarm", ""));
    // The Swarm takes precedence over a leftover Server id.
    assert!(!in_maintenance.host("other", "server"));
    assert!(in_maintenance.host("swarm", "other"));
  }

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
