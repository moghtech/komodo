use std::collections::HashMap;

use komodo_client::{
  api::execute::Execution,
  entities::{
    ResourceTarget, ResourceTargetVariant,
    action::Action,
    alerter::Alerter,
    build::Build,
    builder::{Builder, BuilderConfig},
    deployment::{Deployment, DeploymentImage},
    procedure::{Procedure, ProcedureStage},
    repo::Repo,
    resource::Resource,
    server::Server,
    stack::Stack,
    swarm::Swarm,
    sync::ResourceSync,
  },
};

use crate::{
  helpers::all_resources::AllResourcesById, resource::KomodoResource,
  state::all_resources_cache,
};

/// Runs `$body` with `$map` bound to the [AllResourcesById] map of
/// `$variant`, or gives `$system` for the System variant (no map).
macro_rules! with_resource_map {
  ($all:expr, $variant:expr, $map:ident => $body:expr, system => $system:expr) => {
    match $variant {
      ResourceTargetVariant::System => $system,
      ResourceTargetVariant::Swarm => {
        let $map = &$all.swarms;
        $body
      }
      ResourceTargetVariant::Server => {
        let $map = &$all.servers;
        $body
      }
      ResourceTargetVariant::Stack => {
        let $map = &$all.stacks;
        $body
      }
      ResourceTargetVariant::Deployment => {
        let $map = &$all.deployments;
        $body
      }
      ResourceTargetVariant::Build => {
        let $map = &$all.builds;
        $body
      }
      ResourceTargetVariant::Repo => {
        let $map = &$all.repos;
        $body
      }
      ResourceTargetVariant::Procedure => {
        let $map = &$all.procedures;
        $body
      }
      ResourceTargetVariant::Action => {
        let $map = &$all.actions;
        $body
      }
      ResourceTargetVariant::ResourceSync => {
        let $map = &$all.syncs;
        $body
      }
      ResourceTargetVariant::Builder => {
        let $map = &$all.builders;
        $body
      }
      ResourceTargetVariant::Alerter => {
        let $map = &$all.alerters;
        $body
      }
    }
  };
}

/// Replaces the resource `id` with that resource's name in `map`,
/// or empty when there is no such resource.
fn name_of<C: Default, I: Default>(
  map: &HashMap<String, Resource<C, I>>,
  id: &mut String,
) {
  *id = map
    .get(id.as_str())
    .map(|r| r.name.clone())
    .unwrap_or_default();
}

/// The name of the resource of `variant` with `id`,
/// empty when there is no such resource.
pub fn resource_name(
  all: &AllResourcesById,
  variant: ResourceTargetVariant,
  id: &str,
) -> String {
  with_resource_map!(all, variant, map => {
    map.get(id).map(|r| r.name.clone()).unwrap_or_default()
  }, system => String::new())
}

/// The names of every resource of `variant`.
pub fn resource_names(
  all: &AllResourcesById,
  variant: ResourceTargetVariant,
) -> Vec<String> {
  with_resource_map!(all, variant, map => {
    map.values().map(|r| r.name.clone()).collect()
  }, system => Vec::new())
}

/// The target of `variant` with `id`.
pub fn target_of(
  variant: ResourceTargetVariant,
  id: String,
) -> ResourceTarget {
  match variant {
    ResourceTargetVariant::System => ResourceTarget::System(id),
    ResourceTargetVariant::Swarm => ResourceTarget::Swarm(id),
    ResourceTargetVariant::Server => ResourceTarget::Server(id),
    ResourceTargetVariant::Stack => ResourceTarget::Stack(id),
    ResourceTargetVariant::Deployment => {
      ResourceTarget::Deployment(id)
    }
    ResourceTargetVariant::Build => ResourceTarget::Build(id),
    ResourceTargetVariant::Repo => ResourceTarget::Repo(id),
    ResourceTargetVariant::Procedure => ResourceTarget::Procedure(id),
    ResourceTargetVariant::Action => ResourceTarget::Action(id),
    ResourceTargetVariant::ResourceSync => {
      ResourceTarget::ResourceSync(id)
    }
    ResourceTargetVariant::Builder => ResourceTarget::Builder(id),
    ResourceTargetVariant::Alerter => ResourceTarget::Alerter(id),
  }
}

