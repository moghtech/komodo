use std::{
  io::ErrorKind,
  path::{Path, PathBuf},
};

use anyhow::Context;
use command::run_komodo_standard_command;
use formatting::format_serror;
use komodo_client::entities::{
  RepoExecutionArgs, RepoExecutionResponse, all_logs_success,
  update::Log,
};

use crate::{
  get_commit_hash_log, network_command_options, network_env,
  run::{RepoRun, locked},
};

/// Clones the repo afresh, replacing the existing clone at the path,
/// and gets the latest hash / message.
///
/// The clone is made next to the path, and moved onto it once
/// complete (checked out at the commit, if one is set): a failed
/// clone leaves the existing one in place, and a reader of the path
/// never sees a half deleted or half written tree. Holds the path's
/// lock (see [locked]).
pub async fn clone<T>(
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
    locked(run, |run| async { (clone_locked(run).await, ()) }).await;
  Ok(res)
}

/// [clone], while holding the path's lock.
pub(crate) async fn clone_locked(
  run: RepoRun,
) -> RepoExecutionResponse {
  let RepoRun {
    args,
    url,
    auth,
    mut res,
  } = run;
  let path = res.path.clone();

  let Some((fresh, aside)) = siblings(&path) else {
    res.logs.push(Log::error(
      "Clean Repo Root",
      format!("Refusing to clone into root path {path:?}"),
    ));
    return res;
  };

  // Ensure parent folder exists
  if let Some(parent) = path.parent()
    && let Err(e) = tokio::fs::create_dir_all(parent)
      .await
      .context("Failed to create clone parent directory.")
  {
    res.logs.push(Log::error(
      "Prepare Repo Root",
      format_serror(&e.into()),
    ));
    return res;
  }

  // Leftovers of an interrupted clone: only a clone of this path,
  // under its lock, uses these names.
  for leftover in [&fresh, &aside] {
    if let Err(e) = remove(leftover).await {
      res.logs.push(Log::error(
        "Clean Repo Root",
        format_serror(
          &anyhow::Error::from(e)
            .context(format!("Failed to remove {leftover:?}"))
            .into(),
        ),
      ));
      return res;
    }
  }

  // Blobless: only the checked out tree's blobs are downloaded, the
  // rest of the history is fetched on demand. A full clone of a
  // large repo can outlast the network timeout Core sets (see
  // set_network_timeout), and then never completes: every refresh
  // downloads it again and discards it at the cap.
  let command = format!(
    "git clone --filter=blob:none {url} {} -b {}",
    fresh.display(),
    args.branch
  );
  let env = network_env(auth.as_ref()).await;
  let mut log = run_komodo_standard_command(
    "Clone Repo",
    command,
    network_command_options(None, &env),
  )
  .await;
  if let Some(auth) = &auth {
    auth.sanitize(&mut log);
  }
  res.logs.push(log);

  if all_logs_success(&res.logs)
    && let Some(commit) = &args.commit
  {
    // Resetting to a pinned commit lazy-fetches its blobs from the
    // promisor remote, so it needs the network environment (auth,
    // stall limits) like the clone itself.
    let mut log = run_komodo_standard_command(
      "Set commit",
      format!("git reset --hard {commit}"),
      network_command_options(Some(fresh.as_path()), &env),
    )
    .await;
    if let Some(auth) = &auth {
      auth.sanitize(&mut log);
    }
    res.logs.push(log);
  }

  if !all_logs_success(&res.logs) {
    // The existing clone stays as it was.
    let _ = remove(&fresh).await;
    return res;
  }

  match replace(&fresh, &path, &aside).await {
    Ok(true) => {
      // The clone is in place, a leftover is removed by the next one.
      if let Err(e) = remove(&aside).await {
        res.logs.push(Log::simple(
          "Remove Previous Clone",
          format!(
            "Failed to remove the previous clone at {aside:?} | {e:?}"
          ),
        ));
      }
    }
    Ok(false) => {}
    Err(e) => {
      res.logs.push(Log::error(
        "Move Clone Into Place",
        format_serror(&e.into()),
      ));
      let _ = remove(&fresh).await;
      return res;
    }
  }

  match get_commit_hash_log(&path)
    .await
    .context("Failed to get latest commit")
  {
    Ok((log, hash, message)) => {
      res.logs.push(log);
      res.commit_hash = Some(hash);
      res.commit_message = Some(message);
    }
    Err(e) => {
      res
        .logs
        .push(Log::simple("Latest Commit", format_serror(&e.into())));
    }
  };

  res
}

/// The fresh clone, and the existing one moved aside, next to `path`
/// (same filesystem, so the moves are renames).
fn siblings(path: &Path) -> Option<(PathBuf, PathBuf)> {
  let parent = path.parent()?;
  let name = path.file_name()?.to_string_lossy();
  Some((
    parent.join(format!(".{name}.komodo-clone")),
    parent.join(format!(".{name}.komodo-replaced")),
  ))
}

/// Puts `fresh` at `path`. Whatever is at `path` is moved to `aside`
/// first (returns whether there was something), for the caller to
/// remove: the path only goes missing between the two renames. If the
/// second rename fails, the previous one is put back.
async fn replace(
  fresh: &Path,
  path: &Path,
  aside: &Path,
) -> anyhow::Result<bool> {
  let replaced = match tokio::fs::rename(path, aside).await {
    Ok(()) => true,
    Err(e) if e.kind() == ErrorKind::NotFound => false,
    Err(e) => {
      return Err(anyhow::Error::from(e).context(format!(
        "Failed to move the existing {path:?} aside"
      )));
    }
  };
  if let Err(e) = tokio::fs::rename(fresh, path).await {
    if replaced {
      let _ = tokio::fs::rename(aside, path).await;
    }
    return Err(
      anyhow::Error::from(e)
        .context(format!("Failed to move the clone to {path:?}")),
    );
  }
  Ok(replaced)
}

/// Removes the directory (or file) at `path`, if there is one.
async fn remove(path: &Path) -> std::io::Result<()> {
  let res = match tokio::fs::symlink_metadata(path).await {
    Ok(metadata) if metadata.is_dir() => {
      tokio::fs::remove_dir_all(path).await
    }
    Ok(_) => tokio::fs::remove_file(path).await,
    Err(e) => Err(e),
  };
  match res {
    Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
    res => res,
  }
}
