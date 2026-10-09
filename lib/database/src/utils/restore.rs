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
  folders::{COMPLETE_MARKER, backup_folders},
};

/// Restores the backup in `restore_folder` (relative to
/// `backups_folder`), or without it, the newest complete one.
pub async fn restore(
  db: &Database,
  backups_folder: &Path,
  restore_folder: Option<&Path>,
) -> anyhow::Result<()> {
  // Get the specific dated folder to restore contents of
  let restore_folder = if let Some(restore_folder) = restore_folder {
    let restore_folder = backups_folder
      .join(restore_folder)
      .components()
      .collect::<PathBuf>();
    if !tokio::fs::try_exists(restore_folder.join(COMPLETE_MARKER))
      .await
      .unwrap_or(false)
    {
      warn!(
        "{restore_folder:?} isn't marked complete: its backup may have failed part way (or been made before v2.4). Restoring the collections it has."
      );
    }
    restore_folder
  } else {
    latest_restore_folder(backups_folder).await?
  };

  info!("Restore folder: {restore_folder:?}");

  let restore_files =
    get_restore_files(backups_folder, &restore_folder).await?;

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

/// The newest complete backup folder (see [COMPLETE_MARKER]). A
/// failed backup leaves a dated folder with only some collections:
/// picked as "the latest", it restored a partial database.
async fn latest_restore_folder(
  backups_folder: &Path,
) -> anyhow::Result<PathBuf> {
  let folders = backup_folders(backups_folder).await?;
  if let Some(latest) = folders.iter().rev().find(|f| f.complete) {
    return Ok(latest.path.clone());
  }
  match folders.last() {
    Some(newest) => Err(anyhow!(
      "No backup in {backups_folder:?} is marked complete (backups made before v2.4 aren't). Pass the folder to restore with --restore-folder (-r), eg. the newest: {:?}",
      newest.path.file_name().unwrap_or_default()
    )),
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

  /// The newest complete backup is restored by default, never a
  /// newer one which failed part way.
  #[tokio::test]
  async fn the_latest_restore_folder_is_complete() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-restore-latest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(latest_restore_folder(&dir).await.is_err());

    for name in ["2026-10-01_01-00-00", "2026-10-02_01-00-00"] {
      std::fs::create_dir_all(dir.join(name)).unwrap();
    }
    // Only backups before the marker: restore says to pick one.
    let e = latest_restore_folder(&dir).await.unwrap_err();
    assert!(e.to_string().contains("2026-10-02_01-00-00"), "{e}");

    super::super::folders::mark_complete(
      &dir.join("2026-10-01_01-00-00"),
      &[],
    )
    .await
    .unwrap();
    std::fs::create_dir_all(dir.join("lost+found")).unwrap();
    assert_eq!(
      latest_restore_folder(&dir).await.unwrap(),
      dir.join("2026-10-01_01-00-00")
    );
    let _ = std::fs::remove_dir_all(&dir);
  }
}
