//! What the cancel executions share: refusing a cancel which has
//! nothing to cancel ([validate_cancel_run]), and the cancels of a
//! deploy ([DeployCancels]). A build's are in
//! [BuilderRun](super::builder::BuilderRun).

use std::time::Duration;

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

use crate::{
  helpers::{
    channel::BroadcastChannel,
    query::{latest_run, latest_runs},
    update::{
      UpdateRun, find_update, poll_update_until_complete,
      update_update,
    },
  },
  periphery::PeripheryClient,
};

/// Refuses a cancel (CancelBuild, CancelRepoBuild, CancelStackDeploy,
/// CancelDeploy) before its Update is stored, when there is nothing to
/// cancel: none of the `runs` of the `target` is in progress, or a
/// newer `cancel` of it which didn't fail exists already. A failed
/// cancel (eg. one sent while nothing was building) cancelled
/// nothing, so it doesn't count.
/// `noun` names the run in the messages ("Build", "Repo build").
///
/// The run in progress isn't always the latest run: one started
/// while it runs is refused as busy, and leaves a failed Update
/// after it.
pub async fn validate_cancel_run(
  target: &ResourceTarget,
  runs: &[Operation],
  cancel: Operation,
  noun: &'static str,
) -> anyhow::Result<()> {
  let (variant, id) = target.extract_variant_id();
  let (runs, cancel) = tokio::try_join!(
    latest_runs(variant, id, runs, in_progress(), 1),
    latest_run(variant, id, cancel, doc! { "success": true }),
  )
  .context(
    "Failed to query the run in progress and the latest cancel",
  )?;
  match cancel_refusal(noun, runs.first(), cancel.as_ref()) {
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

/// Sends the cancel of the deploy of the Stack / Deployment
/// `target_id` (CancelStackDeploy / CancelDeploy, with its `update`)
/// to the deploy, and waits for what comes of it: the deploy finishes
/// the Update once it is over ([DeployCancels]), which is returned.
/// So the cancel is complete when its target can be deployed again.
///
/// Should no deploy take the cancel (it ended as the cancel was
/// sent), the Update is finished as failed after a minute, rather
/// than left in progress.
pub async fn cancel_deploy(
  channel: &BroadcastChannel<(String, Update)>,
  target_id: String,
  update: &Update,
) -> anyhow::Result<Update> {
  channel
    .sender
    .lock()
    .await
    .send((target_id, update.clone()))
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
pub struct DeployCancels {
  receiver: broadcast::Receiver<(String, Update)>,
  target_id: String,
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
  /// Subscribes to the cancels of the Stack / Deployment
  /// `target_id` on its cancel channel. Called before the target is
  /// marked deploying: a cancel request goes by that mark, and a
  /// broadcast receiver only gets what is sent after it subscribed,
  /// so a cancel sent in between would be lost.
  ///
  /// Declared before the action guard of the deploy, it is dropped
  /// after it: the cancels are finished once the target is free.
  pub fn subscribe(
    channel: &BroadcastChannel<(String, Update)>,
    target_id: &str,
  ) -> DeployCancels {
    DeployCancels {
      receiver: channel.receiver.resubscribe(),
      target_id: target_id.to_string(),
      deploying: false,
      taken: Vec::new(),
      stopped: None,
    }
  }

  /// The deploy marked its target deploying: the cancels received
  /// since [Self::subscribe] are its own, to take or to refuse.
  /// Until then they may be another deploy's, the one this one is
  /// refused for as busy, and are left alone.
  pub fn deploying(&mut self) {
    self.deploying = true;
  }

  /// Sends the deploy `request` to the Server, and returns its
  /// response. The cancels of the deploy which come in meanwhile are
  /// sent there too ([api::CancelDeploy]): the response is then what
  /// ran until the deploy stopped.
  pub async fn request<T>(
    &mut self,
    periphery: &PeripheryClient,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    let id = self.target_id.clone();
    self
      .run(
        periphery.request(request),
        move || {
          let cancel = api::CancelDeploy { id: id.clone() };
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
      let res = tokio::select! {
        biased;
        res = &mut request => {
          cancel.push_error_log(CANCEL_DEPLOY, FINISHED_FIRST);
          cancel.finalize();
          write(cancel).await;
          return res;
        }
        res = cancel_on_server() => res,
      };
      match res {
        Ok(()) => {
          cancel.push_simple_log(
            ACKNOWLEDGED,
            "The deploy is being stopped on the Server: the step it is on is killed, and the steps after it don't run. This completes once the deploy is over, its Update shows what ran.",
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
        Ok((id, update)) if id == self.target_id => return update,
        // Another deploy's. Missed messages can't be read again,
        // but the cancels sent after them still can.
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
        Ok((id, update)) if id == self.target_id => {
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
    // Refused as busy: the cancels are the running deploy's.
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
    Mutex,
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

  /// The cancels of a deploy which marked `target` deploying.
  fn deploy_cancels(
    channel: &BroadcastChannel<(String, Update)>,
    target: &str,
  ) -> DeployCancels {
    let mut cancels = DeployCancels::subscribe(channel, target);
    cancels.deploying();
    cancels
  }

  async fn send(
    channel: &BroadcastChannel<(String, Update)>,
    target: &str,
    cancel: &str,
  ) {
    channel
      .sender
      .lock()
      .await
      .send((target.to_string(), cancel_update(cancel)))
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-2", "other").await;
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
    send(&channel, "stack-2", "other").await;
    send(&channel, "stack-1", "cancel-2").await;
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
    send(&channel, "stack-1", "cancel-2").await;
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
    let mut cancels = deploy_cancels(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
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

  /// The cancels which come in after the request returned are left
  /// for the end of the deploy, which refuses them.
  #[tokio::test]
  async fn the_cancels_left_at_the_end_are_refused() {
    let channel = BroadcastChannel::new(10);
    let mut cancels = deploy_cancels(&channel, "stack-1");
    assert!(cancels.finish().is_empty());
    send(&channel, "stack-2", "other").await;
    send(&channel, "stack-1", "late-1").await;
    send(&channel, "stack-1", "late-2").await;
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
  /// ends without touching the cancels it received: they are the
  /// running deploy's.
  #[tokio::test]
  async fn a_deploy_refused_as_busy_leaves_the_cancels() {
    let channel = BroadcastChannel::new(10);
    let mut running = deploy_cancels(&channel, "stack-1");
    let mut refused = DeployCancels::subscribe(&channel, "stack-1");
    send(&channel, "stack-1", "cancel-1").await;
    // Refused: `action_state.update` failed, before `deploying`.
    assert!(refused.finish().is_empty());
    drop(refused);
    // The running deploy finishes it.
    let finished = running.finish();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].id, "cancel-1");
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
