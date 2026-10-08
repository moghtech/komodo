use std::{collections::HashMap, time::Duration};

use anyhow::{Context, anyhow};
use formatting::{Color, bold, colored, format_serror, muted};
use futures_util::future::join_all;
use komodo_client::{
  api::{
    execute::{Deploy, DeployStack},
    read::ListBuildVersions,
  },
  entities::{
    ResourceTarget, Version,
    build::Build,
    deployment::{
      Deployment, DeploymentConfig, DeploymentImage, DeploymentState,
      PartialDeploymentConfig,
    },
    stack::{
      PartialStackConfig, Stack, StackConfig,
      StackRemoteFileContents, StackState,
    },
    sync::SyncDeployTarget,
    toml::ResourceToml,
    update::Log,
    user::sync_user,
  },
};
use mogh_resolver::Resolve;
use uuid::Uuid;

use crate::{
  api::{
    execute::{ExecuteArgs, ExecuteRequest},
    read::ReadArgs,
  },
  helpers::update::{handle_resolve_result, init_execution_update},
  state::{deployment_status_cache, stack_status_cache},
};

use super::ResourceSyncTrait;

/// All entries in here are due to be deployed,
/// after the given dependencies,
/// with the given reason.
pub type ToDeployCache = Vec<SyncDeployTarget>;

#[derive(Clone, Copy)]
pub struct SyncDeployParams<'a> {
  pub deployments: &'a [ResourceToml<PartialDeploymentConfig>],
  // Names to deployments
  pub deployment_map: &'a HashMap<String, Deployment>,
  pub stacks: &'a [ResourceToml<PartialStackConfig>],
  // Names to stacks
  pub stack_map: &'a HashMap<String, Stack>,
}

pub async fn deploy_from_cache(
  mut to_deploy: ToDeployCache,
  logs: &mut Vec<Log>,
) {
  if to_deploy.is_empty() {
    return;
  }
  let mut log = format!(
    "{}: running executions to sync deployment / stack state",
    muted("INFO")
  );
  let mut round = 1;
  let user = sync_user();

  while !to_deploy.is_empty() {
    // Collect all waiting deployments without waiting dependencies.
    let good_to_deploy = to_deploy
      .iter()
      .filter(|SyncDeployTarget { after, .. }| {
        to_deploy.iter().all(|SyncDeployTarget { target, .. }| {
          !after.contains(target)
        })
      })
      // The target / reason need the be cloned out to to_deploy is not borrowed from.
      // to_deploy will be mutably accessed later.
      .map(|SyncDeployTarget { target, reason, .. }| {
        (target.clone(), reason.clone())
      })
      .collect::<HashMap<_, _>>();

    // Only a dependency cycle leaves nothing ready to deploy
    // (refused when building the cache), stop rather than loop.
    if good_to_deploy.is_empty() {
      log.push_str(&format!(
        "\n{}: nothing left can deploy in round {}, the remaining ones wait on each other",
        colored("ERROR", Color::Red),
        bold(round)
      ));
      logs.push(Log::error("Sync Deploy", log));
      return;
    }

    // Deploy the ones ready for deployment
    let res = join_all(good_to_deploy.iter().map(
      |(target, reason)| async move {
        let id = Uuid::new_v4();
        let res = async {
          match &target {
            ResourceTarget::Deployment(name) => {
              let req = ExecuteRequest::Deploy(Deploy {
                deployment: name.to_string(),
                stop_signal: None,
                stop_time: None,
              });

              let update = init_execution_update(&req, user).await?;
              let update_id = update.id.clone();
              let ExecuteRequest::Deploy(req) = req else {
                unreachable!()
              };
              handle_resolve_result(
                req
                  .resolve(&ExecuteArgs {
                    user: user.to_owned(),
                    update,
                    task_id: id,
                  })
                  .await
                  .map_err(|e| e.error),
                &update_id,
              )
              .await
            }
            ResourceTarget::Stack(name) => {
              let req = ExecuteRequest::DeployStack(DeployStack {
                stack: name.to_string(),
                services: Vec::new(),
                stop_time: None,
                auto_pull: None,
                force_recreate: None,
                destroy_before_deploy: None,
              });

              let update = init_execution_update(&req, user).await?;
              let update_id = update.id.clone();
              let ExecuteRequest::DeployStack(req) = req else {
                unreachable!()
              };
              handle_resolve_result(
                req
                  .resolve(&ExecuteArgs {
                    user: user.to_owned(),
                    update,
                    task_id: id,
                  })
                  .await
                  .map_err(|e| e.error),
                &update_id,
              )
              .await
            }
            _ => unreachable!(),
          }
        }
        .await;
        (target, reason, res)
      },
    ))
    .await;

    let mut has_error = false;

    // Log results of deploy
    for (target, reason, res) in res {
      let (resource, name) = target.extract_variant_id();
      match res {
        Err(e) => {
          has_error = true;
          log.push_str(&format!(
            "\n{}: failed to deploy {resource} '{}' in round {} | {e:#}",
            colored("ERROR", Color::Red),
            bold(name),
            bold(round),
          ));
        }
        // A finished execution with success = false is a failed deploy.
        Ok(update) if !update.success => {
          has_error = true;
          log.push_str(&format!(
            "\n{}: failed to deploy {resource} '{}' in round {} | see update {}",
            colored("ERROR", Color::Red),
            bold(name),
            bold(round),
            update.id
          ));
        }
        Ok(_) => {
          log.push_str(&format!(
            "\n{}: deployed {resource} '{}' in round {} with reason: {reason}",
            muted("INFO"),
            bold(name),
            bold(round)
          ));
        }
      }
    }

    // Early exit if any deploy has errors
    if has_error {
      log.push_str(&format!(
        "\n{}: exited in round {} {}",
        muted("INFO"),
        bold(round),
        colored("with errors", Color::Red)
      ));
      logs.push(Log::error("Sync Deploy", log));
      return;
    }

    // Remove the deployed ones from 'to_deploy'
    to_deploy.retain(|SyncDeployTarget { target, .. }| {
      !good_to_deploy.contains_key(target)
    });

    // If there must be another round, these are dependent on the first round.
    // Sleep for 1s to allow for first round to startup
    if !to_deploy.is_empty() {
      // Increment the round
      round += 1;
      tokio::time::sleep(Duration::from_secs(1)).await;
    }
  }

  log.push_str(&format!(
    "\n{}: finished after {} round{}",
    muted("INFO"),
    bold(round),
    if round > 1 { "s" } else { Default::default() }
  ));

  logs.push(Log::simple("Sync Deploy", log));
}

