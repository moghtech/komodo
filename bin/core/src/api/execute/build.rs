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
      RunBuild,
    },
    write::RefreshBuildCache,
  },
  entities::{
    Operation, ResourceTarget,
    alert::AlertData,
    all_logs_success,
    build::{Build, BuildConfig},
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
      validate_cancel_run,
    },
    channel::build_cancel_channel,
    git_token_for,
    query::get_deployment_state,
    registry_token,
    update::update_update,
  },
  permission::get_check_permissions,
  resource,
  state::{action_states, db_client},
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::{ExecuteArgs, ExecuteRequest};

impl super::BatchExecute for BatchRunBuild {
  type Resource = Build;
  fn single_request(&self, build: String) -> ExecuteRequest {
    ExecuteRequest::RunBuild(RunBuild { build })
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
        .race(periphery.request(api::build::Build {
          build: build.clone(),
          repo,
          registry_tokens,
          replacers: secret_replacers.into_iter().collect(),
          // To push a commit hash tagged image
          commit_hash: optional_string(&update.commit_hash),
          // Unused for now
          additional_tags: Default::default(),
        }))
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

    if all_logs_success(&update.logs) {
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

pub async fn validate_cancel_build(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelBuild(req) = request {
    let build = resource::get::<Build>(&req.build).await?;
    validate_cancel_run(
      &ResourceTarget::Build(build.id),
      Operation::RunBuild,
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
