use std::{
  collections::{HashMap, HashSet},
  str::FromStr,
};

use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::{doc, oid::ObjectId, to_bson};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  api::{execute::*, write::RefreshStackCache},
  entities::{
    FileContents, Operation, ResourceTarget, SwarmOrServer,
    permission::PermissionLevel,
    repo::Repo,
    server::Server,
    stack::{
      Stack, StackFileRequires, StackInfo, StackRemoteFileContents,
      StackState,
    },
    update::{Log, Update},
    user::User,
  },
};
use mogh_error::AddStatusCodeError as _;
use mogh_resolver::Resolve;
use periphery_client::api::{
  DeployStackResponse, compose::*, swarm::DeploySwarmStack,
};
use reqwest::StatusCode;

use crate::{
  api::write::WriteArgs,
  helpers::{
    cancel::{
      DeployCancels, cancel_deploy, deploy_in_progress,
      validate_cancel_run,
    },
    channel::stack_cancel_channel,
    mask::{SecretMasker, mask_logs},
    periphery_client,
    swarm::{swarm_deploy_request, swarm_request},
    update::update_update,
  },
  monitor::{refresh_server_cache, refresh_swarm_cache},
  permission::get_check_permissions,
  resource,
  stack::{
    StackRun, ensure_deploy_project, ensure_own_project,
    execute::{
      execute_compose, execute_compose_with_stack_and_server,
    },
    prepare_stack_run,
    services::{
      latest_services_after_deploy, record_deployed_services,
      with_dependencies,
    },
    setup_stack_execution,
  },
  state::{action_states, db_client, stack_status_cache},
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::{ExecuteArgs, ExecuteRequest};

impl super::BatchExecute for BatchDeployStack {
  type Resource = Stack;
  type Single = DeployStack;
  const REQUEST: fn(DeployStack) -> ExecuteRequest =
    ExecuteRequest::DeployStack;
  const EXECUTION: fn(DeployStack) -> Execution =
    Execution::DeployStack;
  fn single(&self, stack: String) -> DeployStack {
    DeployStack {
      stack,
      services: Vec::new(),
      stop_time: None,
      auto_pull: self.auto_pull,
      force_recreate: self.force_recreate,
      destroy_before_deploy: self.destroy_before_deploy,
    }
  }
}

impl Resolve<ExecuteArgs> for BatchDeployStack {
  #[instrument(
    "BatchDeployStack",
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

impl Resolve<ExecuteArgs> for DeployStack {
  #[instrument(
    "DeployStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
      stop_time = self.stop_time,
      auto_pull = self.auto_pull,
      force_recreate = self.force_recreate,
      destroy_before_deploy = self.destroy_before_deploy,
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
    let (mut stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;
    crate::stack::discovery::ensure_companion_capability(&stack)
      .await?;
    let refreshed = resource::get::<Stack>(&stack.id).await?;
    if crate::stack::discovery::generation(&stack, None)?
      != crate::stack::discovery::generation(&refreshed, None)?
    {
      return Err(
        anyhow!("Stack configuration changed before deployment")
          .into(),
      );
    }
    stack.info = refreshed.info;

    // `docker stack deploy` always deploys every service.
    if matches!(swarm_or_server, SwarmOrServer::Swarm(_))
      && !self.services.is_empty()
    {
      return Err(
        anyhow!(
          "Cannot deploy specific Stack services when in Swarm mode."
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    }

    // The deploy reaches the host by the project its config names
    // now, which mustn't be another Stack's. Before the Stack is
    // marked deploying, so a refused deploy leaves it as it was.
    ensure_deploy_project(&stack).await?;

    let mut repo = if !stack.config.files_on_host
      && !stack.config.linked_repo.is_empty()
    {
      crate::resource::get::<Repo>(&stack.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };
    let refresh_discovery =
      crate::stack::discovery::uses_discovery(&stack, repo.as_ref());
    let stack_id = stack.id.clone();

    // Subscribed before the stack is marked deploying (see
    // [DeployCancels::subscribe]).
    let mut cancels = DeployCancels::subscribe(
      stack_cancel_channel(),
      &stack.id,
      &update.id,
    );

    // get the action state for the stack (or insert default).
    let action_state =
      action_states().stack.get_or_insert_default(&stack.id).await;

    // Will check to ensure stack not already busy before updating, and return Err if so.
    // The returned guard will set the action state back to default when dropped.
    let action_guard =
      action_state.update(|state| state.deploying = true)?;

    // From here the cancels of the stack are this deploy's.
    cancels.deploying();

    let mut update = update.clone();

    update_update(update.clone()).await?;

    if !self.services.is_empty() {
      update.logs.push(Log::simple(
        "Service/s",
        format!(
          "Execution requested for Stack service/s {}",
          self.services.join(", ")
        ),
      ))
    }

    // A rename of the project moves all of it: the old project comes
    // down whole, and every service comes up under the new name,
    // whatever services were requested. Deploying only those would
    // leave the others running under the old name, where Komodo no
    // longer finds them. Periphery deploys them all then (since
    // v2.4): Core asks for it itself, so that what it records below
    // is what was deployed, whichever version the Periphery is.
    let last_project_name = stack.project_name(false);
    let project_name = stack.project_name(true);
    let requested = if !self.services.is_empty()
      && last_project_name != project_name
    {
      update.logs.push(Log::simple(
        "Deploy All Services",
        format!(
          "Project renamed '{last_project_name}' -> '{project_name}', deploying all services."
        ),
      ));
      Vec::new()
    } else {
      self.services
    };
    // Deploying some of the services leaves the others as they were.
    let partial = !requested.is_empty();
    // Unless there are none: the Stack is down (destroyed, or taken
    // down outside Komodo), so nothing is left of what its last
    // deploy recorded. As the monitor last found it, before this
    // deploy brings anything up.
    let nothing_deployed = stack_status_cache()
      .get(&stack.id)
      .await
      .is_some_and(|status| status.curr.state == StackState::Down);

    // Apply any per run overrides on top of the Stack config.
    // Everything downstream, including Periphery, reads these off the config.
    let mut overrides = Vec::<String>::new();
    if let Some(auto_pull) = self.auto_pull {
      stack.config.auto_pull = auto_pull;
      overrides.push(format!("auto_pull: {auto_pull}"));
    }
    if let Some(force_recreate) = self.force_recreate {
      stack.config.force_recreate = force_recreate;
      overrides.push(format!("force_recreate: {force_recreate}"));
    }
    if let Some(destroy_before_deploy) = self.destroy_before_deploy {
      stack.config.destroy_before_deploy = destroy_before_deploy;
      overrides.push(format!(
        "destroy_before_deploy: {destroy_before_deploy}"
      ));
    }
    if !overrides.is_empty() {
      update.logs.push(Log::simple(
        "Run Overrides",
        format!(
          "Deploying with Stack config overrides | {}",
          overrides.join(", ")
        ),
      ))
    }

    let StackRun {
      git_token,
      registry_token,
      replacers,
      secrets,
    } = prepare_stack_run(
      &mut stack,
      repo.as_mut(),
      Some(&mut update.logs),
    )
    .await?;
    let masker = secrets.map(|secrets| SecretMasker::new(&secrets));

    let DeployStackResponse {
      mut logs,
      deployed,
      services,
      file_contents,
      missing_files,
      remote_errors,
      merged_config,
      commit_hash,
      commit_message,
    } = match &swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      // Sent with the cancels of the deploy, which stop it on the
      // Server: the response is then what ran until it stopped.
      SwarmOrServer::Swarm(swarm) => {
        swarm_deploy_request(
          &swarm.config.server_ids,
          DeploySwarmStack {
            stack: stack.clone(),
            repo,
            git_token,
            registry_token,
            replacers,
          },
          &mut cancels,
        )
        .await?
      }
      SwarmOrServer::Server(server) => {
        let periphery = periphery_client(server).await?;
        cancels
          .request(
            &periphery,
            ComposeUp {
              stack: stack.clone(),
              services: requested.clone(),
              repo,
              git_token,
              registry_token,
              replacers,
            },
          )
          .await?
      }
    };

    // The 'Compose Config' log is the whole resolved compose config,
    // which (like the compose output) can hold any secret in plaintext.
    mask_logs(&masker, &mut logs);
    update.logs.extend(logs);
    // A deploy stopped by a cancel failed as cancelled. What it
    // deployed until then (`deployed`, when it got through
    // `compose up`) is recorded below like any other deploy's.
    cancels.record(&mut update);

    // The file contents and the resolved compose config can hold
    // secrets in plaintext. They are stored encrypted
    // (resource::contents), and opened / masked / removed by
    // permission when the Stack is read (stack::mask).
    let update_info = async {
      // A deploy which failed before Periphery read the files (eg.
      // it failed to write them) returns nothing of the Stack: what
      // the last refresh read of it stays as it is, rather than
      // emptied until the next one.
      if !deployed
        && services.is_empty()
        && file_contents.is_empty()
        && remote_errors.is_empty()
        && missing_files.is_empty()
      {
        return anyhow::Ok(());
      }

      // The services as `docker compose config` resolved them for
      // this deploy.
      let resolved = if services.is_empty() {
        // maybe better to do something else here for services.
        stack.info.latest_services.clone()
      } else {
        services
      };

      // This ensures to get the latest project name,
      // as it may have changed since the last deploy.
      let project_name = stack.project_name(true);
      let latest_services = latest_services_after_deploy(
        &stack,
        &project_name,
        &resolved,
        &file_contents,
      );
      let (
        deployed_services,
        deployed_contents,
        deployed_config,
        deployed_hash,
        deployed_message,
        comparison_resolution,
      ) = if deployed {
        (
          // The services this deploy brought up, as it resolved them
          // (their container names, their images): the monitor finds
          // their containers by them, and the update check looks at
          // their images. All of them, or the requested ones, with
          // the others as recorded before.
          Some(if partial {
            // Along with the ones they depend on, which compose
            // brings up with them unless told not to.
            let no_deps = stack
              .config
              .extra_args
              .iter()
              .any(|arg| arg == "--no-deps");
            let brought_up = if no_deps {
              requested.clone()
            } else {
              with_dependencies(
                &requested,
                merged_config.as_deref().unwrap_or_default(),
              )
            };
            record_deployed_services(
              stack
                .info
                .deployed_services
                .clone()
                .filter(|_| !nothing_deployed),
              &resolved,
              &brought_up,
            )
          } else {
            resolved
          }),
          Some(deployed_file_contents(&stack, &file_contents)),
          merged_config,
          commit_hash.clone(),
          commit_message.clone(),
          None,
        )
      } else {
        (
          stack.info.deployed_services,
          stack.info.deployed_contents,
          stack.info.deployed_config,
          stack.info.deployed_hash,
          stack.info.deployed_message,
          stack.info.comparison_resolution.clone(),
        )
      };

      let mut info = StackInfo {
        missing_files,
        deployed_project_name: project_name.into(),
        deployed_services,
        deployed_contents,
        deployed_config,
        deployed_hash,
        deployed_message,
        latest_services,
        remote_contents: stack
          .config
          .file_contents
          .is_empty()
          .then_some(file_contents),
        remote_errors: stack
          .config
          .file_contents
          .is_empty()
          .then_some(remote_errors),
        latest_hash: commit_hash,
        latest_message: commit_message,
        resolution: stack.info.resolution,
        comparison_resolution,
      };

      // The fresh contents are sealed, the `deployed_*` carried over
      // from the stored Stack (not written below) are sealed already.
      resource::contents::seal_info::<Stack>(&stack.id, &mut info)?;

      if deployed && !partial {
        let id = ObjectId::from_str(&stack.id)
          .context("Stack id is not a valid ObjectId")?;
        let result = db_client()
          .stacks
          .update_one(
            doc! { "_id": id },
            doc! { "$set": { "info": info.to_document()? } },
          )
          .await
          .context("Failed to update stack info")?;
        anyhow::ensure!(result.matched_count == 1, "Stack not found");
        Ok(())
      } else {
        // A failed deploy only refreshes the latest / remote fields.
        // The `deployed_*` fields above are the snapshot read before
        // the deploy started, and must not overwrite what the last
        // successful deploy recorded.
        //
        // So does a deploy of only some of the services: the others
        // still run what the last full deploy recorded, so the next
        // Deploy If Changed must still see the changes waiting for
        // them, rather than taking the latest files as deployed.
        // It does record the project it deployed to, and the services
        // it deployed.
        let mut fields = vec![
          "missing_files",
          "latest_services",
          "remote_contents",
          "remote_errors",
          "latest_hash",
          "latest_message",
        ];
        if deployed {
          fields.push("deployed_project_name");
          fields.push("deployed_services");
        }
        resource::update_info_fields::<Stack>(
          &stack.id, &info, &fields,
        )
        .await
      }
      .context("Failed to update stack info on db")?;
      anyhow::Ok(())
    };

    match update_info.await {
      Err(e) => update.push_error_log(
        "Refresh Stack Info",
        format_serror(
          &e.context("Failed to refresh stack info on db").into(),
        ),
      ),
      Ok(()) if refresh_discovery => {
        if let Err(error) = (RefreshStackCache {
          stack: stack_id.clone(),
        })
        .resolve(&WriteArgs {
          user: user.clone(),
          authenticated_at: None,
        })
        .await
        {
          update.push_error_log(
            "Refresh Stack Info",
            format_serror(
              &error
                .error
                .context(
                  "Deployment finished, but source refresh failed",
                )
                .into(),
            ),
          );
        } else if deployed
          && !partial
          && let Err(error) =
            record_comparison_baseline(&stack_id).await
        {
          update.push_error_log(
            "Refresh Stack Info",
            format_serror(
              &error
                .context(
                  "Failed to record source comparison baseline",
                )
                .into(),
            ),
          );
        }
      }
      Ok(()) => {}
    }

    // Ensure cached stack state up to date by updating server cache
    match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => {
        refresh_swarm_cache(&swarm, true).await;
      }
      SwarmOrServer::Server(server) => {
        refresh_server_cache(&server, true).await;
      }
    }

    update.finalize();

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);
    update_update(update.clone()).await?;

    Ok(update)
  }
}

pub async fn validate_cancel_stack_deploy(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelStackDeploy(req) = request {
    let stack = resource::get::<Stack>(&req.stack).await?;
    let deploying = action_states()
      .stack
      .get(&stack.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.deploying))
      .unwrap_or_default();
    validate_cancel_run(
      &ResourceTarget::Stack(stack.id),
      deploying,
      // The deploy of the whole Stack (DeployStackIfChanged's too),
      // or of some of its services.
      &[Operation::DeployStack, Operation::DeployStackService],
      Operation::CancelStackDeploy,
      "Stack deploy",
    )
    .await?;
  }
  Ok(())
}

impl Resolve<ExecuteArgs> for CancelStackDeploy {
  #[instrument(
    "CancelStackDeploy",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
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
    let stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // Make sure the stack is deploying, and find the deploy: the
    // cancel is for that one only.
    let deploying = action_states()
      .stack
      .get(&stack.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.deploying))
      .unwrap_or_default();
    let Some(deploy) =
      deploying.then(|| deploy_in_progress(&stack.id)).flatten()
    else {
      return Err(anyhow!("Stack is not deploying.").into());
    };

    let mut update = update.clone();

    update.push_simple_log(
      "Cancel Triggered",
      "The stack deploy cancel has been triggered",
    );
    update_update(update.clone()).await?;

    // The deploy finishes the Update with what came of the cancel,
    // once it is over.
    let update =
      cancel_deploy(stack_cancel_channel(), deploy, &update).await?;

    Ok(update)
  }
}

