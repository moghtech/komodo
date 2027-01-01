//! What clone, pull and pull_or_clone share: the setup of a run, and
//! the one lock of each clone path.

use std::{
  future::Future,
  path::{Path, PathBuf},
  sync::OnceLock,
  time::Duration,
};

use komodo_client::entities::{
  RepoExecutionArgs, RepoExecutionResponse,
};
use mogh_cache::TimeoutCache;

use crate::{GitAuth, check_installed};

/// A clone or pull of `args` into [RepoExecutionResponse::path].
pub(crate) struct RepoRun {
  pub args: RepoExecutionArgs,
  /// The plain remote url, which git saves in the clone
  /// (the access token is in [RepoRun::auth]).
  pub url: String,
  pub auth: Option<GitAuth>,
  pub res: RepoExecutionResponse,
}

impl RepoRun {
  pub async fn new(
    args: RepoExecutionArgs,
    root_repo_dir: &Path,
    access_token: Option<String>,
  ) -> anyhow::Result<RepoRun> {
    check_installed().await?;
    let url = args.remote_url(None)?;
    let auth =
      access_token.map(|token| GitAuth::with_url(url.clone(), token));
    let res = RepoExecutionResponse {
      path: args.path(root_repo_dir),
      logs: Vec::new(),
      commit_hash: None,
      commit_message: None,
    };
    Ok(RepoRun {
      args,
      url,
      auth,
      res,
    })
  }
}

/// A finished clone / pull of a path, reused by the runs of the same
/// args and credentials which come in shortly after. The default (no
/// args) is reused by nothing, see [exclusive].
#[derive(Clone, Default)]
pub(crate) struct FinishedRun {
  args: Option<RepoExecutionArgs>,
  /// See [GitAuth::fingerprint].
  auth: Option<u64>,
  res: RepoExecutionResponse,
}

/// How long a finished run is reused.
const REUSE_FOR: Duration = Duration::from_secs(5);

/// The cache prunes the entries of paths no longer in use itself.
fn path_locks() -> &'static TimeoutCache<PathBuf, FinishedRun> {
  static PATH_LOCKS: OnceLock<TimeoutCache<PathBuf, FinishedRun>> =
    OnceLock::new();
  PATH_LOCKS.get_or_init(|| TimeoutCache::new(REUSE_FOR))
}

/// Runs `git_op` (a clone or pull of `run`) holding the lock of the
/// clone path, which every clone, pull and pull_or_clone of the path
/// takes (and the writes to it, see [exclusive]). Unlocked, runs
/// sharing a clone (eg. Stacks linking one Repo, deployed in a batch)
/// raced: two first clones into one directory, or a clone deleting
/// the directory another run was cloning into or pulling.
///
/// A run of the same args and credentials which finished less than
/// 5 s ago is returned instead, with `None`: concurrent requests wait
/// for the first, then share its result. A run with other credentials
/// (eg. retried with a token after failing without) runs.
pub(crate) async fn locked<T, F, Fut>(
  run: RepoRun,
  git_op: F,
) -> (RepoExecutionResponse, Option<T>)
where
  F: FnOnce(RepoRun) -> Fut,
  Fut: Future<Output = (RepoExecutionResponse, T)>,
{
  let lock = path_locks().get_lock(run.res.path.clone()).await;
  let mut finished = lock.lock().await;
  let auth = run.auth.as_ref().map(GitAuth::fingerprint);
  if let Some(Ok(FinishedRun {
    args: Some(args),
    auth: finished_auth,
    res,
  })) = finished.fresh_res()
    && args == run.args
    && finished_auth == auth
  {
    return (res, None);
  }
  let args = run.args.clone();
  let (res, output) = git_op(run).await;
  finished.set(&Ok(FinishedRun {
    args: Some(args),
    auth,
    res: res.clone(),
  }));
  (res, Some(output))
}

