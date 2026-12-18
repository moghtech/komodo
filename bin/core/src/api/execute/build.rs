use std::{
  collections::{HashMap, HashSet},
  time::Duration,
};

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::update_one_by_id,
  find::find_collect,
  mongodb::bson::{doc, to_bson},
};
use formatting::format_serror;
use futures_util::future::join_all;
use interpolate::Interpolator;
use komodo_client::{
  api::{
    execute::{
      BatchExecutionResponse, BatchRunBuild, CancelBuild, Deploy,
      Execution, RunBuild,
    },
    write::RefreshBuildCache,
  },
  entities::{
    Operation, ResourceTarget,
    alert::AlertData,
    all_logs_success,
    build::{Build, BuildConfig, BuildInfo},
    builder::Builder,
    deployment::DeploymentState,
    komodo_timestamp, optional_string,
    permission::PermissionLevel,
    repo::Repo,
    update::{Log, Update},
    user::auto_redeploy_user,
  },
};
use mogh_resolver::Resolve;
use periphery_client::api;

use crate::{
  api::write::WriteArgs,
  helpers::{
    builder::{
      BuilderRun, cleanup_builder_instance,
      connect_builder_periphery, end_builder_run,
    },
    cancel::validate_cancel_run,
    channel::build_cancel_channel,
    git_token_for,
    query::get_deployment_state,
    registry_token,
    update::update_update,
  },
  periphery::LiveLogs,
  permission::get_check_permissions,
  resource,
  state::{action_states, db_client},
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::{ExecuteArgs, ExecuteRequest};

impl super::BatchExecute for BatchRunBuild {
  type Resource = Build;
  type Single = RunBuild;
  const REQUEST: fn(RunBuild) -> ExecuteRequest =
    ExecuteRequest::RunBuild;
  const EXECUTION: fn(RunBuild) -> Execution = Execution::RunBuild;
  fn single(&self, build: String) -> RunBuild {
    RunBuild { build }
  }
}

impl Resolve<ExecuteArgs> for BatchRunBuild {
  #[instrument(
    "BatchRunBuild",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      pattern = self.pattern,
      tags = self.tags.join(","),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs { user, task_id, .. }: &ExecuteArgs,
  ) -> mogh_error::Result<BatchExecutionResponse> {
    Ok(
      super::batch_execute(&self, &self.pattern, &self.tags, user)
        .await?,
    )
  }
}

