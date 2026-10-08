use std::{
  collections::{HashMap, HashSet},
  str::FromStr as _,
};

use anyhow::Context;
use database::mungos::{
  by_id::find_one_by_id,
  find::find_collect,
  mongodb::{
    bson::{Document, doc, oid::ObjectId, serde_helpers},
    options::FindOptions,
  },
};
use komodo_client::{
  api::read::{GetUpdate, ListUpdates, ListUpdatesResponse},
  entities::{
    Operation, ResourceTarget, Version,
    permission::PermissionLevel,
    update::{Update, UpdateListItem, UpdateStatus},
    user::User,
  },
};
use mogh_resolver::Resolve;
use serde::Deserialize;

use crate::{
  helpers::{
    query::{user_query_error, user_query_max_time},
    status::{NotFoundContext as _, request_object_id},
  },
  permission::{
    check_user_target_access, is_own_send_alert,
    user_resource_target_query,
  },
  state::db_client,
};

use super::ReadArgs;

const UPDATES_PER_PAGE: i64 = 100;

impl Resolve<ReadArgs> for ListUpdates {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListUpdatesResponse> {
    let query = user_resource_target_query(user, self.query).await?;

    let updates = find_update_list_items(
      query,
      FindOptions::builder()
        .sort(doc! { "start_ts": -1 })
        .skip(
          (self.page as u64).saturating_mul(UPDATES_PER_PAGE as u64),
        )
        .limit(UPDATES_PER_PAGE)
        .max_time(user_query_max_time(user))
        .build(),
    )
    .await?;

    let next_page = if updates.len() == UPDATES_PER_PAGE as usize {
      Some(self.page + 1)
    } else {
      None
    };

    Ok(ListUpdatesResponse { updates, next_page })
  }
}

/// The fields of an [Update] its list item shows. Updates are
/// listed without their logs and tomls, which can be megabytes.
#[derive(Deserialize)]
struct UpdateListFields {
  #[serde(
    rename = "_id",
    with = "serde_helpers::hex_string_as_object_id"
  )]
  id: String,
  operation: Operation,
  start_ts: i64,
  success: bool,
  operator: String,
  target: ResourceTarget,
  status: UpdateStatus,
  #[serde(default)]
  version: Version,
  #[serde(default)]
  other_data: String,
}

/// Finds the Updates matching `filter` as list items, with the
/// operator user ids resolved to usernames.
pub async fn find_update_list_items(
  filter: impl Into<Option<Document>>,
  mut options: FindOptions,
) -> anyhow::Result<Vec<UpdateListItem>> {
  options.projection = Some(doc! {
    "operation": 1,
    "start_ts": 1,
    "success": 1,
    "operator": 1,
    "target": 1,
    "status": 1,
    "version": 1,
    "other_data": 1,
  });
  let updates = find_collect(
    &db_client().updates.clone_with_type::<UpdateListFields>(),
    filter,
    options,
  )
  .await
  .map_err(|e| {
    user_query_error(e, "failed to pull updates from db")
  })?;
  if updates.is_empty() {
    return Ok(Vec::new());
  }

  #[derive(Deserialize)]
  struct Username {
    #[serde(
      rename = "_id",
      with = "serde_helpers::hex_string_as_object_id"
    )]
    id: String,
    username: String,
  }
  // Just the operators of these updates.
  let operator_ids = updates
    .iter()
    .filter(|u| !User::is_service_user(&u.operator))
    .filter_map(|u| ObjectId::from_str(&u.operator).ok())
    .collect::<HashSet<_>>();
  let usernames = if operator_ids.is_empty() {
    HashMap::new()
  } else {
    find_collect(
      &db_client().users.clone_with_type::<Username>(),
      doc! { "_id": { "$in": operator_ids.into_iter().collect::<Vec<_>>() } },
      FindOptions::builder()
        .projection(doc! { "username": 1 })
        .build(),
    )
    .await
    .context("failed to pull usernames from db")?
    .into_iter()
    .map(|u| (u.id, u.username))
    .collect::<HashMap<_, _>>()
  };

  let updates = updates
    .into_iter()
    .map(|u| {
      let username = if User::is_service_user(&u.operator) {
        u.operator.clone()
      } else {
        usernames
          .get(&u.operator)
          .cloned()
          .unwrap_or("unknown".to_string())
      };
      UpdateListItem {
        username,
        id: u.id,
        operation: u.operation,
        start_ts: u.start_ts,
        success: u.success,
        operator: u.operator,
        target: u.target,
        status: u.status,
        version: u.version,
        other_data: u.other_data,
      }
    })
    .collect();

  Ok(updates)
}

impl Resolve<ReadArgs> for GetUpdate {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Update> {
    request_object_id(&self.id)?;
    let update = find_one_by_id(&db_client().updates, &self.id)
      .await
      .context("failed to query to db")?
      .not_found_context("no update exists with given id")?;
    // Transparent mode is applied by the target check,
    // which keeps System targets admin only.
    if user.admin
      || is_own_send_alert(
        &update.target,
        update.operation,
        &update.operator,
        user,
      )
    {
      return Ok(update);
    }
    check_user_target_access(
      &update.target,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    Ok(update)
  }
}
