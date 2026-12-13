use std::{
  collections::{HashMap, HashSet},
  str::FromStr,
};

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::update_one_by_id,
  mongodb::bson::{doc, oid::ObjectId},
};
use formatting::{Color, colored, format_serror};
use futures_util::FutureExt as _;
use komodo_client::{
  api::{execute::RunSync, write::RefreshResourceSyncPending},
  entities::{
    self, ResourceTarget, ResourceTargetVariant, action::Action,
    alerter::Alerter, build::Build, builder::Builder,
    deployment::Deployment, komodo_timestamp,
    permission::PermissionLevel, procedure::Procedure, repo::Repo,
    server::Server, stack::Stack, swarm::Swarm, sync::ResourceSync,
    update::Update, user::sync_user,
  },
};
use mogh_resolver::Resolve;

use crate::{
  api::write::WriteArgs,
  helpers::{
    all_resources::AllResourcesById, query::get_id_to_tags,
    update::update_update,
  },
  permission::get_check_permissions,
  resource::contents::ensure_opened,
  state::{action_states, db_client},
  sync::{
    ResourceSyncTrait, SyncUpdates,
    deploy::{
      SyncDeployParams, build_deploy_cache, deploy_from_cache,
    },
    empty_delete_refusal,
    execute::{
      ExecuteResourceSync, SyncPasses, get_updates_for_execution,
    },
    mask::sync_contents_mask,
    remote::RemoteResources,
    user_groups, variables,
  },
};

use super::ExecuteArgs;

impl Resolve<ExecuteArgs> for RunSync {
  #[instrument(
    "RunSync",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      sync = self.sync,
      resource_type = format!("{:?}", self.resource_type),
      resources = format!("{:?}", self.resources),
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
    let RunSync {
      sync,
      resource_type: match_resource_type,
      resources: match_resources,
    } = self;
    let mut sync = get_check_permissions::<
      entities::sync::ResourceSync,
    >(&sync, user, PermissionLevel::Execute.into())
    .await?;

    // A sync file which failed to decrypt is refused rather than
    // parsed as its ciphertext.
    ensure_opened::<ResourceSync>(&mut sync.config)?;

