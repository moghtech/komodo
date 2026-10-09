//! Before 2.4, some deletes left references to the deleted
//! resource behind:
//!
//! - A deleted Server stayed on Server Builders and Swarms.
//! - A deleted Swarm stayed on its Stacks and Deployments.
//! - A deleted Tag stayed on Swarms.
//! - A deleted Repo stayed linked on Stacks, Builds and Syncs.
//! - A deleted Build stayed the image of Deployments.
//!
//! The deletes clean these up now. This removes the ones left by
//! earlier deletes, with the same updates. Runs on every startup,
//! and only writes when there is a reference left to remove.
//!
//! Only ids are matched, like the deletes do. The references are
//! read before the existing ids, so a resource created in between
//! can't be taken for a deleted one.

use std::{
  collections::{BTreeSet, HashSet},
  str::FromStr as _,
};

use anyhow::Context as _;
use database::{
  bson::{Bson, Document, doc, oid::ObjectId},
  mungos::mongodb::Collection,
};

use crate::{resource, state::db_client};

pub async fn clean_up_dangling_references() {
  let (builders, swarm_servers, swarms, tags, repos, builds) = tokio::join!(
    prune_builder_servers(),
    prune_swarm_servers(),
    detach_deleted_swarms(),
    prune_swarm_tags(),
    detach_deleted_repos(),
    detach_deleted_builds(),
  );
  if let Err(e) = builders {
    error!("Failed to remove deleted Servers from Builders | {e:#}");
  }
  if let Err(e) = swarm_servers {
    error!("Failed to remove deleted Servers from Swarms | {e:#}");
  }
  if let Err(e) = swarms {
    error!(
      "Failed to detach deleted Swarms from Stacks / Deployments | {e:#}"
    );
  }
  if let Err(e) = tags {
    error!("Failed to remove deleted Tags from Swarms | {e:#}");
  }
  if let Err(e) = repos {
    error!(
      "Failed to detach deleted Repos from Stacks / Builds / Syncs | {e:#}"
    );
  }
  if let Err(e) = builds {
    error!(
      "Failed to detach deleted Builds from Deployments | {e:#}"
    );
  }
}

/// Removes deleted Servers from Server Builders.
async fn prune_builder_servers() -> anyhow::Result<()> {
  let db = db_client();
  let filter = doc! { "config.type": "Server" };

  let (refs, legacy_refs) = tokio::try_join!(
    distinct(
      &db.builders,
      "config.params.server_ids",
      filter.clone()
    ),
    // Server Builders not updated since before 2.3.0 still
    // store the single 'server_id', read in as 'server_ids'.
    distinct(&db.builders, "config.params.server_id", filter.clone()),
  )?;

  let referenced = refs.union(&legacy_refs).cloned().collect();
  let deleted = deleted(&db.servers, &referenced).await?;
  if deleted.is_empty() {
    return Ok(());
  }

  let mut removed = pull_each(
    &db.builders,
    &filter,
    "config.params.server_ids",
    refs.intersection(&deleted),
  )
  .await?;

  let legacy_deleted =
    legacy_refs.intersection(&deleted).collect::<Vec<_>>();
  if !legacy_deleted.is_empty() {
    removed += db
      .builders
      .update_many(
        doc! {
          "config.type": "Server",
          "config.params.server_id": { "$in": legacy_deleted }
        },
        doc! { "$set": { "config.params.server_id": "" } },
      )
      .await
      .context(
        "Failed to detach deleted Servers from legacy Builders",
      )?
      .modified_count;
  }

  if removed > 0 {
    info!(
      "Removed {removed} reference(s) to deleted Servers from Builders"
    );
  }
  Ok(())
}

/// Removes deleted Servers from Swarms.
async fn prune_swarm_servers() -> anyhow::Result<()> {
  let db = db_client();
  let referenced =
    distinct(&db.swarms, "config.server_ids", Document::new())
      .await?;
  let deleted = deleted(&db.servers, &referenced).await?;
  let removed = pull_each(
    &db.swarms,
    &Document::new(),
    "config.server_ids",
    &deleted,
  )
  .await?;
  if removed > 0 {
    info!(
      "Removed {removed} reference(s) to deleted Servers from Swarms"
    );
  }
  Ok(())
}