/// The target naming the resource `target` points to by id (the
/// Sync TOML names resources where Core stores ids), empty when no
/// such resource exists. A System target is kept as it is.
pub fn named_target(
  all: &AllResourcesById,
  target: &ResourceTarget,
) -> ResourceTarget {
  let (variant, id) = target.extract_variant_id();
  if variant == ResourceTargetVariant::System {
    return target.clone();
  }
  target_of(variant, resource_name(all, variant, id))
}

/// Trait implementing replacing of linked resource ids with names for Resource Sync TOML.
pub trait ReplaceIds: KomodoResource {
  /// Replace linked ids (server_id, build_id, etc) with the resource name.
  fn replace_ids(_config: &mut Self::Config) {}
}

// These have no linked resource ids to replace
impl ReplaceIds for Server {}
impl ReplaceIds for Action {}

impl ReplaceIds for ResourceSync {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    name_of(&all.repos, &mut config.linked_repo);
  }
}

impl ReplaceIds for Swarm {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    for server_id in &mut config.server_ids {
      name_of(&all.servers, server_id);
    }
  }
}

impl ReplaceIds for Stack {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    name_of(&all.swarms, &mut config.swarm_id);
    name_of(&all.servers, &mut config.server_id);
    name_of(&all.repos, &mut config.linked_repo);
  }
}

impl ReplaceIds for Deployment {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    name_of(&all.swarms, &mut config.swarm_id);
    name_of(&all.servers, &mut config.server_id);
    if let DeploymentImage::Build { build_id, .. } = &mut config.image
    {
      name_of(&all.builds, build_id);
    }
  }
}

impl ReplaceIds for Build {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    name_of(&all.builders, &mut config.builder_id);
    name_of(&all.repos, &mut config.linked_repo);
  }
}

impl ReplaceIds for Repo {
  fn replace_ids(config: &mut Self::Config) {
    let all = all_resources_cache().load();
    name_of(&all.servers, &mut config.server_id);
    name_of(&all.builders, &mut config.builder_id);
  }
}

impl ReplaceIds for Builder {
  fn replace_ids(config: &mut Self::Config) {
    if let BuilderConfig::Server(config) = config {
      let all = all_resources_cache().load();
      for server_id in &mut config.server_ids {
        name_of(&all.servers, server_id);
      }
    }
  }
}

impl ReplaceIds for Procedure {
  fn replace_ids(config: &mut Self::Config) {
    replace_procedure_stage_ids_with_names(&mut config.stages);
  }
}

impl ReplaceIds for Alerter {
  fn replace_ids(config: &mut Self::Config) {
    if config.resources.is_empty()
      && config.except_resources.is_empty()
    {
      return;
    }

    let all = all_resources_cache().load();

    for resource in config
      .resources
      .iter_mut()
      .chain(config.except_resources.iter_mut())
    {
      *resource = named_target(&all, resource);
    }
  }
}

