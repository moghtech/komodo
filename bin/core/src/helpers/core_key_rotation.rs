//! The two phase rotation of Core's key pair (RotateCoreKeys), the
//! mirror image of a Server key rotation ([crate::resource::rotate_server_keys]):
//!
//! 1. Prepare: Core makes its next key pair beside its key file
//!    (`<key file>.next`, mogh_pki's [RotatableKeyPair::begin_rotation])
//!    without switching to it, and tells every reachable Server
//!    (`PrepareCorePublicKeyRotation`). Each Periphery accepts the next
//!    key as well as the current one from then on.
//! 2. Commit: once every reachable Server prepared, Core switches to
//!    its next key, then tells each prepared Periphery
//!    (`CommitCorePublicKeyRotation`), which drops the previous key. A
//!    Periphery that commit doesn't reach does it at Core's first
//!    login with the new key, as Core makes a Server's pending key its
//!    key at Periphery's first login with it.
//!
//! A reachable Server which can't prepare (an error, or a Periphery
//! older than Core which doesn't know the request) aborts the
//! rotation: Core keeps its key, and the prepared Peripheries are told
//! to forget the next one (best effort: one left there is harmless,
//! and replaced by the next rotation).
//!
//! So a restart of Core at any point leaves every Periphery able to log
//! in: before the commit Core is on its current key, which every
//! Periphery still accepts; after it, on the new key, which every
//! prepared Periphery accepts. A rotation a restart interrupted is
//! resolved at startup ([resolve_interrupted_rotation]).

use anyhow::{Context as _, anyhow};
use futures_util::future::join_all;
use komodo_client::entities::server::{Server, ServerState};
use mogh_pki::RotatableKeyPair;
use periphery_client::api::keys::{
  AbortCorePublicKeyRotation, CommitCorePublicKeyRotation,
  PrepareCorePublicKeyRotation,
};

use crate::{
  config::pinned_public_key,
  helpers::{
    docker_secrets::{DOCKER_SECRETS, under_docker_secrets},
    periphery_client,
  },
};

/// Which Servers a Core key rotation asks to prepare, from their
/// states.
#[derive(Debug, Default)]
pub struct CoreKeyRotationPlan<'a> {
  /// Reachable (`Ok`): each must prepare, or the rotation is aborted.
  pub ask: Vec<&'a Server>,
  /// Disabled: not asked. Core connects to them with whichever key it
  /// has once they are enabled, which they accept only before the
  /// commit.
  pub disabled: Vec<&'a Server>,
  /// Not reachable (`NotOk`), only with `force`: not asked. Their
  /// Peripheries keep pinning Core's previous key, and refuse the new
  /// one: they need it added by hand.
  pub unreachable: Vec<&'a Server>,
}

impl<'a> CoreKeyRotationPlan<'a> {
  /// The plan over the Servers with their states. Without `force`, a
  /// Server which isn't reachable stops the rotation before anything
  /// changes (`Err` with that Server).
  pub fn new(
    servers: &'a [(Server, ServerState)],
    force: bool,
  ) -> Result<CoreKeyRotationPlan<'a>, &'a Server> {
    let mut plan = CoreKeyRotationPlan::default();
    for (server, state) in servers {
      match state {
        ServerState::Ok => plan.ask.push(server),
        ServerState::Disabled => plan.disabled.push(server),
        ServerState::NotOk if force => plan.unreachable.push(server),
        ServerState::NotOk => return Err(server),
      }
    }
    Ok(plan)
  }
}