/// Detaches deleted Swarms from Stacks and Deployments.
async fn detach_deleted_swarms() -> anyhow::Result<()> {
  let db = db_client();

  let (stack_refs, deployment_refs) = tokio::try_join!(
    distinct(&db.stacks, "config.swarm_id", Document::new()),
    distinct(&db.deployments, "config.swarm_id", Document::new()),
  )?;

  let referenced =
    stack_refs.union(&deployment_refs).cloned().collect();
  let deleted = deleted(&db.swarms, &referenced).await?;
  if deleted.is_empty() {
    return Ok(());
  }

  let deleted = deleted.into_iter().collect::<Vec<_>>();
  let filter = doc! { "config.swarm_id": { "$in": deleted } };
  // Clear server_id too, like deleting the Swarm does:
  // falling back to it would leave Swarm mode.
  let detach = doc! { "$set": {
    "config.swarm_id": "",
    "config.server_id": ""
  } };

  let stacks = db
    .stacks
    .update_many(filter.clone(), detach.clone())
    .await
    .context("Failed to detach deleted Swarms from Stacks")?
    .modified_count;
  if stacks > 0 {
    info!("Detached {stacks} Stack(s) from deleted Swarms");
  }

  let deployments = db
    .deployments
    .update_many(filter, detach)
    .await
    .context("Failed to detach deleted Swarms from Deployments")?
    .modified_count;
  if deployments > 0 {
    info!("Detached {deployments} Deployment(s) from deleted Swarms");
  }

  Ok(())
}

/// Detaches deleted Repos from the Stacks, Builds and Syncs which
/// link them.
async fn detach_deleted_repos() -> anyhow::Result<()> {
  let db = db_client();
  let (stacks, builds, syncs) = tokio::try_join!(
    distinct(&db.stacks, "config.linked_repo", Document::new()),
    distinct(&db.builds, "config.linked_repo", Document::new()),
    distinct(
      &db.resource_syncs,
      "config.linked_repo",
      Document::new()
    ),
  )?;
  let referenced = stacks
    .into_iter()
    .chain(builds)
    .chain(syncs)
    .collect::<BTreeSet<_>>();
  let deleted = deleted(&db.repos, &referenced).await?;
  if deleted.is_empty() {
    return Ok(());
  }
  let deleted = deleted.into_iter().collect::<Vec<_>>();
  let detached =
    resource::detach_linked_repo(doc! { "$in": deleted }.into())
      .await?;
  if !detached.is_empty() {
    info!("Detached deleted Repos from {}", detached.join(", "));
  }
  Ok(())
}

/// Detaches deleted Builds from the Deployments deploying them.
async fn detach_deleted_builds() -> anyhow::Result<()> {
  let db = db_client();
  let filter = doc! { "config.image.type": "Build" };
  let (refs, legacy_refs) = tokio::try_join!(
    distinct(
      &db.deployments,
      "config.image.params.build_id",
      filter.clone()
    ),
    // Older Deployments store it as 'build'.
    distinct(&db.deployments, "config.image.params.build", filter),
  )?;
  let referenced = refs.union(&legacy_refs).cloned().collect();
  let deleted = deleted(&db.builds, &referenced).await?;
  if deleted.is_empty() {
    return Ok(());
  }
  let deleted = deleted.into_iter().collect::<Vec<_>>();
  let (filter, detach) =
    resource::detach_build_update(doc! { "$in": deleted }.into());
  let detached = db
    .deployments
    .update_many(filter, detach)
    .await
    .context("Failed to detach deleted Builds from Deployments")?
    .modified_count;
  if detached > 0 {
    info!("Detached {detached} Deployment(s) from deleted Builds");
  }
  Ok(())
}

/// Removes deleted Tags from Swarms, which DeleteTag used to skip.
async fn prune_swarm_tags() -> anyhow::Result<()> {
  let db = db_client();
  let referenced =
    distinct(&db.swarms, "tags", Document::new()).await?;
  let deleted = deleted(&db.tags, &referenced).await?;
  let removed =
    pull_each(&db.swarms, &Document::new(), "tags", &deleted).await?;
  if removed > 0 {
    info!(
      "Removed {removed} reference(s) to deleted Tags from Swarms"
    );
  }
  Ok(())
}

/// The distinct non-empty strings stored at `field`,
/// with arrays flattened.
async fn distinct<T: Send + Sync>(
  coll: &Collection<T>,
  field: &str,
  filter: Document,
) -> anyhow::Result<BTreeSet<String>> {
  let values =
    coll.distinct(field, filter).await.with_context(|| {
      format!("Failed to query {} {field}", coll.name())
    })?;
  Ok(references(values))
}

