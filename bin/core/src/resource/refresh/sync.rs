//! The refresh of a Resource Sync's pending updates: what a run would
//! change now, and the pending updates alert.

use std::collections::HashMap;

use anyhow::{Context as _, anyhow};
use database::mungos::mongodb::bson::doc;
use formatting::format_serror;
use komodo_client::entities::{
  ResourceTarget,
  action::Action,
  alert::{Alert, AlertData, SeverityLevel},
  alerter::Alerter,
  build::Build,
  builder::Builder,
  deployment::Deployment,
  komodo_timestamp,
  procedure::Procedure,
  repo::Repo,
  server::Server,
  stack::Stack,
  swarm::Swarm,
  sync::{ResourceSync, ResourceSyncConfig, ResourceSyncInfo},
};

use crate::{
  alert::send_alerts,
  helpers::{all_resources::AllResourcesById, query::get_id_to_tags},
  resource::{self, contents},
  state::db_client,
  sync::{
    deploy::SyncDeployParams, empty_delete_refusal,
    remote::RemoteResources, view::push_updates_for_view,
  },
};

/// Refreshes the Sync's pending updates (RefreshResourceSyncPending,
/// after a create / update, and the refresh loop), and opens /
/// closes its pending updates alert. Writes only the info fields it
/// computes, and only when they changed. Returns the Sync as stored,
/// unmasked (its file contents encrypted).
pub async fn refresh_sync_pending(
  mut sync: ResourceSync,
) -> anyhow::Result<ResourceSync> {
  let repo = if !sync.config.files_on_host
    && !sync.config.linked_repo.is_empty()
  {
    crate::resource::get_stored::<Repo>(&sync.config.linked_repo)
      .await?
      .into()
  } else {
    None
  };

  if nothing_to_refresh(&sync.config) {
    return Ok(sync);
  }

  // The stored contents are encrypted (resource::contents): opened
  // to compare with the fresh ones, as a sealed value never compares
  // equal, and sealed again before the changed ones are written.
  contents::open_info::<ResourceSync>(&sync.id, &mut sync.info);
  let previous_info = sync.info.clone();

  let res = async {
    let RemoteResources {
      resources,
      files,
      file_errors,
      hash,
      message,
      ..
    } =
      crate::sync::remote::get_remote_resources(&sync, repo.as_ref())
        .await
        .context("failed to get remote resources")?;

    sync.info.remote_contents = files;
    sync.info.remote_errors = file_errors;
    sync.info.pending_hash = hash;
    sync.info.pending_message = message;

    if !sync.info.remote_errors.is_empty() {
      return Err(anyhow!(
        "Remote resources have errors. Cannot compute diffs."
      ));
    }

    let resources = resources?;
    // What RunSync refuses is the pending error, so the view shows
    // why rather than the deletes (K3-3).
    if let Some(refusal) =
      empty_delete_refusal(&sync.config, &resources)
    {
      return Err(anyhow!(refusal));
    }
    let delete = sync.config.managed || sync.config.delete;
    let all_resources = AllResourcesById::load().await?;

    let (resource_updates, deploy_updates) = if sync
      .config
      .include_resources
    {
      let id_to_tags = get_id_to_tags(None).await?;

      let deployments_by_name = all_resources
        .deployments
        .values()
        .map(|deployment| {
          (deployment.name.clone(), deployment.clone())
        })
        .collect::<HashMap<_, _>>();
      let stacks_by_name = all_resources
        .stacks
        .values()
        .map(|stack| (stack.name.clone(), stack.clone()))
        .collect::<HashMap<_, _>>();

      let deploy_updates =
        crate::sync::deploy::get_updates_for_view(SyncDeployParams {
          deployments: &resources.deployments,
          deployment_map: &deployments_by_name,
          stacks: &resources.stacks,
          stack_map: &stacks_by_name,
        })
        .await;

      let mut diffs = Vec::new();

      macro_rules! push_updates {
          ($(($Type:ident, $field:ident)),* $(,)?) => {
            $(
              push_updates_for_view::<$Type>(
                resources.$field,
                delete,
                None,
                None,
                &id_to_tags,
                &sync.config.match_tags,
                &mut diffs,
              )
              .await?;
            )*
          };
        }
      // New resource types need to be added here manually.
      push_updates!(
        (Server, servers),
        (Swarm, swarms),
        (Stack, stacks),
        (Deployment, deployments),
        (Build, builds),
        (Repo, repos),
        (Procedure, procedures),
        (Action, actions),
        (Builder, builders),
        (Alerter, alerters),
        (ResourceSync, resource_syncs),
      );

      (diffs, deploy_updates)
    } else {
      Default::default()
    };

    let variable_updates = if sync.config.include_variables {
      crate::sync::variables::get_updates_for_view(
        &resources.variables,
        delete,
      )
      .await?
    } else {
      Default::default()
    };

    let user_group_updates = if sync.config.include_user_groups {
      crate::sync::user_groups::get_updates_for_view(
        resources.user_groups,
        delete,
      )
      .await?
    } else {
      Default::default()
    };

    anyhow::Ok((
      resource_updates,
      deploy_updates,
      variable_updates,
      user_group_updates,
    ))
  }
  .await;

  let (
    resource_updates,
    (pending_deploys, pending_deploy_error),
    variable_updates,
    user_group_updates,
    pending_error,
  ) = match res {
    Ok(res) => (res.0, res.1, res.2, res.3, None),
    Err(e) => (
      Default::default(),
      Default::default(),
      Default::default(),
      Default::default(),
      Some(format_serror(&e.into())),
    ),
  };

  let has_updates = !resource_updates.is_empty()
    || !pending_deploys.is_empty()
    || !variable_updates.is_empty()
    || !user_group_updates.is_empty();

  let info = ResourceSyncInfo {
    last_sync_ts: sync.info.last_sync_ts,
    last_sync_hash: sync.info.last_sync_hash,
    last_sync_message: sync.info.last_sync_message,
    remote_contents: sync.info.remote_contents,
    remote_errors: sync.info.remote_errors,
    pending_hash: sync.info.pending_hash,
    pending_message: sync.info.pending_message,
    pending_deploys,
    pending_deploy_error,
    resource_updates,
    variable_updates,
    user_group_updates,
    pending_error,
  };

  // Only the fields computed by this refresh are written.
  // The `last_sync_*` fields are owned by RunSync, which may have
  // finished while the remote resources were fetched above.
  let changed = resource::changed_info_fields(
    &previous_info,
    &info,
    &[
      "remote_contents",
      "remote_errors",
      "pending_hash",
      "pending_message",
      "pending_deploys",
      "pending_deploy_error",
      "resource_updates",
      "variable_updates",
      "user_group_updates",
      "pending_error",
    ],
  )?;
  if !changed.is_empty() {
    let mut info = info;
    contents::seal_info::<ResourceSync>(&sync.id, &mut info)?;
    resource::update_info_fields::<ResourceSync>(
      &sync.id, &info, &changed,
    )
    .await
    .context("failed to update resource sync info on db")?;
  }

  // check to update alert
  let id = sync.id.clone();
  let name = sync.name.clone();
  tokio::task::spawn(async move {
    // Two refreshes of the sync at once (eg. the poll and a
    // webhook) could otherwise both find no alert and open one.
    let lock = pending_alert_locks().get_or_insert_default(&id).await;
    let _lock = lock.lock().await;
    let db = db_client();
    let Some(existing) = db_client()
      .alerts
      .find_one(doc! {
        "resolved": false,
        "target.type": "ResourceSync",
        "target.id": &id,
      })
      .await
      .context("failed to query db for alert")
      .inspect_err(|e| warn!("{e:#}"))
      .ok()
    else {
      return;
    };
    match (existing, has_updates) {
      // OPEN A NEW ALERT
      (None, true) => {
        let alert = resource_sync_pending_updates_alert(id, name);
        let opened = db
          .alerts
          .insert_one(&alert)
          .await
          .context(
            "failed to open pending resource sync updates alert",
          )
          .inspect_err(|e| warn!("{e:#}"))
          .is_ok();
        // Only an alert which was opened is sent.
        if opened && sync.config.pending_alert {
          send_alerts(&[alert]).await;
        }
      }
      // CLOSE ALERT
      (Some(_), false) => {
        // Every open one, should an earlier race have left two.
        db.alerts
          .update_many(
            doc! {
              "resolved": false,
              "target.type": "ResourceSync",
              "target.id": &id,
            },
            doc! {
              "$set": {
                "resolved": true,
                "resolved_ts": komodo_timestamp()
              }
            },
          )
          .await
          .context("failed to close existing pending resource sync updates alert")
          .inspect_err(|e| warn!("{e:#}"))
          .ok();
      }
      // NOTHING TO DO
      _ => {}
    }
  });

  crate::resource::get::<ResourceSync>(&sync.id).await
}