pub async fn get_updates_for_view(
  params: SyncDeployParams<'_>,
) -> (Vec<SyncDeployTarget>, Option<String>) {
  match build_deploy_cache(params).await {
    Ok(targets) => (targets, None),
    Err(e) => (Vec::new(), Some(format_serror(&e.into()))),
  }
}

/// Entries are keyed by ResourceTargets wrapping "name" instead of "id".
/// If entry is None, it is confirmed no-deploy.
/// If it is Some, it is confirmed deploy with provided reason and dependencies.
///
/// Used to build up resources to deploy earlier in the sync.
type ToDeployCacheInner =
  HashMap<ResourceTarget, Option<(String, Vec<ResourceTarget>)>>;

/// Maps build ids to the Build and its latest version.
type BuildVersionCache = HashMap<String, CachedBuild>;

/// A Build attached to Deployments in the sync.
struct CachedBuild {
  build: Build,
  /// The version of its latest successful build,
  /// `None` when it was never built.
  latest_version: Option<Version>,
}

impl CachedBuild {
  async fn load(build_id: &str) -> anyhow::Result<CachedBuild> {
    let build = crate::resource::get::<Build>(build_id)
      .await
      .context("failed to get build")?;
    let latest_version = (ListBuildVersions {
      build: build.id.clone(),
      limit: Some(1),
      ..Default::default()
    })
    .resolve(&ReadArgs {
      user: sync_user().to_owned(),
    })
    .await
    .map_err(|e| e.error)
    .context("failed to get build versions")?
    .pop()
    .map(|version| version.version);
    Ok(CachedBuild {
      build,
      latest_version,
    })
  }
}

