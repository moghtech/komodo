use std::{
  path::{Path, PathBuf},
  time::Duration,
};

use anyhow::Context;
use command::{
  CommandOptions, run_komodo_standard_command, run_standard_command,
};
use formatting::format_serror;
use komodo_client::entities::{
  RepoExecutionResponse, all_logs_success, update::Log,
};

use crate::{
  check_installed, contained_write_path, get_commit_hash_log,
};

/// Write file, add, commit, push. If any of it fails, the repo is
/// reset back to the latest commit, discarding the local changes,
/// so changes which never reached the remote don't mask
/// the remote contents.
///
/// The file path is user input, it must stay inside the repo,
/// outside of '.git' (see [contained_write_path]).
/// Repo must be cloned.
pub async fn write_commit_file_or_reset(
  commit_msg: &str,
  repo_dir: &Path,
  // relative to repo root
  relative_file_path: &Path,
  contents: &str,
  branch: &str,
) -> RepoExecutionResponse {
  let (full_file_path, relative_file_path) =
    match repo_file_path(repo_dir, relative_file_path) {
      Ok(paths) => paths,
      // Nothing was written, so there is nothing to reset.
      Err(e) => {
        return RepoExecutionResponse {
          path: repo_dir.to_path_buf(),
          logs: vec![Log::error(
            "Write file",
            format_serror(&e.into()),
          )],
          commit_hash: None,
          commit_message: None,
        };
      }
    };

  // The commit to reset back to if the write / commit / push fails.
  let reset_to = latest_commit_hash(repo_dir).await;

  let mut res = match write_commit_file(
    commit_msg,
    repo_dir,
    &full_file_path,
    &relative_file_path,
    contents,
    branch,
  )
  .await
  {
    Ok(res) => res,
    Err(e) => RepoExecutionResponse {
      path: repo_dir.to_path_buf(),
      logs: vec![Log::error("Write file", format_serror(&e.into()))],
      commit_hash: None,
      commit_message: None,
    },
  };

  reset_on_failure(
    &mut res,
    repo_dir,
    reset_to.as_deref(),
    &relative_file_path,
  )
  .await;

  res
}

/// Resolves the user given `relative_file_path` inside the repo
/// for writing. Symlinks are followed, so the returned relative path
/// is the file which is actually written, and what is committed.
///
/// Returns (full path, path relative to the repo root).
fn repo_file_path(
  repo_dir: &Path,
  relative_file_path: &Path,
) -> anyhow::Result<(PathBuf, PathBuf)> {
  let repo_dir = repo_dir.canonicalize().with_context(|| {
    format!("Failed to resolve repo directory {repo_dir:?}")
  })?;
  let full_file_path =
    contained_write_path(&repo_dir, relative_file_path)?;
  let relative_file_path = full_file_path
    .strip_prefix(&repo_dir)
    .with_context(|| {
      format!("Path {relative_file_path:?} is outside of the repo")
    })?
    .to_path_buf();
  Ok((full_file_path, relative_file_path))
}

/// Quotes `arg` as a single argument for [run_komodo_standard_command],
/// which splits the command shell style. File paths and commit
/// messages are user input, and may contain spaces or quotes,
/// which would otherwise split them into extra arguments to git.
fn quote(arg: &str) -> String {
  format!("'{}'", arg.replace('\'', r"'\''"))
}

async fn latest_commit_hash(repo_dir: &Path) -> Option<String> {
  let res = run_standard_command(
    "git rev-parse HEAD",
    CommandOptions::default()
      .path(repo_dir)
      .timeout(Duration::from_secs(5)),
  )
  .await;
  res
    .status
    .success()
    .then(|| res.stdout.trim().to_string())
    .filter(|hash| !hash.is_empty())
}