impl super::BatchExecute for BatchDeployStackIfChanged {
  type Resource = Stack;
  type Single = DeployStackIfChanged;
  const REQUEST: fn(DeployStackIfChanged) -> ExecuteRequest =
    ExecuteRequest::DeployStackIfChanged;
  const EXECUTION: fn(DeployStackIfChanged) -> Execution =
    Execution::DeployStackIfChanged;
  fn single(&self, stack: String) -> DeployStackIfChanged {
    DeployStackIfChanged {
      stack,
      stop_time: None,
      auto_pull: self.auto_pull,
      force_recreate: self.force_recreate,
      destroy_before_deploy: self.destroy_before_deploy,
    }
  }
}

impl Resolve<ExecuteArgs> for BatchDeployStackIfChanged {
  #[instrument(
    "BatchDeployStackIfChanged",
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

impl Resolve<ExecuteArgs> for DeployStackIfChanged {
  #[instrument(
    "DeployStackIfChanged",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      stop_time = self.stop_time,
      auto_pull = self.auto_pull,
      force_recreate = self.force_recreate,
      destroy_before_deploy = self.destroy_before_deploy,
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
    let stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // Refused before anything runs, also when nothing changed: what
    // it deploys goes to the project the config names now, which
    // mustn't be another Stack's (as for DeployStack).
    ensure_deploy_project(&stack).await?;

    RefreshStackCache {
      stack: stack.id.clone(),
    }
    .resolve(&WriteArgs {
      user: user.clone(),
      authenticated_at: None,
    })
    .await?;

    let mut stack = resource::get::<Stack>(&stack.id).await?;
    // The cached contents are stored encrypted: opened to compare.
    resource::contents::open_info::<Stack>(
      &stack.id,
      &mut stack.info,
    );

    crate::stack::discovery::ensure_change_comparable(&stack).await?;
    let latest_contents = latest_stack_contents(&stack).await?;

    let action = effective_deploy_if_changed_action(
      &stack,
      latest_contents.as_deref(),
    )?;

    let action = if stack.config.swarm_id.is_empty() {
      action
    } else {
      action.for_swarm()
    };

    let mut update = update.clone();

    // Nothing changed: the Update records that the check ran, as a
    // no-op, finalized in its first write. It is never broadcast in
    // progress, so no deploy shows for it (the topbar leaves no-ops
    // out, the Updates page can hide them).
    if action.is_no_op() {
      record_no_op(&mut update, &stack);
      update_update(update.clone()).await?;
      return Ok(update);
    }

    // The Update is stored before the execution starts, so the caller
    // can follow it by its id whatever the outcome. A full deploy runs
    // with this Update. The deploys / restarts of some services run
    // with Updates of their own, and this one records which ran and
    // how they went.
    update_update(update.clone()).await?;

    match action {
      // Existing path pre 1.19.1
      DeployIfChangedAction::FullDeploy { force_recreate } => {
        inner_deploy(
          &stack,
          Vec::new(),
          &self,
          // An explicit per run override wins, otherwise force the
          // recreate only when the diff actually needs it.
          self.force_recreate.or(force_recreate.then_some(true)),
        )
        .resolve(&ExecuteArgs {
          user: user.clone(),
          update,
          task_id: *task_id,
        })
        .await
      }
      DeployIfChangedAction::FullRestart => {
        // For git repo based stacks, the Stack is written (the repo
        // pulled, not the images) to ensure the latest repo contents
        // on the host before restart.
        if let Err(e) = maybe_write_stack(&stack, &mut update).await {
          return finalize_failed_write(update, e).await;
        }

        restart_and_record(
          &stack,
          Vec::new(),
          user,
          &mut update,
          latest_contents,
        )
        .await?;

        update.finalize();
        update_update(update.clone()).await?;
        Ok(update)
      }
      DeployIfChangedAction::Services {
        deploy,
        restart,
        force_recreate,
      } => {
        // An explicit per run override wins, otherwise force the
        // recreate only when the diff actually needs it.
        let force_recreate =
          self.force_recreate.or(force_recreate.then_some(true));
        match (deploy.is_empty(), restart.is_empty()) {
          // Both empty: nothing to do. Returned above before the
          // Update went out in progress, kept for exhaustiveness.
          (true, true) => record_no_op(&mut update, &stack),
          // Only restart
          (true, false) => {
            // For git repo based stacks, the Stack is written (the
            // repo pulled, not the images) to ensure the latest repo
            // contents on the host before restart. Only necessary if
            // no "deploys" (a deploy writes the Stack itself).
            if let Err(e) =
              maybe_write_stack(&stack, &mut update).await
            {
              return finalize_failed_write(update, e).await;
            }

            restart_and_record(
              &stack,
              restart,
              user,
              &mut update,
              latest_contents,
            )
            .await?;
          }
          // Only deploy
          (false, true) => {
            let deploy_update = deploy_services(
              &stack,
              deploy.clone(),
              &self,
              force_recreate,
              user,
            )
            .await?;
            push_execution_log(
              &mut update,
              "Execute Deploys",
              "Deploy",
              &deploy,
              &deploy_update,
            );

            if deploy_update.success {
              // The services of every changed file were deployed,
              // so the latest contents are the deployed contents
              // (a partial deploy doesn't record them itself).
              update_deployed_contents_with_latest(
                &stack.id,
                latest_contents,
                stack.info.comparison_resolution.clone(),
                stack.info.resolution.clone(),
                &mut update,
              )
              .await;
            }
          }
          // Deploy then restart.
          (false, false) => {
            // A service deploy leaves 'stack.info.deployed_contents',
            // they are recorded below once the restarts succeed too.
            let deploy_update = deploy_services(
              &stack,
              deploy.clone(),
              &self,
              force_recreate,
              user,
            )
            .await?;
            push_execution_log(
              &mut update,
              "Execute Deploys",
              "Deploy",
              &deploy,
              &deploy_update,
            );

            if deploy_update.success {
              // The services of every changed file are deployed or
              // restarted once the restarts succeed too, then the
              // latest contents are the deployed contents.
              restart_and_record(
                &stack,
                restart,
                user,
                &mut update,
                latest_contents,
              )
              .await?;
            }
          }
        }

        update.finalize();
        update_update(update.clone()).await?;
        Ok(update)
      }
    }
  }
}

