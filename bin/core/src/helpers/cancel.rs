//! What the cancel executions share: refusing a cancel which has
//! nothing to cancel ([validate_cancel_run]), and the cancels of a
//! deploy ([DeployCancels]). A build's are in
//! [BuilderRun](super::builder::BuilderRun).

use std::{
  collections::HashMap,
  sync::{Mutex, MutexGuard, OnceLock, PoisonError},
  time::Duration,
};

use anyhow::Context;
use database::mungos::mongodb::bson::{Document, doc};
use formatting::format_serror;
use komodo_client::entities::{
  Operation, ResourceTarget, all_logs_success,
  update::{Update, UpdateStatus},
};
use mogh_resolver::HasResponse;
use periphery_client::api;
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::broadcast::{
  self,
  error::{RecvError, TryRecvError},
};
use uuid::Uuid;

use crate::{
  helpers::{
    channel::BroadcastChannel,
    query::{latest_run, latest_runs},
    update::{
      UpdateRun, find_update, poll_update_until_complete,
      update_update,
    },
  },
  periphery::{LiveLogs, PeripheryClient},
};

/// Refuses a cancel (CancelBuild, CancelRepoBuild, CancelStackDeploy,
/// CancelDeploy) before its Update is stored, when there is nothing to
/// cancel: the `target` isn't `running` (the flag of its action state
/// the cancel's resolver checks too, eg. a Stack's `deploying`), none
/// of its `runs` is in progress, or a newer `cancel` of it which
/// didn't fail exists already. A failed cancel (eg. one sent while
/// nothing was building) cancelled nothing, so it doesn't count.
/// `noun` names the run in the messages ("Build", "Repo build").
///
/// The run in progress isn't always the latest run: one started
/// while it runs is refused as busy, and leaves a failed Update
/// after it. It is looked up by its `status`, which no index of the
/// Updates holds: with none in progress, the lookup reads every run
/// of the target. So the flag is checked first, without the
/// database.
pub async fn validate_cancel_run(
  target: &ResourceTarget,
  running: bool,
  runs: &[Operation],
  cancel: Operation,
  noun: &'static str,
) -> anyhow::Result<()> {
  let (variant, id) = target.extract_variant_id();
  refuse_cancel(noun, running, || async {
    let (runs, cancel) = tokio::try_join!(
      latest_runs(variant, id, runs, in_progress(), 1),
      latest_run(variant, id, cancel, doc! { "success": true }),
    )
    .context(
      "Failed to query the run in progress and the latest cancel",
    )?;
    anyhow::Ok((runs.into_iter().next(), cancel))
  })
  .await
}

/// [validate_cancel_run], with `lookup` reading the run in progress
/// and the latest cancel which didn't fail. It runs only while the
/// target is `running`.
async fn refuse_cancel<F>(
  noun: &'static str,
  running: bool,
  lookup: impl FnOnce() -> F,
) -> anyhow::Result<()>
where
  F: Future<
    Output = anyhow::Result<(Option<UpdateRun>, Option<UpdateRun>)>,
  >,
{
  if !running {
    return Err(CancelRefusal::NothingInProgress(noun).into());
  }
  let (run, cancel) = lookup().await?;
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

/// What [validate_cancel_run] matches the run to cancel by.
fn in_progress() -> Document {
  doc! { "status": UpdateStatus::InProgress.as_ref() }
}

/// Why a cancel has nothing to do, from the latest run in progress
/// and the latest cancel which didn't fail.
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

/// The stage of the log saying the Server took a cancel.
const ACKNOWLEDGED: &str = "Cancel acknowledged";
/// The stage of the log saying a cancel stopped the deploy, on the
/// Update of the cancel and of the deploy.
const DEPLOY_CANCELLED: &str = "Deploy Cancelled";
/// The stage of the log saying why a cancel didn't stop the deploy,
/// on the Update of the cancel and of the deploy.
const CANCEL_DEPLOY: &str = "Cancel Deploy";
const FINISHED_FIRST: &str =
  "The deploy finished before it could be cancelled.";
const WENT_THROUGH: &str =
  "The deploy finished before the cancel took effect.";

/// How long a cancel waits for the deploy to take it
/// ([cancel_deploy]).
const UNCLAIMED_AFTER: Duration = Duration::from_secs(60);

/// Sends a cancel (CancelStackDeploy / CancelDeploy, with its
/// `update`) to the deploy whose Update is `deploy`
/// ([deploy_in_progress]), and waits for what comes of it: the deploy
/// finishes the Update once it is over ([DeployCancels]), which is
/// returned. So the cancel is complete when its target can be
/// deployed again.
///
/// Only that deploy takes the cancel. Should it not (it ended as the
/// cancel was sent), the Update is finished as failed after a minute,
/// rather than left in progress: never taken by the next deploy of
/// the target, which it isn't for.
pub async fn cancel_deploy(
  channel: &BroadcastChannel<(String, Update)>,
  deploy: String,
  update: &Update,
) -> anyhow::Result<Update> {
  channel
    .sender
    .lock()
    .await
    .send((deploy, update.clone()))
    .context("Failed to send the cancel to the deploy")?;
  let update_id = update.id.clone();
  tokio::spawn(async move {
    tokio::time::sleep(UNCLAIMED_AFTER).await;
    let res = async {
      let Some(mut update) = find_update(&update_id).await? else {
        return Ok(());
      };
      // Finished, or taken by the deploy, which finishes it.
      if !unclaimed(&update) {
        return Ok(());
      }
      update.push_error_log(CANCEL_DEPLOY, FINISHED_FIRST);
      update.finalize();
      update_update(update).await
    }
    .await;
    if let Err(e) = res {
      warn!(
        "Failed to finish the deploy cancel Update {update_id} which no deploy took | {e:#}"
      );
    }
  });
  poll_update_until_complete(&update.id).await
}

/// Whether no deploy took the cancel with this Update (yet): it is
/// in progress, and no Server acknowledged it.
fn unclaimed(cancel: &Update) -> bool {
  cancel.status == UpdateStatus::InProgress
    && cancel.logs.iter().all(|log| log.stage != ACKNOWLEDGED)
}

/// The deploys in progress: Stack / Deployment id => the id of the
/// deploy's Update, from [DeployCancels::deploying] until the deploy
/// is over. Never held across an await.
fn deploys_in_progress()
-> MutexGuard<'static, HashMap<String, String>> {
  static DEPLOYS: OnceLock<Mutex<HashMap<String, String>>> =
    OnceLock::new();
  DEPLOYS
    .get_or_init(Default::default)
    .lock()
    // Only ever inserted to / removed from: never left half changed.
    .unwrap_or_else(PoisonError::into_inner)
}

