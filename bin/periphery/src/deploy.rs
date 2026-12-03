//! The deploys running on this host (ComposeUp, DeploySwarmStack,
//! RunContainer, CreateSwarmService), for CancelDeploy to cancel.

use std::{
  collections::HashMap,
  sync::{Mutex, MutexGuard, OnceLock, PoisonError},
  time::Duration,
};

use anyhow::anyhow;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// What [cancel] finds of a running deploy.
struct Running {
  /// The deploy request it runs for.
  request: Uuid,
  cancel: CancellationToken,
}

/// Maps Stack / Deployment id => its running deploy. Never held
/// across an await.
fn running_deploys() -> MutexGuard<'static, HashMap<String, Running>>
{
  static RUNNING: OnceLock<Mutex<HashMap<String, Running>>> =
    OnceLock::new();
  RUNNING
    .get_or_init(Default::default)
    .lock()
    // Only ever inserted to / removed from: never left half changed.
    .unwrap_or_else(PoisonError::into_inner)
}

/// A deploy of the Stack / Deployment `id`, which [cancel] finds by
/// that id and the id of its request from [RunningDeploy::register]
/// until it is dropped (on any return of the deploy).
///
/// The deploy passes [RunningDeploy::cancel] to each command which
/// changes what is deployed (the hooks, the `docker` commands): a
/// cancel stops the one running (`SIGTERM`, then `SIGKILL` after
/// [command::CANCEL_GRACE] if it still runs), and the ones after it
/// don't start ([command::CommandOptions::cancel]). So a cancelled
/// deploy stops at the step it was on, and returns the logs of what
/// ran. The write of a Stack before (a repo clone / pull, shared with
/// the other resources on the repo, and bound by the git network
/// timeout) isn't stopped: the deploy stops after it.
pub struct RunningDeploy {
  id: String,
  request: Uuid,
  cancel: CancellationToken,
}

impl RunningDeploy {
  /// `request` is the id of the deploy request
  /// ([crate::api::Args::id]), which Core's cancel of it names
  /// ([periphery_client::api::CancelDeploy::request]).
  pub fn register(id: &str, request: Uuid) -> RunningDeploy {
    let cancel = CancellationToken::new();
    running_deploys().insert(
      id.to_string(),
      Running {
        request,
        cancel: cancel.clone(),
      },
    );
    RunningDeploy {
      id: id.to_string(),
      request,
      cancel,
    }
  }

  /// The token of the deploy's commands.
  pub fn cancel(&self) -> CancellationToken {
    self.cancel.clone()
  }

  pub fn is_cancelled(&self) -> bool {
    self.cancel.is_cancelled()
  }
}

impl Drop for RunningDeploy {
  fn drop(&mut self) {
    let mut deploys = running_deploys();
    // Unless another deploy of it took its place: Core runs one at a
    // time, but loses track of the one running when it restarts.
    if deploys
      .get(&self.id)
      .is_some_and(|running| running.request == self.request)
    {
      deploys.remove(&self.id);
    }
  }
}

/// How long [cancel] waits for the deploy to register.
const REGISTER_WAIT: Duration = Duration::from_secs(2);
const REGISTER_POLL: Duration = Duration::from_millis(50);

/// Cancels the running deploy of the Stack / Deployment `id`: the
/// one of the deploy `request` ([RunningDeploy::register]), or
/// without it, whichever runs.
///
/// Core sends the cancel on the connection it sent the deploy on,
/// maybe right after it: the requests are handled in tasks of their
/// own, so the deploy may not have registered yet. It is given a
/// moment to, before there is none to cancel. The cancel may also
/// arrive after its deploy ended here (its response was on the way
/// back to Core), and the next deploy of the Stack / Deployment
/// registers during that moment: with the `request`, that one isn't
/// taken for it.
pub async fn cancel(
  id: &str,
  request: Option<Uuid>,
) -> anyhow::Result<()> {
  cancel_within(id, request, REGISTER_WAIT).await
}

