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
  EnvironmentVar, Operation, ResourceTarget, ResourceTargetVariant,
  build::{
    Build, BuildConfig, BuildConfigDiff, BuildInfo, BuildListItem,
    BuildListItemInfo, BuildQuerySpecifics, BuildState,
    PartialBuildConfig, validate_image_name, validate_image_tag,
  },
  builder::Builder,
  environment_vars_from_str, optional_string,
  permission::{PermissionLevel, SpecificPermission},
  repo::Repo,
  resource::Resource,
  to_docker_compatible_name,
  update::Update,
  user::User,
};

use crate::{
  config::core_config,
  encryption::{
    BUILD_BUILT_CONTENTS, BUILD_DOCKERFILE, BUILD_REMOTE_CONTENTS,
    BUILD_REMOTE_ERROR, BUILD_SECRET_ARGS, BUILD_WEBHOOK_SECRET,
  },
  helpers::{
    empty_or_only_spaces, query::StateRuns, status::bad_request,
    update::UpdateRun, validations::validate_build_secret_name,
  },
  permission::get_check_permissions,
  state::{
    action_states, all_resources_cache, build_state_cache, db_client,
  },
};

use super::git_source::{
  GitSource, ListedGitSource, listed_git_source,
};

impl super::KomodoResource for Build {
  type Config = BuildConfig;
  type PartialConfig = PartialBuildConfig;
  type ConfigDiff = BuildConfigDiff;
  type Info = BuildInfo;
  type ListItem = BuildListItem;
  type QuerySpecifics = BuildQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Build
  }

  /// The creator needs Attach to attach the Build to Deployments.
  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    [SpecificPermission::Attach].into_iter().collect()
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Build(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(BUILD_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (BUILD_WEBHOOK_SECRET, secret))
      .collect()
  }

  /// The secret args, and the UI defined dockerfile. The build args
  /// are part of the image (its history), so they aren't secret.
  fn config_contents(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![
      (BUILD_SECRET_ARGS, &mut config.secret_args),
      (BUILD_DOCKERFILE, &mut config.dockerfile),
    ]
  }

  fn partial_config_contents(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .secret_args
      .iter_mut()
      .map(|value| (BUILD_SECRET_ARGS, value))
      .chain(
        config
          .dockerfile
          .iter_mut()
          .map(|value| (BUILD_DOCKERFILE, value)),
      )
      .collect()
  }

  fn info_contents(
    info: &mut Self::Info,
  ) -> Vec<(FieldId, &mut String)> {
    let mut contents = Vec::new();
    contents.extend(
      info
        .built_contents
        .iter_mut()
        .map(|value| (BUILD_BUILT_CONTENTS, value)),
    );
    contents.extend(
      info
        .remote_contents
        .iter_mut()
        .map(|value| (BUILD_REMOTE_CONTENTS, value)),
    );
    contents.extend(
      info
        .remote_error
        .iter_mut()
        .map(|value| (BUILD_REMOTE_ERROR, value)),
    );
    contents
  }

  fn validated_name(name: &str) -> String {
    to_docker_compatible_name(name)
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().builds
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.builds
  }

  async fn to_list_item(
    build: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let state = get_build_state(&build.id).await;

    let ListedGitSource {
      git_provider,
      repo,
      branch,
      repo_link,
      linked_repo_name,
    } = listed_git_source(
      &build.config.linked_repo,
      GitSource {
        git_provider: build.config.git_provider,
        repo: build.config.repo,
        branch: build.config.branch,
        git_https: build.config.git_https,
      },
    );

    let builder_name = all_resources_cache()
      .load()
      .builders
      .get(&build.config.builder_id)
      .map(|builder| builder.name.clone())
      .unwrap_or_default();

    BuildListItem {
      name: build.name,
      id: build.id,
      template: build.template,
      tags: build.tags,
      resource_type: ResourceTargetVariant::Build,
      info: BuildListItemInfo {
        last_built_at: build.info.last_built_at,
        version: build.config.version,
        builder_id: build.config.builder_id,
        builder_name,
        files_on_host: build.config.files_on_host,
        dockerfile_contents: !build.config.dockerfile.is_empty(),
        linked_repo: build.config.linked_repo,
        linked_repo_name,
        repo_link,
        git_provider,
        repo,
        branch,
        image_registry_domain: build
          .config
          .image_registry
          .first()
          .and_then(|r| optional_string(&r.domain)),
        built_hash: build.info.built_hash,
        latest_hash: build.info.latest_hash,
        state,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .build
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateBuild
  }

  fn user_can_create(user: &User) -> bool {
    user.admin
      || (!core_config().disable_non_admin_create
        && user.create_build_permissions)
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_build_state(&created.id).await;
    if let Err(e) = super::refresh_build_cache(created.clone()).await
    {
      update.push_error_log(
        "Refresh build cache",
        format_serror(&e.context("The build cache has failed to refresh. This may be due to a misconfiguration of the Build").into())
      );
    };
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateBuild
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
    update: &mut Update,
  ) -> anyhow::Result<()> {
    Self::post_create(updated, update).await
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameBuild
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteBuild
  }

  async fn pre_delete(
    build: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    // Deployments of a deleted Build couldn't deploy, and would
    // show its image as unknown.
    let (filter, detach) =
      detach_build_update(build.id.as_str().into());
    let detached = db_client()
      .deployments
      .update_many(filter, detach)
      .await
      .context("Failed to detach the Build from Deployments")?
      .modified_count;
    if detached > 0 {
      update.push_simple_log(
        "Detach Build",
        format!("Detached the Build from {detached} Deployment(s)."),
      );
    }
    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    build_state_cache().remove(&resource.id).await;
    Ok(())
  }
}

/// The filter and the update detaching the Build(s) `build_id`
/// matches (an id, or eg. `{ "$in": [..] }`) from the Deployments
/// deploying them: a Build delete, and the startup sweep of the
/// Builds deleted before 2.4. Older Deployments store the id as
/// `build`, which `build_id` reads as an alias: it is removed, as a
/// Deployment with both no longer reads.
pub fn detach_build_update(build_id: Bson) -> (Document, Document) {
  (
    doc! {
      "config.image.type": "Build",
      "$or": [
        { "config.image.params.build_id": build_id.clone() },
        { "config.image.params.build": build_id },
      ],
    },
    doc! {
      "$set": { "config.image.params.build_id": "" },
      "$unset": { "config.image.params.build": "" },
    },
  )
}

pub fn spawn_build_state_refresh_loop() {
  tokio::spawn(async move {
    loop {
      refresh_build_state_cache().await;
      tokio::time::sleep(Duration::from_secs(60)).await;
    }
  });
}

pub async fn refresh_build_state_cache() {
  let _ = async {
    let ids = resource_ids(&db_client().builds).await?;
    for id in ids {
      refresh_build_state(&id).await;
    }
    anyhow::Ok(())
  }
  .await
  .inspect_err(|e| {
    error!("failed to refresh build state cache | {e:#}")
  });
}

/// Reads the state of one Build back from its Updates. The last
/// known state stays when they can't be read ([BuildState::Unknown]):
/// a failed query says nothing about the Build.
pub async fn refresh_build_state(id: &str) {
  let state = get_build_state_from_db(id).await;
  if state != BuildState::Unknown {
    build_state_cache().insert(id.to_string(), state).await;
  }
}

/// Records the state a finished RunBuild leaves its Build in, before
/// the Update's final broadcast (clients requery the state on it).
/// A run which went to its end decides the state by its result,
/// known from its finalized Update without a query. A cancelled run
/// doesn't: the run before it does (see [state_deciding_run]),
/// which is read back for this Build only.
pub async fn set_build_state(
  id: &str,
  finished: &Update,
  cancelled: bool,
) {
  if cancelled {
    return refresh_build_state(id).await;
  }
  build_state_cache()
    .insert(
      id.to_string(),
      build_state(Some(&UpdateRun::from(finished))),
    )
    .await;
}

/// The ids of every resource in `coll`. The state caches go by the
/// ids alone, which spares reading every document (configs and all).
pub(super) async fn resource_ids<T: Send + Sync>(
  coll: &Collection<T>,
) -> anyhow::Result<Vec<String>> {
  let ids =
    coll.distinct("_id", doc! {}).await.with_context(|| {
      format!("Failed to query {} ids", coll.name())
    })?;
  Ok(
    ids
      .into_iter()
      .filter_map(|id| id.as_object_id().map(|id| id.to_hex()))
      .collect(),
  )
}

#[instrument("ValidateBuildConfig", skip_all)]
async fn validate_config(
  config: &mut PartialBuildConfig,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(builder_id) = &config.builder_id
    && !builder_id.is_empty()
  {
    let builder = super::get_check_permissions::<Builder>(
      builder_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Build to this Builder")?;
    config.builder_id = Some(builder.id)
  }
  if let Some(linked_repo) = &config.linked_repo
    && !linked_repo.is_empty()
  {
    let repo = get_check_permissions::<Repo>(
      linked_repo,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Repo to this Build")?;
    // in case it comes in as name
    config.linked_repo = Some(repo.id);
  }
  if let Some(build_args) = &config.build_args {
    environment_vars_from_str(build_args)
      .context("Invalid build_args")?;
  }
  if let Some(secret_args) = &config.secret_args {
    for EnvironmentVar { variable, .. } in
      environment_vars_from_str(secret_args)
        .context("Invalid secret_args")?
    {
      // The secret name is used as a file name on the builder.
      validate_build_secret_name(&variable)
        .context("Invalid secret_args")?;
    }
  }
  if let Some(extra_args) = &mut config.extra_args {
    extra_args.retain(|v| !empty_or_only_spaces(v))
  }
  // These go into the image the attached Deployments run, which is
  // passed to docker on their hosts. Write on the Build must give no
  // way to put anything but an image reference there.
  if let Some(image_name) = &config.image_name
    && !image_name.is_empty()
  {
    validate_image_name(image_name).map_err(|e| {
      bad_request(format!("Invalid image_name | {e:#}"))
    })?;
  }
  if let Some(image_tag) = &config.image_tag
    && !image_tag.is_empty()
  {
    validate_image_tag(image_tag).map_err(|e| {
      bad_request(format!("Invalid image_tag | {e:#}"))
    })?;
  }
  for registry in config.image_registry.iter().flatten() {
    registry.validate().map_err(|e| {
      bad_request(format!("Invalid image_registry | {e:#}"))
    })?;
  }
  Ok(())
}

/// The Build state as computed for the build list items,
/// from the in memory action states / state cache.
pub async fn get_build_state(id: &String) -> BuildState {
  if action_states()
    .build
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.building))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
  {
    return BuildState::Building;
  }
  build_state_cache().get(id).await.unwrap_or_default()
}

/// The runs a Build's state is read from: its latest two builds, as
/// a cancelled one gives the state of the one before it
/// ([state_deciding_run])...
pub const BUILD_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Build,
  operations: &[Operation::RunBuild],
  latest: 2,
  complete_only: false,
};