/// The id of the Update of the deploy of the Stack / Deployment
/// `target_id` in progress: the deploy a cancel of it is for, which
/// only that deploy takes ([cancel_deploy]).
pub fn deploy_in_progress(target_id: &str) -> Option<String> {
  deploys_in_progress().get(target_id).cloned()
}

/// The cancels of one deploy (a DeployStack or a Deploy), which it
/// takes while its request runs on the Server ([Self::request]).
///
/// A build which is cancelled is given up on: its builder is cleaned
/// up, and nothing of it is kept. A deploy changes what runs on the
/// Server, and Core records what it deployed, so a cancelled one is
/// stopped there and waited for: the Server kills the step the deploy
/// is on, the steps after it don't run, and the request returns the
/// logs of what ran until then. The deploy is over, and its resource
/// free for the next one, only once it stopped on the Server.
///
/// The Update of each cancel says what came of it:
///
/// - The Server took the cancel: acknowledged on the Update at once,
///   which is finished when the deploy is over (this is dropped), as
///   successful when the cancel stopped the deploy.
/// - The Server didn't (eg. an older Periphery, which can't cancel a
///   deploy), or the deploy finished first: failed with the reason,
///   and the deploy goes on.
///
/// A cancel names the deploy it is for by the deploy's Update, and
/// on the Server by the deploy request: one sent as its deploy ended
/// never stops the next deploy of the target.
pub struct DeployCancels {
  /// The cancels sent ([cancel_deploy]): the id of the Update of the
  /// deploy each is for, and its own Update.
  receiver: broadcast::Receiver<(String, Update)>,
  target_id: String,
  /// The id of the deploy's Update, which its cancels name.
  update_id: String,
  /// The target is marked deploying by this deploy
  /// ([Self::deploying]).
  deploying: bool,
  /// The Updates of the cancels the Server took: the deploy is
  /// stopping there. Finished when it is over ([Self::finish]).
  taken: Vec<Update>,
  /// Whether the cancel the Server took stopped the deploy, once
  /// its response told ([Self::record]).
  stopped: Option<bool>,
}

impl DeployCancels {
  /// Subscribes to the cancels of the deploy with the Update
  /// `update_id` of the Stack / Deployment `target_id`, on its cancel
  /// channel. Called before the target is marked deploying: a cancel
  /// request goes by that mark (and [deploy_in_progress]), and a
  /// broadcast receiver only gets what is sent after it subscribed,
  /// so a cancel sent in between would be lost.
  ///
  /// Declared before the action guard of the deploy, it is dropped
  /// after it: the cancels are finished once the target is free.
  pub fn subscribe(
    channel: &BroadcastChannel<(String, Update)>,
    target_id: &str,
    update_id: &str,
  ) -> DeployCancels {
    DeployCancels {
      receiver: channel.receiver.resubscribe(),
      target_id: target_id.to_string(),
      update_id: update_id.to_string(),
      deploying: false,
      taken: Vec::new(),
      stopped: None,
    }
  }

