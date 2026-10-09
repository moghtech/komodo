use std::collections::HashMap;

use formatting::{Color, bold, colored, muted};
use komodo_client::entities::{
  ResourceTargetVariant,
  action::Action,
  alerter::Alerter,
  build::Build,
  builder::Builder,
  deployment::Deployment,
  procedure::{PartialProcedureConfig, Procedure},
  repo::Repo,
  server::Server,
  stack::Stack,
  swarm::Swarm,
  sync::ResourceSync,
  tag::Tag,
  toml::ResourceToml,
  user::sync_user,
};
use partial_derive2::MaybeNone;

use crate::{
  resource::{
    KomodoResource, ResourceMetaUpdate, with_deferred_cache_refresh,
  },
  sync::{ToUpdateItem, execute::run_update_meta},
};

use super::{
  ResourceSyncTrait, SyncUpdates,
  execute::{ExecuteResourceSync, UpdatesLog},
  include_resource_by_resource_type_and_name,
  include_resource_by_tags,
};

impl ResourceSyncTrait for Server {}
impl ExecuteResourceSync for Server {}

impl ResourceSyncTrait for Swarm {}
impl ExecuteResourceSync for Swarm {}

impl ResourceSyncTrait for Deployment {}
impl ExecuteResourceSync for Deployment {}

impl ResourceSyncTrait for Stack {}
impl ExecuteResourceSync for Stack {}

impl ResourceSyncTrait for Build {
  fn validate_diff(diff: &mut Self::ConfigDiff) {
    if let Some((_, to)) = &diff.version {
      // When setting a build back to "latest" version,
      // Don't actually set version to None.
      // You can do this on the db, or set it to 0.0.1
      if to.is_none() {
        diff.version = None;
      }
    }
  }
}
impl ExecuteResourceSync for Build {}

impl ResourceSyncTrait for Repo {}
impl ExecuteResourceSync for Repo {}

impl ResourceSyncTrait for Alerter {}
impl ExecuteResourceSync for Alerter {}

impl ResourceSyncTrait for Builder {}
impl ExecuteResourceSync for Builder {}

impl ResourceSyncTrait for Action {}
impl ExecuteResourceSync for Action {}

impl ResourceSyncTrait for ResourceSync {
  fn include_resource(
    name: &String,
    config: &Self::Config,
    match_resource_type: Option<ResourceTargetVariant>,
    match_resources: Option<&[String]>,
    resource_tags: &[String],
    id_to_tags: &HashMap<String, Tag>,
    match_tags: &[String],
  ) -> bool {
    if !include_resource_by_resource_type_and_name::<ResourceSync>(
      match_resource_type,
      match_resources,
      name,
    ) || !include_resource_by_tags(
      resource_tags,
      id_to_tags,
      match_tags,
    ) {
      return false;
    }
    // don't include fresh sync
    let contents_empty = config.file_contents.is_empty();
    if contents_empty
      && !config.files_on_host
      && config.repo.is_empty()
      && config.linked_repo.is_empty()
    {
      return false;
    }
    // The file contents MUST be empty
    contents_empty &&
    // The sync must be files on host mode OR git repo mode
    (config.files_on_host || !config.repo.is_empty() || !config.linked_repo.is_empty())
  }

  fn include_resource_partial(
    name: &String,
    config: &Self::PartialConfig,
    match_resource_type: Option<ResourceTargetVariant>,
    match_resources: Option<&[String]>,
    resource_tags: &[String],
    id_to_tags: &HashMap<String, Tag>,
    match_tags: &[String],
  ) -> bool {
    if !include_resource_by_resource_type_and_name::<ResourceSync>(
      match_resource_type,
      match_resources,
      name,
    ) || !include_resource_by_tags(
      resource_tags,
      id_to_tags,
      match_tags,
    ) {
      return false;
    }
    // don't include fresh sync
    let contents_empty = config
      .file_contents
      .as_ref()
      .map(String::is_empty)
      .unwrap_or(true);
    let files_on_host = config.files_on_host.unwrap_or_default();
    if contents_empty
      && !files_on_host
      && config.repo.as_ref().map(String::is_empty).unwrap_or(true)
      && config
        .linked_repo
        .as_ref()
        .map(String::is_empty)
        .unwrap_or(true)
    {
      return false;
    }
    // The file contents MUST be empty
    contents_empty &&
    // The sync must be files on host mode OR git repo mode
    (files_on_host || !config.repo.as_deref().unwrap_or_default().is_empty() || !config.linked_repo.as_deref().unwrap_or_default().is_empty())
  }
}

impl ExecuteResourceSync for ResourceSync {}

impl ResourceSyncTrait for Procedure {}