/// ... and its latest cancel, which tells whether the latest build
/// was cancelled.
pub const BUILD_CANCELS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Build,
  operations: &[Operation::CancelBuild],
  latest: 1,
  complete_only: false,
};

async fn get_build_state_from_db(id: &str) -> BuildState {
  async {
    let (builds, cancels) =
      tokio::try_join!(BUILD_RUNS.read(id), BUILD_CANCELS.read(id))?;
    let state = build_state(state_deciding_run(
      latest_two(&builds),
      cancels.first(),
      Operation::RunBuild,
    ));
    anyhow::Ok(state)
  }
  .await
  .inspect_err(|e| {
    warn!("failed to get build state for {id} | {e:#}")
  })
  .unwrap_or(BuildState::Unknown)
}

/// The state the run deciding it gives a Build.
fn build_state(deciding_run: Option<&UpdateRun>) -> BuildState {
  match deciding_run {
    Some(build) if !build.success => BuildState::Failed,
    // No build update ever, should be fine
    _ => BuildState::Ok,
  }
}

/// The run whose result gives a Build's (or a Repo's) state, from
/// its latest two runs (newest first) and its latest cancel: the
/// latest run, unless a successful cancel started after it, which
/// cancelled it when it is a `cancellable` run. Then the run before
/// it gives the state, rather than the run the user stopped.
/// A cancel which failed (eg. nothing was building) cancelled
/// nothing. `None` when there is no run to go by.
pub(super) fn state_deciding_run<'a>(
  [latest, previous]: [Option<&'a UpdateRun>; 2],
  cancel: Option<&UpdateRun>,
  cancellable: Operation,
) -> Option<&'a UpdateRun> {
  let latest = latest?;
  match cancel {
    Some(cancel)
      if latest.operation == cancellable
        && cancel.success
        && cancel.start_ts > latest.start_ts =>
    {
      previous
    }
    _ => Some(latest),
  }
}

