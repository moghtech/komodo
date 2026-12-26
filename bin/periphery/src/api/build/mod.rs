use std::{
  collections::{HashMap, HashSet},
  path::PathBuf,
  time::Duration,
};

use anyhow::{Context, anyhow};
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_komodo_standard_command,
};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::entities::{
  EnvironmentVar, NoData, all_logs_success,
  build::{Build, BuildConfig},
  environment_vars_from_str, optional_string,
  to_path_compatible_name,
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::build::{
  self, CancelBuild, GetDockerfileContentsOnHost,
  GetDockerfileContentsOnHostResponse, PruneBuilders, PruneBuildx,
  WriteDockerfileContentsToHost,
};
use tokio::fs;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::{
  config::periphery_config,
  docker::docker_login,
  helpers::{format_extra_args, format_labels},
  state::build_cancel_cache,
};

mod helpers;
use helpers::*;

impl Resolve<crate::api::Args> for GetDockerfileContentsOnHost {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<GetDockerfileContentsOnHostResponse> {
    let GetDockerfileContentsOnHost {
      name,
      build_path,
      dockerfile_path,
    } = self;

    let root = periphery_config()
      .build_dir()
      .join(to_path_compatible_name(&name));
    let build_dir =
      root.join(&build_path).components().collect::<PathBuf>();

    if !build_dir.exists() {
      fs::create_dir_all(&build_dir)
        .await
        .context("Failed to initialize build directory")?;
    }

    let full_path = build_dir
      .join(&dockerfile_path)
      .components()
      .collect::<PathBuf>();

    // Only a regular file up to 1 MiB is read: Core keeps the
    // contents on the Build.
    let contents = git::read_capped_file(&full_path)
      .await
      .context("Failed to read dockerfile contents")?;

    Ok(GetDockerfileContentsOnHostResponse {
      contents,
      path: full_path.display().to_string(),
    })
  }
}

impl Resolve<crate::api::Args> for WriteDockerfileContentsToHost {
  #[instrument(
    "WriteDockerfileContentsToHost",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = &self.name,
      build_path = &self.build_path,
      dockerfile_path = &self.dockerfile_path,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let WriteDockerfileContentsToHost {
      name,
      build_path,
      dockerfile_path,
      contents,
    } = self;
    let full_path = periphery_config()
      .build_dir()
      .join(to_path_compatible_name(&name))
      .join(&build_path)
      .join(dockerfile_path)
      .components()
      .collect::<PathBuf>();
    // Ensure parent directory exists
    if let Some(parent) = full_path.parent()
      && !parent.exists()
    {
      tokio::fs::create_dir_all(parent)
        .await
        .with_context(|| format!("Failed to initialize dockerfile parent directory {parent:?}"))?;
    }
    mogh_secret_file::write_async(&full_path, contents)
      .await
      .with_context(|| {
        format!(
          "Failed to write dockerfile contents to {full_path:?}"
        )
      })?;
    Ok(Log::simple(
      "Write dockerfile to host",
      format!("dockerfile contents written to {full_path:?}"),
    ))
  }
}

