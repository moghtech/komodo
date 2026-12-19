use anyhow::Context;
use database::mungos::{
  by_id::find_one_by_id,
  find::find_collect,
  mongodb::{bson::doc, options::FindOptions},
};
use komodo_client::{
  api::read::{
    GetAlert, GetAlertResponse, ListAlerts, ListAlertsResponse,
  },
  entities::permission::PermissionLevel,
};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    query::{user_query_error, user_query_max_time},
    status::{NotFoundContext as _, request_object_id},
  },
  permission::{
    check_user_target_access, user_resource_target_query,
  },
  state::db_client,
};

use super::ReadArgs;

const NUM_ALERTS_PER_PAGE: u64 = 100;

impl Resolve<ReadArgs> for ListAlerts {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListAlertsResponse> {
    // Alerts
    let query = user_resource_target_query(user, self.query)
      .await?
      .unwrap_or_default();

    let alerts = find_collect(
      &db_client().alerts,
      query,
      FindOptions::builder()
        .sort(doc! { "ts": -1 })
        .limit(NUM_ALERTS_PER_PAGE as i64)
        .skip(self.page.saturating_mul(NUM_ALERTS_PER_PAGE))
        .max_time(user_query_max_time(user))
        .build(),
    )
    .await
    .map_err(|e| {
      user_query_error(e, "failed to get alerts from db")
    })?;

    let next_page = if alerts.len() < NUM_ALERTS_PER_PAGE as usize {
      None
    } else {
      Some((self.page + 1) as i64)
    };

    let res = ListAlertsResponse { next_page, alerts };

    Ok(res)
  }
}

impl Resolve<ReadArgs> for GetAlert {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetAlertResponse> {
    request_object_id(&self.id)?;
    let alert = find_one_by_id(&db_client().alerts, &self.id)
      .await
      .context("failed to query db for alert")?
      .not_found_context("no alert found with given id")?;
    // Transparent mode is applied by the target check,
    // which keeps System targets admin only.
    if user.admin {
      return Ok(alert);
    }
    check_user_target_access(
      &alert.target,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    Ok(alert)
  }
}