/// The latest two of `runs` (newest first), as [state_deciding_run]
/// takes them. Taken from the front: a single run is the latest one.
pub(super) fn latest_two(
  runs: &[UpdateRun],
) -> [Option<&UpdateRun>; 2] {
  [runs.first(), runs.get(1)]
}

#[cfg(test)]
mod tests {
  use super::*;

  fn run(
    operation: Operation,
    start_ts: i64,
    success: bool,
  ) -> UpdateRun {
    UpdateRun {
      operation,
      start_ts,
      success,
      ..Default::default()
    }
  }

  /// A run which went to its end has its state recorded from its
  /// Update, without a query. It must be the state a refresh
  /// reads back for it.
  #[test]
  fn finished_run_state_matches_the_refresh() {
    let earlier_cancel = run(Operation::CancelBuild, 1, true);
    let previous = run(Operation::RunBuild, 2, false);
    for success in [true, false] {
      let finished = run(Operation::RunBuild, 3, success);
      for cancel in [None, Some(&earlier_cancel)] {
        for previous in [None, Some(&previous)] {
          let deciding = state_deciding_run(
            [Some(&finished), previous],
            cancel,
            Operation::RunBuild,
          );
          assert_eq!(
            build_state(Some(&finished)),
            build_state(deciding)
          );
        }
      }
      assert_eq!(
        build_state(Some(&finished)),
        if success {
          BuildState::Ok
        } else {
          BuildState::Failed
        }
      );
    }
  }

