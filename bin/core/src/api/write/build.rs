use std::path::PathBuf;

use anyhow::{Context, anyhow};
use formatting::format_serror;
use komodo_client::{
  api::write::*,
  entities::{
    FileContents, NoData, Operation, RepoExecutionArgs,
    all_logs_success,
    build::{Build, BuildInfo},
    builder::{Builder, BuilderConfig},
    permission::PermissionLevel,
    repo::Repo,
    update::Update,
  },
};
use mogh_error::{AddStatusCode as _, StatusCode};
use mogh_resolver::Resolve;
use periphery_client::api::build::{
  GetDockerfileContentsOnHost, WriteDockerfileContentsToHost,
};
use tokio::fs;

use crate::helpers::builder::connect_builder_periphery;
use crate::{
  config::core_config,
  helpers::{
    git_token,
    update::{add_update, make_update},
    validations::{contained_path, contained_write_path},
  },
  periphery::PeripheryClient,
  permission::get_check_permissions,
  resource,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateBuild {
  #[instrument(
    "CreateBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.name,
      config = resource::secrets::redacted_partial_json::<Build>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    resource::create::<Build>(&self.name, self.config, None, user)
      .await
  }
}

impl Resolve<WriteArgs> for CopyBuild {
  #[instrument(
    "CopyBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.name,
      copy_build = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    let mut source = get_check_permissions::<Build>(
      &self.id,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The secrets are copied if the user can write to the source,
    // otherwise they are redacted (and cleared on create).
    resource::secrets::open_or_redact_for_user::<Build>(
      &mut source,
      user,
    )
    .await?;
    let Build { mut config, .. } = source;
    // reset version to 0.0.0
    config.version = Default::default();
    resource::create::<Build>(&self.name, config.into(), None, user)
      .await
  }
}

impl Resolve<WriteArgs> for DeleteBuild {
  #[instrument(
    "DeleteBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    Ok(resource::delete::<Build>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateBuild {
  #[instrument(
    "UpdateBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
      update = resource::secrets::redacted_partial_json::<Build>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    Ok(resource::update::<Build>(&self.id, self.config, user).await?)
  }
}

impl Resolve<WriteArgs> for RenameBuild {
  #[instrument(
    "RenameBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(resource::rename::<Build>(&self.id, &self.name, user).await?)
  }
}

impl Resolve<WriteArgs> for WriteBuildFileContents {
  #[instrument(
    "WriteBuildFileContents",
    skip_all,
    fields(
      operator = args.user.id,
      build = self.build,
    )
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let build = get_check_permissions::<Build>(
      &self.build,
      &args.user,
      PermissionLevel::Write.into(),
    )
    .await?;

    if !build.config.files_on_host
      && build.config.repo.is_empty()
      && build.config.linked_repo.is_empty()
    {
      return Err(anyhow!(
        "Build is not configured to use Files on Host or Git Repo, can't write dockerfile contents"
      ).into());
    }

    let mut update =
      make_update(&build, Operation::WriteDockerfile, &args.user);

    update.push_simple_log("Dockerfile to write", &self.contents);

    if build.config.files_on_host {
      match get_on_host_periphery(&build)
        .await?
        .request(WriteDockerfileContentsToHost {
          name: build.name,
          build_path: build.config.build_path,
          dockerfile_path: build.config.dockerfile_path,
          contents: self.contents,
        })
        .await
        .context("Failed to write dockerfile contents to host")
      {
        Ok(log) => {
          update.logs.push(log);
        }
        Err(e) => {
          update.push_error_log(
            "Write Dockerfile Contents",
            format_serror(&e.into()),
          );
        }
      };

      if !all_logs_success(&update.logs) {
        update.finalize();
        update.id = add_update(update.clone()).await?;

        return Ok(update);
      }

      if let Err(e) =
        (RefreshBuildCache { build: build.id }).resolve(args).await
      {
        update.push_error_log(
          "Refresh build cache",
          format_serror(&e.error.into()),
        );
      }

      update.finalize();
      update.id = add_update(update.clone()).await?;

      Ok(update)
    } else {
      write_dockerfile_contents_git(self, args, build, update).await
    }
  }
}

