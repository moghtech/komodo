use std::{
  collections::HashMap,
  path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};
use database::mungos::{by_id::update_one_by_id, mongodb::bson::doc};
use formatting::format_serror;
use komodo_client::{
  api::{read::ExportAllResourcesToToml, write::*},
  entities::{
    self, Operation, RepoExecutionArgs, ResourceTarget,
    action::Action,
    alert::{Alert, AlertData, SeverityLevel},
    alerter::Alerter,
    all_logs_success,
    build::Build,
    builder::Builder,
    deployment::Deployment,
    komodo_timestamp,
    permission::PermissionLevel,
    procedure::Procedure,
    repo::Repo,
    server::Server,
    stack::Stack,
    swarm::Swarm,
    sync::{ResourceSync, ResourceSyncInfo},
    to_path_compatible_name,
    update::{Log, Update},
    user::sync_user,
  },
};
use mogh_error::{AddStatusCode as _, StatusCode};
use mogh_resolver::Resolve;
use tracing::Instrument;

use crate::{
  alert::send_alerts,
  api::read::toml::{
    ExportSecrets, export_all_resources, redact_resources_toml,
    serialize_resources_toml,
  },
  config::core_config,
  helpers::{
    all_resources::AllResourcesById,
    git_token,
    query::get_id_to_tags,
    redact_contents::{
      open_or_mask_sync_for_user, sync_contents_mask,
    },
    update::{add_update, make_update, update_update},
    validations::contained_write_path,
  },
  permission::get_check_permissions,
  resource,
  state::db_client,
  sync::{
    deploy::SyncDeployParams, remote::RemoteResources,
    view::push_updates_for_view,
  },
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateResourceSync {
  #[instrument(
    "CreateResourceSync",
    skip_all,
    fields(
      operator = user.id,
      sync = self.name,
      config = resource::secrets::redacted_partial_json::<ResourceSync>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    resource::create::<ResourceSync>(
      &self.name,
      self.config,
      None,
      user,
    )
    .await
  }
}

impl Resolve<WriteArgs> for CopyResourceSync {
  #[instrument(
    "CopyResourceSync",
    skip_all,
    fields(
      operator = user.id,
      sync = self.name,
      copy_sync = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    let mut source = get_check_permissions::<ResourceSync>(
      &self.id,
      user,
      PermissionLevel::Write.into(),
    )
    .await?;
    // The secrets and file contents are copied as the user can read
    // them: with Write (required above) as they are, otherwise the
    // secrets redacted (cleared on create) and the contents masked.
    open_or_mask_sync_for_user(&mut source, user).await?;
    let ResourceSync { config, .. } = source;
    resource::create::<ResourceSync>(
      &self.name,
      config.into(),
      None,
      user,
    )
    .await
  }
}

impl Resolve<WriteArgs> for DeleteResourceSync {
  #[instrument(
    "DeleteResourceSync",
    skip_all,
    fields(
      operator = user.id,
      sync = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    Ok(resource::delete::<ResourceSync>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateResourceSync {
  #[instrument(
    "UpdateResourceSync",
    skip_all,
    fields(
      operator = user.id,
      sync = self.id,
      update = resource::secrets::redacted_partial_json::<ResourceSync>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    Ok(
      resource::update::<ResourceSync>(&self.id, self.config, user)
        .await?,
    )
  }
}

impl Resolve<WriteArgs> for RenameResourceSync {
  #[instrument(
    "RenameResourceSync",
    skip_all,
    fields(
      operator = user.id,
      sync = self.id,
      new_name = self.name
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(
      resource::rename::<ResourceSync>(&self.id, &self.name, user)
        .await?,
    )
  }
}

impl Resolve<WriteArgs> for WriteSyncFileContents {
  #[instrument(
    "WriteSyncFileContents",
    skip_all,
    fields(
      operator = args.user.id,
      sync = self.sync,
      resource_path = self.resource_path,
      file_path = self.file_path,
    )
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let sync = get_check_permissions::<ResourceSync>(
      &self.sync,
      &args.user,
      PermissionLevel::Write.into(),
    )
    .await?;

    let repo = if !sync.config.files_on_host
      && !sync.config.linked_repo.is_empty()
    {
      crate::resource::get_stored::<Repo>(&sync.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    if !sync.config.files_on_host
      && sync.config.repo.is_empty()
      && sync.config.linked_repo.is_empty()
    {
      return Err(
        anyhow!(
          "This method is only for 'files on host' or 'repo' based syncs."
        )
        .into(),
      );
    }

    let mut update =
      make_update(&sync, Operation::WriteSyncContents, &args.user);

    // Anyone who can read the Sync sees the log, the
    // secrets are masked as in the Sync file contents.
    let masked = sync_contents_mask(&self.contents)
      .await
      .context("Failed to load secrets to mask the file contents")?
      .mask(&self.contents);
    update.push_simple_log("File contents", masked);

    if sync.config.files_on_host {
      write_sync_file_contents_on_host(self, args, sync, update).await
    } else {
      write_sync_file_contents_git(self, args, sync, repo, update)
        .await
    }
  }
}

#[instrument("WriteSyncFileContentsOnHost", skip_all)]
async fn write_sync_file_contents_on_host(
  req: WriteSyncFileContents,
  args: &WriteArgs,
  sync: ResourceSync,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let WriteSyncFileContents {
    sync: _,
    resource_path,
    file_path,
    contents,
  } = req;

  let root = core_config()
    .sync_directory
    .join(to_path_compatible_name(&sync.name));
  let file_path =
    file_path.parse::<PathBuf>().context("Invalid file path")?;
  let resource_path = resource_path
    .parse::<PathBuf>()
    .context("Invalid resource path")?;
  let full_path =
    contained_write_path(&root, resource_path.join(&file_path))
      .status_code(StatusCode::BAD_REQUEST)?;

  if let Err(e) = mogh_secret_file::write_async(&full_path, &contents)
    .await
    .with_context(|| {
      format!(
        "Failed to write resource file contents to {full_path:?}"
      )
    })
  {
    update.push_error_log("Write File", format_serror(&e.into()));
  } else {
    update.push_simple_log(
      "Write File",
      format!("File written to {full_path:?}"),
    );
  };

  if !all_logs_success(&update.logs) {
    update.finalize();
    update.id = add_update(update.clone()).await?;

    return Ok(update);
  }

  if let Err(e) = (RefreshResourceSyncPending { sync: sync.name })
    .resolve(args)
    .await
  {
    update.push_error_log(
      "Refresh failed",
      format_serror(&e.error.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

#[instrument("WriteSyncFileContentsGit", skip_all)]
async fn write_sync_file_contents_git(
  req: WriteSyncFileContents,
  args: &WriteArgs,
  sync: ResourceSync,
  repo: Option<Repo>,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let WriteSyncFileContents {
    sync: _,
    resource_path,
    file_path,
    contents,
  } = req;

  let mut repo_args: RepoExecutionArgs = if let Some(repo) = &repo {
    repo.into()
  } else {
    (&sync).into()
  };
  let root = repo_args.unique_path(&core_config().repo_directory)?;
  repo_args.destination = Some(root.display().to_string());

  let git_token = if let Some(account) = &repo_args.account {
    git_token(&repo_args.provider, account, |https| repo_args.https = https)
    .await
    .with_context(
      || format!("Failed to get git token in call to db. Stopping run. | {} | {account}", repo_args.provider),
    )?
  } else {
    None
  };

  let file_path =
    file_path.parse::<PathBuf>().with_context(|| {
      format!("File path is not a valid path: {file_path}")
    })?;
  let resource_path =
    resource_path.parse::<PathBuf>().with_context(|| {
      format!("Resource path is not a valid path: {resource_path}")
    })?;
  let file_path = resource_path.join(&file_path);

  // Fail before touching the repo. The write
  // checks it again after the pull below.
  contained_write_path(&root, &file_path)
    .status_code(StatusCode::BAD_REQUEST)?;

  // Ensure the folder is initialized as git repo.
  // This allows a new file to be committed on a branch that may not exist.
  if !root.join(".git").exists() {
    git::init_folder_as_repo(
      &root,
      &repo_args,
      git_token.as_deref(),
      &mut update.logs,
    )
    .await;

    if !all_logs_success(&update.logs) {
      update.finalize();
      update.id = add_update(update.clone()).await?;
      return Ok(update);
    }
  }

  // Save this for later -- repo_args moved next.
  let branch = repo_args.branch.clone();
  // Pull latest changes to repo to ensure linear commit history
  match git::pull_or_clone(
    repo_args,
    &core_config().repo_directory,
    git_token,
  )
  .await
  .context("Failed to pull latest changes before commit")
  {
    Ok((res, _)) => update.logs.extend(res.logs),
    Err(e) => {
      update.push_error_log("Pull Repo", format_serror(&e.into()));
      update.finalize();
      update.id = add_update(update.clone()).await?;
      return Ok(update);
    }
  };

  if !all_logs_success(&update.logs) {
    update.finalize();
    update.id = add_update(update.clone()).await?;
    return Ok(update);
  }

  // This resets the local repo if the write / commit / push fails, so
  // the local changes don't mask the pending remote contents
  // when the sync is refreshed after.
  let commit_res = git::write_commit_file_or_reset(
    &format!("{}: Commit Resource File", args.user.username),
    &root,
    &file_path,
    &contents,
    &branch,
  )
  .await;

  update.logs.extend(commit_res.logs);

  if let Err(e) = (RefreshResourceSyncPending { sync: sync.name })
    .resolve(args)
    .await
    .map_err(|e| e.error)
    .context(
      "Failed to refresh sync pending after writing file contents",
    )
  {
    update.push_error_log(
      "Refresh sync pending",
      format_serror(&e.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<WriteArgs> for CommitSync {
  #[instrument(
    "CommitSync",
    skip_all,
    fields(
      operator = args.user.id,
      sync = self.sync,
    )
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let WriteArgs { user } = args;

    let sync = get_check_permissions::<entities::sync::ResourceSync>(
      &self.sync,
      user,
      PermissionLevel::Write.into(),
    )
    .await?;

    let repo = if !sync.config.files_on_host
      && !sync.config.linked_repo.is_empty()
    {
      crate::resource::get_stored::<Repo>(&sync.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    let file_contents_empty = sync.config.file_contents_empty();

    let fresh_sync = !sync.config.files_on_host
      && sync.config.repo.is_empty()
      && repo.is_none()
      && file_contents_empty;

    if !sync.config.managed && !fresh_sync {
      return Err(
        anyhow!("Cannot commit to sync. Enabled 'managed' mode.")
          .into(),
      );
    }

    // Get this here so it can fail before update created.
    let resource_path = if sync.config.files_on_host
      || !sync.config.repo.is_empty()
      || repo.is_some()
    {
      let resource_path = sync
        .config
        .resource_path
        .first()
        .context("Sync does not have resource path configured.")?
        .parse::<PathBuf>()
        .context("Invalid resource path")?;

      if resource_path
        .extension()
        .context("Resource path missing '.toml' extension")?
        != "toml"
      {
        return Err(
          anyhow!("Resource path missing '.toml' extension").into(),
        );
      }
      Some(resource_path)
    } else {
      None
    };

    // Get the latest existing resources to preserve any meta values
    let RemoteResources { resources, .. } =
      crate::sync::remote::get_remote_resources(&sync, repo.as_ref())
        .await
        .context("failed to get remote resources")?;

    let mut resources = export_all_resources(
      ExportAllResourcesToToml {
        include_resources: sync.config.include_resources,
        tags: sync.config.match_tags.clone(),
        include_variables: sync.config.include_variables,
        include_user_groups: sync.config.include_user_groups,
        existing: resources
          .inspect_err(|e| warn!("Existing resource TOML is unavailable, resource meta will not be preserved | ERROR: {e:#}"))
          .ok(),
      },
      sync_user(),
      ExportSecrets::ForUser,
    )
    .await?;
    // The committed contents carry the secrets as the (admin)
    // sync user sees them, the update log has them redacted.
    let toml = serialize_resources_toml(resources.clone())
      .context("failed to serialize resources to toml")?;
    redact_resources_toml(&mut resources);
    let redacted_toml = serialize_resources_toml(resources)
      .context("failed to serialize resources to toml")?;
    // Also masks the secrets elsewhere in the export (eg. in a Stack's
    // compose file), as the committed contents are masked for users
    // without Write on the Sync.
    let redacted_toml = sync_contents_mask(&toml)
      .await
      .context("Failed to load secrets to mask the resources log")?
      .mask(&redacted_toml);

    let mut update = make_update(&sync, Operation::CommitSync, user);
    // Inserted as in progress, every following return
    // must `update_update` the finalized update.
    update.in_progress();
    update.id = add_update(update.clone()).await?;

    update.logs.push(Log::simple("Resources", redacted_toml));

    if sync.config.files_on_host {
      let Some(resource_path) = resource_path else {
        // Resource path checked above for files_on_host mode.
        unreachable!()
      };
      let root = core_config()
        .sync_directory
        .join(to_path_compatible_name(&sync.name));
      let span = info_span!("CommitSyncOnHost");
      match async {
        let file_path = contained_write_path(&root, &resource_path)?;
        mogh_secret_file::write_async(&file_path, &toml)
          .await
          .with_context(|| {
            format!("Failed to write resource file to {file_path:?}")
          })?;
        anyhow::Ok(file_path)
      }
      .instrument(span)
      .await
      {
        Ok(file_path) => update.push_simple_log(
          "Write contents",
          format!("File contents written to {file_path:?}"),
        ),
        Err(e) => {
          update.push_error_log(
            "Write resource file",
            format_serror(&e.into()),
          );
          update.finalize();
          update_update(update.clone()).await?;
          return Ok(update);
        }
      }
    } else if let Some(repo) = &repo {
      let Some(resource_path) = resource_path else {
        // Resource path checked above for repo mode.
        unreachable!()
      };
      let args: RepoExecutionArgs = repo.into();
      if let Err(e) =
        commit_git_sync(args, &resource_path, &toml, &mut update)
          .await
      {
        update.push_error_log(
          "Write resource file",
          format_serror(&e.into()),
        );
        update.finalize();
        update_update(update.clone()).await?;
        return Ok(update);
      }
    } else if !sync.config.repo.is_empty() {
      let Some(resource_path) = resource_path else {
        // Resource path checked above for repo mode.
        unreachable!()
      };
      let args: RepoExecutionArgs = (&sync).into();
      if let Err(e) =
        commit_git_sync(args, &resource_path, &toml, &mut update)
          .await
      {
        update.push_error_log(
          "Write resource file",
          format_serror(&e.into()),
        );
        update.finalize();
        update_update(update.clone()).await?;
        return Ok(update);
      }

      // ===========
      // UI DEFINED
    } else if let Err(e) = update_one_by_id(
      &db_client().resource_syncs,
      &sync.id,
      doc! { "$set": { "config.file_contents": toml } },
      None,
    )
    .await
    .context("failed to update file_contents on db")
    {
      update.push_error_log(
        "Write resource to database",
        format_serror(&e.into()),
      );
      update.finalize();
      update_update(update.clone()).await?;
      return Ok(update);
    }

    if let Err(e) = (RefreshResourceSyncPending {
      sync: sync.id.clone(),
    })
    .resolve(args)
    .await
    {
      update.push_error_log(
        "Refresh sync pending",
        format_serror(&e.error.into()),
      );
    };

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

#[instrument("CommitSyncGit", skip_all)]
async fn commit_git_sync(
  mut args: RepoExecutionArgs,
  resource_path: &Path,
  toml: &str,
  update: &mut Update,
) -> anyhow::Result<()> {
  let root = args.unique_path(&core_config().repo_directory)?;
  args.destination = Some(root.display().to_string());

  let access_token = if let Some(account) = &args.account {
    git_token(&args.provider, account, |https| args.https = https)
      .await
      .with_context(
        || format!("Failed to get git token in call to db. Stopping run. | {} | {account}", args.provider),
      )?
  } else {
    None
  };

  let (pull_res, _) = git::pull_or_clone(
    args.clone(),
    &core_config().repo_directory,
    access_token,
  )
  .await?;
  update.logs.extend(pull_res.logs);
  if !all_logs_success(&update.logs) {
    return Ok(());
  }

  // This resets the local repo if the commit / push fails,
  // so the local changes don't mask the pending remote contents
  // when the sync is refreshed after.
  let res = git::write_commit_file_or_reset(
    "Commit Sync",
    &root,
    resource_path,
    toml,
    &args.branch,
  )
  .await;
  update.logs.extend(res.logs);

  Ok(())
}

impl Resolve<WriteArgs> for RefreshResourceSyncPending {
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // sync should be able to do this.
    let mut sync =
      get_check_permissions::<entities::sync::ResourceSync>(
        &self.sync,
        user,
        PermissionLevel::Execute.into(),
      )
      .await?;
    let previous_info = sync.info.clone();

    let repo = if !sync.config.files_on_host
      && !sync.config.linked_repo.is_empty()
    {
      crate::resource::get_stored::<Repo>(&sync.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    if !sync.config.managed
      && !sync.config.files_on_host
      && sync.config.file_contents.is_empty()
      && sync.config.repo.is_empty()
      && sync.config.linked_repo.is_empty()
    {
      // Sync not configured, nothing to refresh.
      // Masked for users without Write, as below.
      open_or_mask_sync_for_user(&mut sync, user).await?;
      return Ok(sync);
    }

    let res = async {
      let RemoteResources {
        resources,
        files,
        file_errors,
        hash,
        message,
        ..
      } = crate::sync::remote::get_remote_resources(
        &sync,
        repo.as_ref(),
      )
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
      let delete = sync.config.managed || sync.config.delete;
      let all_resources = AllResourcesById::load().await?;

      let (resource_updates, deploy_updates) =
        if sync.config.include_resources {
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
            crate::sync::deploy::get_updates_for_view(
              SyncDeployParams {
                deployments: &resources.deployments,
                deployment_map: &deployments_by_name,
                stacks: &resources.stacks,
                stack_map: &stacks_by_name,
              },
            )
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
    resource::update_changed_info_fields::<ResourceSync>(
      &sync.id,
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
    )
    .await
    .context("failed to update resource sync info on db")?;

    // check to update alert
    let id = sync.id.clone();
    let name = sync.name.clone();
    tokio::task::spawn(async move {
      // Two refreshes of the sync at once (eg. the poll and a
      // webhook) could otherwise both find no alert and open one.
      let lock =
        pending_alert_locks().get_or_insert_default(&id).await;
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
          let alert = Alert {
            id: Default::default(),
            ts: komodo_timestamp(),
            resolved: false,
            level: SeverityLevel::Ok,
            target: ResourceTarget::ResourceSync(id.clone()),
            data: AlertData::ResourceSyncPendingUpdates { id, name },
            resolved_ts: None,
          };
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

    let mut sync =
      crate::resource::get::<ResourceSync>(&sync.id).await?;
    // Stored as computed, masked for users without Write.
    open_or_mask_sync_for_user(&mut sync, user).await?;
    Ok(sync)
  }
}

/// Serializes the pending updates alert check of each sync,
/// see [RefreshResourceSyncPending].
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