  #[test]
  fn cancelled_run_gives_the_state_of_the_one_before() {
    let deciding = |latest: Option<&UpdateRun>,
                    previous: Option<&UpdateRun>,
                    cancel: Option<&UpdateRun>| {
      state_deciding_run(
        [latest, previous],
        cancel,
        Operation::BuildRepo,
      )
      .map(|run| (run.start_ts, run.success))
    };
    let ok_build = run(Operation::BuildRepo, 1, true);
    let cancelled = run(Operation::BuildRepo, 2, false);
    let cancel = run(Operation::CancelRepoBuild, 3, true);

    // Nothing ran yet.
    assert_eq!(deciding(None, None, None), None);
    assert_eq!(deciding(None, None, Some(&cancel)), None);
    // A failed run without a cancel is the state.
    assert_eq!(
      deciding(Some(&cancelled), Some(&ok_build), None),
      Some((2, false))
    );
    // A successful cancel after it: the run before it is the state.
    assert_eq!(
      deciding(Some(&cancelled), Some(&ok_build), Some(&cancel)),
      Some((1, true))
    );
    // The first run cancelled: nothing to go by.
    assert_eq!(deciding(Some(&cancelled), None, Some(&cancel)), None);
    // A failed cancel cancelled nothing.
    let failed_cancel = run(Operation::CancelRepoBuild, 3, false);
    assert_eq!(
      deciding(
        Some(&cancelled),
        Some(&ok_build),
        Some(&failed_cancel)
      ),
      Some((2, false))
    );
    // A cancel of an earlier run doesn't apply to a later one.
    let later = run(Operation::BuildRepo, 4, false);
    assert_eq!(
      deciding(Some(&later), Some(&cancelled), Some(&cancel)),
      Some((4, false))
    );
    // Only a build is cancelled, not a clone / pull after it.
    let pull = run(Operation::PullRepo, 2, false);
    assert_eq!(
      deciding(Some(&pull), Some(&ok_build), Some(&cancel)),
      Some((2, false))
    );
  }

  /// It sets the process-wide database client, so run it alone:
  /// `KOMODO_TEST_MONGO_URI=... cargo test -p komodo_core failed_read_keeps -- --ignored`.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn a_failed_read_keeps_the_last_state_on_mongodb() {
    crate::state::init_test_db_client("build_state_failed_read")
      .await;
    let build = Build {
      id: database::bson::oid::ObjectId::new().to_hex(),
      name: "build".into(),
      ..Default::default()
    };
    let client = db_client();
    client.builds.insert_one(&build).await.unwrap();
    let state = || async {
      refresh_build_state_cache().await;
      get_build_state(&build.id).await
    };
    let run = |success: bool, start_ts: i64| Update {
      target: ResourceTarget::Build(build.id.clone()),
      operation: Operation::RunBuild,
      start_ts,
      success,
      ..Default::default()
    };
    // The latest run (a string sorts after every number),
    // which fails to deserialize.
    let updates = client.updates.clone_with_type::<Document>();
    let unreadable = doc! {
      "target": { "type": "Build", "id": &build.id },
      "operation": "RunBuild",
      "start_ts": "unreadable",
    };

    // Never read: there is no state to keep.
    updates.insert_one(&unreadable).await.unwrap();
    assert_eq!(state().await, BuildState::Unknown);

    updates.delete_one(unreadable.clone()).await.unwrap();
    client.updates.insert_one(run(false, 1)).await.unwrap();
    assert_eq!(state().await, BuildState::Failed);

    updates.insert_one(&unreadable).await.unwrap();
    client.updates.insert_one(run(true, 2)).await.unwrap();
    assert_eq!(state().await, BuildState::Failed);

    updates.delete_one(unreadable).await.unwrap();
    assert_eq!(state().await, BuildState::Ok);
  }
}