/// A Sync with no source configured yet (no files on host, repo or UI
/// contents) has nothing to refresh, unless it deletes: RunSync
/// refuses the delete pass over its empty contents, which the pending
/// view shows ([empty_delete_refusal]).
fn nothing_to_refresh(config: &ResourceSyncConfig) -> bool {
  !config.managed
    && !config.delete
    && !config.files_on_host
    && config.file_contents.is_empty()
    && config.repo.is_empty()
    && config.linked_repo.is_empty()
}

fn resource_sync_pending_updates_alert(
  id: String,
  name: String,
) -> Alert {
  Alert {
    id: Default::default(),
    ts: komodo_timestamp(),
    resolved: false,
    level: SeverityLevel::Warning,
    target: ResourceTarget::ResourceSync(id.clone()),
    data: AlertData::ResourceSyncPendingUpdates { id, name },
    resolved_ts: None,
  }
}

/// Serializes the pending updates alert check of each sync,
/// see [refresh_sync_pending].
fn pending_alert_locks() -> &'static mogh_cache::CloneCache<
  String,
  std::sync::Arc<tokio::sync::Mutex<()>>,
> {
  static LOCKS: std::sync::OnceLock<
    mogh_cache::CloneCache<
      String,
      std::sync::Arc<tokio::sync::Mutex<()>>,
    >,
  > = std::sync::OnceLock::new();
  LOCKS.get_or_init(Default::default)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A fresh Sync is left alone until it has a source, but one which
  /// deletes is refreshed, so its pending view shows the refused
  /// delete pass of its empty contents.
  #[test]
  fn empty_syncs_which_delete_are_refreshed() {
    let fresh = ResourceSyncConfig::default();
    assert!(nothing_to_refresh(&fresh));
    for deletes in [
      ResourceSyncConfig {
        delete: true,
        ..Default::default()
      },
      ResourceSyncConfig {
        managed: true,
        ..Default::default()
      },
    ] {
      assert!(!nothing_to_refresh(&deletes));
    }
    let ui_defined = ResourceSyncConfig {
      file_contents: String::from("[[variable]]"),
      ..Default::default()
    };
    assert!(!nothing_to_refresh(&ui_defined));
  }

  #[test]
  fn pending_resource_sync_updates_are_warning_alerts() {
    let alert = resource_sync_pending_updates_alert(
      "sync-id".to_string(),
      "sync-name".to_string(),
    );

    assert_eq!(alert.level, SeverityLevel::Warning);
  }
}