async fn cancel_within(
  id: &str,
  request: Option<Uuid>,
  register_wait: Duration,
) -> anyhow::Result<()> {
  let deadline = tokio::time::Instant::now() + register_wait;
  loop {
    if let Some(running) = running_deploys().get(id)
      && request.is_none_or(|request| request == running.request)
    {
      running.cancel.cancel();
      return Ok(());
    }
    if tokio::time::Instant::now() >= deadline {
      return Err(anyhow!("No running deploy found"));
    }
    tokio::time::sleep(REGISTER_POLL).await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn id(name: &str) -> String {
    format!("{name}-{}", Uuid::new_v4())
  }

  #[tokio::test]
  async fn a_running_deploy_is_cancelled_by_its_id() {
    let (id, other) = (id("stack"), id("other"));
    let request = Uuid::new_v4();
    let deploy = RunningDeploy::register(&id, request);
    let other_deploy =
      RunningDeploy::register(&other, Uuid::new_v4());
    assert!(!deploy.is_cancelled());

    // A cancel naming another deploy request leaves it running.
    let e = cancel_within(&id, Some(Uuid::new_v4()), Duration::ZERO)
      .await
      .unwrap_err();
    assert_eq!(e.to_string(), "No running deploy found");
    assert!(!deploy.is_cancelled());

    cancel_within(&id, Some(request), Duration::ZERO)
      .await
      .unwrap();
    assert!(deploy.is_cancelled());
    assert!(deploy.cancel().is_cancelled());
    assert!(!other_deploy.is_cancelled());

    // Cancelled again while it winds down: still there to find.
    cancel_within(&id, Some(request), Duration::ZERO)
      .await
      .unwrap();
    // Also without naming its request.
    cancel_within(&id, None, Duration::ZERO).await.unwrap();

    // Finished: nothing left to cancel.
    drop(deploy);
    let e = cancel_within(&id, Some(request), Duration::ZERO)
      .await
      .unwrap_err();
    assert_eq!(e.to_string(), "No running deploy found");
    let e =
      cancel_within(&id, None, Duration::ZERO).await.unwrap_err();
    assert_eq!(e.to_string(), "No running deploy found");
    assert!(!other_deploy.is_cancelled());
  }

  /// The cancel may be handled before the deploy sent just before it
  /// registered.
  #[tokio::test]
  async fn a_cancel_waits_for_the_deploy_to_register() {
    let id = id("stack");
    let request = Uuid::new_v4();
    let registering = {
      let id = id.clone();
      tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        RunningDeploy::register(&id, request)
      })
    };
    cancel_within(&id, Some(request), Duration::from_secs(5))
      .await
      .unwrap();
    let deploy = registering.await.unwrap();
    assert!(deploy.is_cancelled());

    // None registers: an error once the wait is over.
    let start = std::time::Instant::now();
    let missing = self::id("missing");
    assert!(
      cancel_within(
        &missing,
        Some(Uuid::new_v4()),
        Duration::from_millis(120)
      )
      .await
      .is_err()
    );
    assert!(start.elapsed() >= Duration::from_millis(120));
  }

  /// A cancel which arrives after its deploy ended here (the
  /// deploy's response was on the way back to Core) waits for its
  /// deploy to register, as one which came first would. The next
  /// deploy of the Stack, which registers meanwhile, isn't the one it
  /// names, and keeps running.
  #[tokio::test]
  async fn a_cancel_of_an_ended_deploy_leaves_the_next_one() {
    let id = id("stack");
    let (ended, next) = (Uuid::new_v4(), Uuid::new_v4());
    drop(RunningDeploy::register(&id, ended));
    let registering = {
      let id = id.clone();
      tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        RunningDeploy::register(&id, next)
      })
    };
    let e =
      cancel_within(&id, Some(ended), Duration::from_millis(400))
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "No running deploy found");
    let next_deploy = registering.await.unwrap();
    assert!(!next_deploy.is_cancelled());

    // Its own cancel stops it.
    cancel_within(&id, Some(next), Duration::ZERO)
      .await
      .unwrap();
    assert!(next_deploy.is_cancelled());
  }

  /// A deploy which ends after another of the same id registered
  /// (Core restarted, and deployed again) leaves that one registered.
  #[tokio::test]
  async fn a_finished_deploy_leaves_the_one_which_replaced_it() {
    let id = id("stack");
    let (lost, current) = (Uuid::new_v4(), Uuid::new_v4());
    let lost_deploy = RunningDeploy::register(&id, lost);
    let current_deploy = RunningDeploy::register(&id, current);
    drop(lost_deploy);
    // A cancel naming the lost one can't reach it any more.
    assert!(
      cancel_within(&id, Some(lost), Duration::ZERO)
        .await
        .is_err()
    );
    assert!(!current_deploy.is_cancelled());
    cancel_within(&id, Some(current), Duration::ZERO)
      .await
      .unwrap();
    assert!(current_deploy.is_cancelled());
    drop(current_deploy);
    assert!(cancel_within(&id, None, Duration::ZERO).await.is_err());
  }
}