/// A Procedure's stages with the resource ids of their executions
/// replaced by the resource names, for its TOML.
fn replace_procedure_stage_ids_with_names(
  stages: &mut Vec<ProcedureStage>,
) {
  let all = all_resources_cache().load();
  for stage in stages {
    for execution in &mut stage.executions {
      // Replaces an id field on config with the resource name from `all`.
      macro_rules! replace_id_with_name {
          ($($Variant:ident => $field:ident, $collection:ident);* $(;)?) => {
            match &mut execution.execution {
              $(
                Execution::$Variant(config) => {
                  config.$field = all
                    .$collection
                    .get(&config.$field)
                    .map(|r| r.name.clone())
                    .unwrap_or_default();
                }
              )*
              // SendAlert maps a Vec of alerter ids
              Execution::SendAlert(config) => {
                config.alerters = config
                  .alerters
                  .iter()
                  .map(|alerter| {
                    all
                      .alerters
                      .get(alerter)
                      .map(|a| a.name.clone())
                      .unwrap_or_default()
                  })
                  .collect();
              }
              // No-op variants
              Execution::None(_)
              | Execution::BatchRunProcedure(_)
              | Execution::BatchRunAction(_)
              | Execution::BatchRunBuild(_)
              | Execution::BatchDeploy(_)
              | Execution::BatchDestroyDeployment(_)
              | Execution::BatchCloneRepo(_)
              | Execution::BatchPullRepo(_)
              | Execution::BatchBuildRepo(_)
              | Execution::BatchDeployStack(_)
              | Execution::BatchDeployStackIfChanged(_)
              | Execution::BatchPullStack(_)
              | Execution::BatchDestroyStack(_)
              | Execution::ClearRepoCache(_)
              | Execution::BackupCoreDatabase(_)
              | Execution::GlobalAutoUpdate(_)
              | Execution::RotateAllServerKeys(_)
              | Execution::RotateCoreKeys(_)
              | Execution::RotateEncryptionKey(_)
              | Execution::Sleep(_) => {}
            }
          };
        }

      replace_id_with_name!(
        RunProcedure => procedure, procedures;
        CancelProcedure => procedure, procedures;
        RunAction => action, actions;
        CancelAction => action, actions;
        RunBuild => build, builds;
        CancelBuild => build, builds;
        Deploy => deployment, deployments;
        CancelDeploy => deployment, deployments;
        PullDeployment => deployment, deployments;
        StartDeployment => deployment, deployments;
        RestartDeployment => deployment, deployments;
        PauseDeployment => deployment, deployments;
        UnpauseDeployment => deployment, deployments;
        StopDeployment => deployment, deployments;
        DestroyDeployment => deployment, deployments;
        CloneRepo => repo, repos;
        PullRepo => repo, repos;
        BuildRepo => repo, repos;
        CancelRepoBuild => repo, repos;
        StartContainer => server, servers;
        RestartContainer => server, servers;
        PauseContainer => server, servers;
        UnpauseContainer => server, servers;
        StopContainer => server, servers;
        DestroyContainer => server, servers;
        StartAllContainers => server, servers;
        RestartAllContainers => server, servers;
        PauseAllContainers => server, servers;
        UnpauseAllContainers => server, servers;
        StopAllContainers => server, servers;
        PruneContainers => server, servers;
        DeleteNetwork => server, servers;
        PruneNetworks => server, servers;
        DeleteImage => server, servers;
        PruneImages => server, servers;
        DeleteVolume => server, servers;
        PruneVolumes => server, servers;
        PruneDockerBuilders => server, servers;
        PruneBuildx => server, servers;
        PruneSystem => server, servers;
        RunSync => sync, syncs;
        CommitSync => sync, syncs;
        DeployStack => stack, stacks;
        DeployStackIfChanged => stack, stacks;
        CancelStackDeploy => stack, stacks;
        PullStack => stack, stacks;
        StartStack => stack, stacks;
        RestartStack => stack, stacks;
        PauseStack => stack, stacks;
        UnpauseStack => stack, stacks;
        StopStack => stack, stacks;
        DestroyStack => stack, stacks;
        RunStackService => stack, stacks;
        TestAlerter => alerter, alerters;
        RemoveSwarmNodes => swarm, swarms;
        UpdateSwarmNode => swarm, swarms;
        RemoveSwarmStacks => swarm, swarms;
        RemoveSwarmServices => swarm, swarms;
        CreateSwarmConfig => swarm, swarms;
        RotateSwarmConfig => swarm, swarms;
        RemoveSwarmConfigs => swarm, swarms;
        CreateSwarmSecret => swarm, swarms;
        RotateSwarmSecret => swarm, swarms;
        RemoveSwarmSecrets => swarm, swarms;
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn targets_are_named_by_id() {
    let mut all = AllResourcesById::default();
    all.servers.insert(
      String::from("s1"),
      Server {
        id: String::from("s1"),
        name: String::from("prod-1"),
        ..Resource::default()
      },
    );
    assert_eq!(
      named_target(&all, &ResourceTarget::Server(String::from("s1"))),
      ResourceTarget::Server(String::from("prod-1"))
    );
    // A missing one is named empty, System kept.
    assert_eq!(
      named_target(&all, &ResourceTarget::Server(String::from("s2"))),
      ResourceTarget::Server(String::new())
    );
    assert_eq!(
      named_target(&all, &ResourceTarget::system()),
      ResourceTarget::system()
    );
    assert_eq!(
      resource_names(&all, ResourceTargetVariant::Server),
      ["prod-1"]
    );
    assert!(
      resource_names(&all, ResourceTargetVariant::Stack).is_empty()
    );
    let mut id = String::from("s1");
    name_of(&all.servers, &mut id);
    assert_eq!(id, "prod-1");
    let mut id = String::from("s2");
    name_of(&all.servers, &mut id);
    assert_eq!(id, "");
  }
}