impl Resolve<crate::api::Args> for build::Build {
  #[instrument(
    "Build",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      build_id = self.build.id,
      build_name = self.build.name,
      repo = self.repo.as_ref().map(|repo| &repo.name),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Vec<Log>> {
    let build::Build {
      mut build,
      repo: linked_repo,
      registry_tokens,
      mut replacers,
      commit_hash,
      additional_tags,
    } = self;

    let mut logs = Vec::new();

    // Periphery side interpolation
    let mut interpolator =
      Interpolator::new(None, &periphery_config().secrets);
    interpolator
      .interpolate_build(&mut build)?
      .push_logs(&mut logs);

    replacers.extend(interpolator.secret_replacers);

    let Build {
      name,
      config:
        BuildConfig {
          build_path,
          dockerfile_path,
          build_args,
          secret_args,
          labels,
          extra_args,
          use_buildx,
          image_registry,
          repo,
          files_on_host,
          dockerfile,
          pre_build,
          ..
        },
      ..
    } = &build;

    if !*files_on_host
      && repo.is_empty()
      && linked_repo.is_none()
      && dockerfile.is_empty()
    {
      return Err(anyhow!(
        "Build must be files on host mode, have a repo attached, or have dockerfile contents set to build"
      ));
    }

    let registry_tokens = registry_tokens
      .iter()
      .map(|(domain, account, token)| {
        ((domain.as_str(), account.as_str()), token.as_str())
      })
      .collect::<HashMap<_, _>>();

    // Maybe docker login
    let mut should_push = false;
    for (domain, account) in image_registry
      .iter()
      .map(|r| (r.domain.as_str(), r.account.as_str()))
      // This ensures uniqueness / prevents redundant logins
      .collect::<HashSet<_>>()
    {
      match docker_login(
        domain,
        account,
        registry_tokens.get(&(domain, account)).copied(),
      )
      .await
      {
        Ok(logged_in) if logged_in => should_push = true,
        Ok(_) => {}
        Err(e) => {
          logs.push(Log::error(
            "Docker Login",
            format_serror(
              &e.context("failed to login to docker registry").into(),
            ),
          ));
          return Ok(logs);
        }
      };
    }

    let build_path = if let Some(repo) = &linked_repo {
      periphery_config()
        .repo_dir()
        .join(to_path_compatible_name(&repo.name))
        .join(build_path)
    } else {
      periphery_config()
        .build_dir()
        .join(to_path_compatible_name(name))
        .join(build_path)
    }
    .components()
    .collect::<PathBuf>();

    let dockerfile_path = optional_string(dockerfile_path)
      .unwrap_or("Dockerfile".to_owned());

    // Write UI defined Dockerfile to host
    if !*files_on_host
      && repo.is_empty()
      && linked_repo.is_none()
      && !dockerfile.is_empty()
    {
      write_dockerfile(
        &build_path,
        &dockerfile_path,
        dockerfile,
        &mut logs,
      )
      .await;
      if !all_logs_success(&logs) {
        return Ok(logs);
      }
    };

    let cancel = CancellationToken::new();
    build_cancel_cache()
      .insert(build.id.clone(), cancel.clone())
      .await;
    // A cancelled build is killed at once, rather than given the
    // grace of a cancelled deploy step: its cancel is found by the
    // Build's id, which the next build of it (Core runs it as soon as
    // this one is cancelled) registers again, and this one would
    // unregister when it ends.
    let cancel_grace = Duration::ZERO;

    // Pre Build
    if !pre_build.is_none() {
      let pre_build_path = build_path.join(&pre_build.path);
      let span = info_span!("RunPreBuild");
      if let Some(log) = run_komodo_command_with_sanitization(
        "Pre Build",
        &pre_build.command,
        CommandOptions::default()
          .path(pre_build_path.as_path())
          .cancel(cancel.clone())
          .cancel_grace(cancel_grace),
        if pre_build.shell_mode {
          KomodoCommandMode::Shell
        } else {
          KomodoCommandMode::Multiline
        },
        &replacers,
      )
      .instrument(span)
      .await
      {
        let success = log.success;
        logs.push(log);
        if !success {
          build_cancel_cache().remove(&build.id).await;
          return Ok(logs);
        }
      }
    }

    // Get command parts
    // Do this in fallible block to ensure
    // cancel token removed from cache on failure.
    let command = async {
      let mut build_args = environment_vars_from_str(build_args)
      .context("Invalid build_args")?;

      // Add IMAGE_NAME to build args
      if !build_args.iter().any(|a| a.variable == "IMAGE_NAME") {
        build_args.push(EnvironmentVar {
          variable: String::from("IMAGE_NAME"),
          value: if build.config.image_name.is_empty() {
            build.name.clone()
          } else {
            build.config.image_name.clone()
          },
        });
      }
      // Maybe Add IMAGE_TAG to build args
      if !build.config.image_tag.is_empty()
        && !build_args.iter().any(|a| a.variable == "IMAGE_TAG") {
        build_args.push(EnvironmentVar {
          variable: String::from("IMAGE_TAG"),
          value: build.config.image_tag.clone(),
        });
      }
      // Add VERSION to build args
      if !build_args.iter().any(|a| a.variable == "VERSION") {
        build_args.push(EnvironmentVar {
          variable: String::from("VERSION"),
          value: build.config.version.to_string(),
        });
      }

      let build_args = parse_build_args(&build_args);

      let secret_args = environment_vars_from_str(secret_args)
        .context("Invalid secret_args")?;
      let (command_secret_args, secrets_dir) =
        parse_secret_args(&secret_args).await?;

      let labels = format_labels(
        &environment_vars_from_str(labels)
          .context("Invalid labels")?,
      );

      let extra_args = format_extra_args(extra_args);

      let buildx = if *use_buildx { " buildx" } else { "" };

      let image_tags = build
        .get_image_tags_as_arg(
          commit_hash.as_deref(),
          &additional_tags,
        )
        .context("Failed to parse image tags into command")?;

      let maybe_push = if should_push { " --push" } else { "" };

      // Construct command
      let command = format!(
        "docker{buildx} build{build_args}{command_secret_args}{extra_args}{labels}{image_tags}{maybe_push} -f {dockerfile_path} .",
      );

      anyhow::Ok((command, secrets_dir))
    }.await;

    let (command, secrets_dir) = match command {
      Ok(command) => command,
      Err(e) => {
        build_cancel_cache().remove(&build.id).await;
        return Err(e);
      }
    };

    let span = info_span!("RunDockerBuild");
    if let Some(build_log) = run_komodo_command_with_sanitization(
      "Docker Build",
      command,
      CommandOptions::default()
        .path(build_path.as_path())
        .cancel(cancel)
        .cancel_grace(cancel_grace),
      KomodoCommandMode::Shell,
      &replacers,
    )
    .instrument(span)
    .await
    {
      logs.push(build_log);
    };

    // Build secrets are only needed during the build. Dropping the
    // guard removes them, also on the returns above.
    drop(secrets_dir);

    build_cancel_cache().remove(&build.id).await;

    Ok(logs)
  }
}

