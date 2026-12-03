//! The dated backup folders in the backups folder, which of them are
//! complete, failed or made before the markers existed, and which
//! pruning removes.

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

/// Written into a dated backup folder first, before any collection:
/// a folder holding it but no [COMPLETE_MARKER] is a backup which
/// failed (or was stopped) part way, while one holding neither was
/// made before the markers existed (before v2.4), by a backup which
/// finished as far as anyone can tell. Prune caps the failed ones
/// only ([prune_plan]).
pub const STARTED_MARKER: &str = "STARTED";

/// A dated folder in the backups folder: complete
/// ([COMPLETE_MARKER]), failed ([STARTED_MARKER] alone, see
/// [BackupFolder::failed]), or made before the markers existed
/// (neither).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFolder {
  pub path: PathBuf,
  /// Whether the backup finished, see [COMPLETE_MARKER].
  pub complete: bool,
  /// Whether the backup was made with the markers, see
  /// [STARTED_MARKER].
  pub started: bool,
}

impl BackupFolder {
  /// The folder at `path` with its markers as they are on disk (a
  /// marker which can't be read counts as missing).
  pub async fn read(path: PathBuf) -> BackupFolder {
    let has = async |marker: &str| {
      tokio::fs::try_exists(path.join(marker))
        .await
        .unwrap_or(false)
    };
    let complete = has(COMPLETE_MARKER).await;
    let started = has(STARTED_MARKER).await;
    BackupFolder {
      path,
      complete,
      started,
    }
  }

  /// A backup made with the markers which didn't finish.
  pub fn failed(&self) -> bool {
    self.started && !self.complete
  }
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
    folders.push(BackupFolder::read(entry.path()).await);
  }
  // The name format sorts by time.
  folders.sort_by(|a, b| a.path.cmp(&b.path));
  Ok(folders)
}

fn is_backup_folder_name(name: &str) -> bool {
  jiff::civil::DateTime::strptime(BACKUP_FOLDER_FORMAT, name).is_ok()
}

/// The name of the dated folder of a backup made `at`: its wall clock
/// time in `timezone` (the zone `km` runs in, which the caller
/// resolves), in the [BACKUP_FOLDER_FORMAT].
pub fn backup_folder_name(
  at: jiff::Timestamp,
  timezone: &jiff::tz::TimeZone,
) -> String {
  timezone
    .to_datetime(at)
    .strftime(BACKUP_FOLDER_FORMAT)
    .to_string()
}

/// The folders a prune keeping `max_backups` backups removes, from
/// `folders` oldest first ([backup_folders]):
///
/// - Once there are `max_backups` complete backups, every folder
///   older than the oldest of the newest `max_backups` complete ones,
///   whatever it is. Only complete backups count towards these
///   `max_backups`, so failed backups never push complete ones out.
/// - The failed backups ([BackupFolder::failed]) beyond the newest
///   `max_backups` of them (K9-4): a backup failing night after night
///   (one collection's cursor dying part way) writes every other
///   collection each time, which must not fill the backups disk until
///   someone notices. The recent failures stay to look into.
///
/// A backup made before the markers existed (before v2.4: neither
/// marker) is never removed by that cap, so a run of failures after
/// the upgrade doesn't take the good backups made before it: it stays
/// until `max_backups` complete backups are newer.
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
  let oldest_kept_complete = complete
    .len()
    .checked_sub(max_backups)
    .map(|oldest_kept| &complete[oldest_kept].path);
  let mut failed_beyond_cap = folders
    .iter()
    .filter(|folder| folder.failed())
    .count()
    .saturating_sub(max_backups);
  let mut prune = Vec::new();
  for folder in folders {
    // The oldest failed backups are the ones beyond the cap.
    let beyond_cap = folder.failed() && failed_beyond_cap > 0;
    if beyond_cap {
      failed_beyond_cap -= 1;
    }
    let older_than_kept = oldest_kept_complete
      .is_some_and(|oldest_kept| &folder.path < oldest_kept);
    if beyond_cap || older_than_kept {
      prune.push(folder.path.clone());
    }
  }
  prune
}

