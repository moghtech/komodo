use std::{str::FromStr, sync::Arc};

use anyhow::Context;
use database::{
  bson::{doc, oid::ObjectId},
  mungos::find::find_collect,
};
use komodo_client::entities::komodo_timestamp;
use mogh_cache::CloneCache;

use crate::state::db_client;

/// Serializes the read-modify-write updates to a users
/// external logins and group memberships (login syncs, links,
/// unlinks, workload rule applies), which would otherwise
/// interleave. Mongo transactions aren't available on every
/// supported backend.
pub async fn lock_user(
  user_id: &str,
) -> tokio::sync::OwnedMutexGuard<()> {
  static USER_LOCKS: std::sync::LazyLock<
    CloneCache<String, Arc<tokio::sync::Mutex<()>>>,
  > = std::sync::LazyLock::new(Default::default);
  USER_LOCKS
    .get_or_insert_default(&user_id.to_string())
    .await
    .lock_owned()
    .await
}

/// The ids of the existing UserGroups with the given names.
/// Groups are never created, and the `everyone` groups
/// are left out, as membership has no meaning for them.
pub async fn group_ids_by_name(
  names: &[String],
) -> anyhow::Result<Vec<String>> {
  if names.is_empty() {
    return Ok(Vec::new());
  }
  let groups = find_collect(
    &db_client().user_groups,
    doc! {
      "name": { "$in": names },
      "everyone": { "$ne": true },
    },
    None,
  )
  .await
  .context("Failed to query database for user groups")?;
  // Keep the order of the given names.
  Ok(
    names
      .iter()
      .filter_map(|name| {
        groups
          .iter()
          .find(|group| &group.name == name)
          .map(|group| group.id.clone())
      })
      .collect(),
  )
}

/// The ids of the UserGroups the user is an explicit member of.
pub async fn user_group_ids(
  user_id: &str,
) -> anyhow::Result<Vec<String>> {
  let groups = find_collect(
    &db_client().user_groups,
    doc! { "users": user_id },
    None,
  )
  .await
  .context("Failed to query database for user groups")?;
  Ok(groups.into_iter().map(|group| group.id).collect())
}

fn object_ids(ids: &[String]) -> Vec<ObjectId> {
  ids
    .iter()
    .filter_map(|id| ObjectId::from_str(id).ok())
    .collect()
}

pub async fn add_user_to_groups(
  user_id: &str,
  group_ids: &[String],
) -> anyhow::Result<()> {
  if group_ids.is_empty() {
    return Ok(());
  }
  db_client()
    .user_groups
    .update_many(
      doc! { "_id": { "$in": object_ids(group_ids) } },
      doc! {
        "$addToSet": { "users": user_id },
        "$set": { "updated_at": komodo_timestamp() },
      },
    )
    .await
    .context("Failed to add user to user groups")?;
  Ok(())
}

pub async fn remove_user_from_groups(
  user_id: &str,
  group_ids: &[String],
) -> anyhow::Result<()> {
  if group_ids.is_empty() {
    return Ok(());
  }
  db_client()
    .user_groups
    .update_many(
      doc! { "_id": { "$in": object_ids(group_ids) } },
      doc! {
        "$pull": { "users": user_id },
        "$set": { "updated_at": komodo_timestamp() },
      },
    )
    .await
    .context("Failed to remove user from user groups")?;
  Ok(())
}

/// Deletes the users along with their group memberships,
/// permissions, and api keys. Clean up failures are logged.
pub async fn delete_users_with_cleanup(
  user_ids: &[String],
) -> anyhow::Result<()> {
  if user_ids.is_empty() {
    return Ok(());
  }
  let db = db_client();
  db.users
    .delete_many(doc! { "_id": { "$in": object_ids(user_ids) } })
    .await
    .context("Failed to delete users from database")?;
  if let Err(e) = db
    .user_groups
    .update_many(
      doc! { "users": { "$in": user_ids } },
      doc! { "$pull": { "users": { "$in": user_ids } } },
    )
    .await
  {
    warn!("Failed to remove deleted users from user groups | {e:?}");
  };
  if let Err(e) = db
    .permissions
    .delete_many(doc! {
      "user_target.type": "User",
      "user_target.id": { "$in": user_ids },
    })
    .await
  {
    warn!("Failed to clean up deleted users permissions | {e:?}");
  };
  if let Err(e) = db
    .api_keys
    .delete_many(doc! { "user_id": { "$in": user_ids } })
    .await
  {
    warn!("Failed to clean up deleted users api keys | {e:?}");
  };
  Ok(())
}