//

impl Resolve<crate::api::Args> for CancelBuild {
  #[instrument(
    "CancelBuild",
    skip_all,
    fields(
      build_id = self.id,
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    build_cancel_cache()
      .get(&self.id)
      .await
      .context("No running build found")?
      .cancel();
    Ok(NoData {})
  }
}

//

impl Resolve<crate::api::Args> for PruneBuilders {
  #[instrument(
    "PruneBuilders",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let command = String::from("docker builder prune -a -f");
    Ok(
      run_komodo_standard_command(
        "Prune Builders",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for PruneBuildx {
  #[instrument(
    "PruneBuildx",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    prune_buildx(None).await
  }
}

impl Resolve<crate::api::Args> for build::PruneBuildxWithLimit {
  #[instrument(
    "PruneBuildxWithLimit",
    skip_all,
    fields(id = args.id.to_string(), core = args.core)
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    prune_buildx(Some(&self.max_used_space)).await
  }
}

async fn prune_buildx(limit: Option<&str>) -> anyhow::Result<Log> {
  Ok(
    run_komodo_standard_command(
      "Prune Buildx",
      buildx_prune_command(limit)?,
      CommandOptions::default(),
    )
    .await,
  )
}

fn buildx_prune_command(
  limit: Option<&str>,
) -> anyhow::Result<String> {
  let mut command = String::from("docker buildx prune -a -f");
  if let Some(limit) = limit {
    // Keep the size a single argument. Buildx validates its units.
    anyhow::ensure!(
      !limit.is_empty()
        && limit
          .bytes()
          .all(|b| b.is_ascii_alphanumeric() || b == b'.'),
      "Expected a Buildx space limit such as 8GB"
    );
    command.push_str(" --max-used-space=");
    command.push_str(limit);
  }
  Ok(command)
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::build::BuildConfig;
  use uuid::Uuid;

  use super::*;

  #[test]
  fn buildx_prune_limit_is_opt_in() {
    assert_eq!(
      buildx_prune_command(None).unwrap(),
      "docker buildx prune -a -f"
    );
    assert_eq!(
      buildx_prune_command(Some("8GB")).unwrap(),
      "docker buildx prune -a -f --max-used-space=8GB"
    );
    assert!(buildx_prune_command(Some("")).is_err());
    assert!(buildx_prune_command(Some("1GB --all")).is_err());
  }

  /// The tests making build secrets directories run one at a time:
  /// [a_failed_build_removes_its_secrets] scans the temp dir for the
  /// ones left, and would count another test's while it exists.
  static SECRETS_DIRS: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

  fn secrets_dirs() -> Vec<PathBuf> {
    std::fs::read_dir(std::env::temp_dir())
      .unwrap()
      .flatten()
      .map(|entry| entry.path())
      .filter(|path| {
        path.file_name().is_some_and(|name| {
          name.to_string_lossy().starts_with("komodo-build-secrets-")
        })
      })
      .collect()
  }

  /// A build which fails after its secret args were written (here
  /// its labels don't parse) leaves no secret on the builder.
  #[tokio::test]
  async fn a_failed_build_removes_its_secrets() {
    let _secrets_dirs = SECRETS_DIRS.lock().await;
    let before = secrets_dirs();
    let request = build::Build {
      build: Build {
        id: String::from("k5-18-build"),
        name: String::from("k5-18-build"),
        config: BuildConfig {
          files_on_host: true,
          secret_args: String::from("NPM_TOKEN=hunter2"),
          labels: String::from("a label without a value"),
          ..Default::default()
        },
        ..Default::default()
      },
      repo: None,
      registry_tokens: Vec::new(),
      replacers: Vec::new(),
      commit_hash: None,
      additional_tags: Vec::new(),
    };
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let e = request.resolve(&args).await.unwrap_err();
    assert!(format!("{e:#}").contains("Invalid labels"), "{e:#}");
    let left = secrets_dirs()
      .into_iter()
      .filter(|dir| !before.contains(dir))
      .collect::<Vec<_>>();
    assert!(left.is_empty(), "{left:?}");
  }

  #[tokio::test]
  async fn secrets_are_removed_with_their_guard() {
    let _secrets_dirs = SECRETS_DIRS.lock().await;
    let (args, dir) = parse_secret_args(&[EnvironmentVar {
      variable: String::from("TOKEN"),
      value: String::from("hunter2"),
    }])
    .await
    .unwrap();
    let dir = dir.unwrap();
    let path = dir.path().to_path_buf();
    assert!(args.contains("--secret id=TOKEN,src="), "{args}");
    assert_eq!(
      std::fs::read_to_string(path.join("TOKEN")).unwrap(),
      "hunter2"
    );
    drop(dir);
    assert!(!path.exists());
  }

  /// A Dockerfile over the 1 MiB cap is an error naming the file and
  /// its size, not contents sent to Core (which keeps them on the
  /// Build). One at the cap is read.
  #[tokio::test]
  async fn dockerfiles_over_the_cap_are_not_read() {
    let dir = std::env::temp_dir().join(format!(
      "komodo-capped-dockerfile-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
      dir.join("big.Dockerfile"),
      vec![b'#'; git::MAX_READ_FILE_BYTES as usize + 1],
    )
    .unwrap();
    std::fs::write(
      dir.join("Dockerfile"),
      vec![b'#'; git::MAX_READ_FILE_BYTES as usize],
    )
    .unwrap();
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let request =
      |dockerfile_path: &str| GetDockerfileContentsOnHost {
        name: String::from("komodo-capped-dockerfile"),
        // Absolute, so it replaces the build directory.
        build_path: dir.display().to_string(),
        dockerfile_path: dockerfile_path.to_string(),
      };
    let big = request("big.Dockerfile").resolve(&args).await;
    let at_cap = request("Dockerfile").resolve(&args).await;
    std::fs::remove_dir_all(&dir).unwrap();

    let e = format!("{:#}", big.unwrap_err());
    assert!(e.contains("big.Dockerfile"), "{e}");
    assert!(e.contains("is 1048577 bytes"), "{e}");
    assert_eq!(
      at_cap.unwrap().contents.len() as u64,
      git::MAX_READ_FILE_BYTES
    );
  }
}
