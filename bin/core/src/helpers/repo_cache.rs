//! Keeps the clones in the Core repo directory as they are while
//! Core reads them.
//!
//! The lock lib/git takes of a clone ends with the clone / pull. Until
//! the files are read, another pull of the same clone could change
//! them (for a clone pinned to a commit, it first moves to the latest
//! one), and ClearRepoCache could delete them. A Sync listing a
//! directory then finds fewer resource files, without an error, and
//! with `delete` it could delete the resources it missed.

use std::{
  path::{Path, PathBuf},
  sync::{Arc, OnceLock},
  time::Duration,
};

use mogh_cache::{CacheEntry, TimeoutCache};
use tokio::sync::{
  OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard,
  RwLock,
};

/// Waits until nothing else uses the clone at `path`, then keeps it
/// from being pulled, written or cleared until the guard is dropped.
/// Take it before the pull, and keep it until the files are read.
///
/// Not reentrant: taking it again while holding one can deadlock.
pub async fn hold_repo(path: &Path) -> RepoInUse {
  repo_locks().hold(path).await
}

/// Waits until no clone is in use, then keeps all of them
/// from being used until the guard is dropped.
pub async fn hold_all_repos() -> OwnedRwLockWriteGuard<()> {
  repo_locks().hold_all().await
}

/// See [hold_repo].
pub struct RepoInUse {
  _repo: OwnedMutexGuard<CacheEntry<()>>,
  _all: OwnedRwLockReadGuard<()>,
}

struct RepoLocks {
  /// Only used for its locks. It prunes those of
  /// the paths no longer in use itself.
  repos: TimeoutCache<PathBuf, ()>,
  all: Arc<RwLock<()>>,
}

fn repo_locks() -> &'static RepoLocks {
  static REPO_LOCKS: OnceLock<RepoLocks> = OnceLock::new();
  REPO_LOCKS.get_or_init(RepoLocks::new)
}

impl RepoLocks {
  fn new() -> RepoLocks {
    RepoLocks {
      repos: TimeoutCache::new(Duration::ZERO),
      all: Default::default(),
    }
  }

  async fn hold(&self, path: &Path) -> RepoInUse {
    let repo = self.repos.get_lock(path.to_path_buf()).await;
    RepoInUse {
      _repo: repo.lock_owned().await,
      _all: self.all.clone().read_owned().await,
    }
  }

  async fn hold_all(&self) -> OwnedRwLockWriteGuard<()> {
    self.all.clone().write_owned().await
  }
}

#[cfg(test)]
mod tests {
  use std::future::Future;

  use komodo_client::entities::{
    RepoExecutionArgs, build::Build, repo::Repo, stack::Stack,
    sync::ResourceSync,
  };

  use crate::{
    config::core_config, helpers::source_file::SourceFileCommit,
  };

  use super::*;

  async fn waits<T>(
    time: Duration,
    future: impl Future<Output = T>,
  ) -> bool {
    tokio::time::timeout(time, future).await.is_err()
  }

  #[tokio::test]
  async fn a_repo_in_use_is_waited_for() {
    let locks = RepoLocks::new();
    let short = Duration::from_millis(100);
    let (repo, other) = (Path::new("/repo"), Path::new("/other"));

    let in_use = locks.hold(repo).await;
    assert!(waits(short, locks.hold(repo)).await);
    assert!(!waits(short, locks.hold(other)).await);
    assert!(waits(short, locks.hold_all()).await);
    drop(in_use);
    assert!(!waits(short, locks.hold(repo)).await);

    let clearing = locks.hold_all().await;
    assert!(waits(short, locks.hold(repo)).await);
    drop(clearing);
    assert!(!waits(short, locks.hold(repo)).await);
  }

  /// Whatever reads or writes a clone waits for its turn first. One
  /// which doesn't fails within the time, or goes on to the database:
  /// there is none, which ends the test run with exit code 1.
  #[tokio::test]
  async fn everything_using_a_repo_holds_it() {
    let root = &core_config().repo_directory;
    macro_rules! resource {
      ($type:ident, $name:literal) => {{
        let mut resource = $type::default();
        resource.config.git_provider = "git.invalid".into();
        resource.config.repo = concat!("org/", $name).into();
        resource.config.branch = "main".into();
        resource
      }};
    }
    let stack = resource!(Stack, "stack");
    let build = resource!(Build, "build");
    let repo = resource!(Repo, "repo");
    let sync = resource!(ResourceSync, "sync");
    let written =
      RepoExecutionArgs::from(&resource!(Stack, "written"));

    let mut held = Vec::new();
    for args in [
      RepoExecutionArgs::from(&stack),
      RepoExecutionArgs::from(&build),
      RepoExecutionArgs::from(&repo),
      RepoExecutionArgs::from(&sync),
      written.clone(),
    ] {
      held.push(hold_repo(&args.unique_path(root).unwrap()).await);
    }

    let write =
      SourceFileCommit::prepare(written, "compose.yaml".into())
        .await
        .unwrap();
    let mut logs = Vec::new();
    let time = Duration::from_secs(3);
    let (stack, build, repo, sync, write) = tokio::join!(
      waits(
        time,
        crate::stack::remote::get_repo_compose_contents(
          &stack, None, None
        )
      ),
      waits(time, crate::resource::refresh_build_cache(build)),
      waits(time, crate::resource::refresh_repo_cache(repo)),
      waits(
        time,
        crate::sync::remote::get_remote_resources(&sync, None)
      ),
      waits(time, write.commit("message", "contents", &mut logs)),
    );
    assert_eq!(
      [
        ("Stack", stack),
        ("Build", build),
        ("Repo", repo),
        ("Sync", sync),
        ("write", write),
      ],
      ["Stack", "Build", "Repo", "Sync", "write"]
        .map(|user| (user, true)),
      "whether each waited"
    );
  }
}
