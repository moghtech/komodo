use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::update_one_by_id, mongodb::Collection, mongodb::bson::doc,
};
use formatting::format_serror;
use indexmap::IndexSet;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant, SwarmOrServer,
  build::Build,
  deployment::{
    Deployment, DeploymentConfig, DeploymentConfigDiff,
    DeploymentImage, DeploymentInfo, DeploymentListItem,
    DeploymentListItemInfo, DeploymentQuerySpecifics,
    DeploymentState, PartialDeploymentConfig, conversions_from_str,
  },
  environment_vars_from_str, komodo_timestamp, optional_string,
  permission::{
    PermissionLevel, PermissionLevelAndSpecifics, SpecificPermission,
  },
  resource::Resource,
  server::Server,
  swarm::Swarm,
  to_container_compatible_name,
  update::Update,
  user::User,
};
use periphery_client::api::{
  container::{RemoveContainer, RenameContainer},
  swarm::RemoveSwarmServices,
};

use crate::{
  config::core_config,
  helpers::{
    empty_or_only_spaces, periphery_client,
    query::{get_deployment_state, get_swarm_or_server},
    swarm::swarm_request,
  },
  monitor::{refresh_server_cache, refresh_swarm_cache},
  state::{
    action_states, all_resources_cache, db_client,
    deployment_status_cache,
  },
};

use super::get_check_permissions;

