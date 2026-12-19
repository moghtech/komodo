use std::collections::HashMap;

use formatting::{Color, bold, colored, muted};
use futures_util::future::BoxFuture;
use komodo_client::entities::{
  ResourceTargetVariant, tag::Tag, toml::ResourceToml, update::Log,
  user::sync_user,
};
use partial_derive2::MaybeNone;

use crate::resource::{
  ResourceMetaUpdate, with_deferred_cache_refresh,
};

use super::{
  ResourceSyncTrait, SyncDeltas, SyncUpdates, ToUpdateItem,
  deltas::{ResourceDeltas, compute_deltas},
};

/// Gets all the resources to update. For use in sync execution.
pub async fn get_updates_for_execution<
  Resource: ResourceSyncTrait,
>(
  resources: Vec<ResourceToml<Resource::PartialConfig>>,
  delete: bool,
  match_resource_type: Option<ResourceTargetVariant>,
  match_resources: Option<&[String]>,
  id_to_tags: &HashMap<String, Tag>,
  match_tags: &[String],
) -> anyhow::Result<SyncDeltas<Resource::PartialConfig>> {
  compute_deltas::<Resource>(
    resources,
    delete,
    match_resource_type,
    match_resources,
    id_to_tags,
    match_tags,
  )
  .await
  .map(ResourceDeltas::into_sync_deltas)
}

/// What a create / update pass of a RunSync did: its log, and how
/// many of its writes failed ([SyncPasses] holds the deletes and
/// deploys back after any).
#[derive(Default)]
pub struct UpdatesLog {
  pub log: Option<Log>,
  pub failures: usize,
}

impl UpdatesLog {
  /// The pass's `log` under `stage`, an error log when a write failed.
  pub fn new(
    stage: &str,
    log: String,
    failures: usize,
  ) -> UpdatesLog {
    let log = if failures > 0 {
      Log::error(stage, log)
    } else {
      Log::simple(stage, log)
    };
    UpdatesLog {
      log: Some(log),
      failures,
    }
  }
}

/// The passes of a RunSync which write: the create / update passes in
/// dependency order, then the delete passes in reverse dependency
/// order, then the deploys. Built before any runs (each pass is a
/// future, which does nothing until awaited).
pub struct SyncPasses<'a> {
  pub updates: Vec<BoxFuture<'a, UpdatesLog>>,
  pub deletes: Vec<BoxFuture<'a, Option<Log>>>,
  /// How many resources, Variables and User Groups `deletes` delete.
  pub deletes_pending: usize,
  pub deploys: BoxFuture<'a, Vec<Log>>,
  /// How many Deployments / Stacks `deploys` deploys.
  pub deploys_pending: usize,
}

impl SyncPasses<'_> {
  /// Runs the create / update passes, then the deletes and deploys
  /// only if none of their writes failed (K3-21). In a sync file a
  /// rename or a move is "declare the new one, drop the old one", so
  /// running the deletes after a failed create left only the deletion:
  /// the old container destroyed, its replacement missing. Held back,
  /// they are logged as an error, and apply on a run without failures.
  pub async fn run(self, logs: &mut Vec<Log>) {
    let mut failures = 0;
    for pass in self.updates {
      let pass = pass.await;
      failures += pass.failures;
      logs.extend(pass.log);
    }
    if failures > 0 {
      logs.extend(held_back(
        failures,
        self.deletes_pending,
        self.deploys_pending,
      ));
      return;
    }
    for pass in self.deletes {
      logs.extend(pass.await);
    }
    logs.extend(self.deploys.await);
  }
}

/// The log of the deletes / deploys held back after `failures`
/// create / update failures, if any were pending.
fn held_back(
  failures: usize,
  deletes: usize,
  deploys: usize,
) -> Option<Log> {
  if deletes == 0 && deploys == 0 {
    return None;
  }
  let failures = format!(
    "{failures} create / update {}",
    if failures == 1 { "failure" } else { "failures" }
  );
  let mut log = String::new();
  for (pending, what) in [(deletes, "deletes"), (deploys, "deploys")]
  {
    if pending > 0 {
      log.push_str(&format!(
        "{}: {what} held back: {failures} ({pending} not run)\n",
        colored("ERROR", Color::Red),
      ));
    }
  }
  log.push_str(&format!(
    "{}: they apply on a run without failures, once the ones above \
    are fixed",
    muted("INFO"),
  ));
  Some(Log::error("Held Back", log))
}

