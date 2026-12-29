//! The refresh of a Build's cached Dockerfile: what it is now, on
//! the host or in the repo.

use std::path::PathBuf;

use anyhow::{Context as _, anyhow};
use formatting::format_serror;
use komodo_client::entities::{
  FileContents, RepoExecutionArgs,
  build::{Build, BuildInfo},
  builder::{Builder, BuilderConfig},
  repo::Repo,
};
use periphery_client::api::build::GetDockerfileContentsOnHost;

use crate::{
  config::core_config,
  helpers::{
    builder::with_builder_periphery,
    git_token,
    repo_cache::hold_repo,
    validations::{contained_path, read_capped_file},
  },
  periphery::PeripheryClient,
  resource::{self, contents},
};

/// Refreshes the Build's cached Dockerfile (RefreshBuildCache, after
/// a create / update, and the refresh loop). Writes only the info
/// fields it computes, and only when they changed.
pub async fn refresh_build_cache(
  mut build: Build,
) -> anyhow::Result<()> {
  // The stored contents are encrypted (resource::contents): opened
  // to compare with the fresh ones, as a sealed value never compares
  // equal, and sealed again before the changed ones are written.
  contents::open_info::<Build>(&build.id, &mut build.info);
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
    let Some(res) = get_git_remote(&build, repo.into()).await? else {
      // Nothing to do here
      return Ok(());
    };
    res
  } else if !build.config.repo.is_empty() {
    let Some(res) = get_git_remote(&build, (&build).into()).await?
    else {
      // Nothing to do here
      return Ok(());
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
  let changed = resource::changed_info_fields(
    &previous_info,
    &info,
    &[
      "remote_path",
      "remote_contents",
      "remote_error",
      "latest_hash",
      "latest_message",
    ],
  )?;
  if changed.is_empty() {
    return Ok(());
  }
  let mut info = info;
  contents::seal_info::<Build>(&build.id, &mut info)?;
  resource::update_info_fields::<Build>(&build.id, &info, &changed)
    .await
    .context("failed to update build info on db")?;

  Ok(())
}

/// Runs `request` on the Periphery of a Files on Host Build's
/// builder, which is given back after the request, whether it
/// succeeded or not ([with_builder_periphery]). An error is a failure
/// to reach the builder; the request's own result is the `Ok` value.
pub async fn with_on_host_periphery<T>(
  build: &Build,
  request: impl AsyncFnOnce(&PeripheryClient) -> T,
) -> anyhow::Result<T> {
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

  with_builder_periphery(build.name.clone(), builder, request).await
}

/// The successful case will be included as Some(remote_contents).
/// The error case will be included as Some(remote_error)
async fn get_on_host_dockerfile(
  build: &Build,
) -> anyhow::Result<FileContents> {
  let request = GetDockerfileContentsOnHost {
    name: build.name.clone(),
    build_path: build.config.build_path.clone(),
    dockerfile_path: build.config.dockerfile_path.clone(),
  };
  with_on_host_periphery(build, async move |periphery| {
    periphery.request(request).await
  })
  .await?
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
  let _in_use = hold_repo(&repo_path).await;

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
    // Only a regular file up to 1 MiB is read.
    read_capped_file(&full_path)
      .await
      .context("Failed to read dockerfile contents")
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
