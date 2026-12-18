use std::path::PathBuf;

use anyhow::Context;
use database::mungos::{by_id::update_one_by_id, mongodb::bson::doc};
use formatting::format_serror;
use komodo_client::{
  api::{read::ExportAllResourcesToToml, write::*},
  entities::{
    self, Operation, RepoExecutionArgs, all_logs_success,
    permission::PermissionLevel,
    repo::Repo,
    sync::ResourceSync,
    to_path_compatible_name,
    update::{Log, Update, file_contents_stage},
    user::sync_user,
  },
};
use mogh_error::{AddStatusCode as _, StatusCode};
use mogh_resolver::Resolve;
use tracing::Instrument;

use crate::{
  config::core_config,
  helpers::{
    source_file::SourceFileCommit,
    status::{bad_request, conflict},
    update::{add_update, make_update, update_update},
    validations::contained_write_path,
  },
  permission::get_check_permissions,
  resource,
  resource::toml_export::{
    ExportSecrets, export_all_resources, redact_resources_toml,
    serialize_resources_toml,
  },
  state::db_client,
  sync::{
    mask::{open_or_mask_sync_for_user, sync_contents_mask},
    remote::RemoteResources,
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
    WriteArgs { user, .. }: &WriteArgs,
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
    WriteArgs { user, .. }: &WriteArgs,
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
    WriteArgs { user, .. }: &WriteArgs,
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
    WriteArgs { user, .. }: &WriteArgs,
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
    WriteArgs { user, .. }: &WriteArgs,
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
        bad_request(
          "This method is only for 'files on host' or 'repo' based syncs.",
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
    update.push_simple_log(file_contents_stage::SYNC_FILE, masked);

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

  if let Err(e) = (RefreshResourceSyncPending { sync: sync.id })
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

  let source: RepoExecutionArgs = if let Some(repo) = &repo {
    repo.into()
  } else {
    (&sync).into()
  };
  let file_path = PathBuf::from(resource_path).join(file_path);
  let write = SourceFileCommit::prepare(source, file_path).await?;

  let written = write
    .commit(
      &format!("{}: Commit Resource File", args.user.username),
      &contents,
      &mut update.logs,
    )
    .await;

  if written
    && let Err(e) = (RefreshResourceSyncPending { sync: sync.id })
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

/// Where CommitSync writes the resources of a Sync with this
/// `config` (`linked_repo`: it has a linked Repo, outside files on
/// host mode): its first resource path for a files on host or git
/// Sync, `None` for one defined in the UI (the contents are stored on
/// the Sync). Refused, before any Update is made: a Sync not in
/// managed mode (`409`), unless it is a fresh UI Sync which takes its
/// first commit, and a files on host / git Sync without a `.toml`
/// resource path (`400`).
fn commit_resource_path(
  config: &entities::sync::ResourceSyncConfig,
  linked_repo: bool,
) -> anyhow::Result<Option<PathBuf>> {
  let file_based =
    config.files_on_host || !config.repo.is_empty() || linked_repo;
  let fresh_sync = !file_based && config.file_contents_empty();
  if !config.managed && !fresh_sync {
    return Err(conflict(
      "Cannot commit to sync. Enable 'managed' mode.",
    ));
  }
  if !file_based {
    return Ok(None);
  }
  let resource_path =
    config.resource_path.first().map(PathBuf::from).ok_or_else(
      || bad_request("Sync does not have resource path configured."),
    )?;
  if resource_path.extension().is_none_or(|ext| ext != "toml") {
    return Err(bad_request(
      "Resource path missing '.toml' extension",
    ));
  }
  Ok(Some(resource_path))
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
    let WriteArgs { user, .. } = args;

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

    // Get this here so it can fail before update created.
    let resource_path =
      commit_resource_path(&sync.config, repo.is_some())?;
    // A git Sync's write is prepared here too, so a resource path
    // outside the checkout is refused (400) like the other file
    // writes, before the Update.
    let git_source: Option<RepoExecutionArgs> =
      if sync.config.files_on_host {
        None
      } else if let Some(repo) = &repo {
        Some(repo.into())
      } else if !sync.config.repo.is_empty() {
        Some((&sync).into())
      } else {
        None
      };
    let git_write = match (git_source, &resource_path) {
      (Some(source), Some(resource_path)) => Some(
        SourceFileCommit::prepare(source, resource_path.clone())
          .await?,
      ),
      _ => None,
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
        encrypt_secret_variables: sync.config.encrypt_secret_variables,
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
    } else if let Some(git_write) = git_write {
      // The pull failed: nothing written, nothing to refresh.
      if !git_write
        .commit("Commit Sync", &toml, &mut update.logs)
        .await
      {
        update.finalize();
        update_update(update.clone()).await?;
        return Ok(update);
      }

      // ===========
      // UI DEFINED
    } else if let Err(e) = async {
      // Stored encrypted (resource::contents).
      let sealed = crate::encryption::seal(
        &toml,
        crate::encryption::RESOURCE_SYNC_FILE_CONTENTS,
        &sync.id,
      )?;
      update_one_by_id(
        &db_client().resource_syncs,
        &sync.id,
        doc! { "$set": { "config.file_contents": sealed } },
        None,
      )
      .await
      .context("failed to update file_contents on db")
    }
    .await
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

impl Resolve<WriteArgs> for RefreshResourceSyncPending {
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<ResourceSync> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // sync should be able to do this.
    let sync = get_check_permissions::<entities::sync::ResourceSync>(
      &self.sync,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;
    let mut sync = resource::refresh_sync_pending(sync).await?;
    // Stored as computed, masked for users without Write.
    open_or_mask_sync_for_user(&mut sync, user).await?;
    Ok(sync)
  }
}

#[cfg(test)]
mod tests {
  use entities::sync::ResourceSyncConfig;

  use crate::helpers::status::marked_status;

  use super::*;

  fn status(e: anyhow::Error) -> StatusCode {
    marked_status(e.into()).status
  }

  /// K2-4: CommitSync's refusals are the caller's (a Sync not in
  /// managed mode `409`, a missing or non `.toml` resource path
  /// `400`), never a `500`; a fresh UI Sync takes its first commit
  /// without managed mode.
  #[test]
  fn commits_need_a_managed_sync_with_a_toml_path() {
    let ui = ResourceSyncConfig {
      file_contents: String::from("[[stack]]\nname = \"web\""),
      ..Default::default()
    };
    let e = commit_resource_path(&ui, false).unwrap_err();
    assert_eq!(status(e), StatusCode::CONFLICT);
    let fresh = ResourceSyncConfig {
      file_contents: String::from("# nothing yet\n"),
      ..Default::default()
    };
    assert_eq!(commit_resource_path(&fresh, false).unwrap(), None);
    let managed_ui = ResourceSyncConfig {
      managed: true,
      ..ui
    };
    assert_eq!(
      commit_resource_path(&managed_ui, false).unwrap(),
      None
    );

    let git = |resource_path: &[&str]| ResourceSyncConfig {
      managed: true,
      repo: String::from("org/infra"),
      resource_path: resource_path
        .iter()
        .map(|path| path.to_string())
        .collect(),
      ..Default::default()
    };
    for missing in [git(&[]), git(&["resources"]), git(&["a.yaml"])] {
      let e = commit_resource_path(&missing, false).unwrap_err();
      assert_eq!(status(e), StatusCode::BAD_REQUEST);
    }
    assert_eq!(
      commit_resource_path(
        &git(&["infra/sync.toml", "b.toml"]),
        false
      )
      .unwrap(),
      Some(PathBuf::from("infra/sync.toml"))
    );
    // A linked Repo makes it a git Sync, also without `repo`.
    let linked = ResourceSyncConfig {
      managed: true,
      ..Default::default()
    };
    let e = commit_resource_path(&linked, true).unwrap_err();
    assert_eq!(status(e), StatusCode::BAD_REQUEST);
    // Not managed: refused whatever the path.
    let unmanaged = ResourceSyncConfig {
      managed: false,
      ..git(&["infra/sync.toml"])
    };
    let e = commit_resource_path(&unmanaged, false).unwrap_err();
    assert_eq!(status(e), StatusCode::CONFLICT);
  }
}