/// The tag of a container / service image reference, as Docker shows
/// it: `name:tag`, or `name:tag@sha256:...` for a Swarm service.
/// `None` without a tag. (Docker shows the image id for a container
/// whose tag was since moved to another image, which matches no tag.)
fn image_reference_tag(image: &str) -> Option<&str> {
  let image = image.split_once('@').map_or(image, |(name, _)| name);
  // A ':' before the last '/' is a registry port.
  let (_, tag) = image.rsplit_once(':')?;
  (!tag.contains('/')).then_some(tag)
}

pub async fn build_deploy_cache(
  params: SyncDeployParams<'_>,
) -> anyhow::Result<ToDeployCache> {
  check_after_cycles(params)?;

  let mut cache = ToDeployCacheInner::new();
  let mut build_version_cache = BuildVersionCache::new();

  // Just ensure they are all in the cache by looping through them all
  for deployment in params.deployments {
    build_cache_for_deployment(
      deployment,
      params,
      &mut cache,
      &mut build_version_cache,
    )
    .await?;
  }
  for stack in params.stacks {
    build_cache_for_stack(
      stack,
      params,
      &mut cache,
      &mut build_version_cache,
    )
    .await?;
  }

  let cache = cache
    .into_iter()
    .filter_map(|(target, entry)| {
      let (reason, after) = entry?;
      Some((target, (reason, after)))
    })
    .collect::<HashMap<_, _>>();

  // Have to clone here to use it after 'into_iter' below.
  // All entries in cache at this point are deploying.
  let clone = cache.clone();

  Ok(
    cache
      .into_iter()
      .map(|(target, (reason, mut after))| {
        // Only keep targets which are deploying.
        after.retain(|target| clone.contains_key(target));
        SyncDeployTarget {
          target,
          reason,
          after,
        }
      })
      .collect(),
  )
}

type BuildRes<'a> = std::pin::Pin<
  Box<
    dyn std::future::Future<Output = anyhow::Result<()>> + Send + 'a,
  >,
>;

fn build_cache_for_deployment<'a>(
  deployment: &'a ResourceToml<PartialDeploymentConfig>,
  SyncDeployParams {
    deployments,
    deployment_map,
    stacks,
    stack_map,
  }: SyncDeployParams<'a>,
  cache: &'a mut ToDeployCacheInner,
  build_version_cache: &'a mut BuildVersionCache,
) -> BuildRes<'a> {
  Box::pin(async move {
    let target = ResourceTarget::Deployment(deployment.name.clone());

    // First check existing, and continue if already handled.
    if cache.contains_key(&target) {
      return Ok(());
    }

    // Check if deployment doesn't have "deploy" enabled.
    if !deployment.deploy {
      cache.insert(target, None);
      return Ok(());
    }

    let after = get_after_as_resource_targets(
      &deployment.name,
      &deployment.after,
      deployment_map,
      deployments,
      stack_map,
      stacks,
    )?;

    let Some(original) = deployment_map.get(&deployment.name) else {
      // This block is the None case, deployment is not created, should definitely deploy
      cache.insert(
        target,
        Some((String::from("deploy on creation"), after)),
      );
      return Ok(());
    };

    let status = &deployment_status_cache()
      .get_or_insert_default(&original.id)
      .await
      .curr;
    // The lifecycle state ignores healthcheck results, so a running
    // container failing its healthcheck only redeploys if its config changed.
    let state = status.lifecycle_state;

    match state {
      DeploymentState::Unknown => {
        // Can't do anything with unknown state
        cache.insert(target, None);
        return Ok(());
      }
      DeploymentState::Running => {
        // Here can diff the changes, to see if they merit a redeploy.

        // First merge toml resource config (partial) onto default resource config.
        // Makes sure things that aren't defined in toml (come through as None) actually get removed.
        let config: DeploymentConfig =
          deployment.config.clone().into();
        let config: PartialDeploymentConfig = config.into();

        let mut diff =
          Deployment::get_diff(original.config.clone(), config)?;

        Deployment::validate_diff(&mut diff);
        // Needs to only check config fields that affect docker run
        let changed = diff.server_id.is_some()
          || diff.swarm_id.is_some()
          || diff.custom_name.is_some()
          || diff.replicas.is_some()
          || diff.image.is_some()
          || diff.image_registry_account.is_some()
          || diff.skip_secret_interp.is_some()
          || diff.network.is_some()
          || diff.restart.is_some()
          || diff.command.is_some()
          || diff.extra_args.is_some()
          || diff.ports.is_some()
          || diff.volumes.is_some()
          || diff.environment.is_some()
          || diff.labels.is_some();
        if changed {
          cache.insert(
            target,
            Some((
              String::from("deployment config has changed"),
              after,
            )),
          );
          return Ok(());
        }
      }
      // All other cases will require Deploy to enter Running state.
      _ => {
        cache.insert(
          target,
          Some((
            format!(
              "deployment has {} state",
              colored(state, Color::Red)
            ),
            after,
          )),
        );
        return Ok(());
      }
    };

    // We know the config hasn't changed at this point, but still need
    // to check if attached build has updated. Can check original for this (know it hasn't changed)
    if let DeploymentImage::Build { build_id, version } =
      &original.config.image
    {
      // A Swarm mode Deployment runs as a service, not a container.
      let deployed_tag = status
        .container
        .as_ref()
        .and_then(|container| container.image.as_deref())
        .or_else(|| {
          status
            .service
            .as_ref()
            .and_then(|service| service.image.as_deref())
        })
        .and_then(image_reference_tag);
      if !build_version_cache.contains_key(build_id) {
        let build = CachedBuild::load(build_id).await?;
        build_version_cache.insert(build_id.to_string(), build);
      }
      let build = &build_version_cache[build_id];
      let (version, reason) = if !version.is_none() {
        // Pinned to a specific build version.
        // Only redeploy if the deployed tag differs from the pin.
        (
          *version,
          format!(
            "deployed version does not match pinned version: {version}"
          ),
        )
      } else {
        // Tracking the latest build version, redeploy
        // if the build has a newer version than deployed.
        let Some(latest_version) = build.latest_version else {
          // The build has never been built.
          // Skip deploy regardless of 'after' (it can't be deployed)
          // Not sure how this would be reached on Running deployment...
          cache.insert(target, None);
          return Ok(());
        };
        (
          latest_version,
          format!("build has new version: {latest_version}"),
        )
      };
      // The tag Deploy would run (the same one, with the
      // image_tag postfix, or the commit / latest tags).
      let expected_tag =
        build.build.get_deployment_image_tag(version);
      if deployed_tag != Some(expected_tag.as_str()) {
        cache.insert(target, Some((reason, after)));
        return Ok(());
      }
    };

    // Check 'after' to see if they deploy.
    insert_target_using_after_list(
      target,
      after,
      SyncDeployParams {
        deployments,
        deployment_map,
        stacks,
        stack_map,
      },
      cache,
      build_version_cache,
    )
    .await
  })
}

