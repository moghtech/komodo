use std::{
  path::{Path, PathBuf},
  sync::{Arc, atomic},
};

use anyhow::{Context, anyhow};
use async_compression::tokio::bufread::GzipDecoder;
use futures_util::{
  StreamExt, TryStreamExt, stream::FuturesUnordered,
};
use mungos::{
  bulk_update::{BulkUpdate, bulk_update_retry_too_big},
  mongodb::{
    Database,
    bson::{Document, doc},
  },
};
use tokio::io::BufReader;
use tokio_util::codec::{FramedRead, LinesCodec};
use tracing::{error, info, warn};

use super::{
  bulk::check_bulk_write_result,
  folders::{BackupFolder, backup_folders},
};

/// The backup folder a restore reads, the one place it is picked:
/// `restore_folder` when given (relative to `backups_folder`, or
/// absolute), complete or not, otherwise the newest complete backup
/// ([COMPLETE_MARKER](super::COMPLETE_MARKER)). A failed backup
/// leaves a dated folder with only some collections: picked as "the
/// latest", it restored a partial database.
///
/// An incomplete folder given on purpose is restored all the same
/// ([BackupFolder::complete] false): the caller tells the operator
/// before the restore starts, while it can still be called off.
pub async fn pick_restore_folder(
  backups_folder: &Path,
  restore_folder: Option<&Path>,
) -> anyhow::Result<BackupFolder> {
  let Some(restore_folder) = restore_folder else {
    return latest_restore_folder(backups_folder).await;
  };
  let path = backups_folder
    .join(restore_folder)
    .components()
    .collect::<PathBuf>();
  Ok(BackupFolder::read(path).await)
}

/// Restores the backup in `restore_folder`, the dated folder
/// [pick_restore_folder] picked (its `path`), and the Stats kept next
/// to the dated folders in `backups_folder`.
pub async fn restore(
  db: &Database,
  backups_folder: &Path,
  restore_folder: &Path,
) -> anyhow::Result<()> {
  info!("Restore folder: {restore_folder:?}");

  let restore_files =
    get_restore_files(backups_folder, restore_folder).await?;

  let has_error = Arc::new(atomic::AtomicBool::new(false));

  let mut handles = restore_files
    .into_iter()
    .map(|(collection, restore_file)| {
      let db = db.clone();
      let has_error = has_error.clone();
      async {
        let col = collection.clone();
        tokio::join!(
          async { col },
          tokio::spawn(async move {
            let res = async {
              let mut buffer = Vec::<BulkUpdate>::new();
              // The update collection is bigger than others,
              // can hit the max bson limit on the bulk upsert call without this.
              let max_buffer = if collection == "Update" {
                1_000
              } else {
                10_000
              };
              let mut count = 0;
              let mut without_id = 0;

              let file = tokio::fs::File::open(&restore_file)
                .await
                .with_context(|| format!("Failed to open file {restore_file:?}"))?;

              let mut reader = FramedRead::new(
                GzipDecoder::new(BufReader::new(file)),
                LinesCodec::new()
              );

              while let Some(line) = reader.try_next()
                .await
                .context("Failed to get next line")?
              {
                if line.is_empty() {
                  continue;
                }
                let document = match serde_json::from_str::<Document>(&line)
                  .context("Failed to deserialize line")
                {
                  Ok(doc) => doc,
                  Err(e) => {
                    warn!("{e:#}");
                    continue;
                  }
                };
                let Some(upsert) = upsert_by_id(document) else {
                  without_id += 1;
                  continue;
                };
                count += 1;
                buffer.push(upsert);
                if buffer.len() >= max_buffer {
                  if let Err(e) = bulk_update_retry_too_big(&db, &collection, &buffer, true).await.and_then(|res| check_bulk_write_result(&res)).context("Failed to flush documents")
                  {
                    error!("Failed to flush document batch in {collection} collection | {e:#}");
                    has_error.store(true, atomic::Ordering::Relaxed);
                  };
                  buffer.clear();
                }
              }
              if !buffer.is_empty() {
                bulk_update_retry_too_big(&db, &collection, &buffer, true).await.and_then(|res| check_bulk_write_result(&res)).context("Failed to flush documents")?;
              }
              if without_id > 0 {
                warn!("[{collection}]: Skipped {without_id} documents without an _id");
              }
              anyhow::Ok(count)
            }.await;
            match res {
              Ok(count) => {
                if count > 0 {
                  info!("[{collection}]: Restored {count} items");
                }
              }
              Err(e) => {
                error!("[{collection}]: {e:#}");
                has_error.store(true, atomic::Ordering::Relaxed);
              }
            }
          })
        )
      }
    })
    .collect::<FuturesUnordered<_>>();

  loop {
    match handles.next().await {
      Some((_collection, Ok(()))) => {}
      Some((collection, Err(e))) => {
        error!("[{collection}]: {e:#}");
        has_error.store(true, atomic::Ordering::Relaxed);
      }
      None => break,
    }
  }

  if has_error.load(atomic::Ordering::Relaxed) {
    Err(anyhow!("Finished restoring database with errors 🚨"))
  } else {
    info!("Finished restoring database ✅");
    Ok(())
  }
}

/// The newest complete backup folder (see
/// [COMPLETE_MARKER](super::COMPLETE_MARKER)), for
/// [pick_restore_folder].
async fn latest_restore_folder(
  backups_folder: &Path,
) -> anyhow::Result<BackupFolder> {
  let folders = backup_folders(backups_folder).await?;
  if let Some(latest) = folders.iter().rev().find(|f| f.complete) {
    return Ok(latest.clone());
  }
  match folders.last() {
    Some(newest) => {
      let name = newest
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
      Err(anyhow!(
        "No backup in {backups_folder:?} is marked complete. The newest backup folder, '{name}', \
        failed or was stopped half way (or was taken before backups were marked complete, in v2.4). \
        Pass `--restore-folder {name}` to restore it anyway"
      ))
    }
    None => {
      Err(anyhow!("No backup folders found in {backups_folder:?}"))
    }
  }
}