/// Records on the DeployStackIfChanged Update that nothing changed,
/// and finalizes it as a no-op (see [Update::no_op]).
fn record_no_op(update: &mut Update, stack: &Stack) {
  let untracked_remote = matches!(
    &stack.info.resolution,
    Some(komodo_client::entities::stack::ComposeResolutionState::Success(
      resolution
    )) if !resolution.source_identity.observed_snapshot.complete
  );
  update.push_simple_log(
    "Diff compose files",
    if untracked_remote {
      "Deploy cancelled after no tracked source changes detected. Remote Compose includes were not compared; deploy manually to apply remote-only changes."
    } else {
      "Deploy cancelled after no changes detected."
    },
  );
  update.no_op = true;
  update.finalize();
}

/// Restarts `services` of the Stack (every one when empty) with an
/// Update of its own, records it on the DeployStackIfChanged
/// `update`, and once it succeeded takes `latest_contents` as the
/// deployed contents, so the next check doesn't find the same diff.
async fn restart_and_record(
  stack: &Stack,
  services: Vec<String>,
  user: &User,
  update: &mut Update,
  latest_contents: Option<Vec<StackRemoteFileContents>>,
) -> mogh_error::Result<()> {
  let restart_update =
    restart_services(stack, services.clone(), user).await?;
  push_execution_log(
    update,
    "Execute Restarts",
    "Restart",
    &services,
    &restart_update,
  );
  if restart_update.success {
    update_deployed_contents_with_latest(
      &stack.id,
      latest_contents,
      stack.info.comparison_resolution.clone(),
      stack.info.resolution.clone(),
      update,
    )
    .await;
  }
  Ok(())
}

/// Records a deploy / restart which [DeployStackIfChanged] ran with
/// an Update of its own on the DeployStackIfChanged Update, so the
/// caller following it sees what ran, and whether it succeeded.
fn push_execution_log(
  update: &mut Update,
  stage: &str,
  // "Deploy" / "Restart"
  verb: &str,
  services: &[String],
  execution: &Update,
) {
  let services = if services.is_empty() {
    String::from("all services")
  } else {
    services.join(", ")
  };
  if execution.success {
    update.push_simple_log(
      stage,
      format!("{verb}: {services} | Update: {}", execution.id),
    );
  } else {
    update.push_error_log(
      stage,
      format!(
        "{verb} failed: {services} | See Update: {}",
        execution.id
      ),
    );
  }
}

/// The DeployStack a [DeployStackIfChanged] runs, with its per run
/// overrides. By the Stack's id, as the restart ([inner_restart]):
/// it runs after slow steps (the cache refresh, a repo pull, a
/// service deploy), and by name a rename meanwhile would fail it, or
/// run it on another Stack which took the name.
fn inner_deploy(
  stack: &Stack,
  services: Vec<String>,
  origin: &DeployStackIfChanged,
  // Already resolved against `origin.force_recreate`.
  force_recreate: Option<bool>,
) -> DeployStack {
  DeployStack {
    stack: stack.id.clone(),
    services,
    stop_time: origin.stop_time,
    auto_pull: origin.auto_pull,
    force_recreate,
    destroy_before_deploy: origin.destroy_before_deploy,
  }
}

/// The RestartStack a [DeployStackIfChanged] runs, by the Stack's id
/// (see [inner_deploy]).
fn inner_restart(
  stack: &Stack,
  services: Vec<String>,
) -> RestartStack {
  RestartStack {
    stack: stack.id.clone(),
    services,
  }
}

#[instrument(
  "DeployStackServices",
  skip_all,
  fields(
    stack = stack.id,
    services = format!("{services:?}")
  )
)]
async fn deploy_services(
  stack: &Stack,
  services: Vec<String>,
  origin: &DeployStackIfChanged,
  // Already resolved against `origin.force_recreate`.
  force_recreate: Option<bool>,
  user: &User,
) -> mogh_error::Result<Update> {
  // The DeployStackIfChanged Update records the result,
  // the deploy itself runs with an Update of its own.
  Ok(
    super::run_inline(
      inner_deploy(stack, services, origin, force_recreate),
      ExecuteRequest::DeployStack,
      user,
    )
    .await?,
  )
}

#[instrument(
  "RestartStackServices",
  skip_all,
  fields(
    stack = stack.id,
    services = format!("{services:?}")
  )
)]
async fn restart_services(
  stack: &Stack,
  services: Vec<String>,
  user: &User,
) -> mogh_error::Result<Update> {
  // The DeployStackIfChanged Update records the result,
  // the restart itself runs with an Update of its own.
  Ok(
    super::run_inline(
      inner_restart(stack, services),
      ExecuteRequest::RestartStack,
      user,
    )
    .await?,
  )
}

/// This can safely be called in [DeployStackIfChanged]
/// when there are ONLY changes to config files requiring restart,
/// AFTER the restart has been successfully completed.
///
/// In the case the if changed action is not FullDeploy,
/// the only file diff possible is to config files.
/// Also note a full deploy already updates 'deployed_contents',
/// while a service deploy leaves it (the other services weren't
/// deployed), so after one this method records the latest contents.
///
/// Changes to config files after restart is applied should
/// be taken as the deployed contents, otherwise next changed check
/// will restart service again for no reason.
#[instrument(
  "UpdateStackDeployedContents",
  skip_all,
  fields(stack = id)
)]
async fn update_deployed_contents_with_latest(
  id: &str,
  contents: Option<Vec<StackRemoteFileContents>>,
  comparison_resolution: Option<
    komodo_client::entities::stack::AcceptedComposeResolution,
  >,
  resolution: Option<
    komodo_client::entities::stack::ComposeResolutionState,
  >,
  update: &mut Update,
) {
  if let Err(e) = (async {
    let mut fields = database::bson::Document::new();
    if let Some(contents) = contents {
      let contents = contents
        .into_iter()
        .map(|f| FileContents {
          path: f.path,
          contents: f.contents,
        })
        .collect::<Vec<_>>();
      let mut info = StackInfo {
        deployed_contents: Some(contents),
        ..Default::default()
      };
      resource::contents::seal_info::<Stack>(id, &mut info)?;
      fields.insert(
        "info.deployed_contents",
        to_bson(&info.deployed_contents)
          .context("Failed to serialize contents to bson")?,
      );
    }
    let mut filter = doc! {};
    if let Some(deployed) = comparison_resolution {
      filter.insert(
        "info.comparison_resolution",
        to_bson(&deployed)
          .context("Failed to serialize deployed source evidence")?,
      );
      let deployed = match resolution.as_ref() {
        Some(komodo_client::entities::stack::ComposeResolutionState::Success(current)) => {
          filter.insert(
            "info.resolution",
            to_bson(&resolution)
              .context("Failed to serialize current source evidence")?,
          );
          current.clone()
        }
        _ => {
          let mut deployed = deployed;
          deployed.source_identity.observed_snapshot.complete = false;
          deployed
        }
      };
      fields.insert(
        "info.comparison_resolution",
        to_bson(&deployed)
          .context("Failed to serialize deployed source evidence")?,
      );
    }
    if fields.is_empty() {
      return Ok(());
    }
    let id =
      ObjectId::from_str(id).context("Id is not valid ObjectId")?;
    filter.insert("_id", id);
    let result = db_client()
      .stacks
      .update_one(
        filter,
        doc! { "$set": fields },
      )
      .await
      .context("Failed to update stack 'deployed_contents'")?;
    anyhow::ensure!(
      result.matched_count == 1,
      "Stack source evidence changed before restart state could be recorded"
    );
    anyhow::Ok(())
  })
  .await
  {
    // The caller finalizes the update.
    update.push_error_log(
      "Update content cache",
      format_serror(&e.into()),
    );
  }
}

enum DeployIfChangedAction {
  /// Changes to any compose or env files
  /// always lead to this.
  FullDeploy {
    /// See [DeployIfChangedAction::Services::force_recreate].
    force_recreate: bool,
  },
  /// If the above is not met, then changes to
  /// any changed additional file with `requires = "Restart"`
  /// and empty services array will lead to this.
  FullRestart,
  /// If all changed additional files have specific services
  /// they depend on, collect the final necessary
  /// services to deploy / restart.
  /// If eg `deploy` is empty, no services will be redeployed, same for `restart`.
  /// If both are empty, nothing is to be done.
  Services {
    deploy: Vec<String>,
    restart: Vec<String>,
    /// Whether the deploy has to pass `--force-recreate`.
    ///
    /// A config file lives outside the compose config (it is usually
    /// bind mounted in), so changing it leaves `docker compose config`
    /// byte for byte identical. Without `--force-recreate` the
    /// `compose up` is a no-op and the container keeps running against
    /// the old file, making `requires = "Redeploy"` do nothing at all.
    force_recreate: bool,
  },
}

impl DeployIfChangedAction {
  /// Nothing changed: no service to deploy or restart.
  fn is_no_op(&self) -> bool {
    matches!(
      self,
      DeployIfChangedAction::Services { deploy, restart, .. }
        if deploy.is_empty() && restart.is_empty()
    )
  }

  /// A Swarm mode Stack is only ever deployed whole: `docker stack
  /// deploy` applies every service, and there is no compose restart.
  /// With `force_recreate`, the deploy restarts every service
  /// (`docker service update --force`), which also covers the changed
  /// files whose services need a restart or a recreate.
  fn for_swarm(self) -> DeployIfChangedAction {
    match self {
      DeployIfChangedAction::FullDeploy { force_recreate } => {
        DeployIfChangedAction::FullDeploy { force_recreate }
      }
      DeployIfChangedAction::FullRestart => {
        DeployIfChangedAction::FullDeploy {
          force_recreate: true,
        }
      }
      DeployIfChangedAction::Services {
        deploy,
        restart,
        force_recreate,
      } => {
        if deploy.is_empty() && restart.is_empty() {
          // Nothing changed.
          DeployIfChangedAction::Services {
            deploy,
            restart,
            force_recreate,
          }
        } else {
          DeployIfChangedAction::FullDeploy {
            force_recreate: force_recreate || !restart.is_empty(),
          }
        }
      }
    }
  }
}

