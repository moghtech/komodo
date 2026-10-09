//! The dated backup folders in the backups folder, which of them are
//! complete, and which pruning removes.

use std::path::{Path, PathBuf};

use anyhow::Context;
use tokio::io::AsyncWriteExt as _;

/// The name format of the dated backup folders.
pub const BACKUP_FOLDER_FORMAT: &str = "%Y-%m-%d_%H-%M-%S";

/// Written into a dated backup folder last, once every collection was
/// backed up: a backup which failed part way (one collection's cursor
/// timing out, the process killed) leaves a folder with only some
/// collections, and without this. Holds the number of documents backed
/// up per collection.
pub const COMPLETE_MARKER: &str = "COMPLETE";

/// A dated folder in the backups folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFolder {
  pub path: PathBuf,
  /// Whether the backup finished, see [COMPLETE_MARKER].
  pub complete: bool,
}

/// The dated backup folders in `backups_folder`, oldest first. Only
/// folders named in the [BACKUP_FOLDER_FORMAT] count: never another
/// directory kept there (a `.stfolder`, `.git`, `lost+found`), which
/// prune would otherwise delete and restore take for the latest backup.
pub async fn backup_folders(
  backups_folder: &Path,
) -> anyhow::Result<Vec<BackupFolder>> {
  let mut entries =
    tokio::fs::read_dir(backups_folder).await.with_context(|| {
      format!("Failed to read backups folder {backups_folder:?}")
    })?;
  let mut folders = Vec::new();
  loop {
    let entry = match entries.next_entry().await {
      Ok(Some(entry)) => entry,
      Ok(None) => break,
      // A persistent read_dir error cannot make progress,
      // break instead of looping forever.
      Err(e) => {
        tracing::warn!(
          "Failed to read backups folder entry | {:#}",
          anyhow::Error::from(e)
        );
        break;
      }
    };
    let name = entry.file_name();
    let Some(name) = name.to_str() else {
      continue;
    };
    if !is_backup_folder_name(name) {
      continue;
    }
    if !entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
      continue;
    }
    let path = entry.path();
    let complete = tokio::fs::try_exists(path.join(COMPLETE_MARKER))
      .await
      .unwrap_or(false);
    folders.push(BackupFolder { path, complete });
  }
  // The name format sorts by time.
  folders.sort_by(|a, b| a.path.cmp(&b.path));
  Ok(folders)
}

fn is_backup_folder_name(name: &str) -> bool {
  chrono::NaiveDateTime::parse_from_str(name, BACKUP_FOLDER_FORMAT)
    .is_ok()
}

/// The folders a prune keeping `max_backups` backups removes: once
/// there are `max_backups` complete backups, every folder older than
/// the oldest of the newest `max_backups` complete ones. Incomplete
/// folders don't count towards `max_backups`, so failed backups never
/// push complete ones out, and the recent ones are kept to look into.
/// Backups made before the [COMPLETE_MARKER] count as incomplete, so
/// they stay until `max_backups` marked ones replace them.
/// `max_backups = 0` (pruning disabled) removes nothing.
pub fn prune_plan(
  folders: &[BackupFolder],
  max_backups: usize,
) -> Vec<PathBuf> {
  if max_backups == 0 {
    return Vec::new();
  }
  let complete = folders
    .iter()
    .filter(|folder| folder.complete)
    .collect::<Vec<_>>();
  let Some(oldest_kept) = complete
    .len()
    .checked_sub(max_backups)
    .map(|oldest_kept| &complete[oldest_kept].path)
  else {
    return Vec::new();
  };
  folders
    .iter()
    .filter(|folder| &folder.path < oldest_kept)
    .map(|folder| folder.path.clone())
    .collect()
}

