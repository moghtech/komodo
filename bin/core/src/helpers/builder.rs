use std::{collections::HashMap, time::Duration};

use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::{doc, oid::ObjectId};
use formatting::muted;
use futures_util::{StreamExt, stream::FuturesOrdered};
use komodo_client::entities::{
  Operation, ResourceTarget, Version,
  alert::{Alert, AlertData, SeverityLevel},
  builder::{AwsBuilderConfig, Builder, BuilderConfig},
  komodo_timestamp,
  server::{Server, ServerState},
  update::{Log, Update, UpdateStatus},
};
use periphery_client::api::{self, GetVersionResponse};
use tokio::sync::{
  Mutex,
  broadcast::{self, error::RecvError},
};
use tokio_util::sync::CancellationToken;

use crate::{
  alert::send_alerts,
  cloud::{
    BuildCleanupData,
    aws::ec2::{
      Ec2Instance, launch_ec2_instance, spawn_terminate_ec2_instance,
      terminate_on_err,
    },
  },
  connection::{PeripheryConnectionArgs, url_builder_passkey},
  helpers::{
    query::latest_run,
    update::{UpdateRun, update_update},
  },
  periphery::PeripheryClient,
  resource::{self, set_build_state, set_repo_state},
  state::{builder_usage_cache, server_status_cache},
};

use super::{channel::BroadcastChannel, periphery_client};

const BUILDER_POLL_RATE_SECS: u64 = 2;
const BUILDER_POLL_MAX_TRIES: usize = 60;

#[instrument(
  "ConnectBuilderPeriphery",
  skip_all,
  fields(
    resource_name,
    builder_id = builder.id,
    update_id = update.as_ref().map(|u| u.id.as_str())
  )
)]
pub async fn connect_builder_periphery(
  resource_name: String,
  version: Option<Version>,
  builder: Builder,
  update: Option<&mut Update>,
) -> anyhow::Result<(PeripheryClient, BuildCleanupData)> {
  match builder.config {
    BuilderConfig::Aws(config) => {
      get_aws_builder(&resource_name, version, config, update).await
    }
    BuilderConfig::Url(config) => {
      if config.address.is_empty() {
        return Err(anyhow!(
          "Builder has not yet configured an address"
        ));
      }
      let passkey = url_builder_passkey(&builder.id, &config)?;
      // Builder id no good because it may be active for multiple connections.
      let periphery = PeripheryClient::new(
        PeripheryConnectionArgs::from_url_builder(
          &ObjectId::new().to_hex(),
          &config,
          &passkey,
        ),
        config.insecure_tls,
      )
      .await?;
      drop(passkey);
      // Poll for connection to be estalished
      let mut err = None;
      for _ in 0..10 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        match periphery
          .health_check()
          .await
          .context("Url Builder failed health check")
        {
          Ok(_) => return Ok((periphery, BuildCleanupData::Url)),
          Err(e) => err = Some(e),
        };
      }
      // Never became healthy, clean up the connection loop.
      periphery.cleanup().await;
      Err(err.context("Missing error")?)
    }
    BuilderConfig::Server(config) => {
      if config.server_ids.is_empty() {
        return Err(anyhow!(
          "Server Builder has no configured Servers"
        ));
      }

      // Short path for single configured builder
      if config.server_ids.len() == 1 {
        let server =
          resource::get_stored::<Server>(&config.server_ids[0])
            .await?;
        let periphery = periphery_client(&server).await?;
        return Ok((periphery, BuildCleanupData::Server(None)));
      }

      // Get filtered list of available Servers
      let server_status_cache = server_status_cache();
      let available_server_ids = config
        .server_ids
        .iter()
        .map(|server_id| async move {
          server_status_cache
            .get(server_id)
            .await
            .map(|s| matches!(s.state, ServerState::Ok))
            .unwrap_or_default()
            .then_some(server_id)
        })
        .collect::<FuturesOrdered<_>>()
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

      let usage = builder_usage_cache()
        .get_or_insert_default(&builder.id)
        .await;
      let selected = usage
        .select(&available_server_ids)
        .await
        .context("Server builder has no available servers")?
        .to_string();

      let res = async {
        let server =
          resource::get_stored::<Server>(&selected).await?;
        periphery_client(&server).await
      }
      .await;

      match res {
        // Store the builder id so cleanup releases the server
        // from the correct builder_usage_cache entry.
        Ok(periphery) => Ok((
          periphery,
          BuildCleanupData::Server(Some(builder.id.clone())),
        )),
        Err(e) => {
          // The usage count was incremented by `select`,
          // release it since the build will not run there.
          usage.release(&selected).await;
          Err(e)
        }
      }
    }
  }
}

