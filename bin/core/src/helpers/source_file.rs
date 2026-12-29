//! Writes one file into the git checkout of a resource's source (its
//! own repo, or its linked Repo's), then commits and pushes it: the
//! git side of WriteStackFileContents, WriteBuildFileContents,
//! WriteSyncFileContents and CommitSync. Each caller builds the
//! file's path in the checkout and refreshes its resource after; the
//! path containment and the git token handling are here, once, so a
//! hardening of them reaches every resource type.

use std::path::PathBuf;

use anyhow::Context as _;
use formatting::format_serror;
use komodo_client::entities::{
  RepoExecutionArgs, all_logs_success, update::Log,
};
use mogh_error::{AddStatusCode as _, StatusCode};

use crate::{
  config::core_config,
  helpers::{
    git_token, repo_cache::hold_repo,
    validations::contained_write_path,
  },
};

/// A file write into a resource's git checkout: prepared
/// ([SourceFileCommit::prepare]) before anything touches the checkout,
/// then run ([SourceFileCommit::commit]). Holds the git token, so it
/// has no `Debug`.
pub struct SourceFileCommit {
  /// The source, cloned to `root`, with the git provider's https
  /// setting.
  args: RepoExecutionArgs,
  /// The checkout, under the Core repo directory.
  root: PathBuf,
  /// The file, relative to `root`.
  file_path: PathBuf,
  /// The git account's token, for the pull.
  token: Option<String>,
  /// The same token for the push, given to git per command.
  auth: Option<git::GitAuth>,
}

impl SourceFileCommit {
  /// Prepares writing `file_path` (relative to the checkout) into the
  /// checkout of `source`: the checkout's path under the Core repo
  /// directory, the refusal (`400`) of a file path outside of it
  /// before the repo is touched (the write checks it again after the
  /// pull), and the token of the source's git account, looked up by
  /// the provider the source is cloned from (which also sets `https`
  /// as the provider is configured).
  pub async fn prepare(
    mut source: RepoExecutionArgs,
    file_path: PathBuf,
  ) -> mogh_error::Result<SourceFileCommit> {
    let root = source.unique_path(&core_config().repo_directory)?;
    source.destination = Some(root.display().to_string());

    contained_write_path(&root, &file_path)
      .status_code(StatusCode::BAD_REQUEST)?;

    let token = if let Some(account) = &source.account {
      git_token(&source.provider, account, |https| {
        source.https = https
      })
      .await
      .with_context(|| {
        format!(
          "Failed to get git token. Stopping run. | {} | {account}",
          source.provider
        )
      })?
    } else {
      None
    };
    let auth = token
      .as_deref()
      .map(|token| git::GitAuth::new(&source, token))
      .transpose()?;

    Ok(SourceFileCommit {
      args: source,
      root,
      file_path,
      token,
      auth,
    })
  }

  /// Writes `contents` to the file, commits it with `message` and
  /// pushes, logging each step into `logs`: inits the checkout as a
  /// repo when there is none (so a file can be committed on a branch
  /// which doesn't exist yet), pulls the latest changes (for a linear
  /// history), then writes, commits and pushes, resetting the
  /// checkout when that fails, so local changes don't mask the remote
  /// contents the caller's refresh reads. Returns whether it got to
  /// the write: `false` when the init or the pull failed (the caller
  /// has nothing to refresh).
  pub async fn commit(
    self,
    message: &str,
    contents: &str,
    logs: &mut Vec<Log>,
  ) -> bool {
    let SourceFileCommit {
      args,
      root,
      file_path,
      token,
      auth,
    } = self;

    let _in_use = hold_repo(&root).await;

    if !root.join(".git").exists() {
      git::init_folder_as_repo(&root, &args, logs).await;
      if !all_logs_success(logs) {
        return false;
      }
    }

    // Kept for the commit, `args` moves into the pull.
    let branch = args.branch.clone();
    match git::pull_or_clone(
      args,
      &core_config().repo_directory,
      token,
    )
    .await
    .context("Failed to pull latest changes before commit")
    {
      Ok((res, _)) => logs.extend(res.logs),
      Err(e) => {
        logs.push(Log::error("Pull Repo", format_serror(&e.into())));
        return false;
      }
    };
    if !all_logs_success(logs) {
      return false;
    }

    let res = git::write_commit_file_or_reset(
      message,
      &root,
      &file_path,
      contents,
      &branch,
      auth.as_ref(),
    )
    .await;
    logs.extend(res.logs);
    true
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{DefaultRepoFolder, GitSource};

  use super::*;

  fn source(account: &str) -> RepoExecutionArgs {
    RepoExecutionArgs::new(
      "web",
      GitSource {
        provider: "git.example.com",
        https: true,
        account,
        repo: "org/web",
        branch: "main",
        commit: "",
      },
      "",
      DefaultRepoFolder::Stacks,
    )
  }

  /// The file is prepared under the checkout in the Core repo
  /// directory, and a path out of it is refused (`400`) before the
  /// repo or the git accounts are touched.
  #[tokio::test]
  async fn files_outside_the_checkout_are_refused() {
    let write = SourceFileCommit::prepare(
      source(""),
      PathBuf::from("stacks/web/compose.yaml"),
    )
    .await
    .unwrap();
    assert!(write.root.starts_with(&core_config().repo_directory));
    assert_eq!(
      write.args.destination.as_deref(),
      Some(write.root.display().to_string().as_str())
    );
    assert_eq!(
      write.file_path,
      PathBuf::from("stacks/web/compose.yaml")
    );
    assert!(write.token.is_none() && write.auth.is_none());

    for outside in
      ["../other/compose.yaml", "/etc/passwd", ".git/config"]
    {
      // An account which would need the database: the refusal comes
      // first.
      let e = SourceFileCommit::prepare(
        source("deploy-bot"),
        PathBuf::from(outside),
      )
      .await
      .err()
      .unwrap();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{outside}");
    }
  }
}