  /// The deploy marked its target deploying: from here a cancel of
  /// the target is for this deploy ([deploy_in_progress]), until it
  /// is over (this is dropped). A deploy refused as busy never gets
  /// here, so no cancel names it.
  pub fn deploying(&mut self) {
    self.deploying = true;
    deploys_in_progress()
      .insert(self.target_id.clone(), self.update_id.clone());
  }

  /// Sends the deploy `request` to the Server, and returns its
  /// response. The cancels of the deploy which come in meanwhile are
  /// sent there too ([api::CancelDeploy]): the response is then what
  /// ran until the deploy stopped. See
  /// [PeripheryClient::request_with_live_logs] for `live`.
  pub async fn request<T>(
    &mut self,
    periphery: &PeripheryClient,
    request: T,
    live: Option<LiveLogs<'_>>,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    // The Server registers the deploy by the id of its request, and
    // the cancels name it: one which arrives after this deploy ended
    // there leaves the next deploy of the target alone.
    let deploy_request = Uuid::new_v4();
    let id = self.target_id.clone();
    self
      .run(
        periphery.request_on_with_live_logs(
          deploy_request,
          request,
          live,
        ),
        move || {
          let cancel = api::CancelDeploy {
            id: id.clone(),
            request: Some(deploy_request),
          };
          async move { periphery.request(cancel).await.map(|_| ()) }
        },
        write_cancel,
      )
      .await
  }

  /// [Self::request], with the deploy as the `request` future, the
  /// cancel sent to its Server by `cancel_on_server`, and the Update
  /// of a cancel written by `write`.
  async fn run<T, C, W>(
    &mut self,
    request: impl Future<Output = T>,
    cancel_on_server: impl Fn() -> C,
    write: impl Fn(Update) -> W,
  ) -> T
  where
    C: Future<Output = anyhow::Result<()>>,
    W: Future<Output = ()>,
  {
    let mut request = std::pin::pin!(request);
    loop {
      let mut cancel = tokio::select! {
        // The response first: a deploy which is done
        // has nothing left to cancel.
        biased;
        res = &mut request => return res,
        cancel = self.next() => cancel,
      };
      if !self.taken.is_empty() {
        cancel.push_simple_log(
          ACKNOWLEDGED,
          "The deploy is already being cancelled.",
        );
        write(cancel.clone()).await;
        self.taken.push(cancel);
        continue;
      }
      // Sent while the deploy goes on, so its response isn't missed
      // while a Server which doesn't answer the cancel is waited for.
      //
      // The cancel's answer is taken first. The Server answers it as
      // soon as it stopped the deploy's step, and the deploy returns
      // right after, so both can be in when this is polled again:
      // taking the deploy's response first would record a cancel
      // which stopped it as one which came too late. A cancel taken
      // as the deploy finished on its own is told apart afterwards,
      // by the deploy's logs ([Self::record]).
      let res = tokio::select! {
        biased;
        res = cancel_on_server() => res,
        res = &mut request => {
          cancel.push_error_log(CANCEL_DEPLOY, FINISHED_FIRST);
          cancel.finalize();
          write(cancel).await;
          return res;
        }
      };
      match res {
        Ok(()) => {
          cancel.push_simple_log(
            ACKNOWLEDGED,
            "The deploy is being stopped on the Server: the step it is on gets SIGTERM (and SIGKILL after 10 seconds if it still runs), and the steps after it don't run. This completes once the deploy is over, its Update shows what ran.",
          );
          // Shown while the deploy stops, finished when it is over.
          write(cancel.clone()).await;
          self.taken.push(cancel);
        }
        Err(e) => {
          cancel.push_error_log(
            CANCEL_DEPLOY,
            format_serror(
              &e.context("Failed to cancel the deploy on the Server: it keeps running there. Cancelling a deploy needs Periphery v2.4.0 or newer.")
                .into(),
            ),
          );
          cancel.finalize();
          write(cancel).await;
        }
      }
    }
  }

  /// The next cancel of this deploy.
  async fn next(&mut self) -> Update {
    loop {
      match self.receiver.recv().await {
        Ok((deploy, update)) if deploy == self.update_id => {
          return update;
        }
        // Another deploy's: of another target, or one of this target
        // which ended (a cancel sent as it ended). Missed messages
        // can't be read again, but the cancels sent after them still
        // can.
        Ok(_) | Err(RecvError::Lagged(_)) => {}
        // No sender is left to cancel anything.
        Err(RecvError::Closed) => std::future::pending().await,
      }
    }
  }

