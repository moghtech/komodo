use komodo_client::{
  api::read::*,
  entities::{
    permission::PermissionLevel,
    sync::{
      ResourceSync, ResourceSyncActionState, ResourceSyncListItem,
      ResourceSyncSortBy,
    },
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::get_all_tags,
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  state::{action_states, all_resources_cache},
  sync::mask::{mask_sync_list_for_user, open_or_mask_sync_for_user},
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetResourceSync {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ResourceSync> {
    let mut sync = get_check_permissions::<ResourceSync>(
      &self.sync,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The file contents can hold secrets, masked without Write.
    open_or_mask_sync_for_user(&mut sync, user).await?;
    Ok(sync)
  }
}

impl Resolve<ReadArgs> for ListResourceSyncs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<ResourceSyncListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<ResourceSyncListItem> =
      match self.sort_by {
        ResourceSyncSortBy::Name => resource::ListItemSort::Name,
        ResourceSyncSortBy::Source => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .files_on_host
              .cmp(&b.info.files_on_host)
              .then_with(|| {
                a.info.linked_repo_name.cmp(&b.info.linked_repo_name)
              })
              .then_with(|| a.info.repo.cmp(&b.info.repo))
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
        ResourceSyncSortBy::Branch => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .branch
              .cmp(&b.info.branch)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
        ResourceSyncSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    Ok(
      resource::list_items_for_user::<ResourceSync>(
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

impl Resolve<ReadArgs> for ListFullResourceSyncs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullResourceSyncsResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let mut resources = resource::list_full_for_user::<ResourceSync>(
      self.query,
      limit as i64,
      self.page.saturating_mul(limit),
      user,
      PermissionLevel::Read.into(),
      &all_tags,
    )
    .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<ResourceSync>(
      &mut resources,
      user,
    );
    // File contents masked without Write on the Sync.
    mask_sync_list_for_user(&mut resources, user).await?;
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetResourceSyncActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ResourceSyncActionState> {
    let sync = get_check_permissions::<ResourceSync>(
      &self.sync,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .sync
      .get(&sync.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetResourceSyncsSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetResourceSyncsSummaryResponse> {
    // The pending changes are read from the all resources cache, so
    // a refresh of them (eg. after a RunSync) shows here once it is
    // reloaded: within 15 s.
    let all = all_resources_cache().load_full();
    let resource_syncs = cached_resources_for_user::<ResourceSync>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let mut res = GetResourceSyncsSummaryResponse::default();

    let action_states = action_states();

    for resource_sync in resource_syncs {
      res.total += 1;

      if !(resource_sync.info.pending_deploys.is_empty()
        && resource_sync.info.resource_updates.is_empty()
        && resource_sync.info.variable_updates.is_empty()
        && resource_sync.info.user_group_updates.is_empty())
      {
        res.pending += 1;
        continue;
      } else if resource_sync.info.pending_error.is_some()
        || !resource_sync.info.remote_errors.is_empty()
      {
        res.failed += 1;
        continue;
      }
      if action_states
        .sync
        .get(&resource_sync.id)
        .await
        .unwrap_or_default()
        .get()?
        .syncing
      {
        res.syncing += 1;
        continue;
      }
      res.ok += 1;
    }

    Ok(res)
  }
}