#[instrument("WriteDockerfileContentsGit", skip_all)]
async fn write_dockerfile_contents_git(
  req: WriteBuildFileContents,
  args: &WriteArgs,
  build: Build,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let WriteBuildFileContents { build: _, contents } = req;

  let mut repo_args: RepoExecutionArgs = if !build
    .config
    .files_on_host
    && !build.config.linked_repo.is_empty()
  {
    (&crate::resource::get_stored::<Repo>(&build.config.linked_repo)
      .await?)
      .into()
  } else {
    (&build).into()
  };
  let root = repo_args.unique_path(&core_config().repo_directory)?;
  repo_args.destination = Some(root.display().to_string());

  let build_path = build
    .config
    .build_path
    .parse::<PathBuf>()
    .context("Invalid build path")?;
  let dockerfile_path = build
    .config
    .dockerfile_path
    .parse::<PathBuf>()
    .context("Invalid dockerfile path")?;
  let file_path = build_path.join(&dockerfile_path);

  // Fail before touching the repo. The write
  // checks it again after the pull below.
  contained_write_path(&root, &file_path)
    .status_code(StatusCode::BAD_REQUEST)?;

  let access_token = if let Some(account) = &repo_args.account {
    git_token(&repo_args.provider, account, |https| repo_args.https = https)
    .await
    .with_context(
      || format!("Failed to get git token in call to db. Stopping run. | {} | {account}", repo_args.provider),
    )?
  } else {
    None
  };

  // Ensure the folder is initialized as git repo.
  // This allows a new file to be committed on a branch that may not exist.
  if !root.join(".git").exists() {
    git::init_folder_as_repo(
      &root,
      &repo_args,
      access_token.as_deref(),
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
    access_token,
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
  // the local changes don't mask the remote contents
  // when the build cache is refreshed after.
  let commit_res = git::write_commit_file_or_reset(
    &format!("{}: Commit Dockerfile", args.user.username),
    &root,
    &file_path,
    &contents,
    &branch,
  )
  .await;

  update.logs.extend(commit_res.logs);

  if let Err(e) = (RefreshBuildCache { build: build.name })
    .resolve(args)
    .await
  {
    update.push_error_log(
      "Refresh build cache",
      format_serror(&e.error.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<WriteArgs> for RefreshBuildCache {
  async fn resolve(
    self,
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<NoData> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // build should be able to do this.
    let build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;
    let previous_info = build.info.clone();

    let repo = if !build.config.files_on_host
      && !build.config.linked_repo.is_empty()
    {
      crate::resource::get_stored::<Repo>(&build.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    let RemoteDockerfileContents {
      path,
      contents,
      error,
      hash,
      message,
    } = if build.config.files_on_host {
      // =============
      // FILES ON HOST
      // =============
      match get_on_host_dockerfile(&build).await {
        Ok(FileContents { path, contents }) => {
          RemoteDockerfileContents {
            path: Some(path),
            contents: Some(contents),
            ..Default::default()
          }
        }
        Err(e) => RemoteDockerfileContents {
          error: Some(format_serror(&e.into())),
          ..Default::default()
        },
      }
    } else if let Some(repo) = &repo {
      let Some(res) = get_git_remote(&build, repo.into()).await?
      else {
        // Nothing to do here
        return Ok(NoData {});
      };
      res
    } else if !build.config.repo.is_empty() {
      let Some(res) = get_git_remote(&build, (&build).into()).await?
      else {
        // Nothing to do here
        return Ok(NoData {});
      };
      res
    } else {
      // =============
      // UI BASED FILE
      // =============
      RemoteDockerfileContents::default()
    };

    let info = BuildInfo {
      last_built_at: build.info.last_built_at,
      built_hash: build.info.built_hash,
      built_message: build.info.built_message,
      built_contents: build.info.built_contents,
      remote_path: path,
      remote_contents: contents,
      remote_error: error,
      latest_hash: hash,
      latest_message: message,
    };

    // Only the fields computed by this refresh are written.
    // The `built_*` fields are owned by RunBuild, and a build
    // may have finished while the remote contents were fetched above.
    resource::update_changed_info_fields::<Build>(
      &build.id,
      &previous_info,
      &info,
      &[
        "remote_path",
        "remote_contents",
        "remote_error",
        "latest_hash",
        "latest_message",
      ],
    )
    .await
    .context("failed to update build info on db")?;

    Ok(NoData {})
  }
}

async fn get_on_host_periphery(
  build: &Build,
) -> anyhow::Result<PeripheryClient> {
  if build.config.builder_id.is_empty() {
    return Err(anyhow!("No builder associated with build"));
  }

  let builder =
    resource::get_stored::<Builder>(&build.config.builder_id)
      .await
      .context("Failed to get builder")?;

  if let BuilderConfig::Aws(_) = builder.config {
    return Err(anyhow!(
      "Files on host doesn't work with AWS builder"
    ));
  }

  connect_builder_periphery(build.name.clone(), None, builder, None)
    .await
    .map(|(periphery, _)| periphery)
}

/// The successful case will be included as Some(remote_contents).
/// The error case will be included as Some(remote_error)
async fn get_on_host_dockerfile(
  build: &Build,
) -> anyhow::Result<FileContents> {
  get_on_host_periphery(build)
    .await?
    .request(GetDockerfileContentsOnHost {
      name: build.name.clone(),
      build_path: build.config.build_path.clone(),
      dockerfile_path: build.config.dockerfile_path.clone(),
    })
    .await
}

async fn get_git_remote(
  build: &Build,
  mut clone_args: RepoExecutionArgs,
) -> anyhow::Result<Option<RemoteDockerfileContents>> {
  if clone_args.provider.is_empty() {
    // Nothing to do here
    return Ok(None);
  }
  let config = core_config();
  let repo_path = clone_args.unique_path(&config.repo_directory)?;
  clone_args.destination = Some(repo_path.display().to_string());

  let access_token = if let Some(username) = &clone_args.account {
    git_token(&clone_args.provider, username, |https| {
          clone_args.https = https
        })
        .await
        .with_context(
          || format!("Failed to get git token in call to db. Stopping run. | {} | {username}", clone_args.provider),
        )?
  } else {
    None
  };

  let (res, _) = git::pull_or_clone(
    clone_args,
    &config.repo_directory,
    access_token,
  )
  .await
  .context("Failed to clone Build repo")?;

  // Ensure clone / pull successful,
  // propogate error log -> 'errored' and return.
  if let Some(failure) = res.logs.iter().find(|log| !log.success) {
    return Ok(Some(RemoteDockerfileContents {
      path: Some(format!("Failed at: {}", failure.stage)),
      error: Some(failure.combined()),
      ..Default::default()
    }));
  }

  let relative_path = PathBuf::from(&build.config.build_path)
    .join(&build.config.dockerfile_path);

  let (contents, error) = match async {
    let full_path = contained_path(&repo_path, &relative_path)?;
    // Only regular files are read. 'contained_path' resolved
    // any symlink, so this is the file it points to.
    let metadata =
      fs::metadata(&full_path).await.with_context(|| {
        format!("Failed to read dockerfile contents at {full_path:?}")
      })?;
    if !metadata.is_file() {
      return Err(anyhow!("{full_path:?} is not a file"));
    }
    fs::read_to_string(&full_path).await.with_context(|| {
      format!("Failed to read dockerfile contents at {full_path:?}")
    })
  }
  .await
  {
    Ok(contents) => (Some(contents), None),
    Err(e) => (None, Some(format_serror(&e.into()))),
  };
  Ok(Some(RemoteDockerfileContents {
    path: Some(relative_path.display().to_string()),
    contents,
    error,
    hash: res.commit_hash,
    message: res.commit_message,
  }))
}

#[derive(Default)]
pub struct RemoteDockerfileContents {
  pub path: Option<String>,
  pub contents: Option<String>,
  pub error: Option<String>,
  pub hash: Option<String>,
  pub message: Option<String>,
}
