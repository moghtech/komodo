use std::{collections::HashSet, time::Duration};

use anyhow::{Context, anyhow};
use database::mungos::{by_id::update_one_by_id, mongodb::bson::doc};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  api::{execute::*, write::RefreshRepoCache},
  entities::{
    Operation, ResourceTarget,
    alert::AlertData,
    all_logs_success,
    builder::{Builder, BuilderConfig},
    komodo_timestamp,
    permission::PermissionLevel,
    repo::Repo,
    server::Server,
    update::{Log, Update},
    user::User,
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
    channel::repo_cancel_channel,
    git_token_for, periphery_client,
    update::update_update,
  },
  permission::get_check_permissions,
  resource::{self, set_repo_state},
  state::{action_states, db_client},
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::{ExecuteArgs, ExecuteRequest};

impl super::BatchExecute for BatchCloneRepo {
  type Resource = Repo;
  type Single = CloneRepo;
  const REQUEST: fn(CloneRepo) -> ExecuteRequest =
    ExecuteRequest::CloneRepo;
  const EXECUTION: fn(CloneRepo) -> Execution = Execution::CloneRepo;
  fn single(&self, repo: String) -> CloneRepo {
    CloneRepo { repo }
  }
}

impl Resolve<ExecuteArgs> for BatchCloneRepo {
  #[instrument(
    "BatchCloneRepo",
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

impl Resolve<ExecuteArgs> for CloneRepo {
  #[instrument(
    "CloneRepo",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      repo = self.repo,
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
    run_repo_git(&self.repo, user, update, GitOp::Clone).await
  }
}

impl super::BatchExecute for BatchPullRepo {
  type Resource = Repo;
  type Single = PullRepo;
  const REQUEST: fn(PullRepo) -> ExecuteRequest =
    ExecuteRequest::PullRepo;
  const EXECUTION: fn(PullRepo) -> Execution = Execution::PullRepo;
  fn single(&self, repo: String) -> PullRepo {
    PullRepo { repo }
  }
}

impl Resolve<ExecuteArgs> for BatchPullRepo {
  #[instrument(
    "BatchPullRepo",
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

impl Resolve<ExecuteArgs> for PullRepo {
  #[instrument(
    "PullRepo",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      repo = self.repo,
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
    run_repo_git(&self.repo, user, update, GitOp::Pull).await
  }
}

#[derive(Clone, Copy)]
enum GitOp {
  Clone,
  Pull,
}

