use anyhow::Context;
use async_timing_util::{
  ONE_DAY_MS, Timelength, unix_timestamp_ms, wait_until_timelength,
};
use database::mungos::{
  find::find_collect,
  mongodb::{
    Collection,
    bson::{Document, doc, oid::ObjectId},
  },
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use periphery_client::api::docker::PruneImages;

use crate::{config::core_config, state::db_client};

use super::periphery_client;

pub fn spawn_prune_loop() {
  tokio::spawn(async move {
    loop {
      wait_until_timelength(Timelength::OneDay, 5000).await;
      let (
        images_res,
        stats_res,
        alerts_res,
        logins_res,
        updates_res,
      ) = tokio::join!(
        prune_images(),
        prune_stats(),
        prune_alerts(),
        prune_login_records(),
        prune_updates()
      );
      if let Err(e) = images_res {
        error!("error in pruning images | {e:#}");
      }
      if let Err(e) = stats_res {
        error!("error in pruning stats | {e:#}");
      }
      if let Err(e) = alerts_res {
        error!("error in pruning alerts | {e:#}");
      }
      if let Err(e) = logins_res {
        error!("error in pruning login records | {e:#}");
      }
      if let Err(e) = updates_res {
        error!("error in pruning updates | {e:#}");
      }
    }
  });
}

async fn prune_images() -> anyhow::Result<()> {
  let mut futures = find_collect(
    &db_client().servers,
    doc! { "config.enabled": true, "config.auto_prune": true },
    None,
  )
  .await
  .context("failed to get servers from db")?
  .into_iter()
  .map(|server| async move {
    (
      async {
        periphery_client(&server)
          .await?
          .request(PruneImages {})
          .await
      }
      .await,
      server,
    )
  })
  .collect::<FuturesUnordered<_>>();

  while let Some((res, server)) = futures.next().await {
    if let Err(e) = res {
      warn!(
        "Failed to prune images on Server {} ({}) | {e:#}",
        server.name, server.id
      )
    }
  }

  Ok(())
}

async fn prune_stats() -> anyhow::Result<()> {
  if core_config().keep_stats_for_days == 0 {
    return Ok(());
  }
  let delete_before_ts = (unix_timestamp_ms()
    - core_config().keep_stats_for_days as u128 * ONE_DAY_MS)
    as i64;
  let res = db_client()
    .stats
    .delete_many(doc! {
      "ts": { "$lt": delete_before_ts }
    })
    .await?;
  if res.deleted_count > 0 {
    info!("deleted {} stats from db", res.deleted_count);
  }
  Ok(())
}

async fn prune_alerts() -> anyhow::Result<()> {
  if core_config().keep_alerts_for_days == 0 {
    return Ok(());
  }
  let delete_before_ts = (unix_timestamp_ms()
    - core_config().keep_alerts_for_days as u128 * ONE_DAY_MS)
    as i64;
  let res = db_client()
    .alerts
    .delete_many(doc! {
      // Never prune alerts which are still open.
      "resolved": true,
      "ts": { "$lt": delete_before_ts }
    })
    .await?;
  if res.deleted_count > 0 {
    info!("deleted {} alerts from db", res.deleted_count);
  }
  Ok(())
}

async fn prune_login_records() -> anyhow::Result<()> {
  let days = core_config().keep_login_records_for_days;
  if days == 0 {
    return Ok(());
  }
  let delete_before_ts =
    (unix_timestamp_ms() - days as u128 * ONE_DAY_MS) as i64;
  let res = db_client()
    .login_records
    .delete_many(doc! { "ts": { "$lt": delete_before_ts } })
    .await
    .context("failed to delete old login records from db")?;
  if res.deleted_count > 0 {
    info!("deleted {} login records from db", res.deleted_count);
  }
  Ok(())
}

async fn prune_updates() -> anyhow::Result<()> {
  let days = core_config().keep_updates_for_days;
  if days == 0 {
    return Ok(());
  }
  let delete_before_ts =
    (unix_timestamp_ms() - days as u128 * ONE_DAY_MS) as i64;
  let keep = latest_state_updates()
    .await
    .context("failed to find the latest updates to keep")?;
  let res = db_client()
    .updates
    .delete_many(doc! {
      "start_ts": { "$lt": delete_before_ts },
      // Never prune updates which are still running.
      "status": "Complete",
      "_id": { "$nin": keep },
    })
    .await
    .context("failed to delete old updates from db")?;
  if res.deleted_count > 0 {
    info!("deleted {} updates from db", res.deleted_count);
  }
  Ok(())
}

/// The latest Updates which resource states and last run times are
/// derived from (eg. a Build whose last run failed). These are kept
/// however old, so pruning doesn't change what a resource shows.
async fn latest_state_updates() -> anyhow::Result<Vec<ObjectId>> {
  let db = db_client();
  let (builds, repos, actions, procedures) = tokio::try_join!(
    resource_ids(&db.builds),
    resource_ids(&db.repos),
    resource_ids(&db.actions),
    resource_ids(&db.procedures),
  )?;
  // (target type, ids, operations, how many to keep per resource).
  // Build state compares the last two runs with the last cancel.
  let targets: [(&str, &[ObjectId], &[&str], i64); 5] = [
    ("Build", &builds, &["RunBuild"], 2),
    ("Build", &builds, &["CancelBuild"], 1),
    ("Repo", &repos, &["CloneRepo", "PullRepo", "BuildRepo"], 1),
    ("Action", &actions, &["RunAction"], 1),
    ("Procedure", &procedures, &["RunProcedure"], 1),
  ];
  let updates = db.updates.clone_with_type::<Document>();
  let mut keep = Vec::new();
  for (target_type, ids, operations, limit) in targets {
    for id in ids {
      let mut latest = updates
        .find(doc! {
          "target.type": target_type,
          "target.id": id.to_hex(),
          "operation": { "$in": operations },
        })
        .sort(doc! { "start_ts": -1 })
        .limit(limit)
        .projection(doc! { "_id": 1 })
        .await
        .context("failed to query db for latest updates")?;
      while let Some(update) = latest.next().await {
        let update =
          update.context("failed to read latest update from db")?;
        if let Ok(id) = update.get_object_id("_id") {
          keep.push(id);
        }
      }
    }
  }
  Ok(keep)
}

/// The ids of every resource in `collection`.
async fn resource_ids<T: Send + Sync>(
  collection: &Collection<T>,
) -> anyhow::Result<Vec<ObjectId>> {
  let mut cursor = collection
    .clone_with_type::<Document>()
    .find(Document::new())
    .projection(doc! { "_id": 1 })
    .await
    .context("failed to query db for resource ids")?;
  let mut ids = Vec::new();
  while let Some(resource) = cursor.next().await {
    let resource =
      resource.context("failed to read resource id from db")?;
    if let Ok(id) = resource.get_object_id("_id") {
      ids.push(id);
    }
  }
  Ok(ids)
}
