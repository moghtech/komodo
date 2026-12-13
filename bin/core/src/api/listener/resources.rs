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

use crate::{
  api::{
    execute::{ExecuteArgs, ExecuteRequest, run_inline},
    write::WriteArgs,
  },
  encryption::{
    ACTION_WEBHOOK_SECRET, BUILD_WEBHOOK_SECRET,
    PROCEDURE_WEBHOOK_SECRET, REPO_WEBHOOK_SECRET,
    RESOURCE_SYNC_WEBHOOK_SECRET, STACK_WEBHOOK_SECRET,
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

  let branch =
    webhook_branch(&build.config.linked_repo, build.config.branch)
      .await?;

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
    // A failed cancel doesn't stop the new build,
    // the poll below gives up if the old one keeps running.
    let _ = run_as_webhook(
      CancelBuild {
        build: build.id.clone(),
      },
      ExecuteRequest::CancelBuild,
    )
    .await;

    poll_build_until_cancelled(&build.id).await?;
  }

  run_as_webhook(
    RunBuild { build: build.id },
    ExecuteRequest::RunBuild,
  )
  .await
}

/// Runs a webhook triggered execution as the git webhook user (see
/// [run_inline]), to completion, so the resource's listener lock
/// queues the next webhook. A failed execution is an error for the
/// webhook log, pointing at its Update.
async fn run_as_webhook<R>(
  request: R,
  wrap: fn(R) -> ExecuteRequest,
) -> anyhow::Result<()>
where
  R: Resolve<ExecuteArgs, Response = Update, Error = mogh_error::Error>
    + Clone,
{
  let update = run_inline(request, wrap, git_webhook_user()).await?;
  if update.success {
    Ok(())
  } else {
    Err(anyhow!("Execution failed, see Update {}", update.id))
  }
}

/// The branch a push must be to: the linked Repo's when the resource
/// links one (its own branch is unused then), else its own.
async fn webhook_branch(
  linked_repo: &str,
  branch: String,
) -> anyhow::Result<String> {
  if linked_repo.is_empty() {
    return Ok(branch);
  }
  let repo = resource::get::<Repo>(linked_repo)
    .await
    .context("Failed to find 'linked_repo'")?;
  Ok(repo.config.branch)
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

  let repo = repo.id;
  match option {
    RepoWebhookOption::Clone => {
      run_as_webhook(CloneRepo { repo }, ExecuteRequest::CloneRepo)
        .await
    }
    RepoWebhookOption::Pull => {
      run_as_webhook(PullRepo { repo }, ExecuteRequest::PullRepo)
        .await
    }
    RepoWebhookOption::Build => {
      run_as_webhook(BuildRepo { repo }, ExecuteRequest::BuildRepo)
        .await
    }
  }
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
  if !stack.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through, from "action state busy".
  let lock = stack_locks().get_or_insert_default(&stack.id).await;
  let _lock = lock.lock().await;

  let branch =
    webhook_branch(&stack.config.linked_repo, stack.config.branch)
      .await?;

  if !B::branch_matches(&body, &branch)? {
    return Ok(());
  }

  match option {
    StackWebhookOption::Refresh => {
      RefreshStackCache { stack: stack.id }
        .resolve(&WriteArgs {
          user: git_webhook_user().to_owned(),
          authenticated_at: None,
        })
        .await
        .map_err(|e| e.error)?;
      Ok(())
    }
    StackWebhookOption::Deploy
      if stack.config.webhook_force_deploy =>
    {
      run_as_webhook(
        DeployStack {
          stack: stack.id,
          services: Vec::new(),
          stop_time: None,
          auto_pull: None,
          force_recreate: None,
          destroy_before_deploy: None,
        },
        ExecuteRequest::DeployStack,
      )
      .await
    }
    StackWebhookOption::Deploy => {
      run_as_webhook(
        DeployStackIfChanged {
          stack: stack.id,
          stop_time: None,
          auto_pull: None,
          force_recreate: None,
          destroy_before_deploy: None,
        },
        ExecuteRequest::DeployStackIfChanged,
      )
      .await
    }
  }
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
  if !sync.config.webhook_enabled {
    return Ok(());
  }

  // Acquire and hold lock to make a task queue for
  // subsequent listener calls on same resource.
  // It would fail if we let it go through from action state busy.
  let lock = sync_locks().get_or_insert_default(&sync.id).await;
  let _lock = lock.lock().await;

  let branch =
    webhook_branch(&sync.config.linked_repo, sync.config.branch)
      .await?;

  if !B::branch_matches(&body, &branch)? {
    return Ok(());
  }

  match option {
    SyncWebhookOption::Refresh => {
      RefreshResourceSyncPending { sync: sync.id }
        .resolve(&WriteArgs {
          user: git_webhook_user().to_owned(),
          authenticated_at: None,
        })
        .await
        .map_err(|e| e.error)?;
      Ok(())
    }
    SyncWebhookOption::Sync => {
      run_as_webhook(
        RunSync {
          sync: sync.id,
          resource_type: None,
          resources: None,
        },
        ExecuteRequest::RunSync,
      )
      .await
    }
  }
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

  run_as_webhook(
    RunProcedure {
      procedure: procedure.id,
    },
    ExecuteRequest::RunProcedure,
  )
  .await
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

  let git_ref = B::extract_ref(&body)?;
  let Some(branch) = action_webhook_branch(&git_ref, target_branch)
  else {
    debug!(
      "Ignoring webhook | push of '{git_ref}' does not match expected branch '{target_branch}'"
    );
    return Ok(());
  };

  let body = serde_json::Value::from_str(&body)
    .context("Failed to deserialize webhook body")?;
  let serde_json::Value::Object(args) = json!({
    "WEBHOOK_BRANCH": branch,
    "WEBHOOK_BODY": body,
  }) else {
    return Err(anyhow!("Something is wrong with serde_json..."));
  };

  run_as_webhook(
    RunAction {
      action: action.id,
      args: args.into(),
    },
    ExecuteRequest::RunAction,
  )
  .await
}

