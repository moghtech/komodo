use std::{
  collections::{HashMap, HashSet},
  str::FromStr,
};

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::{delete_one_by_id, find_one_by_id, update_one_by_id},
  find::find_collect,
  mongodb::bson::{doc, oid::ObjectId},
};
use komodo_client::{
  api::write::*,
  entities::{komodo_timestamp, user::User, user_group::UserGroup},
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  helpers::{
    query::{id_or_name_filter, id_or_username_filter},
    status::{
      NotFoundContext as _, conflict_on_duplicate, request_object_id,
    },
    validations::validated_user_group_name,
  },
  permission::invalidate_readable_tags_cache,
  state::db_client,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateUserGroup {
  #[instrument(
    "CreateUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let user_group = UserGroup {
      name: validated_user_group_name(&self.name)?,
      id: Default::default(),
      everyone: Default::default(),
      users: Default::default(),
      all: Default::default(),
      updated_at: komodo_timestamp(),
    };
    let db = db_client();
    let id = db
      .user_groups
      .insert_one(&user_group)
      .await
      .map_err(|e| {
        conflict_on_duplicate(e, || {
          format!("User group '{}' already exists", user_group.name)
        })
      })
      .context("failed to create UserGroup on db")?
      .inserted_id
      .as_object_id()
      .context("inserted id is not ObjectId")?
      .to_string();
    let res = find_one_by_id(&db.user_groups, &id)
      .await
      .context("failed to query db for user groups")?
      .context("user group at id not found")?;
    Ok(res)
  }
}

impl Resolve<WriteArgs> for RenameUserGroup {
  #[instrument(
    "RenameUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    request_object_id(&self.id)?;
    let name = validated_user_group_name(&self.name)?;
    let db = db_client();
    update_one_by_id(
      &db.user_groups,
      &self.id,
      doc! { "$set": { "name": &name } },
      None,
    )
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!("User group '{name}' already exists")
      })
    })
    .context("failed to rename UserGroup on db")?;
    let res = find_one_by_id(&db.user_groups, &self.id)
      .await
      .context("failed to query db for UserGroups")?
      .not_found_context("no user group with given id")?;
    Ok(res)
  }
}

impl Resolve<WriteArgs> for DeleteUserGroup {
  #[instrument(
    "DeleteUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    request_object_id(&self.id)?;

    let db = db_client();

    let ug = find_one_by_id(&db.user_groups, &self.id)
      .await
      .context("failed to query db for UserGroups")?
      .not_found_context("no UserGroup found with given id")?;

    delete_one_by_id(&db.user_groups, &self.id, None)
      .await
      .context("failed to delete UserGroup from db")?;

    db.permissions
      .delete_many(doc! {
        "user_target.type": "UserGroup",
        "user_target.id": &ug.id,
      })
      .await
      .context("failed to clean up UserGroups permissions. User Group has been deleted")?;

    invalidate_readable_tags_cache();

    Ok(ug)
  }
}

impl Resolve<WriteArgs> for AddUserToUserGroup {
  #[instrument(
    "AddUserToUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.user_group,
      user = self.user,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    change_membership(
      admin,
      &self.user_group,
      &self.user,
      Membership::Add,
    )
    .await
  }
}

impl Resolve<WriteArgs> for RemoveUserFromUserGroup {
  #[instrument(
    "RemoveUserFromUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.user_group,
      user = self.user,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    change_membership(
      admin,
      &self.user_group,
      &self.user,
      Membership::Remove,
    )
    .await
  }
}

#[derive(Clone, Copy)]
enum Membership {
  Add,
  Remove,
}

