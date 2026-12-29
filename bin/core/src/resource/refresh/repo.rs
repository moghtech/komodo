//! The refresh of a Repo's cached latest commit, from Core's clone.

use anyhow::Context as _;
use komodo_client::entities::{
  RepoExecutionArgs,
  repo::{Repo, RepoInfo},
};

use crate::{
  config::core_config,
  helpers::{git_token, repo_cache::hold_repo},
  resource,
};

/// Refreshes the Repo's cached latest commit (RefreshRepoCache, and
/// the refresh loop). Writes only the info fields it computes.
pub async fn refresh_repo_cache(repo: Repo) -> anyhow::Result<()> {
  let previous_info = repo.info.clone();

  if repo.config.git_provider.is_empty()
    || repo.config.repo.is_empty()
  {
    // Nothing to do
    return Ok(());
  }

  let mut clone_args: RepoExecutionArgs = (&repo).into();
  let repo_path =
    clone_args.unique_path(&core_config().repo_directory)?;
  clone_args.destination = Some(repo_path.display().to_string());
  let _in_use = hold_repo(&repo_path).await;

  let access_token = if let Some(username) = &clone_args.account {
    git_token(&clone_args.provider, username, |https| {
        clone_args.https = https
      })
      .await
      .with_context(
        || format!("Failed to get git token in call to db. Stopping run. | {} | {username}", clone_args.provider),
      )?
  } else {
    None
  };

  let (res, _) = git::pull_or_clone(
    clone_args,
    &core_config().repo_directory,
    access_token,
  )
  .await
  .with_context(|| {
    format!("Failed to update repo at {repo_path:?}")
  })?;

  let info = RepoInfo {
    last_pulled_at: repo.info.last_pulled_at,
    last_built_at: repo.info.last_built_at,
    built_hash: repo.info.built_hash,
    built_message: repo.info.built_message,
    latest_hash: res.commit_hash,
    latest_message: res.commit_message,
  };

  // Only the fields computed by this refresh are written.
  // `last_pulled_at` / `built_*` are owned by the repo executions,
  // which may have finished while the repo was pulled above.
  resource::update_changed_info_fields::<Repo>(
    &repo.id,
    &previous_info,
    &info,
    &["latest_hash", "latest_message"],
  )
  .await
  .context("failed to update repo info on db")?;

  Ok(())
}