/// The `WEBHOOK_BRANCH` an Action's webhook runs it with, `None` when
/// the push doesn't run it: the branch pushed to, when it is the
/// `target_branch` of the webhook url. With `__ANY__`, the push of any
/// ref runs it, and a push of another kind of ref (a tag) passes its
/// whole ref (`refs/tags/v1`).
fn action_webhook_branch<'a>(
  git_ref: &'a str,
  target_branch: &str,
) -> Option<&'a str> {
  match super::branch_of_ref(git_ref) {
    Some(branch) if target_branch == ANY_BRANCH => Some(branch),
    Some(branch) => (branch == target_branch).then_some(branch),
    None => (target_branch == ANY_BRANCH).then_some(git_ref),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The Action runs for its branch only, never for a branch whose
  /// name only reads as it with every `refs/heads/` removed; with
  /// `__ANY__` for every push, a tag's with its whole ref.
  #[test]
  fn action_webhooks_run_for_their_branch() {
    assert_eq!(
      action_webhook_branch("refs/heads/main", "main"),
      Some("main")
    );
    assert_eq!(
      action_webhook_branch("refs/heads/mairefs/heads/n", "main"),
      None
    );
    assert_eq!(action_webhook_branch("refs/tags/v1", "main"), None);
    assert_eq!(action_webhook_branch("refs/heads/dev", "main"), None);
    assert_eq!(
      action_webhook_branch("refs/heads/dev", ANY_BRANCH),
      Some("dev")
    );
    assert_eq!(
      action_webhook_branch("refs/tags/v1", ANY_BRANCH),
      Some("refs/tags/v1")
    );
  }

  /// Without a linked Repo, the resource's own branch is the one
  /// a push must be to (no lookup).
  #[tokio::test]
  async fn own_branch_without_a_linked_repo() {
    let branch =
      webhook_branch("", String::from("release")).await.unwrap();
    assert_eq!(branch, "release");
  }
}