pub trait ExecuteResourceSync: ResourceSyncTrait {
  /// Runs only the creates / updates. Deletes are a separate pass,
  /// see [ExecuteResourceSync::execute_sync_deletes].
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

      for resource in to_create {
        let name = resource.name.clone();
        let id = match crate::resource::create::<Self>(
          &resource.name,
          resource.config,
          None,
          sync_user(),
        )
        .await
        .map_err(|e| e.error)
        {
          Ok(resource) => resource.id,
          Err(e) => {
            failures += 1;
            log.push_str(&format!(
              "\n{}: failed to create {} '{}' | {e:#}",
              colored("ERROR", Color::Red),
              Self::resource_type(),
              bold(&name)
            ));
            continue;
          }
        };
        run_update_meta::<Self>(
          id.clone(),
          &name,
          ResourceMetaUpdate {
            description: Some(resource.description),
            template: Some(resource.template),
            tags: Some(resource.tags),
          },
          &mut log,
          &mut failures,
        )
        .await;
        log.push_str(&format!(
          "\n{}: {} {} '{}'",
          muted("INFO"),
          colored("created", Color::Green),
          Self::resource_type(),
          bold(&name)
        ));
      }

      for ToUpdateItem {
        id,
        resource,
        update_description,
        update_template,
        update_tags,
      } in to_update
      {
        let name = resource.name.clone();

        let meta = ResourceMetaUpdate {
          description: update_description
            .then(|| resource.description.clone()),
          template: update_template.then_some(resource.template),
          tags: update_tags.then(|| resource.tags.clone()),
        };

        if !meta.is_none() {
          run_update_meta::<Self>(
            id.clone(),
            &name,
            meta,
            &mut log,
            &mut failures,
          )
          .await;
        }

        if !resource.config.is_none() {
          if let Err(e) = crate::resource::update::<Self>(
            &id,
            resource.config,
            sync_user(),
          )
          .await
          {
            failures += 1;
            log.push_str(&format!(
              "\n{}: failed to update config on {} '{}' | {e:#}",
              colored("ERROR", Color::Red),
              Self::resource_type(),
              bold(&name),
            ))
          } else {
            log.push_str(&format!(
              "\n{}: {} {} '{}' configuration",
              muted("INFO"),
              colored("updated", Color::Blue),
              Self::resource_type(),
              bold(&name)
            ));
          }
        }
      }

      let stage = format!("Update {}s", Self::resource_type());
      UpdatesLog::new(&stage, log, failures)
    })
    .await
  }

  /// Runs only the deletes. Used to run deletes after all creates / updates,
  /// in reverse dependency order, so eg. a Deployment is deleted
  /// (destroying its container) before the Server it runs on.
  async fn execute_sync_deletes(
    to_delete: Vec<String>,
  ) -> Option<Log> {
    if to_delete.is_empty() {
      return None;
    }
    // One all resources cache reload for the pass, not one per write.
    with_deferred_cache_refresh(async {
      let mut has_error = false;
      let mut log =
        format!("running deletes on {}s", Self::resource_type());
      for resource in to_delete {
        if let Err(e) =
          crate::resource::delete::<Self>(&resource, sync_user())
            .await
        {
          has_error = true;
          log.push_str(&format!(
            "\n{}: failed to delete {} '{}' | {e:#}",
            colored("ERROR", Color::Red),
            Self::resource_type(),
            bold(&resource),
          ))
        } else {
          log.push_str(&format!(
            "\n{}: {} {} '{}'",
            muted("INFO"),
            colored("deleted", Color::Red),
            Self::resource_type(),
            bold(&resource)
          ));
        }
      }
      let stage = format!("Delete {}s", Self::resource_type());
      Some(if has_error {
        Log::error(&stage, log)
      } else {
        Log::simple(&stage, log)
      })
    })
    .await
  }
}

pub async fn run_update_meta<Resource: ResourceSyncTrait>(
  id: String,
  name: &str,
  meta: ResourceMetaUpdate,
  log: &mut String,
  failures: &mut usize,
) {
  if let Err(e) =
    crate::resource::update_meta::<Resource>(&id, meta, sync_user())
      .await
  {
    *failures += 1;
    log.push_str(&format!(
      "\n{}: failed to update tags on {} '{}' | {:#}",
      colored("ERROR", Color::Red),
      Resource::resource_type(),
      bold(name),
      e
    ))
  } else {
    log.push_str(&format!(
      "\n{}: {} {} '{}' meta",
      muted("INFO"),
      colored("updated", Color::Blue),
      Resource::resource_type(),
      bold(name)
    ));
  }
}

