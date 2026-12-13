use std::{path::Path, sync::OnceLock, time::Duration};

use anyhow::anyhow;
use command::{CommandOptions, run_standard_command};
use formatting::{bold, muted};
use komodo_client::entities::{
  LatestCommit, komodo_timestamp, update::Log,
};

mod auth;
mod clone;
mod commit;
mod init;
mod installed;
mod path;
mod pull;
mod pull_or_clone;
mod read;
mod run;
#[cfg(test)]
mod test_remote;

pub use crate::{
  auth::GitAuth,
  clone::clone,
  commit::write_commit_file_or_reset,
  init::init_folder_as_repo,
  installed::check_installed,
  path::{contained_path, contained_write_path},
  pull::pull,
  pull_or_clone::pull_or_clone,
  read::{
    MAX_READ_FILE_BYTES, is_not_found, read_capped_file,
    read_capped_file_blocking,
  },
};

/// A transfer to / from the remote slower than this many bytes per
/// second, for [STALLED_TRANSFER_SECONDS], is aborted.
const STALLED_TRANSFER_BYTES_PER_SECOND: u32 = 1_000;
const STALLED_TRANSFER_SECONDS: u32 = 60;

/// Set by [set_network_timeout].
static NETWORK_TIMEOUT: OnceLock<Duration> = OnceLock::new();

/// Caps how long each git command which reaches the remote (clone,
/// fetch, pull, push) may take: past it, the command and its process
/// group are killed. Core sets it for its own clones of repos
/// (refreshing Stack / Build / Sync contents, writing files), which
/// a single stuck remote must not hold up. Unset (Periphery), the
/// commands are not capped, a large clone over a slow link can take
/// long: a stalled transfer is aborted either way
/// ([network_command_options]). Only the first call takes effect.
pub fn set_network_timeout(timeout: Duration) {
  let _ = NETWORK_TIMEOUT.set(timeout);
}

/// The environment of a git command which reaches the remote:
/// - git aborts a transfer which stalls (below 1 KB/s for a minute: a
///   half-open connection to the git host, a proxy which stopped
///   answering), which it otherwise waits on forever, holding the
///   repo's pull lock.
/// - git never asks for credentials on a terminal: a remote refusing
///   the request fails it, rather than waiting on a prompt nobody
///   answers when Periphery / Core runs in a terminal.
/// - the access token, see [GitAuth].
async fn network_env(
  auth: Option<&GitAuth>,
) -> Vec<(String, String)> {
  let mut env = vec![
    (
      String::from("GIT_HTTP_LOW_SPEED_LIMIT"),
      STALLED_TRANSFER_BYTES_PER_SECOND.to_string(),
    ),
    (
      String::from("GIT_HTTP_LOW_SPEED_TIME"),
      STALLED_TRANSFER_SECONDS.to_string(),
    ),
    (String::from("GIT_TERMINAL_PROMPT"), String::from("0")),
  ];
  if let Some(auth) = auth {
    env.extend(auth.config_env(auth::config_env().await, |name| {
      std::env::var(name).ok()
    }));
  }
  env
}

/// The options of a git command which reaches the remote: its
/// [environment](network_env), and the
/// [network timeout](set_network_timeout) when one is set.
fn network_command_options<'a>(
  path: Option<&'a Path>,
  env: &'a [(String, String)],
) -> CommandOptions<'a> {
  CommandOptions::default()
    .path(path)
    .env(env)
    .timeout(NETWORK_TIMEOUT.get().copied())
}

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

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn network_commands_abort_stalled_transfers_and_take_the_timeout()
   {
    let env = network_env(None).await;
    let options = network_command_options(None, &env);
    let env = |name: &str| {
      options
        .env
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
    };
    assert_eq!(env("GIT_HTTP_LOW_SPEED_LIMIT"), Some("1000"));
    assert_eq!(env("GIT_HTTP_LOW_SPEED_TIME"), Some("60"));
    assert_eq!(env("GIT_TERMINAL_PROMPT"), Some("0"));

    set_network_timeout(Duration::from_secs(300));
    // Only the first call takes effect.
    set_network_timeout(Duration::from_secs(1));
    let options =
      network_command_options(Some(Path::new("/repo")), &[]);
    assert_eq!(options.timeout, Some(Duration::from_secs(300)));
    assert_eq!(options.path, Some(Path::new("/repo")));
  }
}