/// If the commit / push didn't fully succeed, resets the repo back to
/// `reset_to`, discarding the local commit and any leftover
/// changes to `file`.
async fn reset_on_failure(
  res: &mut RepoExecutionResponse,
  repo_dir: &Path,
  reset_to: Option<&str>,
  // relative to repo root
  file: &Path,
) {
  if all_logs_success(&res.logs) {
    return;
  }

  // Without the commit to reset back to, 'git reset --hard HEAD' would
  // keep the local commit in place, which is what must be avoided here.
  let Some(reset_to) = reset_to else {
    res.logs.push(Log::error(
      "Reset local changes",
      String::from(
        "Could not get the commit to reset back to. The local changes are left in place.",
      ),
    ));
    return;
  };

  let reset = run_komodo_standard_command(
    "Reset local changes",
    format!("git reset --hard {reset_to}"),
    CommandOptions::default().path(repo_dir),
  )
  .await;
  let success = reset.success;
  res.logs.push(reset);
  if !success {
    return;
  }

  // A file which was never added to the index
  // is left in place by 'reset --hard'.
  res.logs.push(
    run_komodo_standard_command(
      "Clean local changes",
      format!("git clean -f -- {}", quote(&file.to_string_lossy())),
      CommandOptions::default().path(repo_dir),
    )
    .await,
  );
}

/// Write file, add, commit, push.
/// Repo must be cloned, and the paths resolved with [repo_file_path].
async fn write_commit_file(
  commit_msg: &str,
  repo_dir: &Path,
  full_file_path: &Path,
  // relative to repo root
  relative_file_path: &Path,
  contents: &str,
  branch: &str,
) -> anyhow::Result<RepoExecutionResponse> {
  let mut res = RepoExecutionResponse {
    path: repo_dir.to_path_buf(),
    logs: Vec::new(),
    commit_hash: None,
    commit_message: None,
  };

  // Writes atomically, and creates any missing parent directories.
  mogh_secret_file::write_async(full_file_path, contents)
    .await
    .with_context(|| {
      format!("Failed to write contents to {full_file_path:?}")
    })?;

  res.logs.push(Log::simple(
    "Write file",
    format!("File contents written to {full_file_path:?}"),
  ));

  commit_file_inner(
    commit_msg,
    &mut res,
    repo_dir,
    relative_file_path,
    branch,
  )
  .await;

  Ok(res)
}

async fn commit_file_inner(
  commit_msg: &str,
  res: &mut RepoExecutionResponse,
  repo_dir: &Path,
  // relative to repo root
  file: &Path,
  branch: &str,
) {
  if let Err(e) = check_installed().await {
    res
      .logs
      .push(Log::error("Commit", format_serror(&e.into())));
    return;
  };

  ensure_global_git_config_set().await;

  let add_log = run_komodo_standard_command(
    "Add Files",
    format!("git add -- {}", quote(&file.to_string_lossy())),
    CommandOptions::default().path(repo_dir),
  )
  .await;
  res.logs.push(add_log);
  if !all_logs_success(&res.logs) {
    return;
  }

  let commit_log = run_komodo_standard_command(
    "Commit",
    format!(
      "git commit -m {}",
      quote(&format!("[Komodo] {commit_msg}: update {file:?}"))
    ),
    CommandOptions::default().path(repo_dir),
  )
  .await;

  if !commit_log.success {
    // The user may have nothing to commit, but still should continue push the changes
    if !commit_log.stdout.contains("nothing to commit") {
      res.logs.push(commit_log);
      return;
    }
  } else {
    res.logs.push(commit_log);
  }

  push_with_rebase_retry(res, repo_dir, branch).await;
  if !all_logs_success(&res.logs) {
    return;
  }

  log_latest_commit(res, repo_dir).await;
}

/// Logs the latest commit, and reports it on the response.
/// Called after the push, so a commit which was rebased
/// on the remote is reported as it was pushed.
async fn log_latest_commit(
  res: &mut RepoExecutionResponse,
  repo_dir: &Path,
) {
  match get_commit_hash_log(repo_dir).await {
    Ok((log, hash, message)) => {
      res.logs.push(log);
      res.commit_hash = Some(hash);
      res.commit_message = Some(message);
    }
    Err(e) => res
      .logs
      .push(Log::error("Get commit hash", format_serror(&e.into()))),
  }
}