  /// The cancels of this deploy which nothing took yet.
  fn pending(&mut self) -> Vec<Update> {
    let mut pending = Vec::new();
    loop {
      match self.receiver.try_recv() {
        Ok((deploy, update)) if deploy == self.update_id => {
          pending.push(update)
        }
        Ok(_) | Err(TryRecvError::Lagged(_)) => {}
        Err(TryRecvError::Empty | TryRecvError::Closed) => {
          return pending;
        }
      }
    }
  }

  /// Records a cancel the Server took on the `update` of the deploy,
  /// after the logs of what ran: a deploy stopped by it failed as
  /// cancelled. One which went through anyway (the cancel reached the
  /// Server as its last step ended) is noted, and stays successful.
  pub fn record(&mut self, update: &mut Update) {
    if self.taken.is_empty() {
      return;
    }
    let stopped = !all_logs_success(&update.logs);
    self.stopped = Some(stopped);
    if stopped {
      update.push_error_log(
        DEPLOY_CANCELLED,
        "The deploy was cancelled: the step it was on was stopped, and the steps after it did not run. What it did until then stays as it is, see the logs above.",
      );
    } else {
      update.push_simple_log(CANCEL_DEPLOY, WENT_THROUGH);
    }
  }

  /// The deploy is over: the Updates of its cancels, finished with
  /// what came of them. The ones the Server took by whether they
  /// stopped the deploy ([Self::record]), and the ones which came in
  /// too late for it (as it finished up, after its request
  /// returned) as failed.
  fn finish(&mut self) -> Vec<Update> {
    // Refused as busy: no cancel is for it.
    if !self.deploying {
      return Vec::new();
    }
    let mut finished = std::mem::take(&mut self.taken);
    for cancel in &mut finished {
      match self.stopped {
        Some(true) => cancel
          .push_simple_log(DEPLOY_CANCELLED, "The deploy stopped."),
        Some(false) => {
          cancel.push_error_log(CANCEL_DEPLOY, WENT_THROUGH)
        }
        // The request of the deploy failed.
        None => cancel.push_simple_log(
          DEPLOY_CANCELLED,
          "The deploy ended without the Server's response, see its Update.",
        ),
      }
    }
    for mut cancel in self.pending() {
      cancel.push_error_log(CANCEL_DEPLOY, FINISHED_FIRST);
      finished.push(cancel);
    }
    for cancel in &mut finished {
      cancel.finalize();
    }
    finished
  }
}

impl Drop for DeployCancels {
  /// The deploy is over, and its target free for the next one (its
  /// action guard is dropped before): its cancels are finished.
  fn drop(&mut self) {
    // First, so that a cancel which finds no deploy in progress from
    // here is refused at once, rather than sent to this one after it
    // stopped taking them. Unless the next deploy took its place
    // already.
    if self.deploying {
      let mut deploys = deploys_in_progress();
      if deploys.get(&self.target_id) == Some(&self.update_id) {
        deploys.remove(&self.target_id);
      }
    }
    let finished = self.finish();
    if finished.is_empty() {
      return;
    }
    // Dropping needs no runtime: then nothing is written anymore.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
      return;
    };
    runtime.spawn(async move {
      for cancel in finished {
        write_cancel(cancel).await;
      }
    });
  }
}

/// Writes the Update of a cancel.
async fn write_cancel(update: Update) {
  let id = update.id.clone();
  if let Err(e) = update_update(update).await {
    warn!("Failed to write the deploy cancel Update {id} | {e:#}");
  }
}