/// Marks `folder` as a backup in progress ([STARTED_MARKER]), before
/// anything else is written into it.
pub async fn mark_started(folder: &Path) -> anyhow::Result<()> {
  write_marker(
    folder,
    STARTED_MARKER,
    "Backup in progress, or failed if there is no COMPLETE file\n",
  )
  .await
}

/// Marks `folder` complete, writing the counts per collection.
pub async fn mark_complete(
  folder: &Path,
  counts: &[(String, usize)],
) -> anyhow::Result<()> {
  let mut contents = String::new();
  for (collection, count) in counts {
    contents.push_str(&format!("{collection} {count}\n"));
  }
  write_marker(folder, COMPLETE_MARKER, &contents).await
}

/// Writes the marker `name` into `folder`: to a temporary file
/// first, renamed once synced, so a marker is never partial.
async fn write_marker(
  folder: &Path,
  name: &str,
  contents: &str,
) -> anyhow::Result<()> {
  let marker = folder.join(name);
  let temp = folder.join(format!("{name}.tmp"));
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

  #[derive(Clone, Copy)]
  enum Kind {
    Complete,
    Failed,
    /// Made before the markers existed (before v2.4).
    Legacy,
  }
  use Kind::*;

  fn folder(name: &str, kind: Kind) -> BackupFolder {
    BackupFolder {
      path: PathBuf::from("/backups").join(name),
      complete: matches!(kind, Complete),
      started: !matches!(kind, Legacy),
    }
  }

  fn names(paths: Vec<PathBuf>) -> Vec<String> {
    paths
      .into_iter()
      .map(|path| path.file_name().unwrap().to_string_lossy().into())
      .collect()
  }

  fn day(month: u32, day: u32) -> String {
    format!("2026-{month:02}-{day:02}_01-00-00")
  }

  /// A backup is named for its wall clock time in the zone it is
  /// given, in the format the dated folders are told apart by.
  #[test]
  fn backup_folders_are_named_in_the_given_zone() {
    use jiff::tz::{TimeZone, offset};
    let at: jiff::Timestamp = "2026-12-01T11:00:05Z".parse().unwrap();
    let name = backup_folder_name(at, &TimeZone::fixed(offset(-8)));
    assert_eq!(name, "2026-12-01_03-00-05");
    assert!(is_backup_folder_name(&name));
    assert_eq!(
      backup_folder_name(at, &TimeZone::UTC),
      "2026-12-01_11-00-05"
    );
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
      "2026-10-04_01-00-00",
      ".stfolder",
      "lost+found",
      "pre-upgrade",
    ] {
      std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("Stats.gz"), "").unwrap();
    std::fs::write(dir.join("2026-10-05_01-00-00"), "a file")
      .unwrap();
    // 10-01: complete, 10-02: before the markers, 10-03: complete
    // (marked before the start marker existed), 10-04: failed.
    for name in ["2026-10-01_01-00-00", "2026-10-04_01-00-00"] {
      mark_started(&dir.join(name)).await.unwrap();
    }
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
    let found =
      |name: &str, complete: bool, started: bool| BackupFolder {
        path: dir.join(name),
        complete,
        started,
      };
    assert_eq!(
      folders,
      [
        found("2026-10-01_01-00-00", true, true),
        found("2026-10-02_01-00-00", false, false),
        found("2026-10-03_01-00-00", true, false),
        found("2026-10-04_01-00-00", false, true),
      ]
    );
    assert_eq!(
      folders.iter().map(BackupFolder::failed).collect::<Vec<_>>(),
      [false, false, false, true]
    );
    assert_eq!(
      std::fs::read_to_string(
        dir.join("2026-10-01_01-00-00").join(COMPLETE_MARKER)
      )
      .unwrap(),
      "Server 3\n"
    );
    // No temporary marker file is left behind.
    assert!(
      !dir.join("2026-10-04_01-00-00").join("STARTED.tmp").exists()
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn prune_keeps_complete_backups_and_recent_failures() {
    let folders = [
      folder("2026-09-01_01-00-00", Legacy),
      folder("2026-09-02_01-00-00", Legacy),
      folder("2026-10-01_01-00-00", Complete),
      folder("2026-10-02_01-00-00", Failed),
      folder("2026-10-03_01-00-00", Complete),
      folder("2026-10-04_01-00-00", Complete),
      folder("2026-10-05_01-00-00", Failed), // failed tonight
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
    // Failed backups never push complete ones out (the older failure
    // goes: one failed backup is kept).
    let failures = [
      folder("2026-10-01_01-00-00", Complete),
      folder("2026-10-02_01-00-00", Failed),
      folder("2026-10-03_01-00-00", Failed),
    ];
    assert_eq!(
      names(prune_plan(&failures, 1)),
      ["2026-10-02_01-00-00"]
    );
    assert!(prune_plan(&failures, 2).is_empty());
    // Nothing complete (only backups made before the markers): kept,
    // however many there are.
    let legacy = [
      folder("2026-09-01_01-00-00", Legacy),
      folder("2026-09-02_01-00-00", Legacy),
    ];
    assert!(prune_plan(&legacy, 1).is_empty());
  }

  /// A backup failing every night (K9-4): every night adds a failed
  /// folder holding all the other collections. At most `max_backups`
  /// of them are kept, the newest, and the complete backups from
  /// before the failures all stay.
  #[test]
  fn prune_caps_the_failed_backups() {
    let mut folders = (1..=3)
      .map(|d| folder(&day(9, d), Complete))
      .chain((1..=20).map(|d| folder(&day(10, d), Failed)))
      .collect::<Vec<_>>();
    let failed_oldest =
      (1..=6).map(|d| day(10, d)).collect::<Vec<_>>();
    assert_eq!(names(prune_plan(&folders, 14)), failed_oldest);
    // Still failing the next night: one more goes, never a complete
    // backup.
    folders.push(folder(&day(10, 21), Failed));
    let pruned = names(prune_plan(&folders, 14));
    assert_eq!(pruned.len(), 7);
    assert!(pruned.iter().all(|name| name.starts_with("2026-10-")));
    // Failures between complete backups: the complete rule removes
    // what's older than the oldest kept complete backup, the cap the
    // oldest of the newer failures.
    let mixed = [
      folder("2026-10-01_01-00-00", Complete),
      folder("2026-10-02_01-00-00", Failed),
      folder("2026-10-03_01-00-00", Failed),
      folder("2026-10-04_01-00-00", Complete),
      folder("2026-10-05_01-00-00", Failed),
      folder("2026-10-06_01-00-00", Complete),
      folder("2026-10-07_01-00-00", Failed),
    ];
    assert_eq!(
      names(prune_plan(&mixed, 2)),
      [
        "2026-10-01_01-00-00",
        "2026-10-02_01-00-00",
        "2026-10-03_01-00-00",
      ]
    );
    assert_eq!(names(prune_plan(&mixed, 3)), ["2026-10-02_01-00-00"]);
    assert!(prune_plan(&mixed, 4).is_empty());
    assert!(prune_plan(&mixed, 0).is_empty());
  }

  /// The upgrade to 2.4 (D-K16): the 14 backups kept before it carry
  /// no marker, then the backup fails 20 nights in a row. The failed
  /// folders are capped, every backup from before the upgrade stays
  /// (counted as failed, one went each night after the 14th).
  /// They go once `max_backups` complete backups are newer, by the
  /// rule that held before.
  #[test]
  fn backups_from_before_the_markers_outlast_failures() {
    let mut folders = (1..=14)
      .map(|d| folder(&day(9, d), Legacy))
      .chain((1..=20).map(|d| folder(&day(10, d), Failed)))
      .collect::<Vec<_>>();
    let failed_oldest =
      (1..=6).map(|d| day(10, d)).collect::<Vec<_>>();
    assert_eq!(names(prune_plan(&folders, 14)), failed_oldest);
    // The backup works again: 13 complete ones keep every older
    // folder, the 14th replaces the legacy ones (and the failures
    // before it).
    folders.retain(|folder| {
      !failed_oldest.contains(
        &folder.path.file_name().unwrap().to_string_lossy().into(),
      )
    });
    folders.extend((1..=13).map(|d| folder(&day(11, d), Complete)));
    assert!(prune_plan(&folders, 14).is_empty());
    folders.push(folder(&day(11, 14), Complete));
    let pruned = names(prune_plan(&folders, 14));
    assert_eq!(pruned.len(), 14 + 14);
    assert!(
      (1..=14).all(|d| pruned.contains(&day(9, d))),
      "{pruned:?}"
    );
  }
}