/// Pushes the local commits. If the remote rejects the push for being
/// behind, rebases the local commits on the latest remote commits
/// and pushes again.
async fn push_with_rebase_retry(
  res: &mut RepoExecutionResponse,
  repo_dir: &Path,
  branch: &str,
) {
  /// Number of rebase + push attempts after a rejected push.
  const MAX_RETRIES: u8 = 2;

  for retry in 0..=MAX_RETRIES {
    let push = run_komodo_standard_command(
      "Push",
      format!("git push --set-upstream origin {branch}"),
      CommandOptions::default().path(repo_dir),
    )
    .await;

    // Only a push rejected for being behind the remote can be retried,
    // anything else (auth, protected branch) is rejected again.
    if push.success
      || retry == MAX_RETRIES
      || !rejected_as_behind(&push)
    {
      res.logs.push(push);
      return;
    }

    // Keep the output of the rejected attempt, but don't fail the run
    // on it, the push after the rebase may still succeed.
    res.logs.push(Log {
      stage: String::from("Push rejected"),
      success: true,
      ..push
    });

    // Fetching to FETCH_HEAD, as a repo initialized by Komodo
    // may not have the remote branch checked out.
    let fetch = run_komodo_standard_command(
      "Fetch remote",
      format!("git fetch origin {branch}"),
      CommandOptions::default().path(repo_dir),
    )
    .await;
    if !fetch.success {
      res.logs.push(fetch);
      return;
    }

    let rebase = run_komodo_standard_command(
      "Rebase on remote",
      "git rebase FETCH_HEAD",
      CommandOptions::default().path(repo_dir),
    )
    .await;
    let success = rebase.success;
    res.logs.push(rebase);
    if !success {
      // Don't leave the repo mid rebase,
      // eg when the remote changed the same lines.
      res.logs.push(
        run_komodo_standard_command(
          "Abort rebase",
          "git rebase --abort",
          CommandOptions::default().path(repo_dir),
        )
        .await,
      );
      return;
    }
  }
}

/// Whether the remote rejected the push because it has commits
/// which the local repo doesn't. This is recoverable by rebasing
/// the local commits on the remote commits and pushing again.
fn rejected_as_behind(push: &Log) -> bool {
  let output = push.combined().to_lowercase();
  output.contains("fetch first")
    || output.contains("non-fast-forward")
    || output.contains("behind its remote counterpart")
}

/// Add, commit, and push.
/// Repo must be cloned.
pub async fn commit_all(
  repo_dir: &Path,
  message: &str,
  branch: &str,
) -> RepoExecutionResponse {
  let mut res = RepoExecutionResponse {
    path: repo_dir.to_path_buf(),
    logs: Vec::new(),
    commit_hash: None,
    commit_message: None,
  };

  if let Err(e) = check_installed().await {
    res
      .logs
      .push(Log::error("Commit", format_serror(&e.into())));
    return res;
  };

  ensure_global_git_config_set().await;

  let add_log = run_komodo_standard_command(
    "Add Files",
    "git add -A",
    CommandOptions::default().path(repo_dir),
  )
  .await;
  res.logs.push(add_log);
  if !all_logs_success(&res.logs) {
    return res;
  }

  let commit_log = run_komodo_standard_command(
    "Commit",
    format!(
      "git commit -m {}",
      quote(&format!("[Komodo] {message}"))
    ),
    CommandOptions::default().path(repo_dir),
  )
  .await;
  res.logs.push(commit_log);
  if !all_logs_success(&res.logs) {
    return res;
  }

  push_with_rebase_retry(&mut res, repo_dir, branch).await;
  if !all_logs_success(&res.logs) {
    return res;
  }

  log_latest_commit(&mut res, repo_dir).await;

  res
}

