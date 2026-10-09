use std::path::Path;

use komodo_client::entities::{
  RepoExecutionArgs, RepoExecutionResponse,
};

use crate::{
  clone::clone_locked,
  pull::pull_locked,
  run::{RepoRun, locked},
};

/// This is a mix of clone / pull.
///   - If the folder doesn't exist, it will clone the repo.
///     - Second variable in tuple will be `true`
///   - If it does, it will ensure the remote is correct,
///     ensure the correct branch is (force) checked out,
///     force pull the repo, and switch to specified hash if provided.
///
/// Decided holding the path's lock (see [locked]), so a clone of the
/// path running meanwhile is complete by then. A request which reuses
/// the result of one which just ran cloned nothing (`false`).
pub async fn pull_or_clone<T>(
  clone_args: T,
  root_repo_dir: &Path,
  access_token: Option<String>,
) -> anyhow::Result<(RepoExecutionResponse, bool)>
where
  T: Into<RepoExecutionArgs> + std::fmt::Debug,
{
  let run =
    RepoRun::new(clone_args.into(), root_repo_dir, access_token)
      .await?;
  let (res, cloned) = locked(run, |run| async {
    if run.res.path.exists() {
      (pull_locked(run).await, false)
    } else {
      (clone_locked(run).await, true)
    }
  })
  .await;
  Ok((res, cloned.unwrap_or_default()))
}