/// The references to resources of `coll` which no longer exist.
async fn deleted<T: Send + Sync>(
  coll: &Collection<T>,
  referenced: &BTreeSet<String>,
) -> anyhow::Result<BTreeSet<String>> {
  let ids = object_ids(referenced);
  if ids.is_empty() {
    return Ok(BTreeSet::new());
  }
  let existing = coll
    .distinct("_id", doc! { "_id": { "$in": ids } })
    .await
    .with_context(|| format!("Failed to query {} ids", coll.name()))?
    .into_iter()
    .filter_map(|id| id.as_object_id())
    .collect::<HashSet<_>>();
  Ok(dangling(referenced, &existing))
}

/// Pulls the ids from the array at `field` one at a time,
/// with the same plain `$pull` the deletes use.
/// Returns the number of references removed.
async fn pull_each<'a, T: Send + Sync>(
  coll: &Collection<T>,
  filter: &Document,
  field: &str,
  ids: impl IntoIterator<Item = &'a String>,
) -> anyhow::Result<u64> {
  let mut removed = 0;
  for id in ids {
    let mut filter = filter.clone();
    filter.insert(field, id);
    removed += coll
      .update_many(filter, doc! { "$pull": { field: id } })
      .await
      .with_context(|| {
        format!("Failed to remove {id} from {} {field}", coll.name())
      })?
      .modified_count;
  }
  Ok(removed)
}

/// The non-empty strings among the values.
fn references(values: Vec<Bson>) -> BTreeSet<String> {
  values
    .into_iter()
    .filter_map(|value| match value {
      Bson::String(value) if !value.is_empty() => Some(value),
      _ => None,
    })
    .collect()
}

/// The references which are ids.
fn object_ids(referenced: &BTreeSet<String>) -> Vec<ObjectId> {
  referenced
    .iter()
    .filter_map(|id| ObjectId::from_str(id).ok())
    .collect()
}

/// The references which are ids of no existing resource,
/// as stored. References which aren't ids are left alone.
fn dangling(
  referenced: &BTreeSet<String>,
  existing: &HashSet<ObjectId>,
) -> BTreeSet<String> {
  referenced
    .iter()
    .filter(|id| {
      ObjectId::from_str(id).is_ok_and(|id| !existing.contains(&id))
    })
    .cloned()
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  const LIVE: &str = "65f1a2b3c4d5e6f708192a3b";
  const DELETED: &str = "65f1a2b3c4d5e6f708192a3c";

  fn set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|value| value.to_string()).collect()
  }

  fn existing() -> HashSet<ObjectId> {
    HashSet::from([ObjectId::from_str(LIVE).unwrap()])
  }

  #[test]
  fn deployments_are_detached_from_builds_by_either_key() {
    let (filter, update) =
      resource::detach_build_update(Bson::from(DELETED));
    assert_eq!(
      filter,
      doc! {
        "config.image.type": "Build",
        "$or": [
          { "config.image.params.build_id": DELETED },
          { "config.image.params.build": DELETED },
        ],
      }
    );
    // The legacy key goes: a Deployment with both no longer reads.
    assert_eq!(
      update,
      doc! {
        "$set": { "config.image.params.build_id": "" },
        "$unset": { "config.image.params.build": "" },
      }
    );
  }

  #[test]
  fn references_are_non_empty_strings() {
    let values = vec![
      Bson::String(LIVE.to_string()),
      Bson::String(String::new()),
      Bson::Null,
      Bson::Int32(1),
      Bson::String(DELETED.to_string()),
    ];
    assert_eq!(references(values), set(&[LIVE, DELETED]));
  }

  #[test]
  fn only_ids_are_queried() {
    let ids = object_ids(&set(&[LIVE, "my-server", "", DELETED]));
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&ObjectId::from_str(LIVE).unwrap()));
    assert!(ids.contains(&ObjectId::from_str(DELETED).unwrap()));
  }

  #[test]
  fn dangling_ids_are_found() {
    assert_eq!(
      dangling(&set(&[LIVE, DELETED]), &existing()),
      set(&[DELETED])
    );
    // Nothing to do when every reference exists.
    assert!(dangling(&set(&[LIVE]), &existing()).is_empty());
    assert!(dangling(&BTreeSet::new(), &existing()).is_empty());
  }

  #[test]
  fn references_which_are_not_ids_are_kept() {
    assert!(
      dangling(&set(&["my-server", "a, b"]), &existing()).is_empty()
    );
  }

  #[test]
  fn ids_are_compared_by_value_and_returned_as_stored() {
    let upper_live = LIVE.to_uppercase();
    let upper_deleted = DELETED.to_uppercase();
    assert_eq!(
      dangling(&set(&[&upper_live, &upper_deleted]), &existing()),
      set(&[&upper_deleted])
    );
  }
}
