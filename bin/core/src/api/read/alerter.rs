use komodo_client::{
  api::read::*,
  entities::{
    alerter::{Alerter, AlerterListItem, AlerterSortBy},
    permission::PermissionLevel,
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::get_all_tags,
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  state::all_resources_cache,
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetAlerter {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Alerter> {
    let mut alerter = get_check_permissions::<Alerter>(
      &self.alerter,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    resource::secrets::open_or_redact_for_user::<Alerter>(
      &mut alerter,
      user,
    )
    .await?;
    Ok(alerter)
  }
}

impl Resolve<ReadArgs> for ListAlerters {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<AlerterListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<AlerterListItem> =
      match self.sort_by {
        AlerterSortBy::Name => resource::ListItemSort::Name,
        AlerterSortBy::Type => {
          resource::ListItemSort::DbField("config.endpoint.type")
        }
        AlerterSortBy::Enabled => {
          resource::ListItemSort::DbField("config.enabled")
        }
      };
    Ok(
      resource::list_items_for_user::<Alerter>(
        self.query,
        resource::ListItemsQueryOptions {
          limit,
          page: self.page,
          sort_desc: self.sort_desc,
          sort_by,
        },
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |_| true,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListFullAlerters {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullAlertersResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let mut resources = resource::list_full_for_user::<Alerter>(
      self.query,
      limit as i64,
      self.page.saturating_mul(limit),
      user,
      PermissionLevel::Read.into(),
      &all_tags,
    )
    .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Alerter>(
      &mut resources,
      user,
    );
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetAlertersSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetAlertersSummaryResponse> {
    let all = all_resources_cache().load_full();
    let total = cached_resources_for_user::<Alerter>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?
    .len();
    let res = GetAlertersSummaryResponse {
      total: total as u32,
    };
    Ok(res)
  }
}