#[instrument(
  "GetAwsBuilder",
  skip_all,
  fields(
    resource_name,
    update_id = update.as_ref().map(|u| u.id.as_str()),
  )
)]
async fn get_aws_builder(
  resource_name: &str,
  version: Option<Version>,
  config: AwsBuilderConfig,
  update: Option<&mut Update>,
) -> anyhow::Result<(PeripheryClient, BuildCleanupData)> {
  let start_create_ts = komodo_timestamp();

  let version = version.map(|v| format!("-v{v}")).unwrap_or_default();
  let instance_name = format!("BUILDER-{resource_name}{version}");
  // Terminates the instance itself when it fails after the launch.
  let Ec2Instance { instance_id, ip } =
    launch_ec2_instance(&instance_name, &config).await?;

  // Every step from here runs with the instance up. On any error it
  // is terminated before returning, since the caller only gets the
  // cleanup data (with the instance id) on success.
  let region = config.region.clone();
  let periphery = terminate_on_err(
    &instance_id,
    connect_aws_builder_periphery(
      &instance_id,
      &ip,
      &config,
      start_create_ts,
      update,
    ),
    |instance_id| spawn_terminate_ec2_instance(region, instance_id),
  )
  .await
  .context("Failed to start a usable builder")?;

  Ok((
    periphery,
    BuildCleanupData::Aws {
      instance_id,
      region: config.region,
    },
  ))
}

/// Records the launched instance on the Update and waits for
/// Periphery on it to answer. The Update writes only report
/// progress, so they warn instead of failing the build (which would
/// terminate a working instance).
async fn connect_aws_builder_periphery(
  instance_id: &str,
  ip: &str,
  config: &AwsBuilderConfig,
  start_create_ts: i64,
  mut update: Option<&mut Update>,
) -> anyhow::Result<PeripheryClient> {
  if let Some(update) = update.as_deref_mut() {
    update.logs.push(Log {
      stage: "Start Build Instance".to_string(),
      success: true,
      stdout: start_aws_builder_log(instance_id, ip, config),
      start_ts: start_create_ts,
      end_ts: komodo_timestamp(),
      ..Default::default()
    });
    write_progress(update).await;
  }

  let protocol = if config.use_https { "wss" } else { "ws" };

  let periphery_address =
    format!("{protocol}://{ip}:{}", config.port);
  let periphery = PeripheryClient::new(
    PeripheryConnectionArgs::from_aws_builder(
      &ObjectId::new().to_hex(),
      &periphery_address,
      config,
    ),
    config.insecure_tls,
  )
  .await?;

  let start_connect_ts = komodo_timestamp();
  let mut last_error =
    anyhow!("Periphery on the builder never answered");
  for _ in 0..BUILDER_POLL_MAX_TRIES {
    match periphery.request(api::GetVersion {}).await {
      Ok(GetVersionResponse { version }) => {
        if let Some(update) = update.as_deref_mut() {
          update.logs.push(Log {
            stage: "Build instance connected".to_string(),
            success: true,
            stdout: format!(
              "established contact with periphery on builder\nperiphery version: v{version}"
            ),
            start_ts: start_connect_ts,
            end_ts: komodo_timestamp(),
            ..Default::default()
          });
          write_progress(update).await;
        }
        return Ok(periphery);
      }
      Err(e) => last_error = e,
    }
    tokio::time::sleep(Duration::from_secs(BUILDER_POLL_RATE_SECS))
      .await;
  }

  // Clean up the periphery connection loop for the unusable builder.
  periphery.cleanup().await;

  Err(
    last_error.context("failed to reach periphery client on builder"),
  )
}