/// Add / RemoveUserFromUserGroup: the user (by id or username) joins
/// or leaves the group (by id or name), which is returned. Admin
/// only, and never a workload user, whose groups come from its
/// trusted issuer rule.
async fn change_membership(
  admin: &User,
  user_group: &str,
  user: &str,
  membership: Membership,
) -> mogh_error::Result<UserGroup> {
  if !admin.admin {
    return Err(
      anyhow!("This call is admin only")
        .status_code(StatusCode::FORBIDDEN),
    );
  }

  let db = db_client();

  let user = db
    .users
    .find_one(id_or_username_filter(user))
    .await
    .context("failed to query mongo for users")?
    .not_found_context("no matching user found")?;

  if user.is_workload() {
    return Err(
      anyhow!(
        "The groups of a Workload user are defined by its trusted issuer rule."
      )
      .status_code(StatusCode::BAD_REQUEST),
    );
  }

  let (update, failed) = match membership {
    Membership::Add => (
      doc! { "$addToSet": { "users": &user.id } },
      "failed to add user to group on db",
    ),
    Membership::Remove => (
      doc! { "$pull": { "users": &user.id } },
      "failed to remove user from group on db",
    ),
  };
  let filter = id_or_name_filter(user_group);
  db.user_groups
    .update_one(filter.clone(), update)
    .await
    .context(failed)?;
  invalidate_readable_tags_cache();
  let res = db
    .user_groups
    .find_one(filter)
    .await
    .context("failed to query db for UserGroups")?
    .not_found_context("no user group with given id")?;
  Ok(res)
}

impl Resolve<WriteArgs> for SetUsersInUserGroup {
  #[instrument(
    "SetUsersInUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.user_group,
      users = format!("{:?}", self.users)
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let db = db_client();

    let all_users = find_collect(&db.users, None, None)
      .await
      .context("failed to query db for users")?;
    let workload_users = all_users
      .iter()
      .filter(|u| u.is_workload())
      .map(|u| u.id.clone())
      .collect::<HashSet<_>>();
    let all_users = all_users
      .into_iter()
      .map(|u| (u.username, u.id))
      .collect::<HashMap<_, _>>();

    let filter = id_or_name_filter(&self.user_group);

    // Make sure all users are user ids.
    // Workload users memberships are defined by their
    // trusted issuer rule: keep the existing ones,
    // and ignore any passed.
    let mut users = self
      .users
      .into_iter()
      .filter_map(|user| match ObjectId::from_str(&user) {
        Ok(_) => Some(user),
        Err(_) => all_users.get(&user).cloned(),
      })
      .filter(|user| !workload_users.contains(user))
      .collect::<Vec<_>>();
    if let Some(existing) = db
      .user_groups
      .find_one(filter.clone())
      .await
      .context("failed to query db for UserGroups")?
    {
      users.extend(
        existing
          .users
          .into_iter()
          .filter(|user| workload_users.contains(user)),
      );
    }
    db.user_groups
      .update_one(filter.clone(), doc! { "$set": { "users": users } })
      .await
      .context("failed to set users on user group")?;
    invalidate_readable_tags_cache();
    let res = db
      .user_groups
      .find_one(filter)
      .await
      .context("failed to query db for UserGroups")?
      .not_found_context("no user group with given id")?;
    Ok(res)
  }
}

impl Resolve<WriteArgs> for SetEveryoneUserGroup {
  #[instrument(
    "SetEveryoneUserGroup",
    skip_all,
    fields(
      operator = admin.id,
      group = self.user_group,
      everyone = self.everyone,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UserGroup> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let db = db_client();

    let filter = id_or_name_filter(&self.user_group);
    db.user_groups
      .update_one(
        filter.clone(),
        doc! { "$set": { "everyone": self.everyone } },
      )
      .await
      .context("failed to set everyone on user group")?;
    invalidate_readable_tags_cache();
    let res = db
      .user_groups
      .find_one(filter)
      .await
      .context("failed to query db for UserGroups")?
      .not_found_context("no user group with given id")?;
    Ok(res)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Refused before any lookup.
  #[tokio::test]
  async fn membership_changes_are_admin_only() {
    let user = User::default();
    for membership in [Membership::Add, Membership::Remove] {
      let e = change_membership(&user, "group", "user", membership)
        .await
        .unwrap_err();
      assert_eq!(e.status, StatusCode::FORBIDDEN);
    }
  }
}
