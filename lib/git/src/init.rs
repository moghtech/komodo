use std::path::Path;

use anyhow::Context;
use command::{CommandOptions, run_komodo_standard_command};
use formatting::format_serror;
use komodo_client::entities::{
  RepoExecutionArgs, all_logs_success, update::Log,
};

use crate::{check_installed, run::exclusive};

/// Initializes `folder_path` as a git repo with the remote of `args`
/// as `origin` (the plain url: the access token is given to each
/// command which reaches the remote, see [crate::GitAuth]), on the
/// branch of `args`. Holds the path's lock, like a clone / pull of it.
pub async fn init_folder_as_repo(
  folder_path: &Path,
  args: &RepoExecutionArgs,
  logs: &mut Vec<Log>,
) {
  exclusive(folder_path, init_locked(folder_path, args, logs)).await
}

/// [init_folder_as_repo], while holding the path's lock.
pub(crate) async fn init_locked(
  folder_path: &Path,
  args: &RepoExecutionArgs,
  logs: &mut Vec<Log>,
) {
  if let Err(e) = check_installed().await {
    logs.push(Log::error("Git Init", format_serror(&e.into())));
    return;
  };

  // 'git init' runs in the folder, it has to exist first.
  if let Err(e) = tokio::fs::create_dir_all(folder_path)
    .await
    .with_context(|| {
      format!("Failed to initialize folder {folder_path:?}")
    })
  {
    logs.push(Log::error("Git Init", format_serror(&e.into())));
    return;
  }

  // Initialize the folder as a git repo
  let init_repo = run_komodo_standard_command(
    "Git Init",
    "git init",
    CommandOptions::default().path(folder_path),
  )
  .await;
  logs.push(init_repo);
  if !all_logs_success(logs) {
    return;
  }

  let repo_url = match args.remote_url(None) {
    Ok(url) => url,
    Err(e) => {
      logs
        .push(Log::error("Add git remote", format_serror(&e.into())));
      return;
    }
  };

  // Set remote url
  let set_remote = run_komodo_standard_command(
    "Add git remote",
    format!("git remote add origin {repo_url}"),
    CommandOptions::default().path(folder_path),
  )
  .await;
  if !set_remote.success {
    logs.push(set_remote);
    return;
  }

  // Set branch.
  let init_repo = run_komodo_standard_command(
    "Set Branch",
    format!("git switch -c {}", args.branch),
    CommandOptions::default().path(folder_path),
  )
  .await;
  if !init_repo.success {
    logs.push(init_repo);
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::DefaultRepoFolder;

  use super::*;

  /// The folder to initialize may not exist yet,
  /// eg the first file written to a fresh resource.
  #[tokio::test]
  async fn init_creates_the_folder() {
    let folder = std::env::temp_dir().join(format!(
      "komodo-git-init-test-{}/nested",
      std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(folder.parent().unwrap()).await;

    let args = RepoExecutionArgs {
      name: String::from("test"),
      provider: String::from("github.com"),
      https: true,
      account: None,
      repo: Some(String::from("moghtech/komodo")),
      branch: String::from("main"),
      commit: None,
      destination: None,
      default_folder: DefaultRepoFolder::NotApplicable,
    };

    let mut logs = Vec::new();
    init_folder_as_repo(&folder, &args, &mut logs).await;

    assert!(
      all_logs_success(&logs),
      "init should succeed | {logs:#?}"
    );
    assert!(
      folder.join(".git").exists(),
      "repo should be initialized"
    );

    tokio::fs::remove_dir_all(folder.parent().unwrap())
      .await
      .expect("Failed to clean up test folder");
  }
}