impl Resolve<ExecuteArgs> for RunBuild {
  #[instrument(
    "RunBuild",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      build = self.build,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let mut build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    let mut repo = if !build.config.files_on_host
      && !build.config.linked_repo.is_empty()
    {
      crate::resource::get::<Repo>(&build.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    // Secret args, a dockerfile or a linked Repo environment which
    // failed to decrypt are refused rather than built with.
    resource::contents::ensure_opened::<Build>(&mut build.config)?;
    if let Some(repo) = repo.as_mut() {
      resource::contents::ensure_opened::<Repo>(&mut repo.config)?;
    }

    let VariablesAndSecrets {
      mut variables,
      secrets,
    } = get_variables_and_secrets().await?;

    // Add the $VERSION to variables. Use with [[$VERSION]]
    variables.insert(
      String::from("$VERSION"),
      build.config.version.to_string(),
    );

    if build.config.builder_id.is_empty() {
      return Err(anyhow!("Must attach builder to RunBuild").into());
    }

    // Recorded as the built dockerfile once the build succeeded, as
    // written (before the interpolation below).
    let ui_dockerfile =
      ui_defined_dockerfile(&build.config).map(str::to_string);

    // Subscribed before the build is marked building (see
    // [BuilderRun::subscribe]).
    let mut run = BuilderRun::subscribe(build_cancel_channel());

    // get the action state for the build (or insert default).
    let action_state =
      action_states().build.get_or_insert_default(&build.id).await;

    // This will set action state back to default when dropped.
    // Will also check to ensure build not already busy before updating.
    let action_guard =
      action_state.update(|state| state.building = true)?;

    if build.config.auto_increment_version {
      build.config.version.increment();
    }

    let mut update = update.clone();

    update.version = build.config.version;
    update_update(update.clone()).await?;

    let git_token = git_token_for(
      &build.config.git_provider,
      &build.config.git_account,
      &mut build.config.git_https,
      repo.as_mut(),
    )
    .await?;

    let registry_tokens =
      validate_account_extract_registry_tokens(&build).await?;

    // INTERPOLATE VARIABLES
    // Done before connecting the builder, so no fallible step
    // sits between builder connection and builder cleanup.
    let secret_replacers = if !build.config.skip_secret_interp {
      let mut interpolator =
        Interpolator::new(Some(&variables), &secrets);

      interpolator.interpolate_build(&mut build)?;

      if let Some(repo) = repo.as_mut() {
        interpolator.interpolate_repo(repo)?;
      }

      interpolator.push_logs(&mut update.logs);

      interpolator.secret_replacers
    } else {
      Default::default()
    };

    let builder =
      resource::get::<Builder>(&build.config.builder_id).await?;

    run.listen(build.id.clone(), |cancel| {
      cancel.push_simple_log(
        "Cancel acknowledged",
        "The build cancellation has been queued, it may still take some time.",
      );
      true
    });

    let target = ResourceTarget::Build(build.id.clone());
    let failure_alert = AlertData::BuildFailed {
      id: build.id.clone(),
      name: build.name.clone(),
      version: build.config.version,
    };

    // GET BUILDER PERIPHERY
    let (periphery, cleanup_data) = match connect_builder_periphery(
      build.name.clone(),
      Some(build.config.version),
      builder,
      Some(&mut update),
    )
    .await
    {
      Ok(builder) => builder,
      Err(e) => {
        warn!(
          "Failed to get Builder for Build {} | {e:#}",
          build.name
        );
        update.logs.push(Log::error(
          "Get Builder",
          format_serror(&e.context("Failed to get Builder").into()),
        ));
        drop(action_guard);
        return Ok(
          end_builder_run(update, &target, false, failure_alert)
            .await?,
        );
      }
    };

    let commit_message = if !build.config.files_on_host
      && (!build.config.repo.is_empty()
        || !build.config.linked_repo.is_empty())
    {
      // PULL OR CLONE REPO
      let Some(res) = run
        .race(periphery.request(api::git::PullOrCloneRepo {
          args:
            repo.as_ref().map(Into::into).unwrap_or((&build).into()),
          git_token,
          environment: Default::default(),
          env_file_path: Default::default(),
          on_clone: None,
          on_pull: None,
          skip_secret_interp: Default::default(),
          replacers: Default::default(),
        }))
        .await
      else {
        debug!(
          "Build cancelled during repo clone, cleaning up builder"
        );
        update.push_error_log(
          "Build cancelled",
          String::from("Build cancelled during repo clone"),
        );
        cleanup_builder_instance(
          periphery,
          cleanup_data,
          &mut update,
        )
        .await;
        drop(action_guard);
        return Ok(
          end_builder_run(update, &target, true, failure_alert)
            .await?,
        );
      };

      let commit_message = match res {
        Ok(res) => {
          debug!("Finished repo clone");
          update.logs.extend(res.res.logs);
          update.commit_hash =
            res.res.commit_hash.unwrap_or_default().to_string();
          res.res.commit_message.unwrap_or_default()
        }
        Err(e) => {
          warn!("Failed build at clone repo | {e:#}");
          update.push_error_log(
            "Clone Repo",
            format_serror(&e.context("Failed to clone repo").into()),
          );
          Default::default()
        }
      };

      // Only reports progress. Failing to write it must not skip
      // the builder cleanup below (eg. leave an AWS builder running).
      if let Err(e) = update_update(update.clone()).await {
        warn!("Failed to update the Update after repo clone | {e:#}");
      }

      Some(commit_message)
    } else {
      None
    };

    if all_logs_success(&update.logs) {
      // RUN BUILD
      let Some(res) = run
        .race(periphery.request_with_live_logs(
          api::build::Build {
            build: build.clone(),
            repo,
            registry_tokens,
            replacers: secret_replacers.into_iter().collect(),
            // To push a commit hash tagged image
            commit_hash: optional_string(&update.commit_hash),
            // Unused for now
            additional_tags: Default::default(),
          },
          Some(LiveLogs {
            update: &update,
            mask: &|_| {},
          }),
        ))
        .await
      else {
        info!("Build cancelled during build, cleaning up builder");
        if let Err(e) = periphery
          .request(api::build::CancelBuild {
            id: build.id.clone(),
          })
          .await
          .context("Failed to cancel build execution on Server")
        {
          update
            .push_error_log("Cancel Build", format_serror(&e.into()));
        }
        update.push_error_log(
          "Build Cancelled",
          String::from(
            "User cancelled build during image build step",
          ),
        );
        cleanup_builder_instance(
          periphery,
          cleanup_data,
          &mut update,
        )
        .await;
        drop(action_guard);
        return Ok(
          end_builder_run(update, &target, true, failure_alert)
            .await?,
        );
      };

      match res.context("Failed at call to Periphery to build") {
        Ok(logs) => {
          debug!("finished build");
          update.logs.extend(logs);
        }
        Err(e) => {
          warn!("Error in build | {e:#}");
          update.push_error_log(
            "Build Error",
            format_serror(&e.context("Failed to build").into()),
          )
        }
      };
    }

    let built = all_logs_success(&update.logs);
    if built {
      let _ = update_one_by_id(
        &db_client().builds,
        &build.id,
        doc! { "$set": {
          "config.version": to_bson(&build.config.version)
            .context("failed at converting version to bson")?,
          "info.last_built_at": komodo_timestamp(),
          "info.built_hash": &update.commit_hash,
          "info.built_message": commit_message
        }},
        None,
      )
      .await;
    }

    // If building on temporary cloud server (AWS),
    // this will terminate the server.
    cleanup_builder_instance(periphery, cleanup_data, &mut update)
      .await;

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);

    // Refresh cache before the final broadcast
    if let Err(e) = (RefreshBuildCache {
      build: build.name.clone(),
    })
    .resolve(&WriteArgs {
      user: user.clone(),
      authenticated_at: None,
    })
    .await
    {
      // A failed cache refresh doesn't fail the build,
      // so it doesn't mark the log failed.
      update.logs.push(Log {
        success: true,
        ..Log::error(
          "Refresh build cache",
          format_serror(&e.error.into()),
        )
      });
    }

    // After the cache refresh, which read the repo / host dockerfile
    // the build used.
    if built
      && let Err(e) = record_built_contents(
        &build.id,
        ui_dockerfile,
        build.config.files_on_host,
        &update.commit_hash,
      )
      .await
    {
      warn!(
        "Failed to record the built dockerfile of Build {} | {e:#}",
        build.name
      );
    }

    let update =
      end_builder_run(update, &target, false, failure_alert).await?;

    if update.success {
      // don't hold response up for user
      let id = build.id;
      tokio::spawn(async move {
        handle_post_build_redeploy(&id).await;
      });
    }

    Ok(update)
  }
}

