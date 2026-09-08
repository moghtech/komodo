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

pub async fn restore(
  db: &Database,
  backups_folder: &Path,
  restore_folder: Option<&Path>,
) -> anyhow::Result<()> {
  // Get the specific dated folder to restore contents of
  let restore_folder = if let Some(restore_folder) = restore_folder {
    backups_folder.join(restore_folder)
  } else {
    latest_restore_folder(backups_folder).await?
  }
  .components()
  .collect::<PathBuf>();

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
                let Some(id) = document.get("_id").and_then(|id| id.as_object_id()) else {
                  continue;
                };
                count += 1;
                buffer.push(BulkUpdate { query: doc! { "_id": id }, update: doc! { "$set": document } });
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

async fn latest_restore_folder(
  backups_folder: &Path,
) -> anyhow::Result<PathBuf> {
  let mut max = PathBuf::new();
  let mut backups_dir = tokio::fs::read_dir(backups_folder)
    .await
    .context("Failed to read backup directory")?;
  loop {
    match backups_dir
      .next_entry()
      .await
      .context("Failed to read backup dir entry")
    {
      Ok(Some(entry)) => {
        let path = entry.path();
        if path.is_dir() && path > max {
          max = path;
        }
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
  Ok(max.components().collect())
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

/// The bulk `update` command returns `ok: 1` even when individual
/// documents failed to write (eg. a duplicate key on a unique index),
/// reporting them in `writeErrors`. Surface those as an error.
pub(crate) fn check_bulk_write_result(
  res: &Document,
) -> anyhow::Result<()> {
  let mut errors = Vec::new();
  if let Ok(write_errors) = res.get_array("writeErrors") {
    for error in write_errors {
      if let Some(error) = error.as_document() {
        errors.push(
          error
            .get_str("errmsg")
            .unwrap_or("unknown write error")
            .to_string(),
        );
      }
    }
  }
  if let Ok(error) = res.get_document("writeConcernError") {
    errors.push(
      error
        .get_str("errmsg")
        .unwrap_or("write concern error")
        .to_string(),
    );
  }
  if errors.is_empty() {
    Ok(())
  } else {
    Err(anyhow!(
      "{} document write error(s) | {}",
      errors.len(),
      errors.join(" | ")
    ))
  }
}
