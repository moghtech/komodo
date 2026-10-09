use anyhow::Context;
use komodo_client::api::read::*;
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    query::{id_or_name_filter, list_user_groups_for},
    status::NotFoundContext as _,
  },
  state::db_client,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetUserGroup {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetUserGroupResponse> {
    let mut filter = id_or_name_filter(&self.user_group);
    // Don't allow non admin users to get UserGroups they aren't a part of.
    if !user.admin {
      // Filter for only UserGroups which contain the users id
      filter.insert("users", &user.id);
    }
    let res = db_client()
      .user_groups
      .find_one(filter)
      .await
      .context("failed to query db for user groups")?
      .not_found_context(
        "no UserGroup found with given name or id",
      )?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListUserGroups {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListUserGroupsResponse> {
    Ok(list_user_groups_for(user).await?)
  }
}