/// The upsert of a backed up / copied document by its `_id`, whatever
/// its type: an ObjectId for most, a string for some (the organization
/// branding is `_id: "branding"`), which were skipped before. None
/// without an `_id`, the caller counts those.
pub(crate) fn upsert_by_id(document: Document) -> Option<BulkUpdate> {
  let id = document.get("_id")?.clone();
  Some(BulkUpdate {
    query: doc! { "_id": id },
    update: doc! { "$set": document },
  })
}

async fn get_restore_files(
  backups_folder: &Path,
  restore_folder: &Path,
) -> anyhow::Result<Vec<(String, PathBuf)>> {
  let mut restore_dir =
    tokio::fs::read_dir(restore_folder).await.with_context(|| {
      format!("Failed to read restore directory {restore_folder:?}")
    })?;

  let mut restore_files: Vec<(String, PathBuf)> = Vec::new();

  // Stats are backed up outside the dated folders, and only
  // exist if the source database had a Stats collection.
  let stats_path: PathBuf =
    backups_folder.join("Stats.gz").components().collect();
  if tokio::fs::try_exists(&stats_path).await.unwrap_or(false) {
    restore_files.push((String::from("Stats"), stats_path));
  } else {
    info!(
      "No Stats.gz found in backups folder, skipping Stats restore"
    );
  }

  loop {
    match restore_dir
      .next_entry()
      .await
      .context("Failed to read restore dir entry")
    {
      Ok(Some(file)) => {
        let path = file.path();
        let Some(file_name) = path.file_name() else {
          continue;
        };
        let Some(file_name) = file_name.to_str() else {
          continue;
        };
        let Some(collection) = file_name.strip_suffix(".gz") else {
          continue;
        };
        restore_files.push((
          collection.to_string(),
          path.components().collect(),
        ));
      }
      Ok(None) => break,
      Err(e) => {
        // A persistent read_dir error cannot make progress,
        // break instead of looping forever.
        warn!("{e:#}");
        break;
      }
    }
  }

  Ok(restore_files)
}

#[cfg(test)]
mod tests {
  use mungos::mongodb::bson::{Bson, oid::ObjectId};

  use super::*;

  /// Documents are upserted by their `_id` whatever its type (the
  /// organization branding is `_id: "branding"`).
  #[test]
  fn documents_are_upserted_by_any_id() {
    let oid = ObjectId::new();
    let ids: [Bson; 3] = [oid.into(), "branding".into(), 7.into()];
    for id in ids {
      let document = doc! { "_id": id.clone(), "name": "document" };
      let upsert = upsert_by_id(document.clone()).unwrap();
      assert_eq!(upsert.query, doc! { "_id": id });
      assert_eq!(upsert.update, doc! { "$set": document });
    }
    assert!(upsert_by_id(doc! { "name": "no id" }).is_none());
  }

  fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
      .join(format!("komodo-restore-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// The newest complete backup is restored by default, never a
  /// newer one which failed part way.
  #[tokio::test]
  async fn the_latest_restore_folder_is_complete() {
    let dir = temp_dir("latest");
    let e = pick_restore_folder(&dir, None).await.unwrap_err();
    assert!(e.to_string().contains("No backup folders"), "{e}");

    for name in ["2026-10-01_01-00-00", "2026-10-02_01-00-00"] {
      std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    // Only backups before the marker: restore says to pick one.
    let e = pick_restore_folder(&dir, None).await.unwrap_err();
    assert!(
      e.to_string()
        .contains("`--restore-folder 2026-10-02_01-00-00`"),
      "{e}"
    );

    super::super::folders::mark_complete(
      &dir.join("2026-10-01_01-00-00"),
      &[],
    )
    .await
    .unwrap();
    std::fs::create_dir_all(dir.join("lost+found")).unwrap();
    assert_eq!(
      pick_restore_folder(&dir, None).await.unwrap(),
      BackupFolder {
        path: dir.join("2026-10-01_01-00-00"),
        complete: true,
        started: false,
      }
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A folder given is the one restored, relative to the backups
  /// folder or absolute, complete or not: the caller warns about an
  /// incomplete one.
  #[tokio::test]
  async fn a_given_restore_folder_is_taken_as_given() {
    let dir = temp_dir("given");
    for name in ["2026-10-01_01-00-00", "2026-10-02_01-00-00"] {
      std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    super::super::folders::mark_complete(
      &dir.join("2026-10-01_01-00-00"),
      &[],
    )
    .await
    .unwrap();
    let pick = async |folder: &Path| {
      pick_restore_folder(&dir, Some(folder)).await.unwrap()
    };
    assert_eq!(
      pick(Path::new("2026-10-02_01-00-00")).await,
      BackupFolder {
        path: dir.join("2026-10-02_01-00-00"),
        complete: false,
        started: false,
      }
    );
    assert_eq!(
      pick(Path::new("./2026-10-01_01-00-00")).await,
      BackupFolder {
        path: dir.join("2026-10-01_01-00-00"),
        complete: true,
        started: false,
      }
    );
    assert_eq!(
      pick(&dir.join("2026-10-01_01-00-00")).await,
      BackupFolder {
        path: dir.join("2026-10-01_01-00-00"),
        complete: true,
        started: false,
      }
    );
    // One which doesn't exist is no complete backup either (the
    // restore then fails to read it).
    assert!(!pick(Path::new("2026-10-03_01-00-00")).await.complete);
    let _ = std::fs::remove_dir_all(&dir);
  }
}
