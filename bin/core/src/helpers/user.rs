use std::{str::FromStr, sync::Arc};

use anyhow::{Context, anyhow};
use database::{
  bson::{doc, oid::ObjectId},
  mungos::find::find_collect,
};
use komodo_client::entities::{komodo_timestamp, user::User};
use mogh_auth_server::AuthImpl as _;
use mogh_cache::CloneCache;
use mogh_error::{AddStatusCodeError as _, StatusCode};

use crate::{
  auth::KomodoAuthImpl, permission::invalidate_readable_tags_cache,
  state::db_client,
};

/// Refuses (403) a workload user (the user of a trusted issuer rule,
/// eg. a CI job's) the requests which make a credential: a service
/// user, an api key for one, a local user, an onboarding key. Each
/// would outlive the rule, as disabling or removing it only disables
/// or deletes the workload user. A rule with `admin: true` makes its
/// user pass the admin checks of these requests, so each calls this,
/// as the auth server refuses workload users its whole management
/// api.
pub fn check_can_make_credentials(
  user: &User,
) -> mogh_error::Result<()> {
  if user.is_workload() {
    return Err(
      anyhow!(
        "Workload users can't create credentials, which would outlive their trusted issuer rule"
      )
      .status_code(StatusCode::FORBIDDEN),
    );
  }
  Ok(())
}

/// The username of a user an admin creates (CreateLocalUser,
/// CreateServiceUser): the auth server's rules for a new name, as at a
/// sign up (`400`: [KomodoAuthImpl]'s `validate_username`, then its
/// `validate_new_username`, which refuses the name of a built in user,
/// `System`, `Procedure`, `Action`, as every lookup by name finds the
/// built in user instead). Then not taken (`409`, see
/// [username_taken]).
pub async fn check_new_username(
  username: &str,
) -> mogh_error::Result<()> {
  validate_new_username(username)?;
  if db_client()
    .users
    .find_one(doc! { "username": username })
    .await
    .context("Failed to query for existing users")?
    .is_some()
  {
    return Err(username_taken());
  }
  Ok(())
}

fn validate_new_username(username: &str) -> mogh_error::Result<()> {
  KomodoAuthImpl.validate_username(username)?;
  KomodoAuthImpl.validate_new_username(username)
}

/// A username another user has (`409`): found by
/// [check_new_username], or taken meanwhile (the unique index refused
/// the insert, `is_duplicate_key`).
pub fn username_taken() -> mogh_error::Error {
  anyhow!("Username already taken").status_code(StatusCode::CONFLICT)
}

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
/// permissions, api keys and signing keys. Clean up failures are
/// logged.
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
  invalidate_readable_tags_cache();
  if let Err(e) = db
    .api_keys
    .delete_many(doc! { "user_id": { "$in": user_ids } })
    .await
  {
    warn!("Failed to clean up deleted users api keys | {e:?}");
  };
  if let Err(e) = db
    .signing_keys
    .delete_many(doc! { "user_id": { "$in": user_ids } })
    .await
  {
    warn!("Failed to clean up deleted users signing keys | {e:?}");
  };
  Ok(())
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::user::UserConfig;

  use super::*;

  /// An admin workload user (its rule has `admin: true`) is refused,
  /// other admins aren't.
  #[test]
  fn workload_users_make_no_credentials() {
    let workload = User {
      admin: true,
      config: UserConfig::Workload {
        issuer_id: String::from("github"),
        rule_id: String::from("deploy"),
        subject: String::from("repo:org/app"),
      },
      ..Default::default()
    };
    let e = check_can_make_credentials(&workload).unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let admin = User {
      admin: true,
      ..Default::default()
    };
    check_can_make_credentials(&admin).unwrap();
  }

  /// A user named like a built in one can't be found by name.
  #[test]
  fn built_in_usernames_are_refused() {
    for name in ["System", "Procedure", "Action", "Git Webhook"] {
      let e = validate_new_username(name).unwrap_err();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{name}");
    }
    // Only the exact names are found by the lookups.
    for name in ["system", "action-runner", "admin"] {
      validate_new_username(name).unwrap();
    }
    assert_eq!(username_taken().status, StatusCode::CONFLICT);
  }
}