/// Whether Periphery writes this Stack's compose file from
/// `config.file_contents`. Mirrors the order Periphery's
/// `write_stack` and RefreshStackCache pick the source in: files on
/// host, then a linked or inline repo, then the UI defined contents.
fn is_ui_defined(stack: &Stack) -> bool {
  !stack.config.files_on_host
    && stack.config.linked_repo.is_empty()
    && stack.config.repo.is_empty()
}

/// The contents a deploy would write now, to diff with the deployed
/// contents. For a repo / files on host Stack these are the remote
/// contents RefreshStackCache just read. A UI defined Stack has
/// none: Periphery writes its compose file from `config.file_contents`
/// after the interpolation DeployStack applies, which records that
/// text as the deployed contents ([deployed_file_contents]). So its
/// latest contents are the config's, interpolated the same way.
async fn latest_stack_contents(
  stack: &Stack,
) -> anyhow::Result<Option<Vec<StackRemoteFileContents>>> {
  if !is_ui_defined(stack) {
    return Ok(stack.info.remote_contents.clone());
  }
  let mut stack = stack.clone();
  if !stack.config.skip_secret_interp {
    let VariablesAndSecrets { variables, secrets } =
      get_variables_and_secrets().await?;
    Interpolator::new(Some(&variables), &secrets)
      .interpolate_stack(&mut stack)?;
  }
  let mut contents = ui_defined_contents(&stack);
  if let Some(remote) = &stack.info.remote_contents {
    for file in remote {
      if !contents.iter().any(|sent| sent.path == file.path) {
        contents.push(file.clone());
      }
    }
  }
  Ok(Some(contents))
}

/// The deployed contents a successful deploy records: the files
/// Periphery read back after writing the Stack, except for a UI
/// defined Stack's compose file, which is recorded as Core sent it
/// (`stack` as interpolated for the deploy, [ui_defined_contents]),
/// the very text [latest_stack_contents] compares with. Periphery
/// interpolates its own secrets into that file before writing it:
/// its read back has them as `[[NAME]]` again, but an older
/// Periphery returns their values, which would never compare equal
/// to Core's `[[NAME]]` (every DeployStackIfChanged a full deploy),
/// and are no value for Core to store.
fn deployed_file_contents(
  stack: &Stack,
  read_back: &[StackRemoteFileContents],
) -> Vec<FileContents> {
  let sent = is_ui_defined(stack).then(|| ui_defined_contents(stack));
  read_back
    .iter()
    .map(|file| FileContents {
      path: file.path.clone(),
      contents: sent
        .as_ref()
        .and_then(|sent| {
          sent.iter().find(|sent| sent.path == file.path)
        })
        .map(|sent| sent.contents.clone())
        .unwrap_or_else(|| file.contents.clone()),
    })
    .collect()
}

/// The UI-defined files Periphery writes after Core interpolation.
fn ui_defined_contents(
  stack: &Stack,
) -> Vec<StackRemoteFileContents> {
  let mut files = vec![StackRemoteFileContents {
    path: stack
      .compose_file_paths()
      .first()
      .cloned()
      .unwrap_or_default(),
    contents: stack.config.file_contents.clone(),
    services: Vec::new(),
    requires: StackFileRequires::Redeploy,
  }];
  files.extend(stack.config.inline_files.iter().map(|file| {
    StackRemoteFileContents {
      path: file.path.clone(),
      contents: file.contents.clone(),
      services: Vec::new(),
      requires: StackFileRequires::Redeploy,
    }
  }));
  files
}

fn comparison_baseline(
  resolution: &Option<
    komodo_client::entities::stack::ComposeResolutionState,
  >,
  generation: &str,
) -> Option<komodo_client::entities::stack::AcceptedComposeResolution>
{
  match resolution {
    Some(
      komodo_client::entities::stack::ComposeResolutionState::Success(
        current,
      ),
    ) if current
      .source_identity
      .request_identity
      .config_generation
      == generation =>
    {
      Some(current.clone())
    }
    _ => None,
  }
}

async fn record_comparison_baseline(id: &str) -> anyhow::Result<()> {
  let stack = resource::get::<Stack>(id).await?;
  crate::stack::discovery::ensure_current(&stack).await?;
  let repo = if !stack.config.files_on_host
    && !stack.config.linked_repo.is_empty()
  {
    Some(resource::get::<Repo>(&stack.config.linked_repo).await?)
  } else {
    None
  };
  let generation =
    crate::stack::discovery::generation(&stack, repo.as_ref())?;
  let Some(baseline) =
    comparison_baseline(&stack.info.resolution, &generation)
  else {
    return Ok(());
  };
  let result = db_client()
    .stacks
    .update_one(
      doc! {
        "_id": ObjectId::from_str(id)?,
        "info.resolution": to_bson(&stack.info.resolution)?,
      },
      doc! {
        "$set": { "info.comparison_resolution": to_bson(&baseline)? },
      },
    )
    .await
    .context("Failed to update source comparison baseline")?;
  anyhow::ensure!(
    result.matched_count == 1,
    "Stack source changed before its comparison baseline was recorded"
  );
  Ok(())
}

fn effective_deploy_if_changed_action(
  stack: &Stack,
  latest_contents: Option<&[StackRemoteFileContents]>,
) -> anyhow::Result<DeployIfChangedAction> {
  use komodo_client::entities::stack::ComposeResolutionState;
  if crate::stack::discovery::uses_discovery(stack, None)
    && let Some(ComposeResolutionState::Success(latest)) =
      &stack.info.resolution
    && latest.source_identity.observed_snapshot.complete
    && stack.info.comparison_resolution.as_ref().is_some_and(
      |deployed| deployed.source_identity.observed_snapshot.complete,
    )
  {
    let services = stack
      .info
      .latest_services
      .iter()
      .map(|service| service.service_name.clone())
      .collect::<Vec<_>>();
    return resolve_discovered_deploy_action(&stack.info, &services);
  }
  if crate::stack::discovery::uses_discovery(stack, None)
    && let Some(ComposeResolutionState::Success(latest)) =
      &stack.info.resolution
    && let (Some(deployed), Some(contents)) =
      (stack.info.deployed_contents.as_deref(), latest_contents)
    && (!stack.config.environment.trim().is_empty()
      || !stack.config.compose_cmd_wrapper.trim().is_empty()
      || contents.iter().any(|file| file.contents.contains('$'))
      || latest.dependencies.iter().any(|dependency| {
        !contents.iter().any(|file| file.path == dependency.path)
          || !deployed.iter().any(|file| file.path == dependency.path)
      })
      || deployed.iter().any(|file| {
        !contents.iter().any(|latest| latest.path == file.path)
      }))
  {
    return Ok(DeployIfChangedAction::FullDeploy {
      force_recreate: false,
    });
  }
  Ok(deploy_if_changed_action(
    stack,
    stack.info.deployed_contents.as_deref(),
    latest_contents,
  ))
}

fn deploy_if_changed_action(
  stack: &Stack,
  deployed_contents: Option<&[FileContents]>,
  latest_contents: Option<&[StackRemoteFileContents]>,
) -> DeployIfChangedAction {
  match (deployed_contents, latest_contents) {
    (Some(deployed_contents), Some(latest_contents)) => {
      let services = stack
        .info
        .latest_services
        .iter()
        .map(|s| s.service_name.clone())
        .collect::<Vec<_>>();
      resolve_deploy_if_changed_action(
        stack,
        deployed_contents,
        latest_contents,
        &services,
      )
    }
    // Nothing deployed yet, so there is nothing to force recreate.
    // Or the latest contents are unknown (eg. a files on host Stack
    // whose Server was never reached): what changed can't be told,
    // and taking it as "no changes" would never deploy it.
    _ => DeployIfChangedAction::FullDeploy {
      force_recreate: false,
    },
  }
}

#[cfg(test)]
mod compose_diff_tests {
  use super::*;
  use komodo_client::entities::stack::{
    AcceptedComposeResolution, ComposeResolutionSource,
    ComposeResolutionState, ComposeSourceIdentity,
    DerivedComposeDependency, ObservedComposeSnapshot,
    ResolutionRequestIdentity,
  };

  fn dependency(path: &str, kind: &str) -> DerivedComposeDependency {
    serde_json::from_value(serde_json::json!({
      "path":path,"kind":kind,"project_directory":".","fingerprint":"a".repeat(64),
    })).unwrap()
  }

  fn accepted(
    dependencies: Vec<DerivedComposeDependency>,
  ) -> AcceptedComposeResolution {
    AcceptedComposeResolution {
      source_identity: ComposeSourceIdentity {
        request_identity: ResolutionRequestIdentity {
          stack_id: "stack-id".into(),
          config_generation: "generation".into(),
          source: ComposeResolutionSource::Host {
            server_id: "server".into(),
            run_directory: ".".into(),
          },
        },
        observed_snapshot: ObservedComposeSnapshot {
          complete: true,
          dependency_fingerprints: dependencies
            .iter()
            .map(DerivedComposeDependency::observed_fingerprint)
            .collect(),
          commit_id: None,
          config_generation: None,
        },
      },
      dependencies,
    }
  }

  fn info(
    latest: Vec<DerivedComposeDependency>,
    deployed: Vec<DerivedComposeDependency>,
  ) -> StackInfo {
    StackInfo {
      resolution: Some(ComposeResolutionState::Success(accepted(
        latest,
      ))),
      comparison_resolution: Some(accepted(deployed)),
      ..Default::default()
    }
  }

  #[test]
  fn compose_include_comparison_baseline_uses_only_current_discovery()
  {
    let current =
      accepted(vec![dependency("compose.yaml", "compose")]);
    let generation = current
      .source_identity
      .request_identity
      .config_generation
      .clone();
    let resolution =
      Some(ComposeResolutionState::Success(current.clone()));
    assert!(
      comparison_baseline(&resolution, &generation) == Some(current)
    );
    assert!(comparison_baseline(&resolution, "stale").is_none());
    assert!(comparison_baseline(&None, &generation).is_none());
  }

  #[test]
  fn compose_include_ui_compares_recorded_files_without_proof()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.config.file_contents = "include: [child.yaml]".into();
    stack.config.inline_files = vec![FileContents {
      path: "child.yaml".into(),
      contents: "services: {child: {image: old}}".into(),
    }];
    let latest = ui_defined_contents(&stack);
    stack.info.deployed_contents =
      Some(deployed_file_contents(&stack, &latest));
    stack.info.resolution =
      Some(ComposeResolutionState::Success(accepted(vec![
        dependency("compose.yaml", "compose"),
        dependency("child.yaml", "compose"),
      ])));

