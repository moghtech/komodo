//! Maintains the configured `health_file` on disk to reflect
//! whether Periphery has an active connection to Core.
//!
//! The file exists (listing the connected Core hosts) while at least
//! one Core connection is logged in, in either connection direction,
//! and is removed when the last connection drops.
//! The Periphery Docker image checks for this file in its HEALTHCHECK.

use std::{path::Path, sync::OnceLock};

use anyhow::Context;
use tokio::sync::Mutex;

use crate::config::periphery_config;

/// The hosts of the currently connected Cores.
/// A host may appear more than once (multiple connections).
fn connected_cores() -> &'static Mutex<Vec<String>> {
  static CONNECTED_CORES: OnceLock<Mutex<Vec<String>>> =
    OnceLock::new();
  CONNECTED_CORES.get_or_init(Default::default)
}

/// Removes any stale health file left over from a previous run.
/// Should be called on startup, before any Core connection is made.
pub async fn init() {
  let Some(path) = periphery_config().health_file.as_deref() else {
    return;
  };
  if let Err(e) = remove_health_file(path).await {
    warn!("{e:#}");
  }
}

/// Call after a Core connection is logged in.
pub async fn core_connected(core: &str) {
  let mut cores = connected_cores().lock().await;
  cores.push(core.to_string());
  sync_health_file(&cores).await;
}

/// Call after a Core connection is closed.
pub async fn core_disconnected(core: &str) {
  let mut cores = connected_cores().lock().await;
  if let Some(index) = cores.iter().position(|c| c == core) {
    cores.remove(index);
  }
  sync_health_file(&cores).await;
}

/// Writes the connected Core hosts to the health file,
/// or removes the file if no Core is connected.
async fn sync_health_file(cores: &[String]) {
  let Some(path) = periphery_config().health_file.as_deref() else {
    return;
  };
  let res = if cores.is_empty() {
    remove_health_file(path).await
  } else {
    write_health_file(path, cores).await
  };
  if let Err(e) = res {
    warn!("{e:#}");
  }
}

async fn write_health_file(
  path: &Path,
  cores: &[String],
) -> anyhow::Result<()> {
  if let Some(parent) = path
    .parent()
    .filter(|parent| !parent.as_os_str().is_empty())
  {
    tokio::fs::create_dir_all(parent).await.with_context(|| {
      format!(
        "Failed to create health file parent directory at {parent:?}"
      )
    })?;
  }
  let mut contents = cores.join("\n");
  contents.push('\n');
  tokio::fs::write(path, contents).await.with_context(|| {
    format!("Failed to write health file at {path:?}")
  })
}

async fn remove_health_file(path: &Path) -> anyhow::Result<()> {
  match tokio::fs::remove_file(path).await {
    Ok(()) => Ok(()),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(e) => Err(e).with_context(|| {
      format!("Failed to remove health file at {path:?}")
    }),
  }
}