async fn write_progress(update: &Update) {
  if let Err(e) = update_update(update.clone()).await {
    warn!(
      "Failed to write builder progress to Update {} | {e:#}",
      update.id
    );
  }
}

#[instrument(
  "CleanupBuilderInstance",
  skip_all,
  fields(update_id = update.id)
)]
pub async fn cleanup_builder_instance(
  periphery: PeripheryClient,
  cleanup_data: BuildCleanupData,
  update: &mut Update,
) {
  match cleanup_data {
    BuildCleanupData::Server(None) => {
      // Nothing to clean up
    }
    BuildCleanupData::Server(Some(builder_id)) => {
      // Release periphery (server) id from builder
      builder_usage_cache()
        .get_or_insert_default(&builder_id)
        .await
        .release(&periphery.id)
        .await
    }
    BuildCleanupData::Url => {
      periphery.cleanup().await;
    }
    BuildCleanupData::Aws {
      instance_id,
      region,
    } => {
      periphery.cleanup().await;
      spawn_terminate_ec2_instance(region, instance_id.clone());
      update.push_simple_log(
        "terminate instance",
        format!("termination queued for instance id {instance_id}"),
      );
    }
  }
}

pub fn start_aws_builder_log(
  instance_id: &str,
  ip: &str,
  config: &AwsBuilderConfig,
) -> String {
  let AwsBuilderConfig {
    ami_id,
    instance_type,
    volume_gb,
    subnet_id,
    assign_public_ip,
    security_group_ids,
    use_public_ip,
    use_https,
    ..
  } = config;

  let readable_sec_group_ids = security_group_ids.join(", ");

  [
    format!("{}: {instance_id}", muted("instance id")),
    format!("{}: {ip}", muted("ip")),
    format!("{}: {ami_id}", muted("ami id")),
    format!("{}: {instance_type}", muted("instance type")),
    format!("{}: {volume_gb} GB", muted("volume size")),
    format!("{}: {subnet_id}", muted("subnet id")),
    format!("{}: {readable_sec_group_ids}", muted("security groups")),
    format!("{}: {assign_public_ip}", muted("assign public ip")),
    format!("{}: {use_public_ip}", muted("use public ip")),
    format!("{}: {use_https}", muted("use https")),
  ]
  .join("\n")
}

/// What RunBuild and BuildRepo share around their builder: the
/// listener for their cancel, and racing each step against it.
/// Dropping it (on any return) stops the listener.
pub struct BuilderRun {
  receiver: Option<broadcast::Receiver<(String, Update)>>,
  /// Set once a cancel of the run was acknowledged.
  cancelled: CancellationToken,
  /// Set when the run ends, stopping the listener.
  done: CancellationToken,
}

impl BuilderRun {
  /// Subscribes to the run's cancel channel. Called before the
  /// target is marked busy: a cancel request goes by that mark, and
  /// a broadcast receiver only gets what is sent after it subscribed,
  /// so a cancel sent in between would be lost.
  pub fn subscribe(
    channel: &BroadcastChannel<(String, Update)>,
  ) -> BuilderRun {
    BuilderRun {
      receiver: Some(channel.receiver.resubscribe()),
      cancelled: CancellationToken::new(),
      done: CancellationToken::new(),
    }
  }