fn build_cache_for_stack<'a>(
  stack: &'a ResourceToml<PartialStackConfig>,
  SyncDeployParams {
    deployments,
    deployment_map,
    stacks,
    stack_map,
  }: SyncDeployParams<'a>,
  cache: &'a mut ToDeployCacheInner,
  build_version_cache: &'a mut BuildVersionCache,
) -> BuildRes<'a> {
  Box::pin(async move {
    let target = ResourceTarget::Stack(stack.name.clone());

    // First check existing, and continue if already handled.
    if cache.contains_key(&target) {
      return Ok(());
    }

    // Check if stack doesn't have "deploy" enabled.
    if !stack.deploy {
      cache.insert(target, None);
      return Ok(());
    }

    let after = get_after_as_resource_targets(
      &stack.name,
      &stack.after,
      deployment_map,
      deployments,
      stack_map,
      stacks,
    )?;

    let Some(original) = stack_map.get(&stack.name) else {
      // This block is the None case, deployment is not created, should definitely deploy
      cache.insert(
        target,
        Some((String::from("deploy on creation"), after)),
      );
      return Ok(());
    };

    let status = &stack_status_cache()
      .get_or_insert_default(&original.id)
      .await
      .curr;
    // The lifecycle state ignores healthcheck results, so a running
    // container failing its healthcheck only redeploys if its config changed.
    let state = status.lifecycle_state;

    match state {
      StackState::Unknown => {
        // Can't do anything with unknown state
        cache.insert(target, None);
        return Ok(());
      }
      StackState::Running => {
        // Here can diff the changes, to see if they merit a redeploy.

        // See if any remote contents don't match deployed contents
        #[allow(clippy::single_match)]
        match (
          &original.info.deployed_contents,
          &original.info.remote_contents,
        ) {
          (Some(deployed_contents), Some(remote_contents)) => {
            for StackRemoteFileContents {
              path,
              contents,
              services: _services,
              requires: _requires,
            } in remote_contents
            {
              if let Some(deployed) =
                deployed_contents.iter().find(|c| &c.path == path)
              {
                if &deployed.contents != contents {
                  cache.insert(
                    target,
                    Some((
                      format!(
                        "File contents for {path} have changed"
                      ),
                      after,
                    )),
                  );
                  return Ok(());
                }
              } else {
                cache.insert(
                  target,
                  Some((
                    format!("New file contents at {path}"),
                    after,
                  )),
                );
                return Ok(());
              }
            }
          }
          // Maybe should handle other cases
          _ => {}
        }

        // Merge toml resource config (partial) onto default resource config.
        // Makes sure things that aren't defined in toml (come through as None) actually get removed.
        let config: StackConfig = stack.config.clone().into();
        let config: PartialStackConfig = config.into();

        let mut diff =
          Stack::get_diff(original.config.clone(), config)?;

        Stack::validate_diff(&mut diff);
        // Needs to only check config fields that affect docker compose command
        let changed = diff.server_id.is_some()
          || diff.swarm_id.is_some()
          || diff.config_files.is_some()
          || diff.project_name.is_some()
          || diff.run_directory.is_some()
          || diff.file_paths.is_some()
          || diff.file_contents.is_some()
          || diff.skip_secret_interp.is_some()
          || diff.extra_args.is_some()
          || diff.environment.is_some()
          || diff.env_file_path.is_some()
          || diff.additional_env_files.is_some()
          || diff.linked_repo.is_some()
          || diff.repo.is_some()
          || diff.branch.is_some()
          || diff.commit.is_some()
          || diff.compose_cmd_wrapper.is_some();
        if changed {
          cache.insert(
            target,
            Some((String::from("stack config has changed"), after)),
          );
          return Ok(());
        }
      }
      // All other cases will require Deploy to enter Running state.
      _ => {
        cache.insert(
          target,
          Some((
            format!("stack has {} state", colored(state, Color::Red)),
            after,
          )),
        );
        return Ok(());
      }
    };

    // Check 'after' to see if they deploy.
    insert_target_using_after_list(
      target,
      after,
      SyncDeployParams {
        deployments,
        deployment_map,
        stacks,
        stack_map,
      },
      cache,
      build_version_cache,
    )
    .await
  })
}