/// CloneRepo / PullRepo: the git operation on the Repo's Server,
/// recording the commit it leaves the Repo on, the last pulled time,
/// and the refreshed Repo cache.
async fn run_repo_git(
  repo: &str,
  user: &User,
  update: &Update,
  op: GitOp,
) -> mogh_error::Result<Update> {
  let mut repo = get_check_permissions::<Repo>(
    repo,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  // An environment which failed to decrypt is refused rather than
  // written to the repo's env file as its ciphertext.
  resource::contents::ensure_opened::<Repo>(&mut repo.config)?;

  // get the action state for the repo (or insert default).
  let action_state =
    action_states().repo.get_or_insert_default(&repo.id).await;

  // This will set action state back to default when dropped.
  // Will also check to ensure repo not already busy before updating.
  let action_guard = action_state.update(|state| match op {
    GitOp::Clone => state.cloning = true,
    GitOp::Pull => state.pulling = true,
  })?;

  let mut update = update.clone();
  update_update(update.clone()).await?;

  if repo.config.server_id.is_empty() {
    return Err(anyhow!("repo has no server attached").into());
  }

  // By the provider the Repo is cloned from, as for a Stack / Build.
  let git_token = git_token_for(
    &repo.config.git_provider,
    &repo.config.git_account,
    &mut repo.config.git_https,
    None,
  )
  .await?;

  let server =
    resource::get::<Server>(&repo.config.server_id).await?;

  let periphery = periphery_client(&server).await?;

  // interpolate variables / secrets, returning the sanitizing replacers to send to
  // periphery so it may sanitize the final command for safe logging (avoids exposing secret values)
  let replacers = interpolate(&mut repo, &mut update)
    .await?
    .into_iter()
    .collect();

  let args = (&repo).into();
  let environment = repo.config.env_vars()?;
  let res = match op {
    GitOp::Clone => {
      periphery
        .request(api::git::CloneRepo {
          args,
          git_token,
          environment,
          env_file_path: repo.config.env_file_path.clone(),
          on_clone: repo.config.on_clone.clone().into(),
          on_pull: repo.config.on_pull.clone().into(),
          skip_secret_interp: repo.config.skip_secret_interp,
          replacers,
        })
        .await
    }
    GitOp::Pull => {
      periphery
        .request(api::git::PullRepo {
          args,
          git_token,
          environment,
          env_file_path: repo.config.env_file_path.clone(),
          on_pull: repo.config.on_pull.clone().into(),
          skip_secret_interp: repo.config.skip_secret_interp,
          replacers,
        })
        .await
    }
  };

  match res {
    Ok(res) => {
      update.commit_hash = res.res.commit_hash.unwrap_or_default();
      update.logs.extend(res.res.logs);
    }
    Err(e) => {
      let (stage, failure) = match op {
        GitOp::Clone => ("Clone Repo", "Failed to clone repo"),
        GitOp::Pull => ("Pull Repo", "Failed to pull repo"),
      };
      update.push_error_log(
        stage,
        format_serror(&e.context(failure).into()),
      );
    }
  }

  update.finalize();

  if update.success {
    update_last_pulled_time(&repo.id).await;
  }

  if let Err(e) = (RefreshRepoCache {
    repo: repo.id.clone(),
  })
  .resolve(&WriteArgs {
    user: user.clone(),
    authenticated_at: None,
  })
  .await
  .map_err(|e| e.error)
  .context("Failed to refresh repo cache")
  {
    // The Update is already finalized: a failed cache refresh
    // doesn't fail the run, so it doesn't mark the log failed.
    update.logs.push(Log {
      success: true,
      ..Log::error("Refresh Repo cache", format_serror(&e.into()))
    });
  };

  // Drop action guard before updating
  // clients to requery action state
  drop(action_guard);

  // Before the final broadcast, which clients requery the state on.
  set_repo_state(&repo.id, &update, false).await;
  update_update(update.clone()).await?;
  Ok(update)
}

#[instrument("UpdateLastPulledTime")]
async fn update_last_pulled_time(repo_id: &str) {
  let res = update_one_by_id(
    &db_client().repos,
    repo_id,
    doc! { "$set": { "info.last_pulled_at": komodo_timestamp() } },
    None,
  )
  .await;
  if let Err(e) = res {
    warn!(
      "failed to update repo last_pulled_at | repo: {repo_id} | {e:#}",
    );
  }
}

impl super::BatchExecute for BatchBuildRepo {
  type Resource = Repo;
  type Single = BuildRepo;
  const REQUEST: fn(BuildRepo) -> ExecuteRequest =
    ExecuteRequest::BuildRepo;
  const EXECUTION: fn(BuildRepo) -> Execution = Execution::BuildRepo;
  fn single(&self, repo: String) -> BuildRepo {
    BuildRepo { repo }
  }
}

impl Resolve<ExecuteArgs> for BatchBuildRepo {
  #[instrument(
    "BatchBuildRepo",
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

impl Resolve<ExecuteArgs> for BuildRepo {
  #[instrument(
    "BuildRepo",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      repo = self.repo,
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
    let mut repo = get_check_permissions::<Repo>(
      &self.repo,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    if repo.config.builder_id.is_empty() {
      return Err(anyhow!("Must attach builder to BuildRepo").into());
    }

    // An environment which failed to decrypt is refused rather than
    // written to the repo's env file as its ciphertext.
    resource::contents::ensure_opened::<Repo>(&mut repo.config)?;

    // Subscribed before the repo is marked building (see
    // [BuilderRun::subscribe]).
    let mut run = BuilderRun::subscribe(repo_cancel_channel());

    // get the action state for the repo (or insert default).
    let action_state =
      action_states().repo.get_or_insert_default(&repo.id).await;

    // This will set action state back to default when dropped.
    // Will also check to ensure repo not already busy before updating.
    let action_guard =
      action_state.update(|state| state.building = true)?;

    let mut update = update.clone();
    update_update(update.clone()).await?;

    // By the provider the Repo is cloned from, as for a Stack / Build.
    let git_token = git_token_for(
      &repo.config.git_provider,
      &repo.config.git_account,
      &mut repo.config.git_https,
      None,
    )
    .await?;

    // Interpolate variables / secrets before connecting the builder,
    // so no fallible step sits between builder connection and cleanup.
    // Returns the sanitizing replacers to send to periphery so it may
    // sanitize the final command for safe logging.
    let secret_replacers =
      interpolate(&mut repo, &mut update).await?;
    let environment = repo.config.env_vars()?;

    let builder =
      resource::get::<Builder>(&repo.config.builder_id).await?;

    run.listen(
      repo.id.clone(),
      if matches!(&builder.config, BuilderConfig::Server(_)) {
        |cancel: &mut Update| {
          cancel.push_error_log(
            "Cancel acknowledged",
            "Repo Build cancellation is not possible on server builders at this time. Use an AWS builder to enable this feature.",
          );
          false
        }
      } else {
        |cancel: &mut Update| {
          cancel.push_simple_log(
            "Cancel acknowledged",
            "The repo build cancellation has been queued, it may still take some time.",
          );
          true
        }
      },
    );

    let target = ResourceTarget::Repo(repo.id.clone());
    let failure_alert = AlertData::RepoBuildFailed {
      id: repo.id.clone(),
      name: repo.name.clone(),
    };

    // GET BUILDER PERIPHERY

    let (periphery, cleanup_data) = match connect_builder_periphery(
      repo.name.clone(),
      None,
      builder,
      Some(&mut update),
    )
    .await
    {
      Ok(builder) => builder,
      Err(e) => {
        warn!("failed to get builder for repo {} | {e:#}", repo.name);
        update.logs.push(Log::error(
          "get builder",
          format_serror(&e.context("failed to get builder").into()),
        ));
        // Drop action guard before updating
        // clients to requery action state
        drop(action_guard);
        return Ok(
          end_builder_run(update, &target, false, failure_alert)
            .await?,
        );
      }
    };

    // CLONE REPO

    let Some(res) = run
      .race(periphery.request(api::git::CloneRepo {
        args: (&repo).into(),
        git_token,
        environment,
        env_file_path: repo.config.env_file_path,
        on_clone: repo.config.on_clone.into(),
        on_pull: repo.config.on_pull.into(),
        skip_secret_interp: repo.config.skip_secret_interp,
        replacers: secret_replacers.into_iter().collect(),
      }))
      .await
    else {
      debug!("build cancelled during clone, cleaning up builder");
      update.push_error_log(
        "build cancelled",
        String::from("user cancelled build during repo clone"),
      );
      cleanup_builder_instance(periphery, cleanup_data, &mut update)
        .await;
      info!("builder cleaned up");
      // Drop action guard before updating
      // clients to requery action state
      drop(action_guard);
      return Ok(
        end_builder_run(update, &target, true, failure_alert).await?,
      );
    };

    let commit_message = match res {
      Ok(res) => {
        debug!("finished repo clone");
        update.logs.extend(res.res.logs);
        update.commit_hash = res.res.commit_hash.unwrap_or_default();

        res.res.commit_message.unwrap_or_default()
      }
      Err(e) => {
        update.push_error_log(
          "Clone Repo",
          format_serror(&e.context("Failed to clone repo").into()),
        );
        Default::default()
      }
    };

    if all_logs_success(&update.logs) {
      let _ = update_one_by_id(
        &db_client().repos,
        &repo.id,
        doc! { "$set": {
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

    Ok(end_builder_run(update, &target, false, failure_alert).await?)
  }
}

pub async fn validate_cancel_repo_build(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelRepoBuild(req) = request {
    let repo = resource::get::<Repo>(&req.repo).await?;
    let building = action_states()
      .repo
      .get(&repo.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.building))
      .unwrap_or_default();
    validate_cancel_run(
      &ResourceTarget::Repo(repo.id),
      building,
      &[Operation::BuildRepo],
      Operation::CancelRepoBuild,
      "Repo build",
    )
    .await?;
  }
  Ok(())
}

impl Resolve<ExecuteArgs> for CancelRepoBuild {
  #[instrument(
    "CancelRepoBuild",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      repo = self.repo,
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
    let repo = get_check_permissions::<Repo>(
      &self.repo,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // make sure the build is building
    if !action_states()
      .repo
      .get(&repo.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.building))
      .unwrap_or_default()
    {
      return Err(anyhow!("Repo is not building.").into());
    }

    let mut update = update.clone();

    update.push_simple_log(
      "cancel triggered",
      "the repo build cancel has been triggered",
    );
    update_update(update.clone()).await?;

    repo_cancel_channel()
      .sender
      .lock()
      .await
      .send((repo.id, update.clone()))?;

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
          "failed to set CancelRepoBuild Update status Complete after timeout | {e:#}"
        )
      }
    });

    Ok(update)
  }
}

#[instrument(
  "Interpolate",
  skip_all,
  fields(
    skip_secret_interp = repo.config.skip_secret_interp
  )
)]
async fn interpolate(
  repo: &mut Repo,
  update: &mut Update,
) -> anyhow::Result<HashSet<(String, String)>> {
  if !repo.config.skip_secret_interp {
    let VariablesAndSecrets { variables, secrets } =
      get_variables_and_secrets().await?;

    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);

    interpolator
      .interpolate_repo(repo)?
      .push_logs(&mut update.logs);

    Ok(interpolator.secret_replacers)
  } else {
    Ok(Default::default())
  }
}
