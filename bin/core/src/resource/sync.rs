use anyhow::Context;
use database::encryption::FieldId;
use database::mongo_indexed::doc;
use database::mungos::mongodb::Collection;
use formatting::format_serror;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant, komodo_timestamp,
  permission::PermissionLevel, repo::Repo, resource::Resource,
  sync::*, update::Update, user::User,
};

use crate::{
  encryption::{
    RESOURCE_SYNC_FILE_CONTENTS, RESOURCE_SYNC_PENDING_ERROR,
    RESOURCE_SYNC_REMOTE_CONTENTS, RESOURCE_SYNC_REMOTE_ERRORS,
    RESOURCE_SYNC_RESOURCE_UPDATES, RESOURCE_SYNC_VARIABLE_UPDATES,
    RESOURCE_SYNC_WEBHOOK_SECRET,
  },
  permission::get_check_permissions,
  state::{action_states, db_client},
};

use super::git_source::{
  GitSource, ListedGitSource, listed_git_source,
};

impl super::KomodoResource for ResourceSync {
  type Config = ResourceSyncConfig;
  type PartialConfig = PartialResourceSyncConfig;
  type ConfigDiff = ResourceSyncConfigDiff;
  type Info = ResourceSyncInfo;
  type ListItem = ResourceSyncListItem;
  type QuerySpecifics = ResourceSyncQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::ResourceSync
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::ResourceSync(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(RESOURCE_SYNC_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (RESOURCE_SYNC_WEBHOOK_SECRET, secret))
      .collect()
  }

  fn config_contents(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(RESOURCE_SYNC_FILE_CONTENTS, &mut config.file_contents)]
  }

  fn partial_config_contents(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .file_contents
      .iter_mut()
      .map(|value| (RESOURCE_SYNC_FILE_CONTENTS, value))
      .collect()
  }

  fn info_contents(
    info: &mut Self::Info,
  ) -> Vec<(FieldId, &mut String)> {
    info
      .remote_contents
      .iter_mut()
      .map(|file| (RESOURCE_SYNC_REMOTE_CONTENTS, &mut file.contents))
      .chain(info.remote_errors.iter_mut().map(|file| {
        (RESOURCE_SYNC_REMOTE_ERRORS, &mut file.contents)
      }))
      // The pending view quotes the configs a run would change.
      .chain(info.resource_updates.iter_mut().flat_map(|diff| {
        diff_texts(&mut diff.data)
          .map(|text| (RESOURCE_SYNC_RESOURCE_UPDATES, text))
      }))
      .chain(info.variable_updates.iter_mut().flat_map(|diff| {
        diff_texts(diff)
          .map(|text| (RESOURCE_SYNC_VARIABLE_UPDATES, text))
      }))
      .chain(
        info
          .pending_error
          .iter_mut()
          .map(|error| (RESOURCE_SYNC_PENDING_ERROR, error)),
      )
      .collect()
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().resource_syncs
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.syncs
  }

  async fn to_list_item(
    resource_sync: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let state =
      get_resource_sync_state(&resource_sync.id, &resource_sync.info)
        .await;

    let ListedGitSource {
      git_provider,
      repo,
      branch,
      repo_link,
      linked_repo_name,
    } = listed_git_source(
      &resource_sync.config.linked_repo,
      GitSource {
        git_provider: resource_sync.config.git_provider,
        repo: resource_sync.config.repo,
        branch: resource_sync.config.branch,
        git_https: resource_sync.config.git_https,
      },
    );

    ResourceSyncListItem {
      name: resource_sync.name,
      id: resource_sync.id,
      template: resource_sync.template,
      tags: resource_sync.tags,
      resource_type: ResourceTargetVariant::ResourceSync,
      info: ResourceSyncListItemInfo {
        file_contents: !resource_sync.config.file_contents.is_empty(),
        files_on_host: resource_sync.config.files_on_host,
        managed: resource_sync.config.managed,
        linked_repo: resource_sync.config.linked_repo,
        linked_repo_name,
        repo_link,
        git_provider,
        repo,
        branch,
        last_sync_ts: resource_sync.info.last_sync_ts,
        last_sync_hash: resource_sync.info.last_sync_hash,
        last_sync_message: resource_sync.info.last_sync_message,
        resource_path: resource_sync.config.resource_path,
        state,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .sync
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateResourceSync
  }

  fn user_can_create(user: &User) -> bool {
    user.admin
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    if let Err(e) = super::refresh_sync_pending(created.clone()).await
    {
      update.push_error_log(
        "Refresh sync pending",
        format_serror(&e.context("The sync pending cache has failed to refresh. This is likely due to a misconfiguration of the sync").into())
      );
    };
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateResourceSync
  }

  async fn validate_update_config(
    _id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_update(
    updated: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    Self::post_create(updated, update).await
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameResourceSync
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteResourceSync
  }

  async fn pre_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    db_client().alerts
      .update_many(
        doc! { "target.type": "ResourceSync", "target.id": &resource.id },
        doc! { "$set": {
          "resolved": true,
          "resolved_ts": komodo_timestamp()
        } },
      )
      .await
      .context("failed to close deleted sync alerts")?;

    Ok(())
  }

  async fn post_delete(
    _resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }
}

#[instrument("ValidateSyncConfig", skip_all)]
async fn validate_config(
  config: &mut PartialResourceSyncConfig,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(linked_repo) = &config.linked_repo
    && !linked_repo.is_empty()
  {
    let repo = get_check_permissions::<Repo>(
      linked_repo,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Repo to this Resource Sync")?;
    // in case it comes in as name
    config.linked_repo = Some(repo.id);
  }
  Ok(())
}

async fn get_resource_sync_state(
  id: &String,
  data: &ResourceSyncInfo,
) -> ResourceSyncState {
  if let Some(state) = action_states()
    .sync
    .get(id)
    .await
    .and_then(|s| {
      s.get()
        .map(|s| {
          if s.syncing {
            Some(ResourceSyncState::Syncing)
          } else {
            None
          }
        })
        .ok()
    })
    .flatten()
  {
    return state;
  }
  if data.pending_error.is_some()
    || data.pending_deploy_error.is_some()
    || !data.remote_errors.is_empty()
  {
    ResourceSyncState::Failed
  } else if !data.resource_updates.is_empty()
    || !data.variable_updates.is_empty()
    || !data.user_group_updates.is_empty()
    || !data.pending_deploys.is_empty()
  {
    ResourceSyncState::Pending
  } else {
    ResourceSyncState::Ok
  }
}

/// The texts of a pending diff: the proposed and / or current TOML.
pub fn diff_texts(
  diff: &mut DiffData,
) -> impl Iterator<Item = &mut String> {
  let (first, second) = match diff {
    DiffData::Create { proposed, .. } => (Some(proposed), None),
    DiffData::Update { proposed, current } => {
      (Some(proposed), Some(current))
    }
    DiffData::Delete { current } => (Some(current), None),
  };
  first.into_iter().chain(second)
}
