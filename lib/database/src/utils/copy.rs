use std::sync::{Arc, atomic};

use anyhow::{Context, anyhow};
use futures_util::{
  StreamExt, TryStreamExt, stream::FuturesUnordered,
};
use mungos::{
  bulk_update::{BulkUpdate, bulk_update_retry_too_big},
  mongodb::{Database, bson::Document},
};
use tracing::{error, info, warn};

use super::{bulk::check_bulk_write_result, restore::upsert_by_id};

pub async fn copy(
  source_db: &Database,
  target_db: &Database,
) -> anyhow::Result<()> {
  let has_error = Arc::new(atomic::AtomicBool::new(false));
  let mut handles = source_db
    .list_collection_names()
    .await
    .context("Failed to list collections on source db")?.into_iter().map(|collection| {
      let source = source_db.collection::<Document>(&collection);
      let target_db = target_db.clone();
      let has_error = has_error.clone();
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
          let mut cursor = source
            .find(Document::new())
            .await
            .context("Failed to query source collection")?;
          while let Some(document) = cursor
            .try_next()
            .await
            .context("Failed to get next document")?
          {
            let Some(upsert) = upsert_by_id(document) else {
              without_id += 1;
              continue;
            };
            count += 1;
            buffer.push(upsert);
            if buffer.len() >= max_buffer {
              if let Err(e) = bulk_update_retry_too_big(&target_db, &collection, &buffer, true).await.and_then(|res| check_bulk_write_result(&res)).context("Failed to flush documents")
              {
                error!("Failed to flush document batch in {collection} collection | {e:#}");
                has_error.store(true, atomic::Ordering::Relaxed);
              };
              buffer.clear();
            }
          }
          if !buffer.is_empty() {
            bulk_update_retry_too_big(&target_db, &collection, &buffer, true)
              .await
              .and_then(|res| check_bulk_write_result(&res))
              .context("Failed to flush documents")?;
          }
          if without_id > 0 {
            warn!("[{collection}]: Skipped {without_id} documents without an _id");
          }
          anyhow::Ok(count)
        }
        .await;
        match res {
          Ok(count) => {
            if count > 0 {
              info!("Finished copying {collection} collection | Copied {count}");
            }
          }
          Err(e) => {
            error!("Failed to copy {collection} collection | {e:#}");
            has_error.store(true, atomic::Ordering::Relaxed);
          }
        }
      })
    }).collect::<FuturesUnordered<_>>();

  loop {
    match handles.next().await {
      Some(Ok(())) => {}
      Some(Err(e)) => {
        error!("{e:#}");
        has_error.store(true, atomic::Ordering::Relaxed);
      }
      None => break,
    }
  }

  if has_error.load(atomic::Ordering::Relaxed) {
    Err(anyhow!("Finished copying database with errors 🚨"))
  } else {
    info!("Finished copying database ✅");
    Ok(())
  }
}