    let repo = if !sync.config.files_on_host
      && !sync.config.linked_repo.is_empty()
    {
      crate::resource::get::<Repo>(&sync.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    // get the action state for the sync (or insert default).
    let action_state =
      action_states().sync.get_or_insert_default(&sync.id).await;

    // This will set action state back to default when dropped.
    // Will also check to ensure sync not already busy before updating.
    let action_guard =
      action_state.update(|state| state.syncing = true)?;

    let mut update = update.clone();

    // Send update here for FE to recheck action state
    update_update(update.clone()).await?;

    let RemoteResources {
      resources,
      logs,
      hash,
      message,
      file_errors,
      ..
    } =
      crate::sync::remote::get_remote_resources(&sync, repo.as_ref())
        .await
        .context("failed to get remote resources")?;

    update.logs.extend(logs);
    update_update(update.clone()).await?;

    if !file_errors.is_empty() {
      return Err(
        anyhow!("Found file errors. Cannot execute sync.").into(),
      );
    }

    let resources = match resources {
      Ok(resources) => resources,
      // The parse error can quote the (UI defined) file contents,
      // the secrets are masked as in the contents for the log.
      Err(e) => {
        let mask = sync_contents_mask(&sync.config.file_contents)
          .await
          .context(
            "Failed to load secrets to mask the parse error",
          )?;
        return Err(anyhow!(mask.mask(&format!("{e:#}"))).into());
      }
    };

    // A delete pass over files which declare nothing the Sync manages
    // would delete everything it includes (K3-3): refused, the rest
    // of the run goes on.
    let mut delete = sync.config.managed || sync.config.delete;
    if let Some(refusal) =
      empty_delete_refusal(&sync.config, &resources)
    {
      update.push_error_log("Delete Pass Refused", refusal);
      delete = false;
    }

    let id_to_tags = get_id_to_tags(None).await?;
    let all_resources = AllResourcesById::load().await?;
    // Convert all match_resources to names
    let match_resources = match_resources.map(|resources| {
      resources
        .into_iter()
        .filter_map(|name_or_id| {
          let Some(resource_type) = match_resource_type else {
            return Some(name_or_id);
          };
          macro_rules! resolve_id_to_name {
            ($(($Variant:ident, $field:ident)),* $(,)?) => {
              match ObjectId::from_str(&name_or_id) {
                Ok(_) => match resource_type {
                  $(
                    ResourceTargetVariant::$Variant => all_resources
                      .$field
                      .get(&name_or_id)
                      .map(|r| r.name.clone()),
                  )*
                  ResourceTargetVariant::System => None,
                },
                Err(_) => Some(name_or_id),
              }
            };
          }
          // New resource types need to be added here manually.
          resolve_id_to_name!(
            (Server, servers),
            (Swarm, swarms),
            (Stack, stacks),
            (Deployment, deployments),
            (Build, builds),
            (Repo, repos),
            (Procedure, procedures),
            (Action, actions),
            (ResourceSync, syncs),
            (Builder, builders),
            (Alerter, alerters),
          )
        })
        .collect::<Vec<_>>()
    });

    // The full (unfiltered) maps are used to build the deploy cache,
    // so 'after' dependencies resolve and existing resources
    // are never mistaken for "deploy on creation".
    let deployments_by_name = all_resources
      .deployments
      .values()
      .map(|deployment| (deployment.name.clone(), deployment.clone()))
      .collect::<HashMap<_, _>>();
    let stacks_by_name = all_resources
      .stacks
      .values()
      .map(|stack| (stack.name.clone(), stack.clone()))
      .collect::<HashMap<_, _>>();

    // The names which match the (optional) resource type / names / tags
    // filters. Only these are deployed by a (partial) RunSync.
    let included_deployments = resources
      .deployments
      .iter()
      .filter(|deployment| {
        Deployment::include_resource_partial(
          &deployment.name,
          &deployment.config,
          match_resource_type,
          match_resources.as_deref(),
          &deployment.tags,
          &id_to_tags,
          &sync.config.match_tags,
        )
      })
      .map(|deployment| deployment.name.clone())
      .collect::<HashSet<_>>();
    let included_stacks = resources
      .stacks
      .iter()
      .filter(|stack| {
        Stack::include_resource_partial(
          &stack.name,
          &stack.config,
          match_resource_type,
          match_resources.as_deref(),
          &stack.tags,
          &id_to_tags,
          &sync.config.match_tags,
        )
      })
      .map(|stack| stack.name.clone())
      .collect::<HashSet<_>>();

    let deploy_cache: Vec<_> = build_deploy_cache(SyncDeployParams {
      deployments: &resources.deployments,
      deployment_map: &deployments_by_name,
      stacks: &resources.stacks,
      stack_map: &stacks_by_name,
    })
    .await?
    .into_iter()
    .filter(|entry| match &entry.target {
      ResourceTarget::Deployment(name) => {
        included_deployments.contains(name)
      }
      ResourceTarget::Stack(name) => included_stacks.contains(name),
      _ => false,
    })
    .collect();

    macro_rules! get_deltas {
      ($(($var:ident, $Type:ident, $field:ident)),* $(,)?) => {
        $(
          let $var = if sync.config.include_resources {
            get_updates_for_execution::<$Type>(
              resources.$field,
              delete,
              match_resource_type,
              match_resources.as_deref(),
              &id_to_tags,
              &sync.config.match_tags,
            )
            .await?
          } else {
            Default::default()
          };
        )*
      };
    }
    // New resource types need to be added here manually.
    get_deltas!(
      (server_deltas, Server, servers),
      (swarm_deltas, Swarm, swarms),
      (stack_deltas, Stack, stacks),
      (deployment_deltas, Deployment, deployments),
      (build_deltas, Build, builds),
      (repo_deltas, Repo, repos),
      (procedure_deltas, Procedure, procedures),
      (action_deltas, Action, actions),
      (builder_deltas, Builder, builders),
      (alerter_deltas, Alerter, alerters),
      (resource_sync_deltas, ResourceSync, resource_syncs),
    );

    let (
      variables_to_create,
      variables_to_update,
      variables_to_delete,
    ) = if match_resource_type.is_none()
      && match_resources.is_none()
      && sync.config.include_variables
    {
      variables::get_updates_for_execution(
        resources.variables,
        delete,
      )
      .await?
    } else {
      Default::default()
    };
    let (
      user_groups_to_create,
      user_groups_to_update,
      user_groups_to_delete,
    ) = if match_resource_type.is_none()
      && match_resources.is_none()
      && sync.config.include_user_groups
    {
      user_groups::get_updates_for_execution(
        resources.user_groups,
        delete,
      )
      .await?
    } else {
      Default::default()
    };

    // New resource types need to be added here manually.
    if deploy_cache.is_empty()
      && resource_sync_deltas.no_changes()
      && server_deltas.no_changes()
      && swarm_deltas.no_changes()
      && deployment_deltas.no_changes()
      && stack_deltas.no_changes()
      && build_deltas.no_changes()
      && builder_deltas.no_changes()
      && alerter_deltas.no_changes()
      && repo_deltas.no_changes()
      && procedure_deltas.no_changes()
      && action_deltas.no_changes()
      && user_groups_to_create.is_empty()
      && user_groups_to_update.is_empty()
      && user_groups_to_delete.is_empty()
      && variables_to_create.is_empty()
      && variables_to_update.is_empty()
      && variables_to_delete.is_empty()
    {
      update.push_simple_log(
        "No Changes",
        format!(
          "{}. exiting.",
          colored("nothing to do", Color::Green)
        ),
      );
      update.finalize();

      // Drop action guard before updating
      // clients to requery action state
      drop(action_guard);
      update_update(update.clone()).await?;
      return Ok(update);
    }

    // Deletes are run in their own pass after all creates / updates,
    // in reverse dependency order (eg. Deployments are deleted,
    // destroying their containers, before the Server they run on).
    macro_rules! split_deltas {
      ($(($deltas:ident, $updates:ident, $deletes:ident)),* $(,)?) => {
        $( let ($updates, $deletes) = $deltas.split(); )*
      };
    }
    split_deltas!(
      (server_deltas, server_updates, server_deletes),
      (swarm_deltas, swarm_updates, swarm_deletes),
      (stack_deltas, stack_updates, stack_deletes),
      (deployment_deltas, deployment_updates, deployment_deletes),
      (build_deltas, build_updates, build_deletes),
      (repo_deltas, repo_updates, repo_deletes),
      (procedure_deltas, procedure_updates, procedure_deletes),
      (action_deltas, action_updates, action_deletes),
      (builder_deltas, builder_updates, builder_deletes),
      (alerter_deltas, alerter_updates, alerter_deletes),
      (
        resource_sync_deltas,
        resource_sync_updates,
        resource_sync_deletes
      ),
    );

    // The running sync cannot update / delete itself while its
    // action guard is held. Its own update is applied after the
    // guard is released below, and self deletion is refused.
    let mut resource_sync_updates = resource_sync_updates;
    let self_update = resource_sync_updates
      .to_update
      .iter()
      .position(|item| item.id == sync.id)
      .map(|i| resource_sync_updates.to_update.remove(i));
    let mut resource_sync_deletes = resource_sync_deletes;
    let self_delete = resource_sync_deletes
      .iter()
      .position(|name| name == &sync.name)
      .map(|i| resource_sync_deletes.remove(i));

    // The deletes and the deploys only run when no create / update
    // failed: a failed rename or move would leave only its deletion
    // (K3-21), see [SyncPasses::run].
    let deletes_pending = variables_to_delete.len()
      + user_groups_to_delete.len()
      + server_deletes.len()
      + swarm_deletes.len()
      + stack_deletes.len()
      + deployment_deletes.len()
      + build_deletes.len()
      + repo_deletes.len()
      + procedure_deletes.len()
      + action_deletes.len()
      + builder_deletes.len()
      + alerter_deletes.len()
      + resource_sync_deletes.len();
    let deploys_pending = deploy_cache.len();
    SyncPasses {
      // The ordering these are executed does matter, since latter
      // resources may depend on prior synced resources already being
      // updated with the declared state.
      updates: vec![
        // No deps
        variables::run_updates(
          variables_to_create,
          variables_to_update,
        )
        .boxed(),
        user_groups::run_updates(
          user_groups_to_create,
          user_groups_to_update,
        )
        .boxed(),
        Server::execute_sync_updates(server_updates).boxed(),
        Action::execute_sync_updates(action_updates).boxed(),
        // Depends on server
        Swarm::execute_sync_updates(swarm_updates).boxed(),
        // Depends on server
        Builder::execute_sync_updates(builder_updates).boxed(),
        // Depends on server / builder
        Repo::execute_sync_updates(repo_updates).boxed(),
        // Depends on builder / repo
        Build::execute_sync_updates(build_updates).boxed(),
        // Depends on server / repo
        Stack::execute_sync_updates(stack_updates).boxed(),
        // Depends on repo
        ResourceSync::execute_sync_updates(resource_sync_updates)
          .boxed(),
        // Depends on server / build
        Deployment::execute_sync_updates(deployment_updates).boxed(),
        // Alerter resource filters can reference any resource
        Alerter::execute_sync_updates(alerter_updates).boxed(),
        // Depends on everything
        Procedure::execute_sync_updates(procedure_updates).boxed(),
      ],
      // In reverse dependency order, eg. Deployments are deleted
      // (destroying their containers) before the Server they run on.
      deletes: vec![
        variables::run_deletes(variables_to_delete).boxed(),
        user_groups::run_deletes(user_groups_to_delete).boxed(),
        Procedure::execute_sync_deletes(procedure_deletes).boxed(),
        Alerter::execute_sync_deletes(alerter_deletes).boxed(),
        Deployment::execute_sync_deletes(deployment_deletes).boxed(),
        ResourceSync::execute_sync_deletes(resource_sync_deletes)
          .boxed(),
        Stack::execute_sync_deletes(stack_deletes).boxed(),
        Build::execute_sync_deletes(build_deletes).boxed(),
        Repo::execute_sync_deletes(repo_deletes).boxed(),
        Builder::execute_sync_deletes(builder_deletes).boxed(),
        Swarm::execute_sync_deletes(swarm_deletes).boxed(),
        Action::execute_sync_deletes(action_deletes).boxed(),
        Server::execute_sync_deletes(server_deletes).boxed(),
      ],
      deletes_pending,
      deploys: async move {
        let mut logs = Vec::new();
        deploy_from_cache(deploy_cache, &mut logs).await;
        logs
      }
      .boxed(),
      deploys_pending,
    }
    .run(&mut update.logs)
    .await;

    let db = db_client();

    if let Err(e) = update_one_by_id(
      &db.resource_syncs,
      &sync.id,
      doc! {
        "$set": {
          "info.last_sync_ts": komodo_timestamp(),
          "info.last_sync_hash": hash,
          "info.last_sync_message": message,
        }
      },
      None,
    )
    .await
    {
      warn!(
        "failed to update resource sync {} info after sync | {e:#}",
        sync.name
      )
    }

    if let Err(e) = (RefreshResourceSyncPending { sync: sync.id })
      .resolve(&WriteArgs {
        user: sync_user().to_owned(),
        authenticated_at: None,
      })
      .await
    {
      warn!(
        "failed to refresh sync {} after run | {:#}",
        sync.name, e.error
      );
      update.push_error_log(
        "refresh sync",
        format_serror(
          &e.error
            .context("failed to refresh sync pending after run")
            .into(),
        ),
      );
    }

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);

    // Apply any update to the running sync itself,
    // now that its action guard is released.
    if let Some(self_update) = self_update {
      update.logs.extend(
        ResourceSync::execute_sync_updates(SyncUpdates {
          to_create: Vec::new(),
          to_update: vec![self_update],
        })
        .await
        .log,
      );
    }
    if self_delete.is_some() {
      update.push_error_log(
        "Delete ResourceSync",
        "The running sync cannot delete itself. It must be deleted manually.",
      );
    }

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}