    assert!(
      effective_deploy_if_changed_action(&stack, Some(&latest))?
        .is_no_op()
    );
    stack.config.environment = "IMAGE=old".into();
    assert!(matches!(
      effective_deploy_if_changed_action(&stack, Some(&latest))?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    stack.config.environment.clear();
    stack.config.inline_files[0].contents =
      "services: {child: {image: new}}".into();
    let changed = ui_defined_contents(&stack);
    assert!(matches!(
      effective_deploy_if_changed_action(&stack, Some(&changed))?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    if let Some(ComposeResolutionState::Success(latest)) =
      &mut stack.info.resolution
    {
      latest.dependencies.push(dependency(".env", "environment"));
    }
    assert!(matches!(
      effective_deploy_if_changed_action(&stack, Some(&latest))?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    stack.info.deployed_contents = None;
    assert!(matches!(
      effective_deploy_if_changed_action(&stack, Some(&changed))?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    Ok(())
  }

  #[test]
  fn compose_include_untracked_remote_no_op_reports_comparison_limit()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.config.file_contents =
      "include: [https://example.invalid/fixture.git]".into();
    let latest = ui_defined_contents(&stack);
    stack.info.deployed_contents =
      Some(deployed_file_contents(&stack, &latest));
    let mut resolution =
      accepted(vec![dependency("compose.yaml", "compose")]);
    resolution.source_identity.observed_snapshot.complete = false;
    stack.info.resolution =
      Some(ComposeResolutionState::Success(resolution));
    assert!(
      effective_deploy_if_changed_action(&stack, Some(&latest))?
        .is_no_op()
    );
    let mut update = Update::default();
    record_no_op(&mut update, &stack);
    assert!(update.no_op);
    assert!(update.logs[0].stdout.contains("not compared"));
    assert!(update.logs[0].stdout.contains("deploy manually"));
    Ok(())
  }

  #[test]
  fn compose_include_diff_detects_include_edit_add_remove_and_private_environment_changes()
  -> anyhow::Result<()> {
    let original = vec![
      dependency("compose.yaml", "compose"),
      dependency("modules/child.yaml", "compose"),
      dependency(".env", "environment"),
    ];
    for changed in [1, 2] {
      let mut latest = original.clone();
      latest[changed].fingerprint = "b".repeat(64);
      assert!(matches!(
        resolve_discovered_deploy_action(
          &info(latest, original.clone()),
          &[]
        )?,
        DeployIfChangedAction::FullDeploy { .. }
      ));
    }
    let mut added = original.clone();
    added.push(dependency("modules/nested.yaml", "compose"));
    assert!(matches!(
      resolve_discovered_deploy_action(
        &info(added, original.clone()),
        &[]
      )?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    let mut removed = original.clone();
    removed.remove(1);
    assert!(matches!(
      resolve_discovered_deploy_action(
        &info(removed, original.clone()),
        &[]
      )?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    assert!(
      matches!(resolve_discovered_deploy_action(&info(original.clone(),original), &[])?, DeployIfChangedAction::Services { deploy, restart, .. } if deploy.is_empty() && restart.is_empty())
    );
    Ok(())
  }

  #[test]
  fn compose_include_no_include_diff_keeps_upstream_behavior_without_proof()
  -> anyhow::Result<()> {
    let unchanged = vec![dependency("compose.yaml", "compose")];
    let mut state = info(unchanged.clone(), unchanged.clone());

    assert!(matches!(
      resolve_discovered_deploy_action(&state, &[])?,
      DeployIfChangedAction::Services { deploy, restart, .. }
        if deploy.is_empty() && restart.is_empty()
    ));

    let mut changed = unchanged.clone();
    changed[0].fingerprint = "b".repeat(64);
    state.resolution =
      Some(ComposeResolutionState::Success(accepted(changed)));
    assert!(matches!(
      resolve_discovered_deploy_action(&state, &[])?,
      DeployIfChangedAction::FullDeploy { .. }
    ));

    state.comparison_resolution = None;
    assert!(matches!(
      resolve_discovered_deploy_action(&state, &[])?,
      DeployIfChangedAction::FullDeploy { .. }
    ));
    Ok(())
  }

  #[test]
  fn compose_include_conditional_deploy_stops_after_failed_discovery()
  {
    use komodo_client::entities::stack::{
      ComposeResolutionError, ComposeResolutionErrorKind,
      ComposeResolutionStage,
    };

    let dependencies = vec![dependency("compose.yaml", "compose")];
    let mut state = info(dependencies.clone(), dependencies);
    state.resolution = Some(ComposeResolutionState::Failed {
      source_identity: None,
      error: ComposeResolutionError::new(
        ComposeResolutionErrorKind::MissingSource,
        ComposeResolutionStage::Config,
      ),
    });

    let error = resolve_discovered_deploy_action(&state, &[])
      .err()
      .expect("failed discovery must stop conditional deployment");
    assert!(
      error
        .to_string()
        .contains("successful current Compose resolution")
    );
  }

  #[test]
  fn compose_include_diff_preserves_auxiliary_policies_and_accepts_matching_snapshots()
  -> anyhow::Result<()> {
    let mut auxiliary = dependency("settings.conf", "auxiliary");
    auxiliary.requires = StackFileRequires::Restart;
    auxiliary.services = vec!["app".into()];
    let deployed =
      vec![dependency("compose.yaml", "compose"), auxiliary];
    let mut latest = deployed.clone();
    latest[1].fingerprint = "b".repeat(64);
    let mut state = info(latest.clone(), deployed);
    assert!(
      matches!(resolve_discovered_deploy_action(&state, &["app".into()])?, DeployIfChangedAction::Services {deploy, restart, ..} if deploy.is_empty() && restart == ["app"])
    );
    state.comparison_resolution = Some(accepted(latest));
    assert!(
      matches!(resolve_discovered_deploy_action(&state, &[])?, DeployIfChangedAction::Services {deploy, restart, ..} if deploy.is_empty() && restart.is_empty())
    );
    Ok(())
  }

  #[test]
  fn compose_include_diff_forces_recreate_for_changed_auxiliary_files()
  -> anyhow::Result<()> {
    let mut auxiliary = dependency("settings.conf", "auxiliary");
    auxiliary.requires = StackFileRequires::Redeploy;
    auxiliary.services = vec!["app".into()];
    let deployed =
      vec![dependency("compose.yaml", "compose"), auxiliary];
    let mut latest = deployed.clone();
    latest[1].fingerprint = "b".repeat(64);
    assert!(matches!(
      resolve_discovered_deploy_action(
        &info(latest.clone(), deployed.clone()),
        &["app".into()]
      )?,
      DeployIfChangedAction::Services { deploy, force_recreate: true, .. }
        if deploy == ["app"]
    ));
    latest[0].fingerprint = "c".repeat(64);
    assert!(matches!(
      resolve_discovered_deploy_action(&info(latest, deployed), &[])?,
      DeployIfChangedAction::FullDeploy {
        force_recreate: true
      }
    ));
    Ok(())
  }

  #[test]
  fn compose_include_diff_rejects_incomplete_source_evidence() {
    let dependencies = vec![dependency("compose.yaml", "compose")];
    let mut state = info(dependencies.clone(), dependencies);
    if let Some(ComposeResolutionState::Success(latest)) =
      &mut state.resolution
    {
      latest.source_identity.observed_snapshot.complete = false;
    }
    assert!(resolve_discovered_deploy_action(&state, &[]).is_err());
    if let Some(ComposeResolutionState::Success(latest)) =
      &mut state.resolution
    {
      latest.source_identity.observed_snapshot.complete = true;
    }
    state
      .comparison_resolution
      .as_mut()
      .unwrap()
      .source_identity
      .observed_snapshot
      .complete = false;
    assert!(resolve_discovered_deploy_action(&state, &[]).is_err());
  }
}

fn resolve_discovered_deploy_action(
  info: &StackInfo,
  all_services: &[String],
) -> anyhow::Result<DeployIfChangedAction> {
  use komodo_client::entities::stack::{
    ComposeResolutionState, DerivedComposeDependency,
  };
  let Some(ComposeResolutionState::Success(latest)) =
    &info.resolution
  else {
    anyhow::bail!(
      "A successful current Compose resolution is required before comparing sources"
    );
  };
  anyhow::ensure!(
    latest.source_identity.observed_snapshot.complete,
    "Compose includes untracked remote sources; automatic change decisions are unavailable"
  );
  latest.source_identity.observed_snapshot.validate(
    &latest.source_identity.request_identity,
    &latest.dependencies,
  )?;
  let Some(deployed) = &info.comparison_resolution else {
    return Ok(DeployIfChangedAction::FullDeploy {
      force_recreate: false,
    });
  };
  anyhow::ensure!(
    deployed.source_identity.observed_snapshot.complete,
    "Deployed Compose source snapshot is incomplete; cannot compare changes"
  );
  deployed.source_identity.observed_snapshot.validate(
    &deployed.source_identity.request_identity,
    &deployed.dependencies,
  )?;
  let same_input =
    |left: &DerivedComposeDependency,
     right: &DerivedComposeDependency| {
      left.path == right.path
        && left.kind == right.kind
        && left.project_directory == right.project_directory
    };
  let changed = latest.dependencies.iter().filter(|latest| {
    deployed
      .dependencies
      .iter()
      .find(|old| same_input(latest, old))
      .is_none_or(|old| old.fingerprint != latest.fingerprint)
  });
  let removed = deployed.dependencies.iter().filter(|old| {
    !latest
      .dependencies
      .iter()
      .any(|latest| same_input(latest, old))
  });
  Ok(resolve_changed_file_policies(
    changed
      .chain(removed)
      .map(|file| (
        file.requires,
        file.services.as_slice(),
        file.kind == komodo_client::entities::stack::ComposeDependencyKind::Auxiliary,
      )),
    all_services,
  ))
}

fn resolve_deploy_if_changed_action(
  stack: &Stack,
  deployed_contents: &[FileContents],
  latest_contents: &[StackRemoteFileContents],
  all_services: &[String],
) -> DeployIfChangedAction {
  let mut changed = Vec::new();
  for latest in latest_contents {
    // A compose / env file diff shows up in `docker compose config`,
    // so `compose up` recreates on its own. A config file diff does not,
    // and needs `--force-recreate` to reach the running container.
    let needs_force_recreate = stack.is_config_file(&latest.path);
    let Some(deployed) =
      deployed_contents.iter().find(|c| c.path == latest.path)
    else {
      // If file doesn't exist in deployed contents, do full
      // deploy to align this.
      changed.push((
        StackFileRequires::Redeploy,
        &[][..],
        needs_force_recreate,
      ));
      continue;
    };
    // Ignore unchanged files
    if latest.contents == deployed.contents {
      continue;
    }
    changed.push((
      latest.requires,
      latest.services.as_slice(),
      needs_force_recreate,
    ));
  }
  resolve_changed_file_policies(changed.into_iter(), all_services)
}

fn resolve_changed_file_policies<'a>(
  changed: impl Iterator<Item = (StackFileRequires, &'a [String], bool)>,
  all_services: &[String],
) -> DeployIfChangedAction {
  let mut full_deploy = false;
  let mut full_deploy_force_recreate = false;
  let mut full_restart = false;
  let mut deploy = HashSet::<String>::new();
  let mut deploy_force_recreate = false;
  let mut restart = HashSet::<String>::new();
  for (requires, services, needs_force_recreate) in changed {
    match (requires, services.is_empty()) {
      (StackFileRequires::Redeploy, true) => {
        // File has requires = "Redeploy" at global level.
        // Keep scanning, a later config file may still force the recreate.
        full_deploy = true;
        full_deploy_force_recreate |= needs_force_recreate;
      }
      (StackFileRequires::Redeploy, false) => {
        // Requires redeploy on specific services
        deploy.extend(services.iter().cloned());
        deploy_force_recreate |= needs_force_recreate;
      }
      (StackFileRequires::Restart, true) => {
        // Services empty -> Full restart
        full_restart = true;
      }
      (StackFileRequires::Restart, false) => {
        restart.extend(services.iter().cloned());
      }
      (StackFileRequires::None, _) => {
        // File can be ignored even with changes.
        continue;
      }
    }
  }

  if full_deploy {
    return DeployIfChangedAction::FullDeploy {
      force_recreate: full_deploy_force_recreate
        || deploy_force_recreate,
    };
  }

  match (full_restart, deploy.is_empty()) {
    // Full restart required with NO deploys needed -> Full Restart
    (true, true) => DeployIfChangedAction::FullRestart,
    // Full restart required WITH deploys needed -> Deploy those, restart all others
    (true, false) => DeployIfChangedAction::Services {
      restart: all_services
        .iter()
        // Only keep ones that don't need deploy
        .filter(|&s| !deploy.contains(s))
        .cloned()
        .collect(),
      deploy: deploy.into_iter().collect(),
      force_recreate: deploy_force_recreate,
    },
    // No full restart needed -> Deploy / restart as. pickedup.
    (false, _) => DeployIfChangedAction::Services {
      deploy: deploy.into_iter().collect(),
      restart: restart.into_iter().collect(),
      force_recreate: deploy_force_recreate,
    },
  }
}

impl super::BatchExecute for BatchPullStack {
  type Resource = Stack;
  type Single = PullStack;
  const REQUEST: fn(PullStack) -> ExecuteRequest =
    ExecuteRequest::PullStack;
  const EXECUTION: fn(PullStack) -> Execution = Execution::PullStack;
  fn single(&self, stack: String) -> PullStack {
    PullStack {
      stack,
      services: Vec::new(),
    }
  }
}

impl Resolve<ExecuteArgs> for BatchPullStack {
  #[instrument(
    "BatchPullStack",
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

/// The write before restart failed. The DeployStackIfChanged update
/// is finalized with the error, so the failure is visible.
async fn finalize_failed_write(
  mut update: Update,
  e: anyhow::Error,
) -> mogh_error::Result<Update> {
  update.push_error_log("Write Stack", format_serror(&e.into()));
  update.finalize();
  update_update(update.clone()).await?;
  Ok(update)
}

/// Writes repo based stacks before a restart (the clone / pull of the
/// repo, which brings the changed files to the host), attaching the
/// logs to the update. Only writes: a restart needs the latest files,
/// not the images, so their pull (which can fail on a registry rate
/// limit or outage) neither runs nor cancels the restart. Returns Err
/// if the write did not succeed ([stack_written]).
async fn maybe_write_stack(
  stack: &Stack,
  update: &mut Update,
) -> anyhow::Result<()> {
  if stack.config.files_on_host
    || (stack.config.repo.is_empty()
      && stack.config.linked_repo.is_empty())
  {
    // Not repo based, no pull necessary
    return Ok(());
  }
  let server =
    resource::get::<Server>(&stack.config.server_id).await?;
  let repo = if stack.config.repo.is_empty()
    && !stack.config.linked_repo.is_empty()
  {
    Some(resource::get::<Repo>(&stack.config.linked_repo).await?)
  } else {
    None
  };
  let res = pull_stack_inner(
    stack.clone(),
    Vec::new(),
    &server,
    repo,
    Some(update),
    true,
  )
  .await?;
  update.logs.extend(res.logs.iter().cloned());
  if !stack_written(&res) {
    return Err(anyhow!(
      "Failed to write the Stack before restart. See logs."
    ));
  }
  Ok(())
}

/// Whether a write only ComposePull wrote the Stack: judged by its
/// write / git logs. An older Periphery, which doesn't know
/// `write_only`, still logs in to the registry and pulls the images
/// after the write: those logs don't count, the restart needs none
/// of it.
fn stack_written(res: &ComposePullResponse) -> bool {
  res.missing_files.is_empty()
    && res
      .logs
      .iter()
      .filter(|log| !IMAGE_PULL_STAGES.contains(&log.stage.as_str()))
      .all(|log| log.success)
}

/// The log stages of the image pull which follows the write in
/// Periphery's ComposePull: the registry login, the compose command
/// wrapper's refusal, the `docker compose pull`.
const IMAGE_PULL_STAGES: [&str; 3] = [
  "Login to Registry",
  "Compose Command Wrapper",
  "Compose Pull",
];

#[instrument(
  "PullStackInner",
  skip_all,
  fields(
    stack = stack.id,
    services = format!("{services:?}"),
    write_only,
  )
)]
async fn pull_stack_inner(
  mut stack: Stack,
  services: Vec<String>,
  server: &Server,
  mut repo: Option<Repo>,
  mut update: Option<&mut Update>,
  // Only write the Stack, see [ComposePull::write_only].
  write_only: bool,
) -> anyhow::Result<ComposePullResponse> {
  crate::stack::discovery::ensure_companion_capability(&stack)
    .await?;
  if let Some(update) = update.as_mut()
    && !services.is_empty()
  {
    update.logs.push(Log::simple(
      "Service/s",
      format!(
        "Execution requested for Stack service/s {}",
        services.join(", ")
      ),
    ))
  }

  let StackRun {
    git_token,
    registry_token,
    replacers,
    secrets,
  } = prepare_stack_run(
    &mut stack,
    repo.as_mut(),
    update.map(|update| &mut update.logs),
  )
  .await?;
  let masker = secrets.map(|secrets| SecretMasker::new(&secrets));

  let mut res = periphery_client(server)
    .await?
    .request(ComposePull {
      stack,
      services,
      repo,
      git_token,
      registry_token,
      replacers,
      write_only,
    })
    .await?;

  // Compose pull output (and a compose error quoting the files)
  // can hold secrets in plaintext.
  mask_logs(&masker, &mut res.logs);

  // Ensure cached stack state up to date by updating server cache
  refresh_server_cache(server, true).await;

  Ok(res)
}

impl Resolve<ExecuteArgs> for PullStack {
  #[instrument(
    "PullStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    let (stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    let SwarmOrServer::Server(server) = swarm_or_server else {
      return Err(
        anyhow!(
          "PullStack should not be called for Stack in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    let repo = if !stack.config.files_on_host
      && !stack.config.linked_repo.is_empty()
    {
      crate::resource::get::<Repo>(&stack.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    // get the action state for the stack (or insert default).
    let action_state =
      action_states().stack.get_or_insert_default(&stack.id).await;

    // Will check to ensure stack not already busy before updating, and return Err if so.
    // The returned guard will set the action state back to default when dropped.
    let action_guard =
      action_state.update(|state| state.pulling = true)?;

    let mut update = update.clone();
    update_update(update.clone()).await?;

    let res = pull_stack_inner(
      stack,
      self.services,
      &server,
      repo,
      Some(&mut update),
      false,
    )
    .await?;

    update.logs.extend(res.logs);
    update.finalize();

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);
    update_update(update.clone()).await?;

    Ok(update)
  }
}

impl Resolve<ExecuteArgs> for StartStack {
  #[instrument(
    "StartStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    execute_compose::<StartStack>(
      &self.stack,
      self.services,
      user,
      |state| state.starting = true,
      update.clone(),
      (),
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ExecuteArgs> for RestartStack {
  #[instrument(
    "RestartStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    execute_compose::<RestartStack>(
      &self.stack,
      self.services,
      user,
      |state| {
        state.restarting = true;
      },
      update.clone(),
      (),
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ExecuteArgs> for PauseStack {
  #[instrument(
    "PauseStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    execute_compose::<PauseStack>(
      &self.stack,
      self.services,
      user,
      |state| state.pausing = true,
      update.clone(),
      (),
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ExecuteArgs> for UnpauseStack {
  #[instrument(
    "UnpauseStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    execute_compose::<UnpauseStack>(
      &self.stack,
      self.services,
      user,
      |state| state.unpausing = true,
      update.clone(),
      (),
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ExecuteArgs> for StopStack {
  #[instrument(
    "StopStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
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
    execute_compose::<StopStack>(
      &self.stack,
      self.services,
      user,
      |state| state.stopping = true,
      update.clone(),
      self.stop_time,
    )
    .await
    .map_err(Into::into)
  }
}

impl super::BatchExecute for BatchDestroyStack {
  type Resource = Stack;
  type Single = DestroyStack;
  const REQUEST: fn(DestroyStack) -> ExecuteRequest =
    ExecuteRequest::DestroyStack;
  const EXECUTION: fn(DestroyStack) -> Execution =
    Execution::DestroyStack;
  fn single(&self, stack: String) -> DestroyStack {
    DestroyStack {
      stack,
      services: Vec::new(),
      remove_orphans: false,
      stop_time: None,
    }
  }
}

impl Resolve<ExecuteArgs> for BatchDestroyStack {
  #[instrument(
    "BatchDestroyStack",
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
    super::batch_execute(&self, &self.pattern, &self.tags, user)
      .await
      .map_err(Into::into)
  }
}

impl Resolve<ExecuteArgs> for DestroyStack {
  #[instrument(
    "DestroyStack",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      services = format!("{:?}", self.services),
      remove_orphans = self.remove_orphans,
      stop_time = self.stop_time,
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
    let (stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;

    match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => {
        if !self.services.is_empty() {
          return Err(
            anyhow!("Cannot destroy specific Stack services when in Swarm mode.")
              .status_code(StatusCode::BAD_REQUEST)
          );
        }
        // The Swarm stack is removed by the project name of the
        // Stack.
        ensure_own_project(&stack).await?;

        // get the action state for the stack (or insert default).
        let action_state = action_states()
          .stack
          .get_or_insert_default(&stack.id)
          .await;

        // Will check to ensure stack not already busy before updating, and return Err if so.
        // The returned guard will set the action state back to default when dropped.
        let action_guard =
          action_state.update(|state| state.destroying = true)?;

        let mut update = update.clone();
        // Send update here for UI to recheck action state
        update_update(update.clone()).await?;

        match swarm_request(
          &swarm.config.server_ids,
          periphery_client::api::swarm::RemoveSwarmStacks {
            stacks: vec![stack.project_name(false)],
            detach: false,
          },
        )
        .await
        {
          Ok(log) => update.logs.push(log),
          Err(e) => update.push_error_log(
            "Destroy Stack",
            format_serror(
              &e.context("Failed to 'docker stack rm' on swarm")
                .into(),
            ),
          ),
        }

        // Ensure cached stack state up to date by updating swarm cache
        refresh_swarm_cache(&swarm, true).await;

        update.finalize();

        // Drop action guard before updating
        // clients to requery action state
        drop(action_guard);
        update_update(update.clone()).await?;

        Ok(update)
      }
      SwarmOrServer::Server(server) => {
        execute_compose_with_stack_and_server::<DestroyStack>(
          stack,
          server,
          self.services,
          |state| state.destroying = true,
          update.clone(),
          (self.stop_time, self.remove_orphans),
        )
        .await
        .map_err(Into::into)
      }
    }
  }
}

impl Resolve<ExecuteArgs> for RunStackService {
  #[instrument(
    "RunStackService",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      stack = self.stack,
      service = self.service,
      // Not the whole request: the env values may be secrets.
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
    let (mut stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Execute.terminal(),
    )
    .await?;

    let SwarmOrServer::Server(server) = swarm_or_server else {
      return Err(
        anyhow!(
          "RunStackService should not be called for Stack in Swarm Mode"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    };

    // The run joins the project the config names now (its network,
    // its volumes), which mustn't be another Stack's.
    ensure_deploy_project(&stack).await?;

    crate::stack::discovery::ensure_companion_capability(&stack)
      .await?;
    let mut repo = if !stack.config.files_on_host
      && !stack.config.linked_repo.is_empty()
    {
      crate::resource::get::<Repo>(&stack.config.linked_repo)
        .await?
        .into()
    } else {
      None
    };

    let action_state =
      action_states().stack.get_or_insert_default(&stack.id).await;

    // Counted, not exclusive: a run lasts as long as its command (a
    // server process never ends), and must not hold the Stack busy,
    // so Deploy / Stop / Destroy (which also removes the run
    // container) stay possible meanwhile.
    let action_guard = action_state.update_custom(
      |state| state.running_services += 1,
      |state| {
        state.running_services =
          state.running_services.saturating_sub(1)
      },
      false,
    )?;

    let mut update = update.clone();
    update_update(update.clone()).await?;

    // The run env is not interpolated: its values come with the
    // request, so interpolating them would let the caller read any
    // secret out of the run.
    let StackRun {
      git_token,
      registry_token,
      replacers,
      secrets,
    } = prepare_stack_run(
      &mut stack,
      repo.as_mut(),
      Some(&mut update.logs),
    )
    .await?;
    // The run env values are masked too: the logs are shown to
    // every user with Read on the Stack, and the values may well be
    // secrets the caller passed in plain text. They are masked even
    // when the secrets failed to load (see [RunEnvMask]).
    let run_env = RunEnvMask::new(self.env.as_ref());
    let run_env_masker =
      SecretMasker::new(&run_env.with_secrets(Default::default()));
    let masker = secrets.map(|secrets| {
      SecretMasker::new(&run_env.with_secrets(secrets))
    });

    let log = periphery_client(&server)
      .await?
      .request(ComposeRun {
        stack,
        repo,
        git_token,
        registry_token,
        replacers,
        service: self.service,
        command: self.command,
        no_tty: self.no_tty,
        no_deps: self.no_deps,
        detach: self.detach,
        service_ports: self.service_ports,
        env: self.env,
        workdir: self.workdir,
        user: self.user,
        entrypoint: self.entrypoint,
        pull: self.pull,
      })
      .await?;

    // The run output (and the compose pull / errors before it)
    // can hold secrets in plaintext.
    let mut logs = vec![log];
    mask_logs(&masker, &mut logs);
    if masker.is_err() {
      run_env_masker.mask_logs(&mut logs);
    }
    run_env.mask_tokens_in_logs(&mut logs);
    update.logs.extend(logs);
    update.finalize();

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);
    update_update(update.clone()).await?;

    Ok(update)
  }
}

/// Run env values of at least this many chars are masked anywhere,
/// like the secrets. Shorter ones only where they stand as a whole
/// token: masked anywhere, a value like `1`, `80` or `dev` would be
/// replaced inside every number and word of the output.
const RUN_ENV_ANYWHERE_LEN: usize = 8;

/// How the run env values of a RunStackService are masked in its logs.
struct RunEnvMask {
  /// (key, value) of the values masked anywhere.
  anywhere: Vec<(String, String)>,
  /// (value, placeholder) of the values masked as whole tokens,
  /// longest first.
  tokens: Vec<(String, String)>,
}

impl RunEnvMask {
  fn new(env: Option<&HashMap<String, String>>) -> RunEnvMask {
    let mut anywhere = Vec::new();
    let mut tokens = Vec::new();
    for (key, value) in env.into_iter().flatten() {
      if value.is_empty() {
        continue;
      }
      if value.chars().count() >= RUN_ENV_ANYWHERE_LEN {
        anywhere.push((key.clone(), value.clone()));
      } else {
        tokens.push((value.clone(), format!("<{key}>")));
      }
    }
    // Longest first, ties by value, never depending on the map order.
    tokens.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then(a.cmp(b)));
    RunEnvMask { anywhere, tokens }
  }

  /// The secrets to mask with, and the run env values masked
  /// anywhere under their keys. A run env value under the name of a
  /// secret with another value gets a name of its own, so both stay
  /// masked.
  fn with_secrets(
    &self,
    mut secrets: HashMap<String, String>,
  ) -> HashMap<String, String> {
    for (key, value) in &self.anywhere {
      match secrets.get(key) {
        Some(secret) if secret == value => {}
        Some(_) => {
          secrets.insert(format!("{key} (run env)"), value.clone());
        }
        None => {
          secrets.insert(key.clone(), value.clone());
        }
      }
    }
    secrets
  }

  /// Masks the short values where they stand as whole tokens.
  fn mask_tokens_in_logs(&self, logs: &mut [Log]) {
    if self.tokens.is_empty() {
      return;
    }
    for log in logs {
      log.command = mask_whole_tokens(&log.command, &self.tokens);
      log.stdout = mask_whole_tokens(&log.stdout, &self.tokens);
      log.stderr = mask_whole_tokens(&log.stderr, &self.tokens);
    }
  }
}

/// Replaces each value of `tokens` (value, placeholder), longest
/// first, where it stands as a whole token: no word char (alphanumeric
/// or `_`) right before or after it (where the value itself begins /
/// ends with one), eg. `PORT=80` or `:80 ` but not `8080`.
fn mask_whole_tokens(
  text: &str,
  tokens: &[(String, String)],
) -> String {
  let is_word = |c: char| c.is_alphanumeric() || c == '_';
  let mut res = String::with_capacity(text.len());
  let mut i = 0;
  'text: while i < text.len() {
    let before = text[..i].chars().next_back();
    for (value, placeholder) in tokens {
      if !text[i..].starts_with(value.as_str()) {
        continue;
      }
      let first = value.chars().next();
      let last = value.chars().next_back();
      let after = text[i + value.len()..].chars().next();
      let starts =
        !first.is_some_and(is_word) || !before.is_some_and(is_word);
      let ends =
        !last.is_some_and(is_word) || !after.is_some_and(is_word);
      if starts && ends {
        res.push_str(placeholder);
        i += value.len();
        continue 'text;
      }
    }
    let c = text[i..].chars().next().unwrap_or_default();
    res.push(c);
    i += c.len_utf8().max(1);
  }
  res
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    stack::StackFileDependency, update::UpdateStatus,
  };

  use super::*;

  /// Long run env values are masked anywhere, like the secrets
  /// (updated on purpose: every run env value was masked anywhere).
  #[test]
  fn long_run_env_values_are_masked_anywhere() {
    let secrets = HashMap::from([
      (String::from("DB_PASSWORD"), String::from("s3cret-db-pw")),
      (String::from("API_KEY"), String::from("k3y")),
    ]);
    let env = HashMap::from([
      // Same value as the secret of the same name.
      (String::from("DB_PASSWORD"), String::from("s3cret-db-pw")),
      // Another value under the name of a secret.
      (String::from("API_KEY"), String::from("0th3r-k3y-value")),
      (String::from("TOKEN"), String::from("t0k3n-abcdef")),
    ]);
    let run_env = RunEnvMask::new(Some(&env));
    let masker = SecretMasker::new(&run_env.with_secrets(secrets));
    assert_eq!(
      masker.mask("s3cret-db-pw k3y 0th3r-k3y-value xt0k3n-abcdefx"),
      "<DB_PASSWORD> <API_KEY> <API_KEY (run env)> x<TOKEN>x"
    );
  }

  /// Short run env values only where they stand as a whole token,
  /// so `DEBUG=1` doesn't rewrite every `1` of the output.
  #[test]
  fn short_run_env_values_are_masked_as_whole_tokens() {
    let env = HashMap::from([
      (String::from("DEBUG"), String::from("1")),
      (String::from("PORT"), String::from("80")),
      (String::from("MODE"), String::from("dev")),
    ]);
    let run_env = RunEnvMask::new(Some(&env));
    let mut logs = vec![Log::simple(
      "Run",
      String::from(
        "DEBUG=1 listening on :80 (8080 is busy), mode dev, development build 12 took 1.5s",
      ),
    )];
    run_env.mask_tokens_in_logs(&mut logs);
    assert_eq!(
      logs[0].stdout,
      "DEBUG=<DEBUG> listening on :<PORT> (8080 is busy), mode <MODE>, development build 12 took <DEBUG>.5s"
    );
    // The long values aren't token masked, the masker has them.
    assert!(run_env.tokens.iter().all(|(value, _)| value.len() < 8));
  }

  fn services(
    deploy: &[&str],
    restart: &[&str],
    force_recreate: bool,
  ) -> DeployIfChangedAction {
    DeployIfChangedAction::Services {
      deploy: deploy.iter().map(|s| s.to_string()).collect(),
      restart: restart.iter().map(|s| s.to_string()).collect(),
      force_recreate,
    }
  }

  fn is_full_deploy(action: &DeployIfChangedAction) -> bool {
    matches!(action, DeployIfChangedAction::FullDeploy { .. })
  }

  fn is_no_change(action: &DeployIfChangedAction) -> bool {
    matches!(
      action,
      DeployIfChangedAction::Services { deploy, restart, .. }
        if deploy.is_empty() && restart.is_empty()
    )
  }

  /// A UI defined Stack has no remote contents. Its latest contents
  /// are its (interpolated) config contents, which Periphery writes to
  /// the first compose file path and reads back as deployed.
  #[test]
  fn ui_defined_stack_deploys_if_its_contents_changed() {
    let deployed = [FileContents {
      path: String::from("compose.yaml"),
      contents: String::from(
        "services:\n  web:\n    image: nginx:1.27\n",
      ),
    }];

    let mut stack = Stack::default();
    stack.config.file_contents = deployed[0].contents.clone();
    assert!(is_ui_defined(&stack));
    let latest = ui_defined_contents(&stack);
    assert!(is_no_change(&deploy_if_changed_action(
      &stack,
      Some(&deployed),
      Some(&latest),
    )));

    stack.config.file_contents =
      deployed[0].contents.replace("1.27", "1.28");
    let latest = ui_defined_contents(&stack);
    assert!(is_full_deploy(&deploy_if_changed_action(
      &stack,
      Some(&deployed),
      Some(&latest),
    )));

    // Periphery writes the contents to the first compose file path.
    stack.config.file_paths =
      vec![String::from("docker-compose.yml"), String::from("b.yml")];
    assert_eq!(
      ui_defined_contents(&stack)[0].path,
      "docker-compose.yml"
    );

    stack.config.repo = String::from("mbecker20/stacks");
    assert!(!is_ui_defined(&stack));
  }

  /// A UI defined Stack whose compose file uses a secret only
  /// Periphery has: Core leaves its `[[NAME]]`, Periphery writes the
  /// value. The deploy records the file as Core sent it, so an
  /// unchanged Stack is a no-op, whether Periphery's read back has
  /// the placeholder (this Periphery) or the value (an older one),
  /// and the value is never stored (K3-1).
  #[test]
  fn ui_defined_stack_with_a_periphery_secret_compares_as_sent() {
    let compose = |password: &str| {
      format!(
        "services:\n  db:\n    environment:\n      PASSWORD: {password}\n      TOKEN: [[CORE_TOKEN]]\n"
      )
    };
    let mut stack = Stack::default();
    stack.config.file_contents = compose("[[DB_PASS]]");
    stack.config.config_files =
      vec![StackFileDependency::full_redeploy(String::from(
        "app.conf",
      ))];
    // Core's interpolation, as DeployStack (prepare_stack_run) and
    // latest_stack_contents apply it: DB_PASS is not Core's.
    let secrets = HashMap::from([(
      String::from("CORE_TOKEN"),
      String::from("core-value"),
    )]);
    Interpolator::new(Some(&HashMap::new()), &secrets)
      .interpolate_stack(&mut stack)
      .unwrap();
    let sent = stack.config.file_contents.clone();
    assert!(
      sent.contains("[[DB_PASS]]") && sent.contains("core-value")
    );

    let older_periphery = sent.replace("[[DB_PASS]]", "s3cret");
    for read_back in [sent.clone(), older_periphery] {
      let read_back = [
        StackRemoteFileContents {
          path: String::from("compose.yaml"),
          contents: read_back,
          services: Vec::new(),
          requires: StackFileRequires::Redeploy,
        },
        StackRemoteFileContents {
          path: String::from("app.conf"),
          contents: String::from("level = debug"),
          services: Vec::new(),
          requires: StackFileRequires::Redeploy,
        },
      ];
      let deployed = deployed_file_contents(&stack, &read_back);
      assert_eq!(deployed[0].contents, sent);
      // The Stack's other files are recorded as read back.
      assert_eq!(deployed[1].contents, "level = debug");
      assert!(is_no_change(&deploy_if_changed_action(
        &stack,
        Some(&deployed),
        Some(&ui_defined_contents(&stack)),
      )));
    }

    // A repo Stack records its files as read back.
    stack.config.repo = String::from("mbecker20/stacks");
    let read_back = [StackRemoteFileContents {
      path: String::from("compose.yaml"),
      contents: String::from("services: {}"),
      services: Vec::new(),
      requires: StackFileRequires::Redeploy,
    }];
    assert_eq!(
      deployed_file_contents(&stack, &read_back)[0].contents,
      "services: {}"
    );
  }

  /// DeployStackIfChanged runs its deploys / restarts by the Stack's
  /// id, never its name, which a rename during its slow steps would
  /// make another Stack's (K3-10). The per run overrides go along.
  #[test]
  fn deploy_if_changed_runs_by_stack_id() {
    let stack = Stack {
      id: String::from("6560a1b2c3d4e5f6a7b8c9d0"),
      name: String::from("web"),
      ..Default::default()
    };
    let origin = DeployStackIfChanged {
      stack: String::from("web"),
      stop_time: Some(5),
      auto_pull: Some(false),
      force_recreate: None,
      destroy_before_deploy: Some(true),
    };
    let deploy = inner_deploy(
      &stack,
      vec![String::from("db")],
      &origin,
      Some(true),
    );
    assert_eq!(deploy.stack, stack.id);
    assert_eq!(deploy.services, ["db"]);
    assert_eq!(deploy.stop_time, Some(5));
    assert_eq!(deploy.auto_pull, Some(false));
    assert_eq!(deploy.force_recreate, Some(true));
    assert_eq!(deploy.destroy_before_deploy, Some(true));
    let restart = inner_restart(&stack, Vec::new());
    assert_eq!(restart.stack, stack.id);
    assert!(restart.services.is_empty());
  }

  /// The write before a restart is judged by the write / git logs
  /// only: a failed image pull (from an older Periphery, which pulls
  /// anyway) doesn't cancel the restart a changed file needs (K3-8).
  #[test]
  fn restart_write_is_judged_by_the_write_logs() {
    let res =
      |logs: Vec<Log>, missing: &[&str]| ComposePullResponse {
        missing_files: missing
          .iter()
          .map(|f| f.to_string())
          .collect(),
        remote_errors: Vec::new(),
        logs,
      };
    let pulled = Log::simple("Git Pull", String::from("pulled"));
    assert!(stack_written(&res(vec![pulled.clone()], &[])));
    assert!(stack_written(&res(
      vec![
        pulled.clone(),
        Log::error("Login to Registry", String::from("denied")),
        Log::error("Compose Pull", String::from("rate limited")),
      ],
      &[]
    )));
    assert!(!stack_written(&res(
      vec![Log::error("Git Pull", String::from("no route"))],
      &[]
    )));
    assert!(!stack_written(&res(
      vec![Log::error("Write Stack", String::from("disk full"))],
      &[]
    )));
    assert!(!stack_written(&res(vec![pulled], &["nginx.conf"])));
  }

  /// Without latest contents (eg. never read) the changes can't be
  /// told, which must not be taken as "nothing changed".
  #[test]
  fn unknown_latest_contents_is_a_full_deploy() {
    let stack = Stack::default();
    let deployed = [FileContents {
      path: String::from("compose.yaml"),
      contents: String::from("services: {}"),
    }];
    assert!(is_full_deploy(&deploy_if_changed_action(
      &stack,
      Some(&deployed),
      None,
    )));
    assert!(is_full_deploy(&deploy_if_changed_action(
      &stack, None, None,
    )));
  }

  #[test]
  fn missing_deployed_contents_is_a_full_deploy() {
    let stack = Stack::default();
    let latest = [StackRemoteFileContents {
      path: String::from("compose.yaml"),
      contents: String::from("services: {}"),
      ..Default::default()
    }];
    assert!(is_full_deploy(&deploy_if_changed_action(
      &stack,
      None,
      Some(&latest),
    )));
  }

  /// Swarm mode only deploys whole Stacks, restarting the
  /// services (force recreate) when a changed file needs it.
  #[test]
  fn swarm_deploy_if_changed_is_a_full_deploy() {
    let full = |action: DeployIfChangedAction| match action {
      DeployIfChangedAction::FullDeploy { force_recreate } => {
        Some(force_recreate)
      }
      _ => None,
    };
    assert_eq!(
      full(
        DeployIfChangedAction::FullDeploy {
          force_recreate: false
        }
        .for_swarm()
      ),
      Some(false)
    );
    assert_eq!(
      full(DeployIfChangedAction::FullRestart.for_swarm()),
      Some(true)
    );
    assert_eq!(
      full(services(&["web"], &[], false).for_swarm()),
      Some(false)
    );
    assert_eq!(
      full(services(&["web"], &[], true).for_swarm()),
      Some(true)
    );
    assert_eq!(
      full(services(&[], &["db"], false).for_swarm()),
      Some(true)
    );
    // Nothing changed stays nothing to do.
    assert!(services(&[], &[], false).for_swarm().is_no_op());
  }

  /// Only a Services action with nothing to deploy or restart is a
  /// no-op: the run's Update is recorded as one, and never goes out
  /// in progress.
  #[test]
  fn no_op_is_nothing_to_deploy_or_restart() {
    assert!(services(&[], &[], false).is_no_op());
    assert!(services(&[], &[], true).is_no_op());
    assert!(!services(&["web"], &[], false).is_no_op());
    assert!(!services(&[], &["db"], false).is_no_op());
    assert!(
      !DeployIfChangedAction::FullDeploy {
        force_recreate: false
      }
      .is_no_op()
    );
    assert!(!DeployIfChangedAction::FullRestart.is_no_op());

    let mut update = Update::default();
    record_no_op(&mut update, &Stack::default());
    assert!(update.no_op);
    assert!(update.success);
    assert_eq!(update.status, UpdateStatus::Complete);
    assert_eq!(update.logs.len(), 1);
    assert_eq!(update.logs[0].stage, "Diff compose files");
  }
}