async fn ensure_global_git_config_set() {
  let res = run_standard_command(
    "git config --global --get user.email",
    CommandOptions::default(),
  )
  .await;
  if !res.success() {
    let _ = run_standard_command(
      "git config --global user.email komodo@komo.do",
      CommandOptions::default(),
    )
    .await;
  }
  let res = run_standard_command(
    "git config --global --get user.name",
    CommandOptions::default(),
  )
  .await;
  if !res.success() {
    let _ = run_standard_command(
      "git config --global user.name komodo",
      CommandOptions::default(),
    )
    .await;
  }
}

/// Exercises the commit helpers against a local bare repo as the remote.
/// Requires 'git' on the path.
#[cfg(test)]
mod tests {
  use super::*;

  /// Runs a git command in `dir`, and panics if it fails.
  fn run_git(dir: &Path, command: &str) -> String {
    let output = std::process::Command::new("git")
      .args(command.split_whitespace())
      .current_dir(dir)
      .output()
      .expect("Failed to run git command");
    assert!(
      output.status.success(),
      "git {command} failed in {dir:?} | {}",
      String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
  }

  /// Initializes a bare repo with a single `file.toml` commit on `main`,
  /// a `local` clone (the one under test), and an `other` clone
  /// to advance the remote with.
  /// Returns (origin, local, other).
  fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root =
      std::env::temp_dir().join(format!("komodo-git-test-{name}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)
      .expect("Failed to create test root");

    let origin = root.join("origin.git");
    std::fs::create_dir(&origin)
      .expect("Failed to create origin dir");
    run_git(&origin, "init --bare --initial-branch main");

    let clone = |name: &str| -> PathBuf {
      run_git(&root, &format!("clone {} {name}", origin.display()));
      let path = root.join(name);
      run_git(&path, "config user.email komodo@komo.do");
      run_git(&path, "config user.name komodo");
      path
    };

    let local = clone("local");
    std::fs::write(local.join("file.toml"), "remote contents\n")
      .expect("Failed to write file");
    run_git(&local, "add -A");
    run_git(&local, "commit -m init");
    run_git(&local, "push --set-upstream origin main");

    let other = clone("other");

    (origin, local, other)
  }

  fn contents(path: &Path) -> String {
    std::fs::read_to_string(path).expect("Failed to read file")
  }

  /// A push rejected because the remote has newer commits is retried
  /// after rebasing the local commit on the remote commits.
  #[tokio::test]
  async fn rejected_push_is_rebased_and_retried() {
    let (origin, local, other) = setup("rebase-retry");

    // Advance the remote with an unrelated file.
    std::fs::write(other.join("other.toml"), "other contents\n")
      .expect("Failed to write file");
    run_git(&other, "add -A");
    run_git(&other, "commit -m other");
    run_git(&other, "push");

    let res = write_commit_file_or_reset(
      "Test",
      &local,
      Path::new("file.toml"),
      "local contents\n",
      "main",
    )
    .await;

    assert!(
      all_logs_success(&res.logs),
      "commit should succeed after the rebase | {:#?}",
      res.logs
    );
    // The commit made it to the remote, on top of the remote commit.
    assert_eq!(
      run_git(&origin, "show main:file.toml"),
      "local contents"
    );
    assert_eq!(
      run_git(&origin, "show main:other.toml"),
      "other contents"
    );
    // The rewritten commit is reported.
    assert_eq!(
      res.commit_hash,
      Some(run_git(&local, "rev-parse --short HEAD"))
    );
  }

  /// When the rebase can't be applied, the local commit and changes
  /// are reset, so they don't mask the remote contents.
  #[tokio::test]
  async fn conflicting_push_is_reset() {
    let (origin, local, other) = setup("conflict-reset");

    let before = run_git(&local, "rev-parse HEAD");

    // Advance the remote with a conflicting change to the same file.
    std::fs::write(other.join("file.toml"), "other contents\n")
      .expect("Failed to write file");
    run_git(&other, "add -A");
    run_git(&other, "commit -m other");
    run_git(&other, "push");

    let res = write_commit_file_or_reset(
      "Test",
      &local,
      Path::new("file.toml"),
      "local contents\n",
      "main",
    )
    .await;

    assert!(
      !all_logs_success(&res.logs),
      "commit should fail | {:#?}",
      res.logs
    );
    // The local commit and the local changes are gone.
    assert_eq!(run_git(&local, "rev-parse HEAD"), before);
    assert_eq!(
      contents(&local.join("file.toml")),
      "remote contents\n"
    );
    assert_eq!(res.commit_hash, None);
    // The repo isn't left mid rebase.
    assert!(!local.join(".git/rebase-merge").exists());
    assert!(!local.join(".git/rebase-apply").exists());
    // The remote is untouched.
    assert_eq!(
      run_git(&origin, "show main:file.toml"),
      "other contents"
    );
  }

  /// A new file which failed to push is removed,
  /// so it doesn't mask the remote contents.
  #[tokio::test]
  async fn failed_push_of_new_file_is_reset() {
    let (_origin, local, _other) = setup("new-file-reset");

    let before = run_git(&local, "rev-parse HEAD");

    // Make the push fail with an unreachable remote.
    run_git(&local, "remote set-url origin /komodo-test-nonexistent");

    let res = write_commit_file_or_reset(
      "Test",
      &local,
      Path::new("nested/new.toml"),
      "new contents\n",
      "main",
    )
    .await;

    assert!(
      !all_logs_success(&res.logs),
      "commit should fail | {:#?}",
      res.logs
    );
    assert_eq!(run_git(&local, "rev-parse HEAD"), before);
    assert!(
      !local.join("nested/new.toml").exists(),
      "the new file should be cleaned up"
    );
    assert_eq!(res.commit_hash, None);
  }

  /// A file path with spaces, quotes or leading dashes is passed
  /// to git as the one path, not split into extra arguments.
  #[tokio::test]
  async fn path_is_passed_as_one_argument() {
    let (origin, local, _other) = setup("quoted-path");

    let path = "--pathspec-from-file=it's a \"quoted\".toml";
    let res = write_commit_file_or_reset(
      "Test",
      &local,
      Path::new(path),
      "quoted contents\n",
      "main",
    )
    .await;

    assert!(
      all_logs_success(&res.logs),
      "commit should succeed | {:#?}",
      res.logs
    );
    assert_eq!(
      run_git(&origin, "ls-tree -z --name-only main"),
      format!("{path}\0file.toml\0")
    );
    assert_eq!(contents(&local.join(path)), "quoted contents\n");
  }

  /// A path outside the repo, or inside '.git', is rejected before
  /// anything is written, and the repo is left untouched.
  #[tokio::test]
  async fn path_outside_repo_is_rejected() {
    let (_origin, local, _other) = setup("outside-path");

    let before = run_git(&local, "rev-parse HEAD");
    let outside = local.parent().unwrap().join("outside.toml");
    std::os::unix::fs::symlink(
      local.parent().unwrap(),
      local.join("up"),
    )
    .expect("Failed to create symlink");

    for path in [
      Path::new("../outside.toml"),
      &outside,
      Path::new("up/outside.toml"),
      Path::new(".git/hooks/pre-commit"),
    ] {
      let res = write_commit_file_or_reset(
        "Test",
        &local,
        path,
        "contents\n",
        "main",
      )
      .await;
      assert!(!all_logs_success(&res.logs), "{path:?} should fail");
      assert_eq!(res.logs.len(), 1, "{path:?} | {:#?}", res.logs);
    }

    assert!(!outside.exists());
    assert!(!local.join(".git/hooks/pre-commit").exists());
    assert_eq!(run_git(&local, "rev-parse HEAD"), before);
  }
}