/// The UI defined dockerfile, when the Build builds it: it has no
/// files on host, repo or linked repo (as Periphery decides).
fn ui_defined_dockerfile(config: &BuildConfig) -> Option<&str> {
  (!config.files_on_host
    && config.repo.is_empty()
    && config.linked_repo.is_empty()
    && !config.dockerfile.is_empty())
  .then_some(config.dockerfile.as_str())
}

/// The dockerfile a successful build built: the UI defined one, or
/// the one on the host / in the repo, as the cache refresh after the
/// build read it (`info`, opened). A repo's only when the refresh read
/// the commit which was built (`built_hash`): a push in between would
/// otherwise record a dockerfile which wasn't built. `None` when it
/// isn't known (the refresh failed, or read another commit).
fn built_dockerfile(
  ui_dockerfile: Option<String>,
  files_on_host: bool,
  info: &BuildInfo,
  built_hash: &str,
) -> Option<String> {
  if ui_dockerfile.is_some() {
    return ui_dockerfile;
  }
  if info.remote_error.is_some() {
    return None;
  }
  let contents = info.remote_contents.as_ref()?;
  let same_commit = !built_hash.is_empty()
    && info.latest_hash.as_deref() == Some(built_hash);
  (files_on_host || same_commit).then(|| contents.clone())
}

