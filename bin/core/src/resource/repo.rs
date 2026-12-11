use std::time::Duration;

use anyhow::Context;
use database::encryption::FieldId;
use database::mungos::mongodb::{
  Collection,
  bson::{Bson, Document, doc},
};
use formatting::format_serror;
use indexmap::IndexSet;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant,
  builder::Builder,
  permission::{PermissionLevel, SpecificPermission},
  repo::{
    PartialRepoConfig, Repo, RepoConfig, RepoConfigDiff, RepoInfo,
    RepoListItem, RepoListItemInfo, RepoQuerySpecifics, RepoState,
  },
  resource::Resource,
  server::Server,
  to_path_compatible_name,
  update::Update,
  user::User,
};
use periphery_client::api::git::DeleteRepo;

use crate::{
  config::core_config,
  encryption::{REPO_ENVIRONMENT, REPO_WEBHOOK_SECRET},
  helpers::{
    periphery_client, query::StateRuns, repo_link, status::NotFound,
    update::UpdateRun,
  },
  state::{
    action_states, all_resources_cache, db_client, repo_state_cache,
    repo_status_cache,
  },
};

use super::{
  build::{latest_two, resource_ids, state_deciding_run},
  get_check_permissions,
};

impl super::KomodoResource for Repo {
  type Config = RepoConfig;
  type PartialConfig = PartialRepoConfig;
  type ConfigDiff = RepoConfigDiff;
  type Info = RepoInfo;
  type ListItem = RepoListItem;
  type QuerySpecifics = RepoQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Repo
  }

  /// The creator needs Attach to attach the Repo to Stacks, Builds and Resource Syncs.
  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    [SpecificPermission::Attach].into_iter().collect()
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Repo(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(REPO_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (REPO_WEBHOOK_SECRET, secret))
      .collect()
  }

  fn config_contents(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(REPO_ENVIRONMENT, &mut config.environment)]
  }

  fn partial_config_contents(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .environment
      .iter_mut()
      .map(|value| (REPO_ENVIRONMENT, value))
      .collect()
  }

  fn validated_name(name: &str) -> String {
    to_path_compatible_name(name)
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().repos
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.repos
  }

  async fn to_list_item(
    repo: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let state = get_repo_state(&repo.id).await;
    let status =
      repo_status_cache().get(&repo.id).await.unwrap_or_default();
    let all = all_resources_cache().load();
    let server_name = all
      .servers
      .get(&repo.config.server_id)
      .map(|server| server.name.clone())
      .unwrap_or_default();
    let builder_name = all
      .builders
      .get(&repo.config.builder_id)
      .map(|builder| builder.name.clone())
      .unwrap_or_default();
    RepoListItem {
      name: repo.name,
      id: repo.id,
      template: repo.template,
      tags: repo.tags,
      resource_type: ResourceTargetVariant::Repo,
      info: RepoListItemInfo {
        server_id: repo.config.server_id,
        server_name,
        builder_id: repo.config.builder_id,
        builder_name,
        last_pulled_at: repo.info.last_pulled_at,
        last_built_at: repo.info.last_built_at,
        repo_link: repo_link(
          &repo.config.git_provider,
          &repo.config.repo,
          &repo.config.branch,
          repo.config.git_https,
        ),
        git_provider: repo.config.git_provider,
        repo: repo.config.repo,
        branch: repo.config.branch,
        state,
        cloned_hash: status.latest_hash.clone(),
        cloned_message: status.latest_message.clone(),
        latest_hash: repo.info.latest_hash,
        built_hash: repo.info.built_hash,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .repo
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateRepo
  }

  fn user_can_create(user: &User) -> bool {
    user.admin || !core_config().disable_non_admin_create
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_repo_state(&created.id).await;
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateRepo
  }

  async fn validate_update_config(
    _id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_update(
    updated: &Self,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_repo_state(&updated.id).await;
    Ok(())
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameRepo
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteRepo
  }

  async fn pre_delete(
    repo: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    // Resources linked to a deleted Repo fail every refresh and
    // deploy, and show their own (empty) git source.
    let detached =
      detach_linked_repo(repo.id.as_str().into()).await?;
    if !detached.is_empty() {
      update.push_simple_log(
        "Detach Repo",
        format!("Detached the Repo from {}.", detached.join(", ")),
      );
    }

    if repo.config.server_id.is_empty() {
      return Ok(());
    }

    let Some(server) = server_for_cleanup(
      super::get::<Server>(&repo.config.server_id).await,
      update,
    ) else {
      return Ok(());
    };
    let periphery = match periphery_client(&server).await {
      Ok(periphery) => periphery,
      Err(e) => {
        update.push_error_log(
          CLEANUP_STAGE,
          format_serror(
            &e.context(
              "Failed to reach the Server, the repo files were not removed",
            )
            .into(),
          ),
        );
        return Ok(());
      }
    };

    match periphery
      .request(DeleteRepo {
        name: if repo.config.path.is_empty() {
          to_path_compatible_name(&repo.name)
        } else {
          repo.config.path.clone()
        },
        is_build: false,
      })
      .await
    {
      Ok(log) => update.logs.push(log),
      Err(e) => update.push_error_log(
        CLEANUP_STAGE,
        format_serror(
          &e.context("Failed to delete repo files").into(),
        ),
      ),
    }

    Ok(())
  }

  async fn post_delete(
    repo: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    repo_state_cache().remove(&repo.id).await;

    Ok(())
  }
}

/// The filter and the update detaching the Repo(s) `linked_repo`
/// matches (an id, or eg. `{ "$in": [..] }`) from the Stacks, Builds
/// and Syncs linking them.
pub fn detach_linked_repo_update(
  linked_repo: Bson,
) -> (Document, Document) {
  (
    doc! { "config.linked_repo": linked_repo },
    doc! { "$set": { "config.linked_repo": "" } },
  )
}

/// Detaches the Repo(s) `linked_repo` matches from the Stacks,
/// Builds and Syncs linking them ([detach_linked_repo_update]): a
/// Repo delete, and the startup sweep of the Repos deleted before
/// 2.4. Returns what was detached, eg. "2 Stack(s)".
pub async fn detach_linked_repo(
  linked_repo: Bson,
) -> anyhow::Result<Vec<String>> {
  let db = db_client();
  let (filter, detach) = detach_linked_repo_update(linked_repo);
  let (stacks, builds, syncs) = tokio::try_join!(
    async {
      db.stacks
        .update_many(filter.clone(), detach.clone())
        .await
        .context("Failed to detach the Repo from Stacks")
    },
    async {
      db.builds
        .update_many(filter.clone(), detach.clone())
        .await
        .context("Failed to detach the Repo from Builds")
    },
    async {
      db.resource_syncs
        .update_many(filter.clone(), detach.clone())
        .await
        .context("Failed to detach the Repo from Resource Syncs")
    },
  )?;
  Ok(
    [
      (stacks.modified_count, "Stack(s)"),
      (builds.modified_count, "Build(s)"),
      (syncs.modified_count, "Resource Sync(s)"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect(),
  )
}

const CLEANUP_STAGE: &str = "Delete Repo on Periphery";

/// The Server to remove a deleted Repo's clone from, or None, with
/// why on the Update. Removing the clone is best effort, like the
/// teardown of a Stack / Deployment: a Server which is gone or
/// disabled (or, see the caller, an inbound one not connected)
/// mustn't keep its Repos from being deleted, eg. while it is
/// decommissioned.
fn server_for_cleanup(
  server: anyhow::Result<Server>,
  update: &mut Update,
) -> Option<Server> {
  match server {
    Ok(server) if server.config.enabled => Some(server),
    Ok(_) => {
      update.push_simple_log(
        CLEANUP_STAGE,
        "Skipping the removal of the repo files, Server is disabled.",
      );
      None
    }
    Err(e) if e.downcast_ref::<NotFound>().is_some() => {
      update.push_simple_log(
        CLEANUP_STAGE,
        "Skipping the removal of the repo files, the Server no longer exists.",
      );
      None
    }
    Err(e) => {
      update.push_error_log(
        CLEANUP_STAGE,
        format_serror(
          &e.context(
            "Failed to get the Server, the repo files were not removed",
          )
          .into(),
        ),
      );
      None
    }
  }
}

pub fn spawn_repo_state_refresh_loop() {
  tokio::spawn(async move {
    loop {
      refresh_repo_state_cache().await;
      tokio::time::sleep(Duration::from_secs(60)).await;
    }
  });
}

pub async fn refresh_repo_state_cache() {
  let _ = async {
    let ids = resource_ids(&db_client().repos).await?;
    let cache = repo_state_cache();
    for id in ids {
      let state = get_repo_state_from_db(&id).await;
      cache.insert(id, state).await;
    }
    anyhow::Ok(())
  }
  .await
  .inspect_err(|e| {
    warn!("failed to refresh repo state cache | {e:#}")
  });
}

/// Reads the state of one Repo back from its Updates.
pub async fn refresh_repo_state(id: &str) {
  let state = get_repo_state_from_db(id).await;
  repo_state_cache().insert(id.to_string(), state).await;
}

/// Records the state a finished clone / pull / build leaves its Repo
/// in, before the Update's final broadcast (clients requery the state
/// on it). A run which went to its end decides the state by its
/// result, known from its finalized Update without a query. A
/// cancelled build doesn't: the run before it does (like a Build's),
/// which is read back for this Repo only.
pub async fn set_repo_state(
  id: &str,
  finished: &Update,
  cancelled: bool,
) {
  if cancelled {
    return refresh_repo_state(id).await;
  }
  repo_state_cache()
    .insert(
      id.to_string(),
      repo_state(Some(&UpdateRun::from(finished))),
    )
    .await;
}

/// The state the run deciding it gives a Repo.
fn repo_state(deciding_run: Option<&UpdateRun>) -> RepoState {
  match deciding_run {
    Some(run) if !run.success => RepoState::Failed,
    // No clone / pull / build ever, should be fine
    _ => RepoState::Ok,
  }
}

#[instrument("ValidateRepoConfig", skip_all)]
async fn validate_config(
  config: &mut PartialRepoConfig,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(server_id) = &config.server_id
    && !server_id.is_empty()
  {
    let server = get_check_permissions::<Server>(
      server_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Repo to this Server")?;
    config.server_id = Some(server.id);
  }
  if let Some(builder_id) = &config.builder_id
    && !builder_id.is_empty()
  {
    let builder = super::get_check_permissions::<Builder>(
      builder_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Repo to this Builder")?;
    config.builder_id = Some(builder.id);
  }
  Ok(())
}

/// The Repo state as computed for the repo list items,
/// from the in memory action states / state cache.
pub async fn get_repo_state(id: &String) -> RepoState {
  if let Some(state) = action_states()
    .repo
    .get(id)
    .await
    .and_then(|s| {
      s.get()
        .map(|s| {
          if s.cloning {
            Some(RepoState::Cloning)
          } else if s.pulling {
            Some(RepoState::Pulling)
          } else if s.building {
            Some(RepoState::Building)
          } else {
            None
          }
        })
        .ok()
    })
    .flatten()
  {
    return state;
  }
  repo_state_cache().get(id).await.unwrap_or_default()
}

/// The runs a Repo's state is read from: its latest two clones /
/// pulls / builds, as a cancelled build gives the state of the run
/// before it (like a Build's)...
pub const REPO_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Repo,
  operations: &[
    Operation::CloneRepo,
    Operation::PullRepo,
    Operation::BuildRepo,
  ],
  latest: 2,
  complete_only: false,
};

/// ... and its latest build cancel, which tells whether the latest
/// build was cancelled.
pub const REPO_CANCELS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Repo,
  operations: &[Operation::CancelRepoBuild],
  latest: 1,
  complete_only: false,
};

async fn get_repo_state_from_db(id: &str) -> RepoState {
  async {
    let (runs, cancels) =
      tokio::try_join!(REPO_RUNS.read(id), REPO_CANCELS.read(id))?;
    // A cancelled build shows the result before it, like a Build.
    let state = repo_state(state_deciding_run(
      latest_two(&runs),
      cancels.first(),
      Operation::BuildRepo,
    ));
    anyhow::Ok(state)
  }
  .await
  .inspect_err(|e| warn!("failed to get repo state for {id} | {e:#}"))
  .unwrap_or(RepoState::Unknown)
}

#[cfg(test)]
mod tests {
  use anyhow::anyhow;
  use komodo_client::entities::server::ServerConfig;

  use super::*;
  use crate::helpers::status::not_found;

  /// Update pruning keeps the runs a Repo's state is read from: a
  /// Repo whose latest build was cancelled after a successful pull
  /// stays Ok once everything else is pruned.
  #[test]
  fn pruning_keeps_what_the_repo_state_is_read_from() {
    use komodo_client::entities::update::UpdateStatus;

    use crate::resource::STATE_RUNS;

    let run = |operation, start_ts, success| UpdateRun {
      operation,
      start_ts,
      success,
      status: UpdateStatus::Complete,
      ..Default::default()
    };
    // Newest first.
    let history = [
      run(Operation::CancelRepoBuild, 4, true),
      run(Operation::BuildRepo, 3, false),
      run(Operation::PullRepo, 2, true),
      run(Operation::CloneRepo, 1, false),
    ];
    let state = |updates: &[UpdateRun]| {
      let runs = REPO_RUNS.read_from(updates);
      let cancels = REPO_CANCELS.read_from(updates);
      repo_state(state_deciding_run(
        latest_two(&runs),
        cancels.first(),
        Operation::BuildRepo,
      ))
    };
    let kept = history
      .iter()
      .filter(|update| {
        STATE_RUNS.iter().any(|runs| {
          runs.target == ResourceTargetVariant::Repo
            && runs
              .read_from(&history)
              .iter()
              .any(|kept| kept.start_ts == update.start_ts)
        })
      })
      .cloned()
      .collect::<Vec<_>>();
    assert_eq!(state(&history), RepoState::Ok);
    assert_eq!(state(&kept), RepoState::Ok);
    // Only the clone before the pull is pruned.
    assert_eq!(kept.len(), 3);
  }

  #[test]
  fn linked_repos_are_detached_by_id() {
    let (filter, update) =
      detach_linked_repo_update(Bson::from("repo-id"));
    assert_eq!(filter, doc! { "config.linked_repo": "repo-id" });
    assert_eq!(update, doc! { "$set": { "config.linked_repo": "" } });
  }

  #[test]
  fn repo_cleanup_never_blocks_the_delete() {
    let server = |enabled| Server {
      id: String::from("server-id"),
      config: ServerConfig {
        enabled,
        ..Default::default()
      },
      ..Default::default()
    };
    let cleanup = |server: anyhow::Result<Server>| {
      let mut update = Update::default();
      let server = server_for_cleanup(server, &mut update);
      (server.map(|s| s.id), update.logs)
    };

    let (server_id, logs) = cleanup(Ok(server(true)));
    assert_eq!(server_id.as_deref(), Some("server-id"));
    assert!(logs.is_empty());

    // Skipped with a note, not refused.
    let (server_id, logs) = cleanup(Ok(server(false)));
    assert!(server_id.is_none());
    assert!(logs[0].success, "{logs:?}");
    let (server_id, logs) = cleanup(Err(not_found("no Server")));
    assert!(server_id.is_none());
    assert!(logs[0].success, "{logs:?}");

    // A database error: failed, but the delete goes on.
    let (server_id, logs) = cleanup(Err(anyhow!("db down")));
    assert!(server_id.is_none());
    assert!(!logs[0].success, "{logs:?}");
  }
}