/// The steps of a Core key rotation on one Server's Periphery.
pub trait CoreKeyRotationSteps {
  /// Phase 1: Periphery accepts `next` too, beside `previous`.
  /// `next` as Core tells its key ([crate::config::hybrid_public_key]),
  /// here and in the other steps.
  fn prepare(
    &self,
    server: &Server,
    next: &str,
    previous: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Phase 2: Core switched, Periphery drops the previous key.
  fn commit(
    &self,
    server: &Server,
    next: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// The rotation was aborted: Periphery forgets `next`.
  fn abort(
    &self,
    server: &Server,
    next: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
}

/// The steps over each Server's Periphery connection.
pub struct PeripherySteps;

impl CoreKeyRotationSteps for PeripherySteps {
  async fn prepare(
    &self,
    server: &Server,
    next: &str,
    previous: &str,
  ) -> anyhow::Result<()> {
    periphery_client(server)
      .await?
      .request(PrepareCorePublicKeyRotation {
        public_key: next.to_string(),
        previous_public_key: previous.to_string(),
      })
      .await?;
    Ok(())
  }

  async fn commit(
    &self,
    server: &Server,
    next: &str,
  ) -> anyhow::Result<()> {
    periphery_client(server)
      .await?
      .request(CommitCorePublicKeyRotation {
        public_key: next.to_string(),
      })
      .await?;
    Ok(())
  }

  async fn abort(
    &self,
    server: &Server,
    next: &str,
  ) -> anyhow::Result<()> {
    periphery_client(server)
      .await?
      .request(AbortCorePublicKeyRotation {
        public_key: next.to_string(),
      })
      .await?;
    Ok(())
  }
}

/// The answers of the asked Servers to the prepare phase, split:
/// those which prepared, and those which couldn't (with why). The
/// rotation commits only when none failed.
pub struct PrepareAnswers<'a> {
  pub prepared: Vec<&'a Server>,
  pub failed: Vec<(&'a Server, anyhow::Error)>,
}

impl<'a> PrepareAnswers<'a> {
  pub fn new(
    answers: impl IntoIterator<Item = (&'a Server, anyhow::Result<()>)>,
  ) -> PrepareAnswers<'a> {
    let mut prepared = Vec::new();
    let mut failed = Vec::new();
    for (server, answer) in answers {
      match answer {
        Ok(()) => prepared.push(server),
        Err(e) => failed.push((server, e)),
      }
    }
    PrepareAnswers { prepared, failed }
  }

  /// Whether Core switches to its next key: every asked Server
  /// prepared (also when none was asked).
  pub fn commit(&self) -> bool {
    self.failed.is_empty()
  }
}

/// What a Core key rotation did, see [rotate_core_keys].
pub enum CoreKeyRotation<'a> {
  /// Every reachable Server prepared, Core switched to its new key
  /// `next`. The Servers in `cleanup_failed` weren't told to drop the
  /// previous key: they do at Core's next login.
  Committed {
    next: String,
    prepared: Vec<&'a Server>,
    cleanup_failed: Vec<(&'a Server, anyhow::Error)>,
  },
  /// A reachable Server couldn't prepare (`failed`): Core keeps its
  /// key. The prepared ones in `abort_failed` weren't told to forget
  /// the next key.
  Aborted {
    failed: Vec<(&'a Server, anyhow::Error)>,
    abort_failed: Vec<(&'a Server, anyhow::Error)>,
  },
  /// Every reachable Server prepared, but Core failed to switch to
  /// its new key (`error`): it keeps its key, as after an abort.
  SwitchFailed {
    error: anyhow::Error,
    abort_failed: Vec<(&'a Server, anyhow::Error)>,
  },
}

/// Refuses a rotation of Core's key file when it is under
/// /run/secrets/ ([under_docker_secrets]), before anything is written
/// or any Periphery is asked: it may be a copy of a secret, which the
/// next start of the container writes again, with the previous key.
/// The Peripheries no longer accept that key after the rotation, and
/// Core couldn't reach any of them anymore.
pub fn check_key_file_outside_docker_secrets(
  keys: &RotatableKeyPair,
) -> anyhow::Result<()> {
  match keys.path() {
    Some(path) if under_docker_secrets(path) => Err(anyhow!(
      "Core's key file {path:?} is under {DOCKER_SECRETS}/, where Docker puts secrets, so it isn't rotated (nothing changed, no Periphery was asked): it may be a copy of a secret, which Docker Compose writes again at each start of the container, and that copy would bring back the previous key, which the Peripheries no longer accept after the rotation. Rotate the secret itself (put a new private key in it, and give each Periphery its public key in place of the previous one), or move the key file to a directory which persists, outside {DOCKER_SECRETS}/ (private_key = \"file:<path>\"), to rotate it"
    )),
    _ => Ok(()),
  }
}

/// Rotates Core's key pair `keys` in two phases over the Servers the
/// `plan` asks, see the [module docs](self). Errors before anything
/// changed (the rotation couldn't begin), as for a key file under
/// /run/secrets/ ([check_key_file_outside_docker_secrets]).
pub async fn rotate_core_keys<'a>(
  keys: &RotatableKeyPair,
  plan: &CoreKeyRotationPlan<'a>,
  steps: &impl CoreKeyRotationSteps,
) -> anyhow::Result<CoreKeyRotation<'a>> {
  check_key_file_outside_docker_secrets(keys)?;
  // A committed rotation whose retired key wasn't removed (its
  // cleanup failed): mogh_pki begins no rotation while it waits.
  if keys.retired()?.is_some() {
    keys.finish_rotation()?;
  }
  // Resumes a candidate an interrupted rotation left (Peripheries
  // prepared with it accept it already: preparing is idempotent).
  let rotation = keys
    .begin_rotation()
    .context("Failed to begin the Core key rotation")?;
  let previous = rotation.previous().public.to_string();
  // With the fingerprint of its post-quantum key: each Periphery
  // pins both, so Core's first login with the key has to prove both.
  // A next key whose post-quantum key doesn't load is told to no
  // Periphery, and removed: the next rotation makes a new one.
  let next = match pinned_public_key(rotation.candidate()) {
    Ok(next) => next,
    Err(e) => {
      let removed = match rotation.abort() {
        Ok(()) => "removed it",
        Err(abort) => {
          warn!(
            "Failed to remove Core's next key, whose post-quantum key doesn't load | {abort:#}"
          );
          "failed to remove it"
        }
      };
      return Err(e.context(format!(
        "Core's next key can't be told with its post-quantum key ({removed}): the Core key wasn't rotated"
      )));
    }
  };

  let answers = join_all(plan.ask.iter().map(|server| async {
    (*server, steps.prepare(server, &next, &previous).await)
  }))
  .await;
  let answers = PrepareAnswers::new(answers);
  let commit = answers.commit();
  let PrepareAnswers { prepared, failed } = answers;

  if !commit {
    if let Err(e) = rotation.abort() {
      warn!(
        "Failed to remove Core's next key of the aborted key rotation (the next rotation replaces it) | {e:#}"
      );
    }
    let abort_failed = abort_prepared(&prepared, &next, steps).await;
    return Ok(CoreKeyRotation::Aborted {
      failed,
      abort_failed,
    });
  }

  if let Err(error) = rotation.commit() {
    let abort_failed = abort_prepared(&prepared, &next, steps).await;
    return Ok(CoreKeyRotation::SwitchFailed {
      error,
      abort_failed,
    });
  }
  info!("New Public Key: {next}");

  let cleanup = join_all(prepared.iter().map(|server| async {
    (*server, steps.commit(server, &next).await)
  }))
  .await;
  let cleanup_failed = cleanup
    .into_iter()
    .filter_map(|(server, res)| res.err().map(|e| (server, e)))
    .collect();

  // The retired key needs revoking nowhere: every prepared Periphery
  // drops it on the commit, or at Core's next login.
  if let Err(e) = keys.finish_rotation() {
    warn!(
      "Switched to the new Core key, but failed to remove the previous one | {e:#}"
    );
  }

  Ok(CoreKeyRotation::Committed {
    next,
    prepared,
    cleanup_failed,
  })
}

/// Tells the `prepared` Servers to forget the next key `next` of an
/// aborted rotation. Those which couldn't be told, with why.
async fn abort_prepared<'a>(
  prepared: &[&'a Server],
  next: &str,
  steps: &impl CoreKeyRotationSteps,
) -> Vec<(&'a Server, anyhow::Error)> {
  join_all(prepared.iter().map(|server| async {
    (*server, steps.abort(server, next).await)
  }))
  .await
  .into_iter()
  .filter_map(|(server, res)| res.err().map(|e| (server, e)))
  .collect()
}

/// What [resolve_interrupted_rotation] found.
#[derive(Debug, PartialEq)]
pub enum InterruptedRotation {
  /// No rotation was interrupted.
  None,
  /// A rotation was committed (Core runs on the new key), its retired
  /// key is removed: every prepared Periphery accepts the new key,
  /// and pins it at Core's first login with it.
  Committed,
  /// A rotation wasn't committed (Core runs on its current key, which
  /// every Periphery accepts): its next key is removed. Peripheries
  /// which prepared it keep it as a next key nobody holds, harmless,
  /// and replaced by the next rotation.
  Aborted,
}

/// Resolves a Core key rotation a restart interrupted, at startup: a
/// committed one is finished (the retired key removed), one which
/// wasn't committed is aborted (the next key removed).
pub fn resolve_interrupted_rotation(
  keys: &RotatableKeyPair,
) -> anyhow::Result<InterruptedRotation> {
  if !keys.rotatable() || !keys.rotation_pending() {
    return Ok(InterruptedRotation::None);
  }
  if keys.retired()?.is_some() {
    keys.finish_rotation()?;
    return Ok(InterruptedRotation::Committed);
  }
  if keys.candidate_waiting() {
    keys.begin_rotation()?.abort()?;
    return Ok(InterruptedRotation::Aborted);
  }
  // A `.old` holding the key in use (a commit which didn't switch):
  // removed while the key file holds that key too.
  keys.finish_rotation()?;
  Ok(InterruptedRotation::None)
}

/// The warning Core logs at startup for what
/// [resolve_interrupted_rotation] `found` for its key pair `keys`, if
/// anything.
///
/// For a key file under /run/secrets/, which RotateCoreKeys refuses
/// ([check_key_file_outside_docker_secrets]), the warnings don't send
/// the operator to RotateCoreKeys: they say what is true there. A
/// rotation interrupted there (begun by a version which rotated such
/// a key file) can't be finished by RotateCoreKeys, and with mogh_pki
/// 4.2.1 not aborted at startup either: its next key stays beside the
/// key file, for the operator to remove.
pub fn interrupted_rotation_warning(
  keys: &RotatableKeyPair,
  found: anyhow::Result<InterruptedRotation>,
) -> Option<String> {
  let secret = keys.path().filter(|path| under_docker_secrets(path));
  let warning = match (found, secret) {
    (Ok(InterruptedRotation::None), _) => return None,
    (Ok(InterruptedRotation::Committed), _) => String::from(
      "A Core key rotation was interrupted after Core switched to its new key: removed the previous key. The Peripheries which prepared the rotation accept the new key, and drop the previous one at Core's first login",
    ),
    (Ok(InterruptedRotation::Aborted), None) => String::from(
      "A Core key rotation was interrupted before Core switched keys: aborted it, Core keeps its key, which every Periphery accepts. Run RotateCoreKeys again to rotate it",
    ),
    (Ok(InterruptedRotation::Aborted), Some(path)) => format!(
      "A Core key rotation was interrupted before Core switched keys: aborted it, Core keeps its key, which every Periphery accepts. RotateCoreKeys doesn't rotate it again: Core's key file {path:?} is under {DOCKER_SECRETS}/, where Docker puts secrets. Move the key file to a directory which persists, outside {DOCKER_SECRETS}/ (private_key = \"file:<path>\"), to rotate it"
    ),
    (Err(e), None) => format!(
      "Failed to resolve an interrupted Core key rotation (RotateCoreKeys finishes it) | {e:#}"
    ),
    (Err(e), Some(path)) => {
      let mut next = path.as_os_str().to_owned();
      next.push(".next");
      let next = std::path::PathBuf::from(next);
      let left = if next.exists() {
        format!(
          ". Remove the next key the rotation left there ({next:?}): Core uses the key in its key file"
        )
      } else {
        String::new()
      };
      format!(
        "Failed to resolve an interrupted Core key rotation, which RotateCoreKeys doesn't finish: Core's key file {path:?} is under {DOCKER_SECRETS}/, where Docker puts secrets, and RotateCoreKeys doesn't rotate it{left} | {e:#}"
      )
    }
  };
  Some(warning)
}

#[cfg(test)]
mod tests {
  use std::{path::Path, sync::Mutex};

  use anyhow::anyhow;
  use mogh_pki::PkiKind;

  use super::*;
  use crate::{
    config::hybrid_public_key,
    helpers::docker_secrets::tests::{
      TestDir, run_in_namespace, tmpfs_over_run,
    },
  };

  fn server(name: &str) -> Server {
    Server {
      id: name.to_string(),
      name: name.to_string(),
      ..Default::default()
    }
  }

  /// A directory of its own for a test's key file, and the spec of
  /// the key file in it. Removed when dropped, also when an assert
  /// fails: the key file holds a private key.
  fn key_dir(name: &str) -> (TestDir, String) {
    let dir = TestDir::new(&format!("key_rotation_{name}"));
    let spec = format!("file:{}", dir.0.join("core.key").display());
    (dir, spec)
  }

  fn load(spec: &str) -> RotatableKeyPair {
    RotatableKeyPair::from_private_key_spec(PkiKind::Mutual, spec)
      .unwrap()
  }

  /// Peripheries: the Core keys each accepts, by Server name, and
  /// which of them fail which step.
  #[derive(Default)]
  struct Peripheries {
    accepted: Mutex<Vec<(String, Vec<String>)>>,
    fail_prepare: Vec<&'static str>,
    fail_commit: Vec<&'static str>,
  }

  impl Peripheries {
    fn new(servers: &[&str], current: &str) -> Peripheries {
      Peripheries {
        accepted: Mutex::new(
          servers
            .iter()
            .map(|name| (name.to_string(), vec![current.to_string()]))
            .collect(),
        ),
        ..Default::default()
      }
    }

    fn accepted(&self, name: &str) -> Vec<String> {
      self
        .accepted
        .lock()
        .unwrap()
        .iter()
        .find(|(server, _)| server == name)
        .unwrap()
        .1
        .clone()
    }

    fn edit(&self, name: &str, edit: impl FnOnce(&mut Vec<String>)) {
      let mut accepted = self.accepted.lock().unwrap();
      let (_, keys) = accepted
        .iter_mut()
        .find(|(server, _)| server == name)
        .unwrap();
      edit(keys)
    }
  }

  impl CoreKeyRotationSteps for Peripheries {
    async fn prepare(
      &self,
      server: &Server,
      next: &str,
      _: &str,
    ) -> anyhow::Result<()> {
      if self.fail_prepare.contains(&server.name.as_str()) {
        return Err(anyhow!(
          "Unknown request PrepareCorePublicKeyRotation"
        ));
      }
      self.edit(&server.name, |keys| {
        if !keys.iter().any(|key| key == next) {
          keys.push(next.to_string())
        }
      });
      Ok(())
    }

    async fn commit(
      &self,
      server: &Server,
      next: &str,
    ) -> anyhow::Result<()> {
      if self.fail_commit.contains(&server.name.as_str()) {
        return Err(anyhow!("not connected"));
      }
      self.edit(&server.name, |keys| keys.retain(|key| key == next));
      Ok(())
    }

    async fn abort(
      &self,
      server: &Server,
      next: &str,
    ) -> anyhow::Result<()> {
      self.edit(&server.name, |keys| keys.retain(|key| key != next));
      Ok(())
    }
  }

  /// D-K12: which Servers are asked, from their states. Without
  /// `force`, one which isn't reachable stops the rotation first.
  #[test]
  fn the_reachable_servers_are_asked() {
    let servers = [
      (server("ok"), ServerState::Ok),
      (server("off"), ServerState::Disabled),
      (server("down"), ServerState::NotOk),
    ];
    let names = |servers: &[&Server]| {
      servers.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
      CoreKeyRotationPlan::new(&servers, false).unwrap_err().name,
      "down"
    );
    let plan = CoreKeyRotationPlan::new(&servers, true).unwrap();
    assert_eq!(names(&plan.ask), ["ok"]);
    assert_eq!(names(&plan.disabled), ["off"]);
    assert_eq!(names(&plan.unreachable), ["down"]);
  }

  /// D-K12: Core commits only when every asked Server prepared (also
  /// when none was asked): one error, or a Periphery which doesn't
  /// know the request, aborts.
  #[test]
  fn core_commits_only_when_every_asked_server_prepared() {
    let (a, b, c) = (server("a"), server("b"), server("c"));
    type Answers<'a> = Vec<(&'a Server, anyhow::Result<()>)>;
    let table: [(Answers, bool); 5] = [
      (vec![], true),
      (vec![(&a, Ok(()))], true),
      (vec![(&a, Ok(())), (&b, Ok(())), (&c, Ok(()))], true),
      (
        vec![
          (&a, Ok(())),
          (&b, Err(anyhow!("Unknown request"))),
          (&c, Ok(())),
        ],
        false,
      ),
      (vec![(&a, Err(anyhow!("timed out")))], false),
    ];
    for (i, (answers, commit)) in table.into_iter().enumerate() {
      let answers = PrepareAnswers::new(answers);
      assert_eq!(answers.commit(), commit, "row {i}");
      assert_eq!(answers.failed.is_empty(), commit, "row {i}");
    }
  }

  /// D-K12: every reachable Server prepared: Core switches, and each
  /// Periphery ends up accepting only the new key (one the commit
  /// didn't reach still accepts it, and drops the previous one at
  /// Core's next login).
  #[tokio::test]
  async fn a_rotation_every_server_prepared_is_committed() {
    let (_dir, spec) = key_dir("commit");
    let keys = load(&spec);
    let current = keys.load().public.to_string();
    let servers = [
      (server("a"), ServerState::Ok),
      (server("b"), ServerState::Ok),
    ];
    let plan = CoreKeyRotationPlan::new(&servers, false).unwrap();
    let mut peripheries = Peripheries::new(&["a", "b"], &current);
    peripheries.fail_commit = vec!["b"];

    let CoreKeyRotation::Committed {
      next,
      prepared,
      cleanup_failed,
    } = rotate_core_keys(&keys, &plan, &peripheries).await.unwrap()
    else {
      panic!("not committed");
    };
    // The new key as Core tells it: with its post-quantum key.
    assert_eq!(hybrid_public_key(&keys.load()), next);
    let (public_key, fingerprint) = next.split_once('.').unwrap();
    assert_eq!(keys.load().public.as_str(), public_key);
    assert!(mogh_pki::pq::PqFingerprint::parse(fingerprint).is_ok());
    assert_ne!(public_key, current);
    // A restart loads the new key.
    assert_eq!(hybrid_public_key(&load(&spec).load()), next);
    assert!(!keys.rotation_pending());
    assert_eq!(prepared.len(), 2);
    assert_eq!(
      peripheries.accepted("a"),
      std::slice::from_ref(&next)
    );
    assert_eq!(cleanup_failed.len(), 1);
    assert_eq!(cleanup_failed[0].0.name, "b");
    assert_eq!(peripheries.accepted("b"), [current, next]);
  }

  /// D-K12: a reachable Server which can't prepare aborts the
  /// rotation: Core keeps its key (also after a restart), and the
  /// prepared Peripheries forget the next one.
  #[tokio::test]
  async fn a_server_which_cannot_prepare_aborts_the_rotation() {
    let (_dir, spec) = key_dir("abort");
    let keys = load(&spec);
    let current = keys.load().public.to_string();
    let servers = [
      (server("a"), ServerState::Ok),
      (server("old"), ServerState::Ok),
    ];
    let plan = CoreKeyRotationPlan::new(&servers, false).unwrap();
    let mut peripheries = Peripheries::new(&["a", "old"], &current);
    peripheries.fail_prepare = vec!["old"];

    let CoreKeyRotation::Aborted {
      failed,
      abort_failed,
    } = rotate_core_keys(&keys, &plan, &peripheries).await.unwrap()
    else {
      panic!("not aborted");
    };
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0.name, "old");
    assert!(abort_failed.is_empty());
    assert_eq!(keys.load().public.as_str(), current);
    assert_eq!(load(&spec).load().public.as_str(), current);
    assert!(!keys.rotation_pending());
    assert_eq!(
      peripheries.accepted("a"),
      std::slice::from_ref(&current)
    );
    assert_eq!(peripheries.accepted("old"), [current]);
  }

  /// D-K12: a restart in the middle of a rotation. Before the commit,
  /// Core comes back on its current key and drops the next one; after
  /// it, on the new key, the retired one removed. Either way every
  /// Periphery which prepared accepts the key Core is on.
  #[test]
  fn a_restart_resolves_an_interrupted_rotation() {
    let (_dir, spec) = key_dir("restart");
    let keys = load(&spec);
    let current = keys.load().public.clone();
    assert_eq!(
      resolve_interrupted_rotation(&keys).unwrap(),
      InterruptedRotation::None
    );

    // Core restarted after preparing, before the commit.
    let next =
      keys.begin_rotation().unwrap().candidate().public.clone();
    let restarted = load(&spec);
    assert_eq!(restarted.load().public, current);
    assert!(restarted.candidate_waiting());
    assert_eq!(
      resolve_interrupted_rotation(&restarted).unwrap(),
      InterruptedRotation::Aborted
    );
    assert_eq!(restarted.load().public, current);
    assert!(!restarted.rotation_pending());
    // A prepared Periphery accepts both `current` and `next`: Core is
    // on `current`.
    assert_ne!(next, current);

    // Core restarted after the commit, before removing the retired
    // key.
    let rotation = restarted.begin_rotation().unwrap();
    let committed = rotation.candidate().public.clone();
    rotation.commit().unwrap();
    let restarted = load(&spec);
    assert_eq!(restarted.load().public, committed);
    assert!(restarted.retired().unwrap().is_some());
    assert_eq!(
      resolve_interrupted_rotation(&restarted).unwrap(),
      InterruptedRotation::Committed
    );
    assert_eq!(restarted.load().public, committed);
    assert!(!restarted.rotation_pending());
    assert_eq!(
      resolve_interrupted_rotation(&restarted).unwrap(),
      InterruptedRotation::None
    );
  }

  /// O-K-15: the startup warnings of a key file outside /run/secrets/
  /// send the operator to RotateCoreKeys, as before.
  #[test]
  fn startup_warnings_send_to_rotate_core_keys_elsewhere() {
    // Removed when dropped, also when an assert fails: the key file
    // in it holds a private key.
    let dir = TestDir::new("warnings");
    let keys =
      load(&format!("file:{}", dir.0.join("core.key").display()));
    assert_eq!(
      interrupted_rotation_warning(
        &keys,
        Ok(InterruptedRotation::None)
      ),
      None
    );
    let aborted = interrupted_rotation_warning(
      &keys,
      Ok(InterruptedRotation::Aborted),
    )
    .unwrap();
    assert!(
      aborted.ends_with("Run RotateCoreKeys again to rotate it")
    );
    let failed =
      interrupted_rotation_warning(&keys, Err(anyhow!("refused")))
        .unwrap();
    assert!(
      failed.contains("(RotateCoreKeys finishes it) | refused"),
      "{failed}"
    );
  }

  /// O-K-15: Core's key file under /run/secrets/ isn't rotated,
  /// whatever its mode: it may be a copy of a secret, which Docker
  /// Compose writes again at each start of the container, and that
  /// copy would bring back the previous key, which the Peripheries no
  /// longer accept after the rotation. Refused at once: no Periphery
  /// is asked, and nothing is written. Before, the rotation went
  /// through. The startup warnings of a rotation an earlier version
  /// began there don't send the operator to RotateCoreKeys. Runs
  /// [core_key_rotation_under_run_secrets_in_namespace], with real
  /// files at the real path.
  #[test]
  fn a_core_key_file_under_run_secrets_is_not_rotated() {
    run_in_namespace(
      "helpers::core_key_rotation::tests::core_key_rotation_under_run_secrets_in_namespace",
    );
  }

  #[tokio::test]
  #[ignore = "run in a mount namespace by a_core_key_file_under_run_secrets_is_not_rotated"]
  async fn core_key_rotation_under_run_secrets_in_namespace() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    let Some(dir) = tmpfs_over_run() else {
      return;
    };
    let secrets = Path::new(DOCKER_SECRETS);
    let source = dir.join("source.key");
    load(&format!("file:{}", source.display()));
    // The key file `from` copied to `path` with `mode`, as Docker
    // Compose copies a secret.
    let copy = |from: &Path, path: &Path, mode: u32| {
      std::fs::create_dir_all(path.parent().unwrap()).unwrap();
      std::fs::copy(from, path).unwrap();
      std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(mode),
      )
      .unwrap();
    };
    // What a rotation could change: the files in the directory, and
    // the key file's bytes, inode, mode and modification time.
    let state = |path: &Path| {
      let mut names = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
      names.sort();
      let metadata = std::fs::metadata(path).unwrap();
      (
        names,
        std::fs::read(path).unwrap(),
        metadata.ino(),
        metadata.mode(),
        (metadata.mtime(), metadata.mtime_nsec()),
      )
    };
    let servers = [(server("a"), ServerState::Ok)];
    let plan = CoreKeyRotationPlan::new(&servers, false).unwrap();

    let key_file = secrets.join("core.key");
    let link = dir.join("link.key");
    std::os::unix::fs::symlink(&key_file, &link).unwrap();
    for mode in [0o600, 0o444] {
      copy(&source, &key_file, mode);
      // By its path, and through a symlink from outside.
      for spec in [&key_file, &link] {
        let before = state(&key_file);
        let keys = load(&format!("file:{}", spec.display()));
        let current = keys.load().public.to_string();
        let peripheries = Peripheries::new(&["a"], &current);
        let e =
          match rotate_core_keys(&keys, &plan, &peripheries).await {
            Ok(_) => panic!("Rotated {spec:?}"),
            Err(e) => format!("{e:#}"),
          };
        assert!(
          e.contains(&format!("{key_file:?} is under /run/secrets/")),
          "{e}"
        );
        assert!(e.contains("no Periphery was asked"), "{e}");
        // No Periphery was asked to prepare.
        assert_eq!(
          peripheries.accepted("a"),
          std::slice::from_ref(&current)
        );
        assert_eq!(state(&key_file), before);
        assert_eq!(keys.load().public.as_str(), current);
        assert!(!keys.rotation_pending());
        // The check RotateCoreKeys makes at once.
        assert!(
          check_key_file_outside_docker_secrets(&keys).is_err()
        );
      }
      std::fs::remove_file(&key_file).unwrap();
    }

    // Beside it: rotated.
    for path in ["/run/core.key", "/run/secrets2/core.key"] {
      let path = Path::new(path);
      copy(&source, path, 0o600);
      let keys = load(&format!("file:{}", path.display()));
      check_key_file_outside_docker_secrets(&keys).unwrap();
      let current = keys.load().public.to_string();
      let peripheries = Peripheries::new(&["a"], &current);
      let rotation =
        rotate_core_keys(&keys, &plan, &peripheries).await.unwrap();
      let CoreKeyRotation::Committed { next, .. } = rotation else {
        panic!("not committed: {path:?}");
      };
      assert_eq!(peripheries.accepted("a"), [next]);
    }

    // A rotation an earlier version began there, interrupted before
    // the switch: its next key beside the key file. Neither warning
    // sends the operator to RotateCoreKeys, which refuses the key
    // file: the startup's own (mogh_pki 4.2.0 aborts the rotation,
    // 4.2.1 refuses to), and the one of a failure (4.2.1's).
    copy(&source, &key_file, 0o600);
    let candidate = dir.join("candidate.key");
    load(&format!("file:{}", candidate.display()));
    let next = secrets.join("core.key.next");
    let spec = format!("file:{}", key_file.display());
    // The key pair at startup, with the next key left there.
    let interrupted = || {
      copy(&candidate, &next, 0o600);
      let keys = load(&spec);
      assert!(keys.candidate_waiting());
      keys
    };
    let check = |warning: Option<String>| {
      let warning = warning.unwrap();
      assert!(
        warning
          .contains(&format!("{key_file:?} is under /run/secrets/")),
        "{warning}"
      );
      assert!(!warning.contains("Run RotateCoreKeys"), "{warning}");
      assert!(
        !warning.contains("RotateCoreKeys finishes"),
        "{warning}"
      );
      warning
    };
    let keys = interrupted();
    check(interrupted_rotation_warning(
      &keys,
      resolve_interrupted_rotation(&keys),
    ));
    let keys = interrupted();
    let failed = check(interrupted_rotation_warning(
      &keys,
      Err(anyhow!("refused")),
    ));
    assert!(
      failed.contains(&format!(
        "Remove the next key the rotation left there ({next:?})"
      )),
      "{failed}"
    );
  }
}