  /// Spawns the listener for the cancels of `target_id`, until the
  /// run ends. `acknowledge` records a cancel on the cancel's Update
  /// and says whether it cancels the run.
  pub fn listen(
    &mut self,
    target_id: String,
    acknowledge: fn(&mut Update) -> bool,
  ) {
    let Some(mut receiver) = self.receiver.take() else {
      return;
    };
    let cancelled = self.cancelled.clone();
    let done = self.done.clone();
    tokio::spawn(async move {
      loop {
        let (id, mut update) = tokio::select! {
          _ = done.cancelled() => return,
          res = receiver.recv() => match res {
            Ok(cancel) => cancel,
            // Missed messages can't be read again, but the
            // cancels sent after them still can.
            Err(RecvError::Lagged(_)) => continue,
            Err(RecvError::Closed) => return,
          },
        };
        if id != target_id {
          continue;
        }
        let cancel = acknowledge(&mut update);
        update.finalize();
        let update_id = update.id.clone();
        if let Err(e) = update_update(update).await {
          warn!("Failed to modify Update {update_id} on db | {e:#}");
        }
        if cancel {
          cancelled.cancel();
          return;
        }
      }
    });
  }

  /// Runs `step`, unless the run is cancelled first (`None`).
  pub async fn race<T>(
    &self,
    step: impl Future<Output = T>,
  ) -> Option<T> {
    tokio::select! {
      res = step => Some(res),
      _ = self.cancelled.cancelled() => None,
    }
  }
}

impl Drop for BuilderRun {
  fn drop(&mut self) {
    self.done.cancel();
  }
}

/// Ends a builder run (RunBuild / BuildRepo): finalizes its Update,
/// records the state of its `target` and writes the Update. A failed
/// run which wasn't `cancelled` raises `failure_alert`. The builder is
/// cleaned up before, by the caller.
pub async fn end_builder_run(
  mut update: Update,
  target: &ResourceTarget,
  cancelled: bool,
  failure_alert: AlertData,
) -> anyhow::Result<Update> {
  update.finalize();
  // Before the final broadcast, which clients requery the state on.
  match target {
    ResourceTarget::Build(id) => {
      set_build_state(id, &update, cancelled).await
    }
    ResourceTarget::Repo(id) => {
      set_repo_state(id, &update, cancelled).await
    }
    _ => {}
  }
  update_update(update.clone()).await?;
  if !update.success && !cancelled {
    let alert = Alert {
      id: Default::default(),
      target: update.target.clone(),
      ts: komodo_timestamp(),
      resolved_ts: Some(komodo_timestamp()),
      resolved: true,
      level: SeverityLevel::Warning,
      data: failure_alert,
    };
    tokio::spawn(async move { send_alerts(&[alert]).await });
  }
  Ok(update)
}

/// Refuses a CancelBuild / CancelRepoBuild before its Update is
/// stored, when there is nothing to cancel: the latest `run` of the
/// `target` isn't in progress, or a newer `cancel` of it which didn't
/// fail exists already. A failed cancel (eg. one sent while nothing
/// was building) cancelled nothing, so it doesn't count.
/// `noun` names the run in the messages ("Build", "Repo build").
pub async fn validate_cancel_run(
  target: &ResourceTarget,
  run: Operation,
  cancel: Operation,
  noun: &'static str,
) -> anyhow::Result<()> {
  let (variant, id) = target.extract_variant_id();
  let (run, cancel) = tokio::try_join!(
    latest_run(variant, id, run, doc! {}),
    latest_run(variant, id, cancel, doc! { "success": true }),
  )
  .context("Failed to query the latest run and cancel")?;
  match cancel_refusal(noun, run.as_ref(), cancel.as_ref()) {
    None => Ok(()),
    Some(refusal) => Err(refusal.into()),
  }
}

/// Why a cancel has nothing to do. The request conflicts with the
/// state of the run: the execute API answers it with `409`.
#[derive(Debug, PartialEq)]
pub enum CancelRefusal {
  NothingInProgress(&'static str),
  AlreadyCancelled(&'static str),
}

impl std::fmt::Display for CancelRefusal {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      CancelRefusal::NothingInProgress(noun) => {
        write!(f, "No {} in progress", noun.to_lowercase())
      }
      CancelRefusal::AlreadyCancelled(noun) => {
        write!(f, "{noun} has already been cancelled")
      }
    }
  }
}

impl std::error::Error for CancelRefusal {}

