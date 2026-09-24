use std::{path::Path, time::Duration};

use anyhow::anyhow;
use command::{CommandOptions, run_standard_command};
use formatting::{bold, muted};
use komodo_client::entities::{
  LatestCommit, encode_git_userinfo, komodo_timestamp, update::Log,
};

mod clone;
mod commit;
mod init;
mod installed;
mod path;
mod pull;
mod pull_or_clone;

pub use crate::{
  clone::clone,
  commit::{commit_all, write_commit_file_or_reset},
  init::init_folder_as_repo,
  installed::check_installed,
  path::{contained_path, contained_write_path},
  pull::pull,
  pull_or_clone::pull_or_clone,
};

pub async fn get_commit_hash_info(
  repo_dir: &Path,
) -> anyhow::Result<LatestCommit> {
  check_installed().await?;
  let hash = run_standard_command(
    "git rev-parse --short HEAD",
    CommandOptions::default()
      .path(repo_dir)
      .timeout(Duration::from_secs(2)),
  )
  .await;
  let hash = if hash.status.success() {
    hash.stdout.trim().to_string()
  } else {
    return Err(anyhow!(
      "Failed to get short hash | {}",
      hash.stderr
    ));
  };
  let message = run_standard_command(
    "git log -1 --pretty=%B",
    CommandOptions::default()
      .path(repo_dir)
      .timeout(Duration::from_secs(2)),
  )
  .await;
  let message = if message.status.success() {
    message.stdout.trim().to_string()
  } else {
    return Err(anyhow!(
      "Failed to get commit message | {}",
      message.stderr
    ));
  };
  Ok(LatestCommit { hash, message })
}
/// returns (Log, commit hash, commit message)
pub async fn get_commit_hash_log(
  repo_dir: &Path,
) -> anyhow::Result<(Log, String, String)> {
  let start_ts = komodo_timestamp();
  let LatestCommit { hash, message } =
    get_commit_hash_info(repo_dir).await?;
  let log = Log {
    stage: "Latest Commit".into(),
    command: String::from(
      "git rev-parse --short HEAD && git log -1 --pretty=%B",
    ),
    stdout: format!(
      "{} {}\n{} {}",
      muted("hash:"),
      bold(&hash),
      muted("message:"),
      bold(&message),
    ),
    stderr: String::new(),
    success: true,
    start_ts,
    end_ts: komodo_timestamp(),
  };
  Ok((log, hash, message))
}

/// Replace an access token (in both its raw and url-encoded forms,
/// as the encoded form is what appears in remote urls) with `<TOKEN>`
/// in a command log.
pub(crate) fn sanitize_log(log: &mut Log, token: &str) {
  // The remote url embeds the token as url-encoded userinfo
  // (`user:secret` or `token:secret`), so scrub that exact form,
  // plus the raw / encoded token and secret half on their own.
  let userinfo = encode_git_userinfo(token);
  let secret = token.split_once(':').map(|(_, s)| s).unwrap_or(token);
  let encoded_secret =
    urlencoding::encode(secret.trim()).into_owned();
  let mut candidates = vec![
    userinfo.as_str(),
    token.trim(),
    secret.trim(),
    encoded_secret.as_str(),
  ];
  // Longest first, and never an empty pattern
  // (which would insert `<TOKEN>` between every character).
  candidates.sort_by_key(|c| std::cmp::Reverse(c.len()));
  candidates.dedup();
  for candidate in candidates {
    if candidate.is_empty() {
      continue;
    }
    log.command = log.command.replace(candidate, "<TOKEN>");
    log.stdout = log.stdout.replace(candidate, "<TOKEN>");
    log.stderr = log.stderr.replace(candidate, "<TOKEN>");
  }
}