/// Marks `folder` complete, writing the counts per collection. Written
/// to a temporary file and renamed, so a marker is never partial.
pub async fn mark_complete(
  folder: &Path,
  counts: &[(String, usize)],
) -> anyhow::Result<()> {
  let mut contents = String::new();
  for (collection, count) in counts {
    contents.push_str(&format!("{collection} {count}\n"));
  }
  let marker = folder.join(COMPLETE_MARKER);
  let temp = folder.join(format!("{COMPLETE_MARKER}.tmp"));
  let res = async {
    let mut file = tokio::fs::OpenOptions::new()
      .write(true)
      .create(true)
      .truncate(true)
      .mode(0o600)
      .open(&temp)
      .await
      .with_context(|| format!("Failed to create {temp:?}"))?;
    file.write_all(contents.as_bytes()).await?;
    file.sync_all().await?;
    tokio::fs::rename(&temp, &marker)
      .await
      .with_context(|| format!("Failed to write {marker:?}"))
  }
  .await;
  if res.is_err() {
    let _ = tokio::fs::remove_file(&temp).await;
  }
  res
}

#[cfg(test)]
mod tests {
  use super::*;

  fn folder(name: &str, complete: bool) -> BackupFolder {
    BackupFolder {
      path: PathBuf::from("/backups").join(name),
      complete,
    }
  }

  fn names(paths: Vec<PathBuf>) -> Vec<String> {
    paths
      .into_iter()
      .map(|path| path.file_name().unwrap().to_string_lossy().into())
      .collect()
  }

  #[tokio::test]
  async fn only_dated_folders_are_backups() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-backup-folders-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for name in [
      "2026-10-01_01-00-00",
      "2026-10-02_01-00-00",
      "2026-10-03_01-00-00",
      ".stfolder",
      "lost+found",
      "pre-upgrade",
    ] {
      std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("Stats.gz"), "").unwrap();
    std::fs::write(dir.join("2026-10-04_01-00-00"), "a file")
      .unwrap();
    mark_complete(
      &dir.join("2026-10-01_01-00-00"),
      &[(String::from("Server"), 3)],
    )
    .await
    .unwrap();
    mark_complete(&dir.join("2026-10-03_01-00-00"), &[])
      .await
      .unwrap();

    let folders = backup_folders(&dir).await.unwrap();
    assert_eq!(
      folders,
      [
        BackupFolder {
          path: dir.join("2026-10-01_01-00-00"),
          complete: true
        },
        BackupFolder {
          path: dir.join("2026-10-02_01-00-00"),
          complete: false
        },
        BackupFolder {
          path: dir.join("2026-10-03_01-00-00"),
          complete: true
        },
      ]
    );
    assert_eq!(
      std::fs::read_to_string(
        dir.join("2026-10-01_01-00-00").join(COMPLETE_MARKER)
      )
      .unwrap(),
      "Server 3\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn prune_keeps_complete_backups_and_recent_failures() {
    let folders = [
      folder("2026-09-01_01-00-00", false), // before the marker
      folder("2026-09-02_01-00-00", false), // before the marker
      folder("2026-10-01_01-00-00", true),
      folder("2026-10-02_01-00-00", false), // failed
      folder("2026-10-03_01-00-00", true),
      folder("2026-10-04_01-00-00", true),
      folder("2026-10-05_01-00-00", false), // failed tonight
    ];
    // Three complete ones kept: the older folders go.
    assert_eq!(
      names(prune_plan(&folders, 2)),
      [
        "2026-09-01_01-00-00",
        "2026-09-02_01-00-00",
        "2026-10-01_01-00-00",
        "2026-10-02_01-00-00",
      ]
    );
    // All complete ones kept: only what's older than all of them.
    assert_eq!(
      names(prune_plan(&folders, 3)),
      ["2026-09-01_01-00-00", "2026-09-02_01-00-00"]
    );
    // Fewer complete backups than kept: nothing goes yet.
    assert!(prune_plan(&folders, 10).is_empty());
    assert!(prune_plan(&folders, 0).is_empty());
    // Failed backups never push complete ones out.
    let failures = [
      folder("2026-10-01_01-00-00", true),
      folder("2026-10-02_01-00-00", false),
      folder("2026-10-03_01-00-00", false),
    ];
    assert!(prune_plan(&failures, 1).is_empty());
    // Nothing complete (only backups made before the marker): kept.
    let legacy = [
      folder("2026-09-01_01-00-00", false),
      folder("2026-09-02_01-00-00", false),
    ];
    assert!(prune_plan(&legacy, 1).is_empty());
  }
}
