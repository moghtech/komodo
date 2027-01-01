use std::path::Path;

use command::{CommandOptions, run_komodo_standard_command};
use formatting::format_serror;
use komodo_client::entities::{
  RepoExecutionArgs, RepoExecutionResponse, all_logs_success,
  update::Log,
};

use crate::{
  get_commit_hash_log, network_command_options, network_env,
  run::{RepoRun, locked},
};

/// This will pull in a way that handles edge cases
/// from possible state of the repo. For example, the user
/// can change branch after clone, or even the remote.
/// Holds the path's lock (see [locked]).
pub async fn pull<T>(
  clone_args: T,
  root_repo_dir: &Path,
  access_token: Option<String>,
) -> anyhow::Result<RepoExecutionResponse>
where
  T: Into<RepoExecutionArgs> + std::fmt::Debug,
{
  let run =
    RepoRun::new(clone_args.into(), root_repo_dir, access_token)
      .await?;
  let (res, _) =
    locked(run, |run| async { (pull_locked(run).await, ()) }).await;
  Ok(res)
}

/// [pull], while holding the path's lock.
pub(crate) async fn pull_locked(
  run: RepoRun,
) -> RepoExecutionResponse {
  let RepoRun {
    args,
    url: repo_url,
    auth,
    mut res,
  } = run;

  // Check for '.git' path to see if the folder is initialized as a git repo
  let dot_git_path = res.path.join(".git");
  if !dot_git_path.exists() {
    crate::init::init_locked(&res.path, &args, &mut res.logs).await;
    if !all_logs_success(&res.logs) {
      return res;
    }
  }

  // Set remote url. The plain url also scrubs the token which
  // clones made before it moved to the environment kept there.
  let set_remote = run_komodo_standard_command(
    "Set Git Remote",
    format!("git remote set-url origin {repo_url}"),
    CommandOptions::default().path(res.path.as_ref()),
  )
  .await;
  res.logs.push(set_remote);
  if !all_logs_success(&res.logs) {
    return res;
  }

  let env = network_env(auth.as_ref()).await;

  // First fetch remote branches before checkout
  let mut fetch = run_komodo_standard_command(
    "Git Fetch",
    "git fetch --all --prune",
    network_command_options(Some(&res.path), &env),
  )
  .await;
  if !fetch.success {
    if let Some(auth) = &auth {
      auth.sanitize(&mut fetch);
    }
    res.logs.push(fetch);
    return res;
  }

  // Checking out can lazy-fetch blobs of a blobless clone from the
  // promisor remote, so it needs the network environment (auth,
  // stall limits) like the fetch above.
  let mut checkout = run_komodo_standard_command(
    "Checkout branch",
    format!("git checkout -f {}", args.branch),
    network_command_options(Some(&res.path), &env),
  )
  .await;
  if let Some(auth) = &auth {
    auth.sanitize(&mut checkout);
  }
  res.logs.push(checkout);
  if !all_logs_success(&res.logs) {
    return res;
  }

  let mut pull_log = run_komodo_standard_command(
    "Git pull",
    format!("git pull --rebase --force origin {}", args.branch),
    network_command_options(Some(&res.path), &env),
  )
  .await;
  if let Some(auth) = &auth {
    auth.sanitize(&mut pull_log);
  }
  res.logs.push(pull_log);
  if !all_logs_success(&res.logs) {
    return res;
  }

  if let Some(commit) = args.commit {
    // Same lazy fetch as the checkout above.
    let mut reset_log = run_komodo_standard_command(
      "Set commit",
      format!("git reset --hard {commit}"),
      network_command_options(Some(&res.path), &env),
    )
    .await;
    if let Some(auth) = &auth {
      auth.sanitize(&mut reset_log);
    }
    res.logs.push(reset_log);
    if !all_logs_success(&res.logs) {
      return res;
    }
  }

  match get_commit_hash_log(&res.path).await {
    Ok((log, hash, message)) => {
      res.logs.push(log);
      res.commit_hash = Some(hash);
      res.commit_message = Some(message);
    }
    Err(e) => {
      res.logs.push(Log::simple(
        "Latest Commit",
        format_serror(
          &e.context("Failed to get latest commit").into(),
        ),
      ));
    }
  };

  res
}
