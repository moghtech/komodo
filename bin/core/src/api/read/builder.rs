use anyhow::Context;
use database::mongo_indexed::Document;
use database::mungos::mongodb::bson::doc;
use komodo_client::{
  api::read::*,
  entities::{
    builder::{Builder, BuilderListItem, BuilderSortBy},
    permission::PermissionLevel,
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::get_all_tags,
  permission::{get_check_permissions, list_resource_ids_for_user},
  resource,
  state::db_client,
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetBuilder {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Builder> {
    let mut builder = get_check_permissions::<Builder>(
      &self.builder,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    resource::secrets::open_or_redact_for_user::<Builder>(
      &mut builder,
      user,
    )
    .await?;
    Ok(builder)
  }
}

impl Resolve<ReadArgs> for ListBuilders {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<BuilderListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<BuilderListItem> =
      match self.sort_by {
        BuilderSortBy::Name => resource::ListItemSort::Name,
        BuilderSortBy::Provider => {
          resource::ListItemSort::DbField("config.type")
        }
        BuilderSortBy::InstanceType => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .instance_type
              .cmp(&b.info.instance_type)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    Ok(
      resource::list_items_for_user::<Builder>(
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

impl Resolve<ReadArgs> for ListFullBuilders {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullBuildersResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let mut resources = resource::list_full_for_user::<Builder>(
      self.query,
      limit as i64,
      self.page.saturating_mul(limit),
      user,
      PermissionLevel::Read.into(),
      &all_tags,
    )
    .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Builder>(
      &mut resources,
      user,
    );
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetBuildersSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetBuildersSummaryResponse> {
    let query = match list_resource_ids_for_user::<Builder>(
      None,
      None,
      None,
      user,
      PermissionLevel::Read.into(),
    )
    .await?
    {
      Some(ids) => doc! {
        "_id": { "$in": ids }
      },
      None => Document::new(),
    };
    let total = db_client()
      .builders
      .count_documents(query)
      .await
      .context("failed to count all builder documents")?;
    let res = GetBuildersSummaryResponse {
      total: total as u32,
    };
    Ok(res)
  }
}
