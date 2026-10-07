use std::{str::FromStr, sync::OnceLock, time::Duration};

use anyhow::{Context, anyhow};
use database::encryption::FieldId;
use komodo_client::{
  api::{
    execute::*,
    write::{RefreshResourceSyncPending, RefreshStackCache},
  },
  entities::{
    action::Action, build::Build, procedure::Procedure, repo::Repo,
    stack::Stack, sync::ResourceSync, update::Update,
    user::git_webhook_user,
  },
};
use mogh_resolver::Resolve;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{
  api::{
    execute::{ExecuteArgs, ExecuteRequest},
    write::WriteArgs,
  },
  encryption::{
    ACTION_WEBHOOK_SECRET, BUILD_WEBHOOK_SECRET,
    PROCEDURE_WEBHOOK_SECRET, REPO_WEBHOOK_SECRET,
    RESOURCE_SYNC_WEBHOOK_SECRET, STACK_WEBHOOK_SECRET,
  },
  helpers::update::{
    finalize_update_with_error, init_execution_update,
  },
  resource,
  state::action_states,
};

use super::{ANY_BRANCH, ListenerLockCache};

// =======
//  BUILD
// =======

impl super::CustomSecret for Build {
  const WEBHOOK_SECRET: FieldId = BUILD_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

pub async fn handle_build_webhook<B: super::ExtractBranch>(
  build: Build,
  body: String,
) -> anyhow::Result<()> {
  if !build.config.webhook_enabled {
    return Ok(());
  }

  // Use the correct target branch when using linked repo.
  let branch = if build.config.linked_repo.is_empty() {
    build.config.branch
  } else {
    resource::get::<Repo>(&build.config.linked_repo)
      .await
      .context("Failed to find 'linked_repo'")?
      .config
      .branch
  };

  if !B::branch_matches(&body, &branch)? {
    return Ok(());
  }

  // Cancel if currently building
  if action_states()
    .build
    .get(&build.id)
    .await
    .and_then(|states| {
      states.get().ok().map(|states| states.building)
    })
    .unwrap_or_default()
  {
    let user = git_webhook_user().to_owned();
    let cancel = ExecuteRequest::CancelBuild(CancelBuild {
      build: build.id.clone(),
    });
    let update = init_execution_update(&cancel, &user).await?;
    let update_id = update.id.clone();
    let ExecuteRequest::CancelBuild(cancel) = cancel else {
      unreachable!()
    };

    let res = cancel
      .resolve(&ExecuteArgs {
        user,
        update,
        task_id: Uuid::new_v4(),
      })
      .await;
    // A failed cancel doesn't stop the new build,
    // the poll below gives up if the old one keeps running.
    finish_execution(res, &update_id).await.ok();

    poll_build_until_cancelled(&build.id).await?;
  }

  let user = git_webhook_user().to_owned();
  let run = ExecuteRequest::RunBuild(RunBuild { build: build.id });
  let update = init_execution_update(&run, &user).await?;
  let update_id = update.id.clone();
  let ExecuteRequest::RunBuild(run) = run else {
    unreachable!()
  };

  let res = run
    .resolve(&ExecuteArgs {
      user,
      update,
      task_id: Uuid::new_v4(),
    })
    .await;
  finish_execution(res, &update_id).await
}

/// Ends a webhook triggered execution, which runs to completion so
/// the resource's listener lock queues the next webhook. An execution
/// which returns Err has its Update (created by the caller) finalized
/// with the error, as the `/execute` handler does, rather than left
/// In Progress. The error is returned for the webhook log.
async fn finish_execution(
  res: mogh_error::Result<Update>,
  update_id: &str,
) -> anyhow::Result<()> {
  let Err(e) = res else {
    return Ok(());
  };
  // Empty when the execution inserts its own Update
  // (DeployStackIfChanged).
  if !update_id.is_empty()
    && let Err(finalize) =
      finalize_update_with_error(update_id, &e.error).await
  {
    warn!(
      "Failed to finalize webhook execution Update {update_id} | {finalize:#}"
    );
  }
  Err(e.error)
}

async fn poll_build_until_cancelled(
  build_id: &String,
) -> anyhow::Result<()> {
  let action_states = action_states();
  // Poll to ensure cancelled
  for _ in 0..10 {
    if !action_states
      .build
      .get(build_id)
      .await
      .and_then(|states| {
        states.get().ok().map(|states| states.building)
      })
      .unwrap_or_default()
    {
      return Ok(());
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
  }
  Err(anyhow!("Build still running after cancel"))
}

// ======
//  REPO
// ======

impl super::CustomSecret for Repo {
  const WEBHOOK_SECRET: FieldId = REPO_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

fn repo_locks() -> &'static ListenerLockCache {
  static REPO_LOCKS: OnceLock<ListenerLockCache> = OnceLock::new();
  REPO_LOCKS.get_or_init(Default::default)
}

pub trait RepoExecution {
  async fn resolve(repo: Repo) -> anyhow::Result<()>;
}

impl RepoExecution for CloneRepo {
  async fn resolve(repo: Repo) -> anyhow::Result<()> {
    let user = git_webhook_user().to_owned();
    let req =
      crate::api::execute::ExecuteRequest::CloneRepo(CloneRepo {
        repo: repo.id,
      });
    let update = init_execution_update(&req, &user).await?;
    let update_id = update.id.clone();
    let crate::api::execute::ExecuteRequest::CloneRepo(req) = req
    else {
      unreachable!()
    };
    let res = req
      .resolve(&ExecuteArgs {
        user,
        update,
        task_id: Uuid::new_v4(),
      })
      .await;
    finish_execution(res, &update_id).await
  }
}

impl RepoExecution for PullRepo {
  async fn resolve(repo: Repo) -> anyhow::Result<()> {
    let user = git_webhook_user().to_owned();
    let req =
      crate::api::execute::ExecuteRequest::PullRepo(PullRepo {
        repo: repo.id,
      });
    let update = init_execution_update(&req, &user).await?;
    let update_id = update.id.clone();
    let crate::api::execute::ExecuteRequest::PullRepo(req) = req
    else {
      unreachable!()
    };
    let res = req
      .resolve(&ExecuteArgs {
        user,
        update,
        task_id: Uuid::new_v4(),
      })
      .await;
    finish_execution(res, &update_id).await
  }
}

impl RepoExecution for BuildRepo {
  async fn resolve(repo: Repo) -> anyhow::Result<()> {
    let user = git_webhook_user().to_owned();
    let req =
      crate::api::execute::ExecuteRequest::BuildRepo(BuildRepo {
        repo: repo.id,
      });
    let update = init_execution_update(&req, &user).await?;
    let update_id = update.id.clone();
    let crate::api::execute::ExecuteRequest::BuildRepo(req) = req
    else {
      unreachable!()
    };
    let res = req
      .resolve(&ExecuteArgs {
        user,
        update,
        task_id: Uuid::new_v4(),
      })
      .await;
    finish_execution(res, &update_id).await
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepoWebhookOption {
  Clone,
  Pull,
  Build,
}

pub async fn handle_repo_webhook<B: super::ExtractBranch>(
  option: RepoWebhookOption,
  repo: Repo,
  body: String,
) -> anyhow::Result<()> {
  match option {
    RepoWebhookOption::Clone => {
      handle_repo_webhook_inner::<B, CloneRepo>(repo, body).await
    }
    RepoWebhookOption::Pull => {
      handle_repo_webhook_inner::<B, PullRepo>(repo, body).await
    }
    RepoWebhookOption::Build => {
      handle_repo_webhook_inner::<B, BuildRepo>(repo, body).await
    }
  }
}

async fn handle_repo_webhook_inner<
  B: super::ExtractBranch,
  E: RepoExecution,
>(
  repo: Repo,
  body: String,
) -> anyhow::Result<()> {
  if !repo.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through from action state busy.
  let lock = repo_locks().get_or_insert_default(&repo.id).await;
  let _lock = lock.lock().await;

  if !B::branch_matches(&body, &repo.config.branch)? {
    return Ok(());
  }

  E::resolve(repo).await
}

// =======
//  STACK
// =======

impl super::CustomSecret for Stack {
  const WEBHOOK_SECRET: FieldId = STACK_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

fn stack_locks() -> &'static ListenerLockCache {
  static STACK_LOCKS: OnceLock<ListenerLockCache> = OnceLock::new();
  STACK_LOCKS.get_or_init(Default::default)
}

pub trait StackExecution {
  async fn resolve(stack: Stack) -> mogh_error::Result<()>;
}

impl StackExecution for RefreshStackCache {
  async fn resolve(stack: Stack) -> mogh_error::Result<()> {
    RefreshStackCache { stack: stack.id }
      .resolve(&WriteArgs {
        user: git_webhook_user().to_owned(),
      })
      .await?;
    Ok(())
  }
}

impl StackExecution for DeployStack {
  async fn resolve(stack: Stack) -> mogh_error::Result<()> {
    let user = git_webhook_user().to_owned();
    if stack.config.webhook_force_deploy {
      let req = ExecuteRequest::DeployStack(DeployStack {
        stack: stack.id,
        services: Vec::new(),
        stop_time: None,
        auto_pull: None,
        force_recreate: None,
        destroy_before_deploy: None,
      });
      let update = init_execution_update(&req, &user).await?;
      let update_id = update.id.clone();
      let ExecuteRequest::DeployStack(req) = req else {
        unreachable!()
      };
      let res = req
        .resolve(&ExecuteArgs {
          user,
          update,
          task_id: Uuid::new_v4(),
        })
        .await;
      finish_execution(res, &update_id).await?;
    } else {
      let req =
        ExecuteRequest::DeployStackIfChanged(DeployStackIfChanged {
          stack: stack.id,
          stop_time: None,
          auto_pull: None,
          force_recreate: None,
          destroy_before_deploy: None,
        });
      let update = init_execution_update(&req, &user).await?;
      let update_id = update.id.clone();
      let ExecuteRequest::DeployStackIfChanged(req) = req else {
        unreachable!()
      };
      let res = req
        .resolve(&ExecuteArgs {
          user,
          update,
          task_id: Uuid::new_v4(),
        })
        .await;
      finish_execution(res, &update_id).await?;
    }

    Ok(())
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StackWebhookOption {
  Refresh,
  Deploy,
}

pub async fn handle_stack_webhook<B: super::ExtractBranch>(
  option: StackWebhookOption,
  stack: Stack,
  body: String,
) -> anyhow::Result<()> {
  match option {
    StackWebhookOption::Refresh => {
      handle_stack_webhook_inner::<B, RefreshStackCache>(stack, body)
        .await
    }
    StackWebhookOption::Deploy => {
      handle_stack_webhook_inner::<B, DeployStack>(stack, body).await
    }
  }
}

pub async fn handle_stack_webhook_inner<
  B: super::ExtractBranch,
  E: StackExecution,
>(
  stack: Stack,
  body: String,
) -> anyhow::Result<()> {
  if !stack.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through, from "action state busy".
  let lock = stack_locks().get_or_insert_default(&stack.id).await;
  let _lock = lock.lock().await;

  // Use the correct target branch when using linked repo.
  let branch = if stack.config.linked_repo.is_empty() {
    stack.config.branch.clone()
  } else {
    resource::get::<Repo>(&stack.config.linked_repo)
      .await
      .context("Failed to find 'linked_repo'")?
      .config
      .branch
  };

  if !B::branch_matches(&body, &branch)? {
    return Ok(());
  }

  E::resolve(stack).await.map_err(|e| e.error)
}

// ======
//  SYNC
// ======

impl super::CustomSecret for ResourceSync {
  const WEBHOOK_SECRET: FieldId = RESOURCE_SYNC_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

fn sync_locks() -> &'static ListenerLockCache {
  static SYNC_LOCKS: OnceLock<ListenerLockCache> = OnceLock::new();
  SYNC_LOCKS.get_or_init(Default::default)
}

pub trait SyncExecution {
  async fn resolve(sync: ResourceSync) -> anyhow::Result<()>;
}

impl SyncExecution for RefreshResourceSyncPending {
  async fn resolve(sync: ResourceSync) -> anyhow::Result<()> {
    RefreshResourceSyncPending { sync: sync.id }
      .resolve(&WriteArgs {
        user: git_webhook_user().to_owned(),
      })
      .await
      .map_err(|e| e.error)?;
    Ok(())
  }
}

impl SyncExecution for RunSync {
  async fn resolve(sync: ResourceSync) -> anyhow::Result<()> {
    let user = git_webhook_user().to_owned();
    let req = ExecuteRequest::RunSync(RunSync {
      sync: sync.id,
      resource_type: None,
      resources: None,
    });
    let update = init_execution_update(&req, &user).await?;
    let update_id = update.id.clone();
    let ExecuteRequest::RunSync(req) = req else {
      unreachable!()
    };
    let res = req
      .resolve(&ExecuteArgs {
        user,
        update,
        task_id: Uuid::new_v4(),
      })
      .await;
    finish_execution(res, &update_id).await
  }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncWebhookOption {
  Refresh,
  Sync,
}

pub async fn handle_sync_webhook<B: super::ExtractBranch>(
  option: SyncWebhookOption,
  sync: ResourceSync,
  body: String,
) -> anyhow::Result<()> {
  match option {
    SyncWebhookOption::Refresh => {
      handle_sync_webhook_inner::<B, RefreshResourceSyncPending>(
        sync, body,
      )
      .await
    }
    SyncWebhookOption::Sync => {
      handle_sync_webhook_inner::<B, RunSync>(sync, body).await
    }
  }
}

async fn handle_sync_webhook_inner<
  B: super::ExtractBranch,
  E: SyncExecution,
>(
  sync: ResourceSync,
  body: String,
) -> anyhow::Result<()> {
  if !sync.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through from action state busy.
  let lock = sync_locks().get_or_insert_default(&sync.id).await;
  let _lock = lock.lock().await;

  // Use the correct target branch when using linked repo.
  let branch = if sync.config.linked_repo.is_empty() {
    sync.config.branch.clone()
  } else {
    resource::get::<Repo>(&sync.config.linked_repo)
      .await
      .context("Failed to find 'linked_repo'")?
      .config
      .branch
  };

  if !B::branch_matches(&body, &branch)? {
    return Ok(());
  }

  E::resolve(sync).await
}

// ===========
//  PROCEDURE
// ===========

impl super::CustomSecret for Procedure {
  const WEBHOOK_SECRET: FieldId = PROCEDURE_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

fn procedure_locks() -> &'static ListenerLockCache {
  static PROCEDURE_LOCKS: OnceLock<ListenerLockCache> =
    OnceLock::new();
  PROCEDURE_LOCKS.get_or_init(Default::default)
}

pub async fn handle_procedure_webhook<B: super::ExtractBranch>(
  procedure: Procedure,
  target_branch: &str,
  body: String,
) -> anyhow::Result<()> {
  if !procedure.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through from action state busy.
  let lock =
    procedure_locks().get_or_insert_default(&procedure.id).await;
  let _lock = lock.lock().await;

  if target_branch != ANY_BRANCH
    && !B::branch_matches(&body, target_branch)?
  {
    return Ok(());
  }

  let user = git_webhook_user().to_owned();
  let req = ExecuteRequest::RunProcedure(RunProcedure {
    procedure: procedure.id,
  });
  let update = init_execution_update(&req, &user).await?;
  let update_id = update.id.clone();
  let ExecuteRequest::RunProcedure(req) = req else {
    unreachable!()
  };
  let res = req
    .resolve(&ExecuteArgs {
      user,
      update,
      task_id: Uuid::new_v4(),
    })
    .await;
  finish_execution(res, &update_id).await
}

// ========
//  ACTION
// ========

impl super::CustomSecret for Action {
  const WEBHOOK_SECRET: FieldId = ACTION_WEBHOOK_SECRET;
  fn stored_custom_secret(resource: &Self) -> &str {
    &resource.config.webhook_secret
  }
}

fn action_locks() -> &'static ListenerLockCache {
  static ACTION_LOCKS: OnceLock<ListenerLockCache> = OnceLock::new();
  ACTION_LOCKS.get_or_init(Default::default)
}

pub async fn handle_action_webhook<B: super::ExtractBranch>(
  action: Action,
  target_branch: &str,
  body: String,
) -> anyhow::Result<()> {
  if !action.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through from action state busy.
  let lock = action_locks().get_or_insert_default(&action.id).await;
  let _lock = lock.lock().await;

  let branch = B::extract_branch(&body)?;

  if target_branch != ANY_BRANCH && branch != target_branch {
    debug!(
      "Ignoring webhook | push to branch '{branch}' does not match expected branch '{target_branch}'"
    );
    return Ok(());
  }

  let user = git_webhook_user().to_owned();

  let body = serde_json::Value::from_str(&body)
    .context("Failed to deserialize webhook body")?;
  let serde_json::Value::Object(args) = json!({
    "WEBHOOK_BRANCH": branch,
    "WEBHOOK_BODY": body,
  }) else {
    return Err(anyhow!("Something is wrong with serde_json..."));
  };

  let req = ExecuteRequest::RunAction(RunAction {
    action: action.id,
    args: args.into(),
  });
  let update = init_execution_update(&req, &user).await?;
  let update_id = update.id.clone();
  let ExecuteRequest::RunAction(req) = req else {
    unreachable!()
  };
  let res = req
    .resolve(&ExecuteArgs {
      user,
      update,
      task_id: Uuid::new_v4(),
    })
    .await;
  finish_execution(res, &update_id).await
}