async fn insert_target_using_after_list<'a>(
  target: ResourceTarget,
  after: Vec<ResourceTarget>,
  SyncDeployParams {
    deployments,
    deployment_map,
    stacks,
    stack_map,
  }: SyncDeployParams<'a>,
  cache: &'a mut ToDeployCacheInner,
  build_version_cache: &'a mut BuildVersionCache,
) -> anyhow::Result<()> {
  for parent in &after {
    match cache.get(parent) {
      Some(Some(_)) => {
        // a parent will deploy
        let (variant, name) = parent.extract_variant_id();
        cache.insert(
          target.to_owned(),
          Some((
            format!(
              "{variant} parent dependency '{}' is deploying",
              bold(name)
            ),
            after,
          )),
        );
        return Ok(());
      }
      // The parent will not deploy, do nothing here.
      Some(None) => {}
      None => {
        match parent {
          ResourceTarget::Deployment(name) => {
            let Some(parent_deployment) =
              deployments.iter().find(|d| &d.name == name)
            else {
              // The parent is not in the sync, so won't be deploying
              // Note that cross-sync deploy dependencies are not currently supported.
              continue;
            };
            // Recurse to add the parent to cache, then check again.
            build_cache_for_deployment(
              parent_deployment,
              SyncDeployParams {
                deployments,
                deployment_map,
                stacks,
                stack_map,
              },
              cache,
              build_version_cache,
            )
            .await?;
            match cache.get(parent) {
              Some(Some(_)) => {
                // Same as the 'Some' case above
                let (variant, name) = parent.extract_variant_id();
                cache.insert(
                  target.to_owned(),
                  Some((
                    format!(
                      "{variant} parent dependency '{}' is deploying",
                      bold(name)
                    ),
                    after,
                  )),
                );
                return Ok(());
              }
              // The parent will not deploy, do nothing here.
              Some(None) => {}
              None => {
                return Err(anyhow!(
                  "Did not find parent in cache after build recursion. This should not happen."
                ));
              }
            }
          }
          ResourceTarget::Stack(name) => {
            let Some(parent_stack) =
              stacks.iter().find(|d| &d.name == name)
            else {
              // The parent is not in the sync, so won't be deploying
              // Note that cross-sync deploy dependencies are not currently supported.
              continue;
            };
            // Recurse to add the parent to cache, then check again.
            build_cache_for_stack(
              parent_stack,
              SyncDeployParams {
                deployments,
                deployment_map,
                stacks,
                stack_map,
              },
              cache,
              build_version_cache,
            )
            .await?;
            match cache.get(parent) {
              Some(Some(_)) => {
                // Same as the 'Some' case above
                let (variant, name) = parent.extract_variant_id();
                cache.insert(
                  target.to_owned(),
                  Some((
                    format!(
                      "{variant} parent dependency '{}' is deploying",
                      bold(name)
                    ),
                    after,
                  )),
                );
                return Ok(());
              }
              // The parent will not deploy, do nothing here.
              Some(None) => {}
              None => {
                return Err(anyhow!(
                  "Did not find parent in cache after build recursion. This should not happen."
                ));
              }
            }
          }
          _ => unreachable!(),
        }
      }
    }
  }

  // If it has reached here, its not deploying
  cache.insert(target, None);
  Ok(())
}