/// Runs `op`, which changes the clone at `path` (a commit, an init),
/// holding the path's lock, so no clone / pull of it runs meanwhile.
/// The finished run of the path isn't reused after: the next pull
/// reports the new commit.
pub(crate) async fn exclusive<T>(
  path: &Path,
  op: impl Future<Output = T>,
) -> T {
  let lock = path_locks().get_lock(path.to_path_buf()).await;
  let mut finished = lock.lock().await;
  let output = op.await;
  // A run without args, which no run matches.
  finished.set(&Ok(FinishedRun::default()));
  output
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::all_logs_success;

  use crate::test_remote::{TestDir, TestRemote, run_git, test_dir};

  use super::*;

  fn dir(name: &str) -> TestDir {
    test_dir(&format!("run-{name}"))
  }

  const SECRET: &str = "komodo-run-test-secret";

  /// Concurrent first runs of one clone path: one clones, the others
  /// wait for it and share its result, none fails.
  #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
  async fn concurrent_runs_of_a_path_share_one_clone() {
    let dir = dir("concurrent");
    let remote = TestRemote::start(&dir, SECRET).await;
    let repos = dir.join("repos");
    let args = remote.args("shared");

    let runs = (0..5).map(|_| {
      let args = args.clone();
      let repos = repos.clone();
      tokio::spawn(async move {
        crate::pull_or_clone(args, &repos, Some(SECRET.to_string()))
          .await
          .unwrap()
      })
    });
    let results = futures_util_join_all(runs).await;
    for (res, _) in &results {
      assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
      assert!(res.commit_hash.is_some());
    }
    let cloned = results.iter().filter(|(_, cloned)| *cloned).count();
    assert_eq!(cloned, 1, "one clone, the others reuse it");
    assert_eq!(
      std::fs::read_to_string(args.path(&repos).join("file.toml"))
        .unwrap(),
      "remote contents\n"
    );
  }

  /// A clone which fails (here at the commit to check out) leaves the
  /// existing clone as it was, and nothing next to it. A run with
  /// other args (the commit) isn't served the last one's result.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_failed_clone_keeps_the_existing_one() {
    let dir = dir("failed");
    let remote = TestRemote::start(&dir, SECRET).await;
    let repos = dir.join("repos");
    let args = remote.args("kept");
    let path = args.path(&repos);

    let res = crate::clone(args.clone(), &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    let marker = path.join("marker");
    std::fs::write(&marker, "").unwrap();

    // The same args within 5 s: the clone just made is reused.
    let res = crate::clone(args.clone(), &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert!(marker.exists(), "reused, not cloned again");

    let missing_commit = RepoExecutionArgs {
      commit: Some(String::from("0123456789abcdef")),
      ..args.clone()
    };
    let res =
      crate::clone(missing_commit, &repos, Some(SECRET.into()))
        .await
        .unwrap();
    assert!(!all_logs_success(&res.logs), "{:#?}", res.logs);
    assert!(marker.exists(), "the existing clone stays");
    assert_eq!(
      std::fs::read_to_string(path.join("file.toml")).unwrap(),
      "remote contents\n"
    );
    let siblings = std::fs::read_dir(&repos)
      .unwrap()
      .flatten()
      .map(|entry| entry.file_name())
      .collect::<Vec<_>>();
    assert_eq!(siblings, ["kept"], "{siblings:?}");

    // A commit which exists: other args, so cloned afresh.
    let head = run_git(&path, &["rev-parse", "HEAD"]);
    let at_head = RepoExecutionArgs {
      commit: Some(head),
      ..args
    };
    let res = crate::clone(at_head, &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert!(!marker.exists(), "cloned afresh");
  }

  /// The first clone is blobless, so a large history does not have
  /// to fit inside the network timeout, and the steps which then
  /// lazy-fetch blobs (pull, resetting to a pinned commit) work
  /// against the authenticated remote.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn first_clone_is_blobless_and_lazy_fetches_work() {
    let dir = dir("blobless");
    let remote = TestRemote::start(&dir, SECRET).await;
    let repos = dir.join("repos");
    let args = remote.args("blobless");
    let path = args.path(&repos);

    let res = crate::clone(args.clone(), &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert_eq!(
      run_git(
        &path,
        &["config", "--get", "remote.origin.partialclonefilter"]
      ),
      "blob:none"
    );
    assert_eq!(
      std::fs::read_to_string(path.join("file.toml")).unwrap(),
      "remote contents\n"
    );
    let first = run_git(&path, &["rev-parse", "HEAD"]);

    remote.advance(&dir, "newer contents\n");
    let res = crate::pull(args.clone(), &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert_eq!(
      std::fs::read_to_string(path.join("file.toml")).unwrap(),
      "newer contents\n"
    );

    // Back to the pinned first commit: its blobs were never in the
    // clone, they are lazy-fetched with the auth environment.
    let pinned = RepoExecutionArgs {
      commit: Some(first),
      ..args
    };
    let res = crate::pull(pinned, &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert_eq!(
      std::fs::read_to_string(path.join("file.toml")).unwrap(),
      "remote contents\n"
    );
  }

  /// A write to the clone isn't followed by a reused pull from before
  /// it: the pull right after reports the pushed commit.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_write_ends_the_reuse_of_the_last_pull() {
    let dir = dir("write");
    let remote = TestRemote::start(&dir, SECRET).await;
    let repos = dir.join("repos");
    let args = remote.args("written");
    let path = args.path(&repos);

    let (res, _) =
      crate::pull_or_clone(args.clone(), &repos, Some(SECRET.into()))
        .await
        .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    let before = res.commit_hash.unwrap();

    let auth = crate::GitAuth::new(&args, SECRET).unwrap();
    let res = crate::write_commit_file_or_reset(
      "Test",
      &path,
      Path::new("file.toml"),
      "written contents\n",
      "main",
      Some(&auth),
    )
    .await;
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    let written = res.commit_hash.unwrap();
    assert_ne!(before, written);

    let res = crate::pull(args, &repos, Some(SECRET.into()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    assert_eq!(res.commit_hash.unwrap(), written);
  }

  async fn futures_util_join_all<T>(
    handles: impl Iterator<Item = tokio::task::JoinHandle<T>>,
  ) -> Vec<T> {
    let mut results = Vec::new();
    for handle in handles.collect::<Vec<_>>() {
      results.push(handle.await.unwrap());
    }
    results
  }
}