/// Records the dockerfile a successful build built on the Build
/// (`info.built_contents`, see [built_dockerfile]), sealed like the
/// other cached contents. Cleared when it isn't known, rather than
/// left showing an earlier build's.
async fn record_built_contents(
  id: &str,
  ui_dockerfile: Option<String>,
  files_on_host: bool,
  built_hash: &str,
) -> anyhow::Result<()> {
  let built_contents = if ui_dockerfile.is_some() {
    ui_dockerfile
  } else {
    let mut build = resource::get::<Build>(id).await?;
    resource::contents::open_info::<Build>(id, &mut build.info);
    built_dockerfile(None, files_on_host, &build.info, built_hash)
  };
  let mut info = BuildInfo {
    built_contents,
    ..Default::default()
  };
  resource::contents::seal_info::<Build>(id, &mut info)?;
  resource::update_info_fields::<Build>(
    id,
    &info,
    &["built_contents"],
  )
  .await
}

pub async fn validate_cancel_build(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelBuild(req) = request {
    let build = resource::get::<Build>(&req.build).await?;
    let building = action_states()
      .build
      .get(&build.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.building))
      .unwrap_or_default();
    validate_cancel_run(
      &ResourceTarget::Build(build.id),
      building,
      &[Operation::RunBuild],
      Operation::CancelBuild,
      "Build",
    )
    .await?;
  }
  Ok(())
}

impl Resolve<ExecuteArgs> for CancelBuild {
  #[instrument(
    "CancelBuild",
    skip(user, update),
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      build = self.build,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // make sure the build is building
    if !action_states()
      .build
      .get(&build.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.building))
      .unwrap_or_default()
    {
      return Err(anyhow!("Build is not building.").into());
    }

    let mut update = update.clone();

    update.push_simple_log(
      "Cancel Triggered",
      "The build cancel has been triggered",
    );
    update_update(update.clone()).await?;

    build_cancel_channel()
      .sender
      .lock()
      .await
      .send((build.id, update.clone()))?;

    // Make sure cancel is set to complete after some time in case
    // no reciever is there to do it. Prevents update stuck in InProgress.
    let update_id = update.id.clone();
    tokio::spawn(async move {
      tokio::time::sleep(Duration::from_secs(60)).await;
      if let Err(e) = update_one_by_id(
        &db_client().updates,
        &update_id,
        doc! { "$set": { "status": "Complete" } },
        None,
      )
      .await
      {
        warn!(
          "Failed to set CancelBuild Update status Complete after timeout | {e:#}"
        )
      }
    });

    Ok(update)
  }
}

#[instrument("PostBuildRedeploy")]
async fn handle_post_build_redeploy(build_id: &str) {
  let Ok(redeploy_deployments) = find_collect(
    &db_client().deployments,
    doc! {
      "config.image.params.build_id": build_id,
      "config.redeploy_on_build": true
    },
    None,
  )
  .await
  else {
    return;
  };

  let futures =
    redeploy_deployments
      .into_iter()
      .map(|deployment| async move {
        let state =
          get_deployment_state(&deployment).await.unwrap_or_default();
        if ![
          DeploymentState::NotDeployed,
          DeploymentState::Exited,
          DeploymentState::Unknown,
        ]
        .contains(&state)
        {
          // A Deploy request: when the image pull fails it still
          // runs the image on the host, which for a Build without a
          // registry is the only copy (built there). Only the image
          // auto update requires the pull.
          let res = super::run_inline(
            Deploy {
              deployment: deployment.id.clone(),
              stop_signal: None,
              stop_time: None,
            },
            super::ExecuteRequest::Deploy,
            auto_redeploy_user(),
          )
          .await;
          Some((deployment.id.clone(), res))
        } else {
          None
        }
      });

  for res in join_all(futures).await {
    let Some((id, res)) = res else {
      continue;
    };
    match res {
      Err(e) => {
        warn!("failed post build redeploy for deployment {id}: {e:#}")
      }
      Ok(update) if !update.success => warn!(
        "post build redeploy for deployment {id} failed, see update {}",
        update.id
      ),
      Ok(_) => {}
    }
  }
}