#[cfg(test)]
mod tests {
  use std::sync::{Arc, Mutex};

  use futures_util::FutureExt as _;

  use super::*;

  /// What the passes did, in order.
  type Done = Arc<Mutex<Vec<String>>>;

  fn update(
    done: &Done,
    name: &'static str,
    failures: usize,
  ) -> BoxFuture<'static, UpdatesLog> {
    let done = done.clone();
    async move {
      done.lock().unwrap().push(name.to_string());
      UpdatesLog::new(name, format!("wrote {name}"), failures)
    }
    .boxed()
  }

  fn delete(
    done: &Done,
    name: &'static str,
  ) -> BoxFuture<'static, Option<Log>> {
    let done = done.clone();
    async move {
      done.lock().unwrap().push(format!("delete {name}"));
      Some(Log::simple("Delete", format!("deleted {name}")))
    }
    .boxed()
  }

  fn deploy(done: &Done) -> BoxFuture<'static, Vec<Log>> {
    let done = done.clone();
    async move {
      done.lock().unwrap().push(String::from("deploy"));
      vec![Log::simple("Sync Deploy", String::from("deployed"))]
    }
    .boxed()
  }

  /// A Sync file renaming Deployment `api` to `api-v2` on a new
  /// Server: the old one is in the deletes, the new one in the
  /// creates. The create failing keeps `api` (and its container), and
  /// nothing deploys: the deletes and deploys are held back, logged
  /// as an error, for a run without failures (K3-21).
  #[tokio::test]
  async fn a_failed_rename_keeps_the_old_resource() {
    let done = Done::default();
    let mut logs = Vec::new();
    SyncPasses {
      updates: vec![
        update(&done, "Update Servers", 0),
        update(&done, "Update Deployments", 1),
        update(&done, "Update Procedures", 0),
      ],
      deletes: vec![delete(&done, "Deployment api")],
      deletes_pending: 1,
      deploys: deploy(&done),
      deploys_pending: 1,
    }
    .run(&mut logs)
    .await;
    // Every create / update pass ran, nothing else.
    assert_eq!(
      *done.lock().unwrap(),
      ["Update Servers", "Update Deployments", "Update Procedures"]
    );
    let stages = logs.iter().map(|log| log.stage.as_str());
    assert_eq!(
      stages.collect::<Vec<_>>(),
      [
        "Update Servers",
        "Update Deployments",
        "Update Procedures",
        "Held Back"
      ]
    );
    let held = logs.last().unwrap();
    assert!(!held.success);
    assert!(
      held
        .stderr
        .contains("deletes held back: 1 create / update failure "),
      "{}",
      held.stderr
    );
    assert!(
      held.stderr.contains("deploys held back"),
      "{}",
      held.stderr
    );
  }

  /// Without a failure the deletes run after every create / update,
  /// then the deploys.
  #[tokio::test]
  async fn the_deletes_and_deploys_run_after_clean_updates() {
    let done = Done::default();
    let mut logs = Vec::new();
    SyncPasses {
      updates: vec![
        update(&done, "Update Servers", 0),
        update(&done, "Update Deployments", 0),
      ],
      deletes: vec![
        delete(&done, "Deployment api"),
        delete(&done, "Server old"),
      ],
      deletes_pending: 2,
      deploys: deploy(&done),
      deploys_pending: 1,
    }
    .run(&mut logs)
    .await;
    assert_eq!(
      *done.lock().unwrap(),
      [
        "Update Servers",
        "Update Deployments",
        "delete Deployment api",
        "delete Server old",
        "deploy"
      ]
    );
    assert!(logs.iter().all(|log| log.success));
  }

  /// Only what was pending is named, with the number of failures.
  #[test]
  fn held_back_names_what_did_not_run() {
    assert!(held_back(2, 0, 0).is_none());
    let log = held_back(2, 3, 0).unwrap();
    assert!(
      log
        .stderr
        .contains("deletes held back: 2 create / update failures"),
      "{}",
      log.stderr
    );
    assert!(log.stderr.contains("(3 not run)"), "{}", log.stderr);
    assert!(!log.stderr.contains("deploys"), "{}", log.stderr);
  }
}