/// Refuses `after` dependencies which form a cycle (including a
/// resource listed in its own `after`): no deploy order satisfies
/// them, and building the deploy cache would recurse forever.
/// Only resources with `deploy = true` walk their `after` list.
fn check_after_cycles(
  SyncDeployParams {
    deployments,
    deployment_map,
    stacks,
    stack_map,
  }: SyncDeployParams<'_>,
) -> anyhow::Result<()> {
  let mut graph =
    HashMap::<ResourceTarget, Vec<ResourceTarget>>::new();
  for deployment in deployments.iter().filter(|d| d.deploy) {
    graph.insert(
      ResourceTarget::Deployment(deployment.name.clone()),
      get_after_as_resource_targets(
        &deployment.name,
        &deployment.after,
        deployment_map,
        deployments,
        stack_map,
        stacks,
      )?,
    );
  }
  for stack in stacks.iter().filter(|s| s.deploy) {
    graph.insert(
      ResourceTarget::Stack(stack.name.clone()),
      get_after_as_resource_targets(
        &stack.name,
        &stack.after,
        deployment_map,
        deployments,
        stack_map,
        stacks,
      )?,
    );
  }
  match find_cycle(&graph) {
    Some(cycle) => Err(anyhow!(
      "The 'after' dependencies form a cycle, which no deploy order satisfies: {}",
      cycle
        .iter()
        .map(|target| {
          let (variant, name) = target.extract_variant_id();
          format!("{variant} '{name}'")
        })
        .collect::<Vec<_>>()
        .join(" -> ")
    )),
    None => Ok(()),
  }
}

/// A cycle in the graph, as the path which closes it
/// (the first node repeated at the end), if there is one.
fn find_cycle(
  graph: &HashMap<ResourceTarget, Vec<ResourceTarget>>,
) -> Option<Vec<ResourceTarget>> {
  #[derive(Clone, Copy, PartialEq)]
  enum Mark {
    Visiting,
    Done,
  }
  let mut marks = HashMap::<&ResourceTarget, Mark>::new();
  for start in graph.keys() {
    if marks.contains_key(start) {
      continue;
    }
    // Depth first, iterative: (node, index of its next edge).
    let mut path = vec![(start, 0)];
    marks.insert(start, Mark::Visiting);
    while let Some((node, next_edge)) = path.last_mut() {
      let edges = graph.get(*node).map(Vec::as_slice).unwrap_or(&[]);
      let Some(next) = edges.get(*next_edge) else {
        marks.insert(*node, Mark::Done);
        path.pop();
        continue;
      };
      *next_edge += 1;
      match marks.get(next) {
        Some(Mark::Done) => {}
        Some(Mark::Visiting) => {
          // `next` is on the path: the cycle runs from it to here.
          let from = path.iter().position(|(n, _)| *n == next)?;
          let mut cycle = path[from..]
            .iter()
            .map(|(n, _)| (*n).clone())
            .collect::<Vec<_>>();
          cycle.push(next.clone());
          return Some(cycle);
        }
        None => {
          // A target outside the sync has no edges, it ends here.
          let Some((next, _)) = graph.get_key_value(next) else {
            continue;
          };
          marks.insert(next, Mark::Visiting);
          path.push((next, 0));
        }
      }
    }
  }
  None
}