/// This will make sure that a build with non-none image registry has an account attached,
/// and will check the core config for a token matching requirements.
/// Otherwise it is left to periphery.
#[instrument("ValidateRegistryTokens")]
async fn validate_account_extract_registry_tokens(
  Build {
    config: BuildConfig { image_registry, .. },
    ..
  }: &Build,
  // Maps (domain, account) -> token
) -> mogh_error::Result<Vec<(String, String, String)>> {
  let mut res = HashMap::with_capacity(image_registry.capacity());

  for (domain, account) in image_registry
    .iter()
    .map(|r| (r.domain.as_str(), r.account.as_str()))
    // This ensures uniqueness / prevents redundant logins
    .collect::<HashSet<_>>()
  {
    if domain.is_empty() {
      continue;
    }
    if account.is_empty() {
      return Err(
        anyhow!(
          "Must attach account to use registry provider {domain}"
        )
        .into(),
      );
    }
    let Some(registry_token) = registry_token(domain, account).await.with_context(
      || format!("Failed to get registry token in call to db. Stopping run. | {domain} | {account}"),
    )? else {
      continue;
    };

    res.insert(
      (domain.to_string(), account.to_string()),
      registry_token,
    );
  }

  Ok(
    res
      .into_iter()
      .map(|((domain, account), token)| (domain, account, token))
      .collect(),
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  /// K3-3 / D-K8: the dockerfile a successful build records, from the
  /// source the build used.
  #[test]
  fn built_dockerfile_comes_from_the_source_built() {
    // UI defined: the dockerfile as written (before interpolation).
    let ui = BuildConfig {
      dockerfile: String::from("FROM alpine\nARG V=[[VERSION]]\n"),
      ..Default::default()
    };
    assert_eq!(
      ui_defined_dockerfile(&ui),
      Some(ui.dockerfile.as_str())
    );
    // A repo, linked repo or files on host build uses its file, even
    // with a UI dockerfile left in the config.
    for config in [
      BuildConfig {
        repo: String::from("org/repo"),
        ..ui.clone()
      },
      BuildConfig {
        linked_repo: String::from("repo-id"),
        ..ui.clone()
      },
      BuildConfig {
        files_on_host: true,
        ..ui.clone()
      },
      BuildConfig::default(),
    ] {
      assert_eq!(ui_defined_dockerfile(&config), None);
    }

    let refreshed = |hash: Option<&str>| BuildInfo {
      remote_contents: Some(String::from("FROM debian\n")),
      latest_hash: hash.map(str::to_string),
      ..Default::default()
    };
    let built =
      |ui: Option<&str>, on_host, info: &BuildInfo, hash| {
        built_dockerfile(ui.map(str::to_string), on_host, info, hash)
      };
    // The UI dockerfile wins over any cached file.
    assert_eq!(
      built(Some("FROM alpine\n"), false, &refreshed(None), "")
        .as_deref(),
      Some("FROM alpine\n")
    );
    // Files on host: the file the refresh read after the build.
    assert_eq!(
      built(None, true, &refreshed(None), "").as_deref(),
      Some("FROM debian\n")
    );
    // A repo: only when the refresh read the commit built.
    assert_eq!(
      built(None, false, &refreshed(Some("abc1234")), "abc1234")
        .as_deref(),
      Some("FROM debian\n")
    );
    assert_eq!(
      built(None, false, &refreshed(Some("def5678")), "abc1234"),
      None
    );
    assert_eq!(built(None, false, &refreshed(None), ""), None);
    // The refresh failed: not known.
    let failed = BuildInfo {
      remote_error: Some(String::from("Failed to read dockerfile")),
      ..refreshed(Some("abc1234"))
    };
    assert_eq!(built(None, false, &failed, "abc1234"), None);
    assert_eq!(built(None, true, &BuildInfo::default(), ""), None);
  }

  /// The recorded dockerfile is sealed like the other cached
  /// contents, under the built contents field of the Build.
  #[test]
  fn built_dockerfile_is_sealed() {
    crate::encryption::init_test_keys();
    let id = "65f0c0ffee65f0c0ffee65fb";
    let mut info = BuildInfo {
      built_contents: Some(String::from("FROM alpine\n")),
      ..Default::default()
    };
    resource::contents::seal_info::<Build>(id, &mut info).unwrap();
    let stored = info.built_contents.clone().unwrap();
    assert!(database::encryption::is_sealed(&stored));
    assert_eq!(
      crate::encryption::open(
        &stored,
        crate::encryption::BUILD_BUILT_CONTENTS,
        id
      )
      .unwrap()
      .as_str(),
      "FROM alpine\n"
    );
    let update =
      resource::partial_info_update(&info, &["built_contents"])
        .unwrap();
    assert_eq!(
      update,
      doc! { "$set": { "info.built_contents": stored } }
    );
  }
}