#[cfg(test)]
mod tests {
  use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
  };

  use anyhow::anyhow;
  use tokio::sync::Notify;

  use super::*;

  fn update(start_ts: i64, status: UpdateStatus) -> UpdateRun {
    UpdateRun {
      start_ts,
      status,
      success: true,
      ..Default::default()
    }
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
    assert_eq!(
      CancelRefusal::NothingInProgress("Stack deploy").to_string(),
      "No stack deploy in progress"
    );
    // The run is looked up among the ones in progress: a later run
    // refused as busy (complete, failed) doesn't hide it.
    assert_eq!(in_progress(), doc! { "status": "InProgress" });
    assert_eq!(
      CancelRefusal::AlreadyCancelled("Deploy").to_string(),
      "Deploy has already been cancelled"
    );
  }

  /// A cancel while nothing runs (its action state's flag isn't set)
  /// is refused without the database: the lookup of the run in
  /// progress would read every run of the target to find none. While
  /// it runs, the lookup decides.
  #[tokio::test]
  async fn a_cancel_of_nothing_running_is_refused_without_a_query() {
    let lookups = AtomicUsize::new(0);
    let refused = refuse_cancel("Deploy", false, || async {
      lookups.fetch_add(1, Ordering::SeqCst);
      anyhow::Ok((Some(update(2, UpdateStatus::InProgress)), None))
    })
    .await
    .unwrap_err();
    assert_eq!(
      refused.downcast_ref::<CancelRefusal>(),
      Some(&CancelRefusal::NothingInProgress("Deploy"))
    );
    assert_eq!(lookups.load(Ordering::SeqCst), 0);

    refuse_cancel("Deploy", true, || async {
      lookups.fetch_add(1, Ordering::SeqCst);
      anyhow::Ok((Some(update(2, UpdateStatus::InProgress)), None))
    })
    .await
    .unwrap();
    let refused = refuse_cancel("Deploy", true, || async {
      lookups.fetch_add(1, Ordering::SeqCst);
      anyhow::Ok((
        Some(update(2, UpdateStatus::InProgress)),
        Some(update(3, UpdateStatus::InProgress)),
      ))
    })
    .await
    .unwrap_err();
    assert_eq!(
      refused.downcast_ref::<CancelRefusal>(),
      Some(&CancelRefusal::AlreadyCancelled("Deploy"))
    );
    assert_eq!(lookups.load(Ordering::SeqCst), 2);
  }

  /// The Update of a cancel, as the cancel execution sends it.
  fn cancel_update(id: &str) -> Update {
    let mut update = Update {
      id: id.to_string(),
      operation: Operation::CancelStackDeploy,
      status: UpdateStatus::InProgress,
      success: true,
      ..Default::default()
    };
    update.push_simple_log("Cancel Triggered", "triggered");
    update
  }

  /// A target of its own: the deploys in progress are shared by the
  /// tests running at once.
  fn target() -> String {
    format!("stack-{}", Uuid::new_v4())
  }

  /// The cancels of the deploy with the Update `deploy`, which marked
  /// its target deploying.
  fn deploy_cancels(
    channel: &BroadcastChannel<(String, Update)>,
    deploy: &str,
  ) -> DeployCancels {
    let mut cancels =
      DeployCancels::subscribe(channel, &target(), deploy);
    cancels.deploying();
    cancels
  }

  /// Sends the cancel with the Update `cancel` to the deploy with the
  /// Update `deploy`, as [cancel_deploy] does.
  async fn send(
    channel: &BroadcastChannel<(String, Update)>,
    deploy: &str,
    cancel: &str,
  ) {
    channel
      .sender
      .lock()
      .await
      .send((deploy.to_string(), cancel_update(cancel)))
      .unwrap();
  }

  /// A cancel Update as it was written: its id, whether it is
  /// complete and successful, and its last log (stage, text).
  type Written = (String, bool, bool, String, String);

  fn written(update: &Update) -> Written {
    let log = update.logs.last().unwrap();
    (
      update.id.clone(),
      update.status == UpdateStatus::Complete,
      update.success,
      log.stage.clone(),
      format!("{}{}", log.stdout, log.stderr),
    )
  }

  /// The writes of cancel Updates a deploy made.
  #[derive(Default)]
  struct Writes(Mutex<Vec<Written>>);

  impl Writes {
    async fn write(&self, update: Update) {
      self.0.lock().unwrap().push(written(&update));
    }

    fn take(&self) -> Vec<Written> {
      std::mem::take(&mut self.0.lock().unwrap())
    }
  }

  /// A deploy without a cancel returns its response, cancels of
  /// other deploys aside, and has none to finish.
  #[tokio::test]
  async fn a_deploy_without_a_cancel_returns_its_response() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-2", "other").await;
    let writes = &Writes::default();
    let stopped = &Notify::new();
    let res = cancels
      .run(
        async {
          tokio::time::sleep(Duration::from_millis(50)).await;
          "deployed"
        },
        || async {
          stopped.notify_one();
          Ok(())
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "deployed");
    assert!(cancels.taken.is_empty());
    assert!(writes.take().is_empty());
    let mut update = Update::default();
    cancels.record(&mut update);
    assert!(update.logs.is_empty());
    assert!(cancels.finish().is_empty());
  }

  /// A cancel is sent to the Server while the deploy goes on, and
  /// acknowledged on its Update once the Server took it. The
  /// deploy's response (what ran until it stopped) is still
  /// returned. A cancel sent before the request (received since
  /// [DeployCancels::subscribe]) is taken as it starts, and further
  /// ones are told it is cancelling already, without another request
  /// to the Server. Their Updates stay in progress until the deploy
  /// is over, then finish as successful: it was stopped.
  #[tokio::test]
  async fn a_cancel_stops_the_deploy_on_the_server_and_keeps_its_response()
   {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    send(&channel, "deploy-2", "other").await;
    send(&channel, "deploy-1", "cancel-2").await;
    let writes = &Writes::default();
    let stopped = &Notify::new();
    let sent = &AtomicUsize::new(0);
    let res = cancels
      .run(
        // The deploy on the Server: returns once it is cancelled.
        async {
          stopped.notified().await;
          // After the second cancel was read too.
          tokio::time::sleep(Duration::from_millis(100)).await;
          "stopped at Compose Pull"
        },
        || async {
          sent.fetch_add(1, Ordering::SeqCst);
          stopped.notify_one();
          Ok(())
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "stopped at Compose Pull");
    assert_eq!(sent.load(Ordering::SeqCst), 1);
    // Acknowledged, still in progress.
    let writes = writes.take();
    assert_eq!(writes.len(), 2, "{writes:?}");
    let (id, complete, success, stage, text) = &writes[0];
    assert_eq!(
      (id.as_str(), *complete, *success),
      ("cancel-1", false, true)
    );
    assert_eq!(stage, ACKNOWLEDGED);
    assert!(text.contains("being stopped on the Server"), "{text}");
    let (id, complete, success, stage, text) = &writes[1];
    assert_eq!(
      (id.as_str(), *complete, *success),
      ("cancel-2", false, true)
    );
    assert_eq!(stage, ACKNOWLEDGED);
    assert!(text.contains("already being cancelled"), "{text}");

    // The response shows the deploy stopped: it failed as cancelled.
    let mut deploy = Update {
      success: true,
      ..Default::default()
    };
    deploy.push_simple_log("Compose Config", "services: {}");
    deploy.push_error_log(
      "Compose Pull",
      "Command cancelled (process group killed)",
    );
    cancels.record(&mut deploy);
    deploy.finalize();
    assert!(!deploy.success);
    let last = deploy.logs.last().unwrap();
    assert_eq!(last.stage, DEPLOY_CANCELLED);
    assert!(!last.success);

    // Over: the cancels finish as successful.
    let finished =
      cancels.finish().iter().map(written).collect::<Vec<_>>();
    assert_eq!(finished.len(), 2, "{finished:?}");
    for (cancel, (id, complete, success, stage, text)) in
      ["cancel-1", "cancel-2"].into_iter().zip(&finished)
    {
      assert_eq!(
        (id.as_str(), *complete, *success),
        (cancel, true, true)
      );
      assert_eq!(stage, DEPLOY_CANCELLED);
      assert_eq!(text, "The deploy stopped.");
    }
    // Only once.
    assert!(cancels.finish().is_empty());
  }

  /// A cancel the Server took as the deploy's last step ended
  /// stopped nothing: the deploy stays successful (with a note), and
  /// the cancel fails, saying so.
  #[tokio::test]
  async fn a_cancel_which_came_too_late_fails_and_the_deploy_succeeds()
   {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    let writes = &Writes::default();
    let stopped = &Notify::new();
    cancels
      .run(
        stopped.notified(),
        || async {
          stopped.notify_one();
          Ok(())
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(cancels.taken.len(), 1);

    let mut deploy = Update {
      success: true,
      ..Default::default()
    };
    deploy.push_simple_log("Compose Up", "Started");
    cancels.record(&mut deploy);
    deploy.finalize();
    assert!(deploy.success);
    let last = deploy.logs.last().unwrap();
    assert_eq!(
      (last.stage.as_str(), last.stdout.as_str()),
      (CANCEL_DEPLOY, WENT_THROUGH)
    );

    let finished =
      cancels.finish().iter().map(written).collect::<Vec<_>>();
    assert_eq!(
      finished,
      [(
        String::from("cancel-1"),
        true,
        false,
        String::from(CANCEL_DEPLOY),
        String::from(WENT_THROUGH)
      )]
    );
  }

  /// A deploy whose request failed after the Server took its cancel
  /// (so nothing recorded how it ended) still finishes the cancel.
  #[tokio::test]
  async fn a_taken_cancel_is_finished_without_a_response() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    let writes = &Writes::default();
    let stopped = &Notify::new();
    cancels
      .run(
        stopped.notified(),
        || async {
          stopped.notify_one();
          Ok(())
        },
        |update| writes.write(update),
      )
      .await;
    let finished =
      cancels.finish().iter().map(written).collect::<Vec<_>>();
    assert_eq!(finished.len(), 1);
    let (id, complete, success, stage, _) = &finished[0];
    assert_eq!(
      (id.as_str(), *complete, *success),
      ("cancel-1", true, true)
    );
    assert_eq!(stage, DEPLOY_CANCELLED);
  }

  /// A cancel the Server didn't take (eg. an older Periphery) fails
  /// at once with the reason, and the deploy goes on to its end. A
  /// later cancel is sent to the Server again.
  #[tokio::test]
  async fn a_cancel_the_server_refuses_fails_and_the_deploy_goes_on()
  {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    send(&channel, "deploy-1", "cancel-2").await;
    let writes = &Writes::default();
    let sent = &AtomicUsize::new(0);
    let res = cancels
      .run(
        async {
          tokio::time::sleep(Duration::from_millis(200)).await;
          "deployed"
        },
        || async {
          sent.fetch_add(1, Ordering::SeqCst);
          Err(anyhow!("Timed out waiting for response"))
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "deployed");
    assert!(cancels.taken.is_empty());
    assert_eq!(sent.load(Ordering::SeqCst), 2);
    let writes = writes.take();
    assert_eq!(writes.len(), 2, "{writes:?}");
    for (cancel, (id, complete, success, stage, text)) in
      ["cancel-1", "cancel-2"].into_iter().zip(&writes)
    {
      assert_eq!(
        (id.as_str(), *complete, *success),
        (cancel, true, false)
      );
      assert_eq!(stage, CANCEL_DEPLOY);
      assert!(
        text.contains("Failed to cancel the deploy on the Server"),
        "{text}"
      );
      assert!(text.contains("Timed out waiting for response"));
    }
    // The deploy's Update isn't marked cancelled.
    let mut update = Update::default();
    update.push_error_log("Compose Up", "exit 1");
    cancels.record(&mut update);
    assert_eq!(update.logs.len(), 1);
    assert!(cancels.finish().is_empty());
  }

  /// A deploy which finishes while its cancel is on the way to the
  /// Server wasn't cancelled: the cancel fails, saying so.
  #[tokio::test]
  async fn a_deploy_which_finishes_first_refuses_the_cancel() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    let writes = &Writes::default();
    let res = cancels
      .run(
        async {
          tokio::time::sleep(Duration::from_millis(100)).await;
          "deployed"
        },
        // The Server never answers.
        std::future::pending::<anyhow::Result<()>>,
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "deployed");
    assert!(cancels.taken.is_empty());
    assert_eq!(
      writes.take(),
      [(
        String::from("cancel-1"),
        true,
        false,
        String::from(CANCEL_DEPLOY),
        String::from(FINISHED_FIRST)
      )]
    );
  }

  /// The Server answers a cancel as soon as it stopped the deploy's
  /// step, and the deploy returns right after: both answers can be
  /// in by the next poll. The cancel stopped the deploy, so it is
  /// taken, and the deploy is marked cancelled, rather than the
  /// cancel recorded as one which came too late.
  #[tokio::test]
  async fn a_cancel_answered_with_the_deploys_response_is_taken() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    send(&channel, "deploy-1", "cancel-1").await;
    let writes = &Writes::default();
    // The Server's answer to the cancel, and the deploy's response.
    let answered = Arc::new(Notify::new());
    let responded = Arc::new(Notify::new());
    let res = cancels
      .run(
        // The deploy on the Server: returns once its step is killed.
        async {
          responded.notified().await;
          "stopped at Pre Deploy"
        },
        || {
          let answered = answered.clone();
          let responded = responded.clone();
          async move {
            // The Server kills the deploy's step and answers the
            // cancel, and the deploy returns: both come in before
            // this is polled again (the test runtime runs the task
            // once this one waits).
            tokio::spawn({
              let answered = answered.clone();
              async move {
                answered.notify_one();
                responded.notify_one();
              }
            });
            answered.notified().await;
            Ok(())
          }
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "stopped at Pre Deploy");
    assert_eq!(cancels.taken.len(), 1);
    let writes = writes.take();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let (id, complete, success, stage, _) = &writes[0];
    assert_eq!(
      (id.as_str(), *complete, *success, stage.as_str()),
      ("cancel-1", false, true, ACKNOWLEDGED)
    );

    let mut deploy = Update {
      success: true,
      ..Default::default()
    };
    deploy.push_error_log(
      "Pre Deploy",
      "Command cancelled (process group killed)",
    );
    cancels.record(&mut deploy);
    assert_eq!(deploy.logs.last().unwrap().stage, DEPLOY_CANCELLED);
    let finished =
      cancels.finish().iter().map(written).collect::<Vec<_>>();
    assert_eq!(
      finished,
      [(
        String::from("cancel-1"),
        true,
        true,
        String::from(DEPLOY_CANCELLED),
        String::from("The deploy stopped.")
      )]
    );
  }

  /// The cancels which come in after the request returned are left
  /// for the end of the deploy, which refuses them.
  #[tokio::test]
  async fn the_cancels_left_at_the_end_are_refused() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "deploy-1");
    assert!(cancels.finish().is_empty());
    send(&channel, "deploy-2", "other").await;
    send(&channel, "deploy-1", "late-1").await;
    send(&channel, "deploy-1", "late-2").await;
    let finished =
      cancels.finish().iter().map(written).collect::<Vec<_>>();
    assert_eq!(finished.len(), 2, "{finished:?}");
    for (cancel, (id, complete, success, stage, text)) in
      ["late-1", "late-2"].into_iter().zip(&finished)
    {
      assert_eq!(
        (id.as_str(), *complete, *success),
        (cancel, true, false)
      );
      assert_eq!(stage, CANCEL_DEPLOY);
      assert_eq!(text, FINISHED_FIRST);
    }
    assert!(cancels.finish().is_empty());
  }

  /// A deploy refused as busy (its target is deploying already)
  /// ends without touching the cancels of the target, nor the deploy
  /// in progress: they are the running deploy's.
  #[tokio::test]
  async fn a_deploy_refused_as_busy_leaves_the_cancels() {
    let channel = BroadcastChannel::new(10);
    let target = target();
    let mut running =
      DeployCancels::subscribe(&channel, &target, "deploy-1");
    running.deploying();
    let mut refused =
      DeployCancels::subscribe(&channel, &target, "deploy-2");
    // A cancel of the target is for the deploy in progress.
    let deploy = deploy_in_progress(&target).unwrap();
    assert_eq!(deploy, "deploy-1");
    send(&channel, &deploy, "cancel-1").await;
    // Refused: `action_state.update` failed, before `deploying`.
    assert!(refused.finish().is_empty());
    drop(refused);
    assert_eq!(
      deploy_in_progress(&target).as_deref(),
      Some("deploy-1")
    );
    // The running deploy finishes it.
    let finished = running.finish();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].id, "cancel-1");
    drop(running);
    assert_eq!(deploy_in_progress(&target), None);
  }

  /// A cancel is for the deploy which was in progress when it was
  /// sent. One which reaches the cancel channel only after that
  /// deploy ended (it found the deploy in progress, then wrote its
  /// Update) isn't taken by the next deploy of the target, which a
  /// cancel of its own would name.
  #[tokio::test]
  async fn a_cancel_of_an_ended_deploy_is_not_taken_by_the_next() {
    let channel = BroadcastChannel::new(10);
    let target = target();
    let mut ended =
      DeployCancels::subscribe(&channel, &target, "deploy-1");
    ended.deploying();
    // The cancel finds the deploy in progress...
    let deploy = deploy_in_progress(&target).unwrap();
    assert_eq!(deploy, "deploy-1");
    // ...which ends, and the next deploy of the target starts.
    drop(ended);
    assert_eq!(deploy_in_progress(&target), None);
    let mut next =
      DeployCancels::subscribe(&channel, &target, "deploy-2");
    next.deploying();
    assert_eq!(
      deploy_in_progress(&target).as_deref(),
      Some("deploy-2")
    );
    // Then the cancel is sent.
    send(&channel, &deploy, "late").await;
    let writes = &Writes::default();
    let sent = &AtomicUsize::new(0);
    let res = next
      .run(
        async {
          tokio::time::sleep(Duration::from_millis(50)).await;
          "deployed"
        },
        || async {
          sent.fetch_add(1, Ordering::SeqCst);
          Ok(())
        },
        |update| writes.write(update),
      )
      .await;
    assert_eq!(res, "deployed");
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    assert!(writes.take().is_empty());
    assert!(next.finish().is_empty());

    // An ended deploy dropped late (after the next one marked the
    // target deploying) leaves the next one in progress.
    let mut late =
      DeployCancels::subscribe(&channel, &target, "deploy-1");
    late.deploying();
    next.deploying();
    drop(late);
    assert_eq!(
      deploy_in_progress(&target).as_deref(),
      Some("deploy-2")
    );
    drop(next);
    assert_eq!(deploy_in_progress(&target), None);
  }

  /// A cancel no deploy took is failed after a while. One a deploy
  /// took (acknowledged) is the deploy's to finish, however long it
  /// takes to stop, and a finished one is left as it is.
  #[test]
  fn only_a_cancel_no_deploy_took_is_unclaimed() {
    let mut cancel = cancel_update("cancel-1");
    assert!(unclaimed(&cancel));
    cancel.push_simple_log(ACKNOWLEDGED, "being stopped");
    assert!(!unclaimed(&cancel));
    let mut finished = cancel_update("cancel-2");
    finished.push_error_log(CANCEL_DEPLOY, FINISHED_FIRST);
    finished.finalize();
    assert!(!unclaimed(&finished));
  }
}