fn get_after_as_resource_targets(
  resource_name: &str,
  after: &[String],
  // Names to deployments
  deployment_map: &HashMap<String, Deployment>,
  deployments: &[ResourceToml<PartialDeploymentConfig>],
  // Names to stacks
  stack_map: &HashMap<String, Stack>,
  stacks: &[ResourceToml<PartialStackConfig>],
) -> anyhow::Result<Vec<ResourceTarget>> {
  after
    .iter()
    .map(|name| match deployment_map.get(name) {
      Some(_) => Ok(ResourceTarget::Deployment(name.clone())),
      None => {
        if deployments
          .iter()
          .any(|deployment| deployment.name.as_str() == name)
        {
          Ok(ResourceTarget::Deployment(name.clone()))
        } else {
          match stack_map.get(name) {
            Some(_) => Ok(ResourceTarget::Stack(name.clone())),
            None => {
              if stacks
                .iter()
                .any(|stack| stack.name.as_str() == name)
              {
                Ok(ResourceTarget::Stack(name.clone()))
              } else {
                Err(anyhow!("failed to match deploy dependency in 'after' list | resource: {resource_name} | dependency: {name}"))
              }
            }
          }
        }
      }
    })
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn graph(
    edges: &[(&str, &[&str])],
  ) -> HashMap<ResourceTarget, Vec<ResourceTarget>> {
    edges
      .iter()
      .map(|(node, after)| {
        (
          ResourceTarget::Deployment(node.to_string()),
          after
            .iter()
            .map(|a| ResourceTarget::Deployment(a.to_string()))
            .collect(),
        )
      })
      .collect()
  }

  fn names(cycle: Vec<ResourceTarget>) -> Vec<String> {
    cycle
      .into_iter()
      .map(|t| t.extract_variant_id().1.to_string())
      .collect()
  }

  #[test]
  fn reads_the_tag_of_deployed_images() {
    assert_eq!(image_reference_tag("app:1.2.3"), Some("1.2.3"));
    assert_eq!(
      image_reference_tag("ghcr.io/org/app:1.2.3-dev"),
      Some("1.2.3-dev")
    );
    assert_eq!(
      image_reference_tag("registry:5000/org/app:latest"),
      Some("latest")
    );
    // Swarm service images carry the digest.
    assert_eq!(
      image_reference_tag("org/app:1.2.3@sha256:0123abcd"),
      Some("1.2.3")
    );
    // No tag.
    assert_eq!(image_reference_tag("registry:5000/org/app"), None);
    assert_eq!(image_reference_tag("org/app@sha256:0123abcd"), None);
    assert_eq!(image_reference_tag("app"), None);
  }

  #[test]
  fn finds_after_cycles() {
    // No cycle: a chain, a diamond, and a target outside the sync.
    assert!(
      find_cycle(&graph(&[
        ("a", &["b"]),
        ("b", &["c", "d"]),
        ("c", &["d"]),
        ("d", &["outside"]),
      ]))
      .is_none()
    );
    // Self reference.
    assert_eq!(
      names(find_cycle(&graph(&[("a", &["a"])])).unwrap()),
      ["a", "a"]
    );
    // Two and three long, behind a node which isn't in the cycle.
    let cycle = names(
      find_cycle(&graph(&[("a", &["b"]), ("b", &["a"])])).unwrap(),
    );
    assert!(cycle == ["a", "b", "a"] || cycle == ["b", "a", "b"]);
    let cycle = find_cycle(&graph(&[
      ("x", &["a"]),
      ("a", &["b"]),
      ("b", &["c"]),
      ("c", &["a"]),
    ]))
    .unwrap();
    assert_eq!(cycle.len(), 4);
    assert_eq!(cycle.first(), cycle.last());
    assert!(!names(cycle).contains(&String::from("x")));
  }
}