/// Why a cancel has nothing to do, from the latest run and the
/// latest cancel which didn't fail.
fn cancel_refusal(
  noun: &'static str,
  latest_run: Option<&UpdateRun>,
  latest_cancel: Option<&UpdateRun>,
) -> Option<CancelRefusal> {
  let Some(run) =
    latest_run.filter(|run| run.status == UpdateStatus::InProgress)
  else {
    return Some(CancelRefusal::NothingInProgress(noun));
  };
  match latest_cancel {
    Some(cancel) if cancel.start_ts > run.start_ts => {
      Some(CancelRefusal::AlreadyCancelled(noun))
    }
    _ => None,
  }
}

#[derive(Default)]
pub struct BuilderUsage(Mutex<HashMap<String, usize>>);

impl BuilderUsage {
  pub async fn select<'a>(
    &self,
    available: &'a [&String],
  ) -> Option<&'a str> {
    let mut lock = self.0.lock().await;
    let selected = *available.iter().min_by_key(|key| {
      lock.get(key.as_str()).copied().unwrap_or(0)
    })?;
    *lock.entry(selected.clone()).or_insert(0) += 1;
    Some(selected.as_str())
  }

  pub async fn release(&self, key: &str) {
    let mut lock = self.0.lock().await;
    if let Some(count) = lock.get_mut(key)
      && *count > 0
    {
      *count -= 1;
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn update(start_ts: i64, status: UpdateStatus) -> UpdateRun {
    UpdateRun {
      start_ts,
      status,
      success: true,
      ..Default::default()
    }
  }

  /// The receiver exists from `subscribe`, before the target is
  /// marked busy, so a cancel sent before the listener is spawned
  /// still reaches it.
  #[tokio::test]
  async fn a_cancel_sent_before_listening_is_kept() {
    let channel = BroadcastChannel::new(10);
    let mut run = BuilderRun::subscribe(&channel);
    channel
      .sender
      .lock()
      .await
      .send((String::from("build-1"), Update::default()))
      .unwrap();
    let receiver = run.receiver.as_mut().unwrap();
    assert_eq!(receiver.try_recv().unwrap().0, "build-1");
  }

  #[tokio::test]
  async fn a_cancel_ends_the_race_and_the_end_stops_listening() {
    let channel = BroadcastChannel::new(10);
    let run = BuilderRun::subscribe(&channel);
    assert_eq!(run.race(async { 1 }).await, Some(1));
    run.cancelled.cancel();
    assert_eq!(run.race(std::future::pending::<u8>()).await, None);
    let done = run.done.clone();
    assert!(!done.is_cancelled());
    drop(run);
    assert!(done.is_cancelled());
  }

  #[test]
  fn only_a_newer_cancel_of_a_running_build_refuses() {
    let running = update(2, UpdateStatus::InProgress);
    let finished = update(2, UpdateStatus::Complete);
    let older_cancel = update(1, UpdateStatus::Complete);
    let newer_cancel = update(3, UpdateStatus::Complete);
    let refusal = |run, cancel| cancel_refusal("Build", run, cancel);
    let nothing = Some(CancelRefusal::NothingInProgress("Build"));
    assert_eq!(refusal(None, None), nothing);
    assert_eq!(refusal(Some(&finished), None), nothing);
    assert_eq!(refusal(Some(&running), None), None);
    assert_eq!(refusal(Some(&running), Some(&older_cancel)), None);
    assert_eq!(
      refusal(Some(&running), Some(&newer_cancel)),
      Some(CancelRefusal::AlreadyCancelled("Build"))
    );
    // A finished build is not cancellable, cancelled or not.
    assert_eq!(
      refusal(Some(&finished), Some(&newer_cancel)),
      nothing
    );
    assert_eq!(
      CancelRefusal::NothingInProgress("Repo build").to_string(),
      "No repo build in progress"
    );
    assert_eq!(
      CancelRefusal::AlreadyCancelled("Build").to_string(),
      "Build has already been cancelled"
    );
  }
}