impl ExecuteResourceSync for Procedure {
  async fn execute_sync_updates(
    SyncUpdates {
      to_create,
      to_update,
    }: SyncUpdates<Self::PartialConfig>,
  ) -> UpdatesLog {
    if to_create.is_empty() && to_update.is_empty() {
      return UpdatesLog::default();
    }

    // One all resources cache reload for the pass, not one per write.
    with_deferred_cache_refresh(async {
      let mut failures = 0;
      let mut log =
        format!("running updates on {}s", Self::resource_type());

      // The meta doesn't depend on other Procedures existing,
      // so it is applied once, not on every retry pass below.
      for ToUpdateItem {
        id,
        resource,
        update_description,
        update_template,
        update_tags,
      } in &to_update
      {
        let meta = ResourceMetaUpdate {
          description: update_description
            .then(|| resource.description.clone()),
          template: update_template.then_some(resource.template),
          tags: update_tags.then(|| resource.tags.clone()),
        };
        if !meta.is_none() {
          run_update_meta::<Procedure>(
            id.clone(),
            &resource.name,
            meta,
            &mut log,
            &mut failures,
          )
          .await;
        }
      }

      let writes =
        to_update
          .into_iter()
          .filter(|item| !item.resource.config.is_none())
          .map(|item| ProcedureWrite::Update(Box::new(item)))
          .chain(to_create.into_iter().map(|resource| {
            ProcedureWrite::Create(Box::new(resource))
          }))
          .collect::<Vec<_>>();

      let (applied, failed) =
        apply_with_retries(writes, apply_procedure_write).await;

      for (lines, meta_failures) in applied {
        log.push_str(&lines);
        failures += meta_failures;
      }

      for (write, e) in failed {
        failures += 1;
        let (verb, name) = match &write {
          ProcedureWrite::Update(item) => {
            ("update", &item.resource.name)
          }
          ProcedureWrite::Create(resource) => {
            ("create", &resource.name)
          }
        };
        log.push_str(&format!(
          "\n{}: failed to {verb} {} '{}' | {e:#}",
          colored("ERROR", Color::Red),
          Self::resource_type(),
          bold(name)
        ));
      }

      UpdatesLog::new("Update Procedures", log, failures)
    })
    .await
  }
}

enum ProcedureWrite {
  Update(Box<ToUpdateItem<PartialProcedureConfig>>),
  Create(Box<ResourceToml<PartialProcedureConfig>>),
}

/// Applies one Procedure create / update. Gives back the log lines
/// (and how many meta updates of a create failed), or the write with
/// its error, to be retried.
async fn apply_procedure_write(
  write: ProcedureWrite,
) -> Result<(String, usize), (ProcedureWrite, anyhow::Error)> {
  let mut log = String::new();
  let mut meta_failures = 0;
  match &write {
    ProcedureWrite::Update(item) => {
      let ToUpdateItem { id, resource, .. } = item.as_ref();
      if let Err(e) = crate::resource::update::<Procedure>(
        id,
        resource.config.clone(),
        sync_user(),
      )
      .await
      {
        return Err((write, e));
      }
      log.push_str(&format!(
        "\n{}: {} '{}' updated",
        muted("INFO"),
        Procedure::resource_type(),
        bold(&resource.name)
      ));
    }
    ProcedureWrite::Create(resource) => {
      let id = match crate::resource::create::<Procedure>(
        &resource.name,
        resource.config.clone(),
        None,
        sync_user(),
      )
      .await
      {
        Ok(created) => created.id,
        Err(e) => return Err((write, e.error)),
      };
      run_update_meta::<Procedure>(
        id,
        &resource.name,
        ResourceMetaUpdate {
          description: Some(resource.description.clone()),
          template: Some(resource.template),
          tags: Some(resource.tags.clone()),
        },
        &mut log,
        &mut meta_failures,
      )
      .await;
      log.push_str(&format!(
        "\n{}: {} {} '{}'",
        muted("INFO"),
        colored("created", Color::Green),
        Procedure::resource_type(),
        bold(&resource.name)
      ));
    }
  }
  Ok((log, meta_failures))
}

/// Applies each item with `apply`, and the failed ones again as long
/// as a pass applies anything: a Procedure stage can name another
/// Procedure the same sync creates, which validates only once that
/// one exists. A pass which applies nothing can't make another pass
/// go differently, so the errors left then are final (eg. a refused
/// stage, or a stage target which doesn't exist at all). Returns the
/// outputs of the applied items, in the order they applied, and the
/// items left with their error.
async fn apply_with_retries<T, O, E, Fut>(
  mut items: Vec<T>,
  mut apply: impl FnMut(T) -> Fut,
) -> (Vec<O>, Vec<(T, E)>)
where
  Fut: Future<Output = Result<O, (T, E)>>,
{
  let mut applied = Vec::new();
  loop {
    let count = items.len();
    let mut failed = Vec::new();
    for item in items {
      match apply(item).await {
        Ok(output) => applied.push(output),
        Err(failure) => failed.push(failure),
      }
    }
    if failed.is_empty() || failed.len() == count {
      return (applied, failed);
    }
    items = failed.into_iter().map(|(item, _)| item).collect();
  }
}

#[cfg(test)]
mod tests {
  use std::collections::{HashMap, HashSet};

  use super::*;

  #[tokio::test]
  async fn retries_only_while_a_pass_makes_progress() {
    // Each needs the one it names to exist first,
    // listed so only one more applies per pass.
    let needs = HashMap::from([("c", "b"), ("b", "a")]);
    let mut applied = HashSet::new();
    let mut attempts = 0;
    let (outputs, failed) = apply_with_retries(
      vec!["c", "b", "a", "refused"],
      |name: &'static str| {
        attempts += 1;
        let res = if name == "refused" {
          Err((name, "stage refused"))
        } else {
          match needs.get(name) {
            Some(need) if !applied.contains(need) => {
              Err((name, "stage target not found"))
            }
            _ => {
              applied.insert(name);
              Ok(name)
            }
          }
        };
        async move { res }
      },
    )
    .await;
    assert_eq!(outputs, ["a", "b", "c"]);
    // The error which never resolves is kept, with its reason,
    // and stops the retries after the first pass without progress.
    assert_eq!(failed, [("refused", "stage refused")]);
    assert_eq!(attempts, 4 + 3 + 2 + 1);
  }
}
