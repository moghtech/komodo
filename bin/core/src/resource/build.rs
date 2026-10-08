use std::time::Duration;

use anyhow::Context;
use database::encryption::FieldId;
use database::mungos::{
  find::find_collect,
  mongodb::{Collection, bson::doc, options::FindOptions},
};
use formatting::format_serror;
use indexmap::IndexSet;
use komodo_client::{
  api::write::RefreshBuildCache,
  entities::{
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
    user::{User, build_user},
  },
};
use mogh_resolver::Resolve;

use crate::{
  api::write::WriteArgs,
  config::core_config,
  encryption::BUILD_WEBHOOK_SECRET,
  helpers::{
    empty_or_only_spaces, query::get_latest_update, repo_link,
    status::bad_request, validations::validate_build_secret_name,
  },
  permission::get_check_permissions,
  state::{
    action_states, all_resources_cache, build_state_cache, db_client,
  },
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

  fn validated_name(name: &str) -> String {
    to_docker_compatible_name(name)
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().builds
  }

  async fn to_list_item(
    build: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let state = get_build_state(&build.id).await;

    let default_git = (
      build.config.git_provider,
      build.config.repo,
      build.config.branch,
      build.config.git_https,
      String::new(),
    );
    let (git_provider, repo, branch, git_https, linked_repo_name) =
      if build.config.linked_repo.is_empty() {
        default_git
      } else {
        all_resources_cache()
          .load()
          .repos
          .get(&build.config.linked_repo)
          .map(|r| {
            (
              r.config.git_provider.clone(),
              r.config.repo.clone(),
              r.config.branch.clone(),
              r.config.git_https,
              r.name.clone(),
            )
          })
          .unwrap_or(default_git)
      };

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
        repo_link: repo_link(
          &git_provider,
          &repo,
          &branch,
          git_https,
        ),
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
    refresh_build_state_cache().await;
    if let Err(e) = (RefreshBuildCache {
      build: created.name.clone(),
    })
    .resolve(&WriteArgs {
      user: build_user().to_owned(),
    })
    .await
    {
      update.push_error_log(
        "Refresh build cache",
        format_serror(&e.error.context("The build cache has failed to refresh. This may be due to a misconfiguration of the Build").into())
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
    _resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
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
    let builds = find_collect(&db_client().builds, None, None)
      .await
      .context("failed to get builds from db")?;
    let cache = build_state_cache();
    for build in builds {
      let state = get_build_state_from_db(&build.id).await;
      cache.insert(build.id, state).await;
    }
    anyhow::Ok(())
  }
  .await
  .inspect_err(|e| {
    error!("failed to refresh build state cache | {e:#}")
  });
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

async fn get_build_state_from_db(id: &str) -> BuildState {
  async {
    let ([latest, previous], cancel) = tokio::try_join!(
      latest_2_build_updates(id),
      get_latest_update(
        ResourceTargetVariant::Build,
        id,
        Operation::CancelBuild
      ),
    )?;
    let state = match state_deciding_run(
      [latest.as_ref(), previous.as_ref()],
      cancel.as_ref(),
      Operation::RunBuild,
    ) {
      Some(build) if !build.success => BuildState::Failed,
      // No build update ever, should be fine
      _ => BuildState::Ok,
    };
    anyhow::Ok(state)
  }
  .await
  .inspect_err(|e| {
    warn!("failed to get build state for {id} | {e:#}")
  })
  .unwrap_or(BuildState::Unknown)
}

/// The run whose result gives a Build's (or a Repo's) state, from
/// its latest two runs (newest first) and its latest cancel: the
/// latest run, unless a successful cancel started after it, which
/// cancelled it when it is a `cancellable` run. Then the run before
/// it gives the state, rather than the run the user stopped.
/// A cancel which failed (eg. nothing was building) cancelled
/// nothing. `None` when there is no run to go by.
pub(super) fn state_deciding_run<'a>(
  [latest, previous]: [Option<&'a Update>; 2],
  cancel: Option<&Update>,
  cancellable: Operation,
) -> Option<&'a Update> {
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

/// The latest two builds, newest first.
async fn latest_2_build_updates(
  id: &str,
) -> anyhow::Result<[Option<Update>; 2]> {
  let mut builds = find_collect(
    &db_client().updates,
    doc! {
      "target.type": "Build",
      "target.id": id,
      "operation": "RunBuild"
    },
    FindOptions::builder()
      .sort(doc! { "start_ts": -1 })
      .limit(2)
      .build(),
  )
  .await
  .context("failed to query for latest updates")?
  // Taken from the front: a single build is the latest one.
  .into_iter();
  Ok([builds.next(), builds.next()])
}

#[cfg(test)]
mod tests {
  use super::*;

  fn run(
    operation: Operation,
    start_ts: i64,
    success: bool,
  ) -> Update {
    Update {
      operation,
      start_ts,
      success,
      ..Default::default()
    }
  }

  #[test]
  fn cancelled_run_gives_the_state_of_the_one_before() {
    let deciding = |latest: Option<&Update>,
                    previous: Option<&Update>,
                    cancel: Option<&Update>| {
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
}