impl super::KomodoResource for Deployment {
  type Config = DeploymentConfig;
  type PartialConfig = PartialDeploymentConfig;
  type ConfigDiff = DeploymentConfigDiff;
  type Info = DeploymentInfo;
  type ListItem = DeploymentListItem;
  type QuerySpecifics = DeploymentQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Deployment
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Deployment(id.into())
  }

  fn validated_name(name: &str) -> String {
    to_container_compatible_name(name)
  }

  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    [
      SpecificPermission::Inspect,
      SpecificPermission::Logs,
      SpecificPermission::Terminal,
    ]
    .into_iter()
    .collect()
  }

  fn inherit_specific_permissions_from(
    _self: &Resource<Self::Config, Self::Info>,
  ) -> Option<ResourceTarget> {
    if !_self.config.swarm_id.is_empty() {
      Some(ResourceTarget::Swarm(_self.config.swarm_id.clone()))
    } else if !_self.config.server_id.is_empty() {
      Some(ResourceTarget::Server(_self.config.server_id.clone()))
    } else {
      None
    }
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().deployments
  }

  async fn to_list_item(
    deployment: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let status = deployment_status_cache().get(&deployment.id).await;
    let state =
      get_deployment_state(&deployment).await.unwrap_or_default();
    let all = all_resources_cache().load();
    let server_name = all
      .servers
      .get(&deployment.config.server_id)
      .map(|server| server.name.clone())
      .unwrap_or_default();
    let swarm_name = all
      .swarms
      .get(&deployment.config.swarm_id)
      .map(|swarm| swarm.name.clone())
      .unwrap_or_default();
    let (build_image, build_id) = match deployment.config.image {
      DeploymentImage::Build { build_id, version } => {
        let (build_name, build_id, build_version) = all
          .builds
          .get(&build_id)
          .map(|b| (b.name.clone(), b.id.clone(), b.config.version))
          .unwrap_or((
            String::from("unknown"),
            String::new(),
            Default::default(),
          ));
        let version = if version.is_none() {
          build_version.to_string()
        } else {
          version.to_string()
        };
        (format!("{build_name}:{version}"), Some(build_id))
      }
      DeploymentImage::Image { image } => (image, None),
    };
    let (image, current_digests) = status
      .as_ref()
      .map(|s| {
        (
          s.curr
            .service
            .as_ref()
            .map(|service| {
              service
                .image
                .clone()
                .unwrap_or_else(|| String::from("Unknown"))
            })
            .or_else(|| {
              s.curr.container.as_ref().map(|c| {
                c.image
                  .clone()
                  .unwrap_or_else(|| String::from("Unknown"))
              })
            }),
          s.curr.image_digests.as_ref(),
        )
      })
      .unwrap_or_default();
    let image = image.unwrap_or(build_image);
    let update_available = current_digests
      .map(|current_digests| {
        deployment
          .info
          .latest_image_digest
          .update_available(current_digests)
      })
      .unwrap_or_default();
    DeploymentListItem {
      name: deployment.name,
      id: deployment.id,
      template: deployment.template,
      tags: deployment.tags,
      resource_type: ResourceTargetVariant::Deployment,
      info: DeploymentListItemInfo {
        state,
        status: status.as_ref().and_then(|s| {
          s.curr.container.as_ref().and_then(|c| c.status.to_owned())
        }),
        custom_name: optional_string(deployment.info.deployed_name)
          .unwrap_or(deployment.config.custom_name),
        image,
        update_available,
        swarm_id: deployment.config.swarm_id,
        swarm_name,
        server_id: deployment.config.server_id,
        server_name,
        build_id,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .deployment
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateDeployment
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
    if created.config.swarm_id.is_empty()
      && created.config.server_id.is_empty()
    {
      return Ok(());
    }
    let Ok(swarm_or_server) = get_swarm_or_server(
      &created.config.swarm_id,
      &created.config.server_id,
    )
    .await
    .inspect_err(|e| {
      warn!(
        "Failed to get Swarm or Server for Deployment {} | {e:#}",
        created.name
      )
    }) else {
      return Ok(());
    };
    match swarm_or_server {
      SwarmOrServer::Swarm(swarm) => {
        refresh_swarm_cache(&swarm, true).await;
      }
      SwarmOrServer::Server(server) => {
        refresh_server_cache(&server, true).await;
      }
      SwarmOrServer::None => {}
    }
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateDeployment
  }

  async fn validate_update_config(
    id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await?;
    handle_custom_name_update(id, config).await
  }

  async fn post_update(
    updated: &Self,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    if updated.config.swarm_id.is_empty()
      && updated.config.server_id.is_empty()
    {
      super::clear_detached_status(ResourceTarget::Deployment(
        updated.id.clone(),
      ))
      .await;
    }
    Self::post_create(updated, update).await
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameDeployment
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteDeployment
  }

  async fn pre_delete(
    deployment: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    if deployment.config.swarm_id.is_empty()
      && deployment.config.server_id.is_empty()
    {
      return Ok(());
    }
    let state = get_deployment_state(deployment)
      .await
      .context("Failed to get deployment state")?;
    if matches!(
      state,
      DeploymentState::NotDeployed | DeploymentState::Unknown
    ) {
      return Ok(());
    }
    // container / service needs to be destroyed
    let swarm_or_server = match get_swarm_or_server(
      &deployment.config.swarm_id,
      &deployment.config.server_id,
    )
    .await
    {
      Ok(res) => res,
      Err(e) => {
        update.push_error_log(
          "Remove Container / Service",
          format_serror(
            &e.context(
              "Failed to retrieve Swarm / Server from database",
            )
            .into(),
          ),
        );
        return Ok(());
      }
    };
    match swarm_or_server {
      SwarmOrServer::None => {}
      SwarmOrServer::Swarm(swarm) => match swarm_request(
        &swarm.config.server_ids,
        RemoveSwarmServices {
          services: vec![deployment.deployed_name().to_string()],
        },
      )
      .await
      {
        Ok(log) => update.logs.push(log),
        Err(e) => update.push_error_log(
          "Remove Service",
          format_serror(
            &e.context("Failed to remove service").into(),
          ),
        ),
      },
      SwarmOrServer::Server(server) => {
        if !server.config.enabled {
          // Don't need to
          update.push_simple_log(
            "Remove Container",
            "Skipping container removal, server is disabled.",
          );
          return Ok(());
        }
        let periphery = match periphery_client(&server).await {
          Ok(periphery) => periphery,
          Err(e) => {
            // This case won't ever happen, as periphery_client only fallible if the server is disabled.
            // Leaving it for completeness sake
            update.push_error_log(
              "Remove Container",
              format_serror(
                &e.context("Failed to get periphery client").into(),
              ),
            );
            return Ok(());
          }
        };
        match periphery
          .request(RemoveContainer {
            name: deployment.deployed_name().to_string(),
            signal: deployment.config.termination_signal.into(),
            time: deployment.config.termination_timeout.into(),
          })
          .await
        {
          Ok(log) => update.logs.push(log),
          Err(e) => update.push_error_log(
            "Remove Container",
            format_serror(
              &e.context("Failed to remove container").into(),
            ),
          ),
        };
      }
    }

    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    deployment_status_cache().remove(&resource.id).await;
    // Resolve any open alerts on the deployment, they will
    // never be resolved by the monitor once it is deleted.
    db_client()
      .alerts
      .update_many(
        doc! { "target.type": "Deployment", "target.id": &resource.id },
        doc! { "$set": {
          "resolved": true,
          "resolved_ts": komodo_timestamp()
        } },
      )
      .await
      .context("failed to resolve open alerts for deleted deployment")?;
    Ok(())
  }
}

#[instrument("ValidateDeploymentConfig", skip_all)]
async fn validate_config(
  config: &mut PartialDeploymentConfig,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(swarm_id) = &config.swarm_id
    && !swarm_id.is_empty()
  {
    let swarm = get_check_permissions::<Swarm>(
      swarm_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Deployment to this Swarm")?;
    config.swarm_id = Some(swarm.id);
  }
  if let Some(server_id) = &config.server_id
    && !server_id.is_empty()
  {
    let server = get_check_permissions::<Server>(
      server_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Deployment to this Server")?;
    config.server_id = Some(server.id);
  }
  if let Some(DeploymentImage::Build { build_id, version }) =
    &config.image
    && !build_id.is_empty()
  {
    let build = get_check_permissions::<Build>(
      build_id,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot update deployment with this build attached.")?;
    config.image = Some(DeploymentImage::Build {
      build_id: build.id,
      version: *version,
    });
  }
  if let Some(volumes) = &config.volumes {
    conversions_from_str(volumes).context("Invalid volumes")?;
  }
  if let Some(ports) = &config.ports {
    conversions_from_str(ports).context("Invalid ports")?;
  }
  if let Some(environment) = &config.environment {
    environment_vars_from_str(environment)
      .context("Invalid environment")?;
  }
  if let Some(custom_name) = &config.custom_name
    && !custom_name.trim().is_empty()
  {
    config.custom_name =
      Some(to_container_compatible_name(custom_name));
  }
  if let Some(extra_args) = &mut config.extra_args {
    extra_args.retain(|v| !empty_or_only_spaces(v))
  }
  Ok(())
}

/// Handles a config update which changes the custom container name:
///   - Server mode: the container is renamed to keep the Deployment
///     matched to it. This runs before the update is written to the
///     database, so a failed rename rejects the update and nothing
///     is left mismatched.
///   - Swarm mode: services cannot be renamed, so the current
///     service name is pinned in info.deployed_name, and stays
///     in use until the next deploy recreates the service.
async fn handle_custom_name_update(
  id: &str,
  config: &PartialDeploymentConfig,
) -> anyhow::Result<()> {
  let Some(custom_name) = &config.custom_name else {
    return Ok(());
  };
  let deployment = super::get::<Deployment>(id).await?;
  // custom_name is already made container compatible by validate_config.
  let new_container_name = if custom_name.is_empty() {
    deployment.name.as_str()
  } else {
    custom_name.as_str()
  };
  if deployment.custom_name() == new_container_name {
    return Ok(());
  }
  if deployment.config.swarm_id.is_empty()
    && !deployment.config.server_id.is_empty()
  {
    let container_state = get_deployment_state(&deployment).await?;
    if container_state == DeploymentState::Unknown {
      return Err(anyhow!(
        "Cannot change custom container name when container status is unknown"
      ));
    }
    if container_state == DeploymentState::NotDeployed {
      return Ok(());
    }
    let server =
      super::get_stored::<Server>(&deployment.config.server_id)
        .await?;
    let log = periphery_client(&server)
      .await?
      .request(RenameContainer {
        curr_name: deployment.deployed_name().to_string(),
        new_name: new_container_name.to_string(),
      })
      .await
      .context("Failed to rename container to the new custom name")?;
    // Eg. the name is already taken on the host.
    if !log.success {
      return Err(anyhow!(
        "Failed to rename container to the new custom name | {}",
        log.stderr.trim()
      ));
    }
    // Keep the tracked deployed name matched to the renamed container.
    update_one_by_id(
      &db_client().deployments,
      &deployment.id,
      database::mungos::update::Update::Set(
        doc! { "info.deployed_name": new_container_name },
      ),
      None,
    )
    .await
    .context(
      "Failed to update deployed name on db after container rename",
    )?;
  } else if !deployment.config.swarm_id.is_empty()
    && deployment.info.deployed_name.is_empty()
    // Includes the Unknown state, in case a service
    // is still running under the current name.
    && get_deployment_state(&deployment).await?
      != DeploymentState::NotDeployed
  {
    update_one_by_id(
      &db_client().deployments,
      &deployment.id,
      database::mungos::update::Update::Set(
        doc! { "info.deployed_name": deployment.deployed_name() },
      ),
      None,
    )
    .await
    .context("Failed to pin deployed service name on db")?;
  }
  Ok(())
}

pub async fn setup_deployment_execution(
  deployment: &str,
  user: &User,
  required_permissions: PermissionLevelAndSpecifics,
) -> anyhow::Result<(Deployment, SwarmOrServer)> {
  let deployment = get_check_permissions::<Deployment>(
    deployment,
    user,
    required_permissions,
  )
  .await?;

  let swarm_or_server = get_swarm_or_server(
    &deployment.config.swarm_id,
    &deployment.config.server_id,
  )
  .await?;

  Ok((deployment, swarm_or_server))
}
