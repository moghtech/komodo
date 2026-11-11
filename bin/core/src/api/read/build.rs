use std::collections::HashMap;

use anyhow::Context;
use async_timing_util::unix_timestamp_ms;
use database::mungos::{
  find::find_collect,
  mongodb::{
    bson::{Document, doc},
    options::FindOptions,
  },
};
use futures_util::TryStreamExt;
use komodo_client::{
  api::read::*,
  entities::{
    Operation, Version,
    build::{
      Build, BuildActionState, BuildListItem, BuildSortBy, BuildState,
    },
    permission::PermissionLevel,
    update::UpdateStatus,
  },
};
use mogh_resolver::Resolve;
use serde::Deserialize;

use crate::{
  helpers::{
    contents::{
      FileContentsAccess, FileContentsPermits,
      strip_build_info_contents, user_file_contents_access,
    },
    query::get_all_tags,
    update::UpdateRun,
  },
  permission::{
    cached_resources_for_user, get_check_permissions,
    list_resource_ids_for_user,
  },
  resource,
  state::{
    action_states, all_resources_cache, build_state_cache, db_client,
  },
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetBuild {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Build> {
    let mut build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    resource::secrets::open_or_redact_for_user::<Build>(
      &mut build, user,
    )
    .await?;
    // The (encrypted) dockerfile contents need Write or Inspect on
    // the Build.
    match user_file_contents_access::<Build>(user, &build.id).await? {
      FileContentsAccess::None => {
        strip_build_info_contents(&mut build.info)
      }
      _ => resource::contents::open_info::<Build>(
        &build.id,
        &mut build.info,
      ),
    }
    Ok(build)
  }
}

impl Resolve<ReadArgs> for ListBuilds {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<BuildListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<BuildListItem> =
      match self.sort_by {
        BuildSortBy::Name => resource::ListItemSort::Name,
        BuildSortBy::Source => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .files_on_host
              .cmp(&b.info.files_on_host)
              .then_with(|| {
                a.info.linked_repo_name.cmp(&b.info.linked_repo_name)
              })
              .then_with(|| a.info.repo.cmp(&b.info.repo))
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
        BuildSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    let builds = resource::list_items_for_user::<Build>(
      self.query,
      resource::ListItemsQueryOptions {
        limit,
        page: self.page,
        sort_desc: self.sort_desc,
        sort_by,
      },
      user,
      PermissionLevel::Read.into(),
      &all_tags,
      |build| states.is_empty() || states.contains(&build.info.state),
    )
    .await?;
    Ok(builds)
  }
}

impl Resolve<ReadArgs> for ListFullBuilds {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullBuildsResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let mut resources =
      resource::list_full_for_user_filtered::<Build, _>(
        self.query,
        limit,
        self.page,
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |build| {
          let states = states.clone();
          async move {
            if states.is_empty()
              || states
                .contains(&resource::get_build_state(&build.id).await)
            {
              Some(build)
            } else {
              None
            }
          }
        },
      )
      .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Build>(
      &mut resources,
      user,
    );
    // The (encrypted) dockerfile contents need Write or Inspect on
    // the Build.
    if user.admin {
      for build in &mut resources {
        resource::contents::open_info::<Build>(
          &build.id,
          &mut build.info,
        );
      }
    } else {
      let mut permits =
        FileContentsPermits::load::<Build>(user).await?;
      for build in &mut resources {
        match permits.access::<Build>(build).await? {
          FileContentsAccess::None => {
            strip_build_info_contents(&mut build.info)
          }
          _ => resource::contents::open_info::<Build>(
            &build.id,
            &mut build.info,
          ),
        }
      }
    }
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetBuildActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<BuildActionState> {
    let build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .build
      .get(&build.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetBuildsSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetBuildsSummaryResponse> {
    let all = all_resources_cache().load_full();
    let builds = cached_resources_for_user::<Build>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let mut res = GetBuildsSummaryResponse::default();

    let cache = build_state_cache();
    let action_states = action_states();

    for build in builds {
      res.total += 1;

      match (
        cache.get(&build.id).await.unwrap_or_default(),
        action_states
          .build
          .get(&build.id)
          .await
          .unwrap_or_default()
          .get()?,
      ) {
        (_, action_states) if action_states.building => {
          res.building += 1;
        }
        (BuildState::Ok, _) => res.ok += 1,
        (BuildState::Failed, _) => res.failed += 1,
        (BuildState::Unknown, _) => res.unknown += 1,
        // will never come off the cache in the building state, since that comes from action states
        (BuildState::Building, _) => unreachable!(),
      }
    }

    Ok(res)
  }
}

const ONE_DAY_MS: i64 = 86400000;

impl Resolve<ReadArgs> for GetBuildMonthlyStats {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetBuildMonthlyStatsResponse> {
    let curr_ts = unix_timestamp_ms() as i64;
    let next_day = curr_ts - curr_ts % ONE_DAY_MS + ONE_DAY_MS;

    let close_ts =
      next_day - (self.page as i64).saturating_mul(30 * ONE_DAY_MS);
    let open_ts = close_ts - 30 * ONE_DAY_MS;

    let mut filter = doc! {
      "start_ts": {
        "$gte": open_ts,
        "$lt": close_ts
      },
      "operation": Operation::RunBuild.to_string(),
    };
    // Only aggregate builds the user is allowed to read.
    // `None` means the user can read all builds.
    if let Some(build_ids) = list_resource_ids_for_user::<Build>(
      None,
      user,
      PermissionLevel::Read.into(),
    )
    .await?
    {
      filter.insert("target.type", "Build");
      filter.insert("target.id", doc! { "$in": build_ids });
    }

    // Only when each build ran: not their logs (the build output).
    let mut build_updates = db_client()
      .updates
      .clone_with_type::<UpdateRun>()
      .find(filter)
      .projection(UpdateRun::projection())
      .await
      .context("failed to get updates cursor")?;

    let mut days = HashMap::<i64, BuildStatsDay>::with_capacity(32);

    let mut curr = open_ts;

    while curr < close_ts {
      let stats = BuildStatsDay {
        ts: curr as f64,
        ..Default::default()
      };
      days.insert(curr, stats);
      curr += ONE_DAY_MS;
    }

    while let Some(update) = build_updates.try_next().await? {
      if let Some(end_ts) = update.end_ts {
        let day = update.start_ts - update.start_ts % ONE_DAY_MS;
        let entry = days.entry(day).or_default();
        entry.count += 1.0;
        entry.time += ms_to_hour(end_ts - update.start_ts);
      }
    }

    Ok(GetBuildMonthlyStatsResponse::new(
      days.into_values().collect(),
    ))
  }
}

const MS_TO_HOUR_DIVISOR: f64 = 1000.0 * 60.0 * 60.0;
fn ms_to_hour(duration: i64) -> f64 {
  duration as f64 / MS_TO_HOUR_DIVISOR
}

impl Resolve<ReadArgs> for ListBuildVersions {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<BuildVersionResponseItem>> {
    let ListBuildVersions {
      build,
      major,
      minor,
      patch,
      limit,
    } = self;
    let build = get_check_permissions::<Build>(
      &build,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let versions = find_collect(
      &db_client().updates.clone_with_type::<BuildVersionRun>(),
      build_versions_filter(&build.id, major, minor, patch),
      FindOptions::builder()
        .sort(build_versions_sort())
        .limit(limit)
        .projection(doc! { "_id": 0, "version": 1, "start_ts": 1 })
        .build(),
    )
    .await
    .context("failed to pull versions from mongo")?
    .into_iter()
    .filter(|run| !run.version.is_none())
    .map(|run| BuildVersionResponseItem {
      version: run.version,
      ts: run.start_ts,
    })
    .collect();
    Ok(versions)
  }
}

/// What ListBuildVersions reads of a RunBuild Update: its version and
/// start. Not its logs, which hold the build output (megabytes).
#[derive(Deserialize)]
struct BuildVersionRun {
  #[serde(default)]
  version: Version,
  start_ts: i64,
}

/// The successful RunBuilds of the Build with a version (matching
/// the version parts given). The target is matched on its dotted
/// fields: the Updates' `{target.type, target.id, operation,
/// start_ts}` index serves them, sorted by [build_versions_sort],
/// where a match of the embedded `target` document as a whole can
/// use no index (and scanned the Updates, logs and all).
fn build_versions_filter(
  build_id: &str,
  major: Option<i32>,
  minor: Option<i32>,
  patch: Option<i32>,
) -> Document {
  let mut filter = doc! {
    "target.type": "Build",
    "target.id": build_id,
    "operation": Operation::RunBuild.as_ref(),
    "status": UpdateStatus::Complete.as_ref(),
    "success": true,
    // Version 0.0.0 (none) isn't stored. Filtered in the query, so
    // the limit counts only versions.
    "version": { "$exists": true },
  };
  if let Some(major) = major {
    filter.insert("version.major", major);
  }
  if let Some(minor) = minor {
    filter.insert("version.minor", minor);
  }
  if let Some(patch) = patch {
    filter.insert("version.patch", patch);
  }
  filter
}

/// Latest first, along the index.
fn build_versions_sort() -> Document {
  doc! { "start_ts": -1 }
}

impl Resolve<ReadArgs> for ListCommonBuildExtraArgs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListCommonBuildExtraArgsResponse> {
    Ok(
      super::list_common_config_strings::<Build>(
        self.query,
        user,
        |config| config.extra_args,
      )
      .await?,
    )
  }
}

#[cfg(test)]
mod tests {
  use database::bson;
  use komodo_client::entities::update::Update;

  use crate::helpers::index_use;

  use super::*;

  /// The versions are read along an index of the Updates.
  #[test]
  fn build_versions_are_read_along_an_index() {
    let filter =
      build_versions_filter("build-id", Some(1), None, None);
    assert!(index_use::serves::<Update>(
      &filter,
      &build_versions_sort()
    ));
    assert!(!filter.contains_key("target"));
    assert_eq!(filter.get_str("target.id"), Ok("build-id"));
    assert_eq!(filter.get_i32("version.major"), Ok(1));
    assert!(!filter.contains_key("version.minor"));
  }

  /// By a real MongoDB's query planner: ListBuildVersions reads
  /// along the run index, no sort in memory, where the shape it had
  /// (the embedded `target`, by `_id`) had no index serving it.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn build_versions_use_the_run_index_on_mongodb() {
    let db = index_use::live_updates("build_versions").await;
    let planned = async |filter, sort| {
      index_use::planned_index(&db, "Update", filter, sort).await
    };
    assert_eq!(
      planned(
        build_versions_filter("b2", Some(1), Some(2), None),
        build_versions_sort()
      )
      .await
      .as_deref(),
      Some(index_use::RUN_INDEX)
    );
    assert_eq!(
      planned(
        doc! {
          "target": { "type": "Build", "id": "b2" },
          "operation": "RunBuild",
          "status": "Complete",
          "success": true,
        },
        doc! { "_id": -1 },
      )
      .await,
      None
    );
    db.drop().await.unwrap();
  }

  /// A projected RunBuild (version and start only) is read, and one
  /// without a version stored reads as none.
  #[test]
  fn build_versions_are_read_without_the_logs() {
    let run: BuildVersionRun = bson::from_document(doc! {
      "version": { "major": 1, "minor": 2, "patch": 3 },
      "start_ts": 7_i64,
    })
    .unwrap();
    assert_eq!(
      (run.version, run.start_ts),
      (
        Version {
          major: 1,
          minor: 2,
          patch: 3
        },
        7
      )
    );
    let run: BuildVersionRun =
      bson::from_document(doc! { "start_ts": 8_i64 }).unwrap();
    assert!(run.version.is_none());
  }
}
