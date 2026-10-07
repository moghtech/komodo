use std::str::FromStr;

use anyhow::Context;
use database::encryption::FieldId;
use database::mungos::mongodb::{
  Collection,
  bson::{doc, oid::ObjectId},
};
use indexmap::IndexSet;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant, komodo_timestamp,
  optional_string,
  permission::SpecificPermission,
  resource::Resource,
  server::{
    PartialServerConfig, Server, ServerConfig, ServerConfigDiff,
    ServerInfo, ServerListItem, ServerListItemInfo,
    ServerQuerySpecifics,
  },
  update::Update,
  user::User,
};
use periphery_client::api;

use crate::{
  config::core_config,
  encryption::SERVER_PASSKEY,
  helpers::periphery_client,
  monitor::refresh_server_cache,
  state::{
    action_states, db_client, periphery_connections,
    server_status_cache,
  },
};

impl super::KomodoResource for Server {
  type Config = ServerConfig;
  type PartialConfig = PartialServerConfig;
  type ConfigDiff = ServerConfigDiff;
  type Info = ServerInfo;
  type ListItem = ServerListItem;
  type QuerySpecifics = ServerQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Server
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Server(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(SERVER_PASSKEY, &mut config.passkey)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .passkey
      .iter_mut()
      .map(|passkey| (SERVER_PASSKEY, passkey))
      .collect()
  }

  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    [
      SpecificPermission::Terminal,
      SpecificPermission::Inspect,
      SpecificPermission::Attach,
      SpecificPermission::Logs,
      SpecificPermission::Processes,
    ]
    .into_iter()
    .collect()
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().servers
  }

  async fn to_list_item(
    server: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let status = server_status_cache().get(&server.id).await;
    let (periphery_info, system_info, system_stats) = status
      .as_ref()
      .map(|s| {
        (
          s.periphery_info.as_ref(),
          s.system_info.as_ref(),
          s.system_stats.as_ref(),
        )
      })
      .unwrap_or_default();
    let (
      version,
      public_key,
      public_ip,
      terminals_disabled,
      container_terminals_disabled,
    ) = match periphery_info {
      Some(info) => (
        Some(info.version.clone()),
        Some(info.public_key.clone()),
        info.public_ip.clone(),
        info.terminals_disabled,
        info.container_terminals_disabled,
      ),
      None => (None, None, None, true, true),
    };
    ServerListItem {
      name: server.name,
      id: server.id,
      template: server.template,
      tags: server.tags,
      resource_type: ResourceTargetVariant::Server,
      info: ServerListItemInfo {
        state: status.as_ref().map(|s| s.state).unwrap_or_default(),
        err: status.as_ref().and_then(|s| s.err.clone()),
        stats: system_stats.map(Into::into),
        alerting_thresholds: (&server.config).into(),
        core_count: system_info.and_then(|i| i.core_count),
        logical_core_count: system_info
          .and_then(|i| i.logical_core_count),
        region: server.config.region,
        address: optional_string(server.config.address),
        external_address: optional_string(
          server.config.external_address,
        ),
        send_unreachable_alerts: server
          .config
          .send_unreachable_alerts,
        send_cpu_alerts: server.config.send_cpu_alerts,
        send_mem_alerts: server.config.send_mem_alerts,
        send_disk_alerts: server.config.send_disk_alerts,
        send_version_mismatch_alerts: server
          .config
          .send_version_mismatch_alerts,
        version,
        public_key,
        attempted_public_key: optional_string(
          server.info.attempted_public_key,
        ),
        public_ip,
        terminals_disabled,
        container_terminals_disabled,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .server
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateServer
  }

  fn user_can_create(user: &User) -> bool {
    user.admin
      || (!core_config().disable_non_admin_create
        && user.create_server_permissions)
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    _user: &User,
  ) -> anyhow::Result<()> {
    if let Some(windows) = &config.maintenance_windows {
      crate::helpers::maintenance::validate_maintenance_windows(
        windows,
      )?;
    }
    Ok(())
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_server_cache(created, true).await;
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateServer
  }

  async fn validate_update_config(
    _id: &str,
    config: &mut Self::PartialConfig,
    _user: &User,
  ) -> anyhow::Result<()> {
    if let Some(windows) = &config.maintenance_windows {
      crate::helpers::maintenance::validate_maintenance_windows(
        windows,
      )?;
    }
    Ok(())
  }

  async fn post_update(
    updated: &Self,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_server_cache(updated, true).await;
    Ok(())
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameServer
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteServer
  }

  async fn pre_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    let db = db_client();

    let id = &resource.id;

    db.builders
      .update_many(
        doc! {
          "config.type": "Server",
          "config.params.server_ids": &id
        },
        doc! { "$pull": { "config.params.server_ids": &id } },
      )
      .await
      .context("failed to detach server from builders")?;

    // Server Builders not updated since before 2.3.0 still
    // store the single 'server_id', read in as 'server_ids'.
    db.builders
      .update_many(
        doc! {
          "config.type": "Server",
          "config.params.server_id": &id
        },
        doc! { "$set": { "config.params.server_id": "" } },
      )
      .await
      .context("failed to detach server from legacy builders")?;

    db.swarms
      .update_many(
        doc! { "config.server_ids": &id },
        doc! { "$pull": { "config.server_ids": &id } },
      )
      .await
      .context("failed to detach server from swarms")?;

    // The Stacks / Deployments in Swarm mode only lose a server_id
    // they don't use, the others are detached from any monitoring.
    let detached = super::stack_and_deployment_targets(doc! {
      "config.server_id": &id,
      "$or": [
        { "config.swarm_id": "" },
        { "config.swarm_id": { "$exists": false } },
      ],
    })
    .await?;

    db.deployments
      .update_many(
        doc! { "config.server_id": &id },
        doc! { "$set": { "config.server_id": "" } },
      )
      .await
      .context("failed to detach server from deployments")?;

    db.stacks
      .update_many(
        doc! { "config.server_id": &id },
        doc! { "$set": { "config.server_id": "" } },
      )
      .await
      .context("failed to detach server from stacks")?;

    for target in detached {
      super::clear_detached_status(target).await;
    }

    db.repos
      .update_many(
        doc! { "config.server_id": &id },
        doc! { "$set": { "config.server_id": "" } },
      )
      .await
      .context("failed to detach server from repos")?;

    db.alerts
      .update_many(
        doc! { "target.type": "Server", "target.id": &id },
        doc! { "$set": {
          "resolved": true,
          "resolved_ts": komodo_timestamp()
        } },
      )
      .await
      .context("failed to close deleted server alerts")?;

    let _ = db_client()
      .onboarding_keys
      .update_many(
        doc! { "onboarded": &id },
        doc! { "$pull": { "onboarded": &id } },
      )
      .await;

    let _ = db_client()
      .onboarding_keys
      .update_many(
        doc! { "copy_server": &id },
        doc! { "$set": { "copy_server": "" } },
      )
      .await;

    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    tokio::join!(
      server_status_cache().remove(&resource.id),
      periphery_connections().remove(&resource.id),
    );
    Ok(())
  }
}

pub async fn update_server_public_key(
  server_id: &str,
  public_key: &str,
) -> anyhow::Result<()> {
  db_client()
    .servers
    .update_one(
      doc! { "_id": ObjectId::from_str(server_id)? },
      doc! { "$set": { "info.public_key": public_key } },
    )
    .await
    .context("Failed to update Server public key on database")?;
  Ok(())
}

/// Rotates Periphery keys and updates
/// `server.info.public_key` to match new public key.
/// Does so without making a specific update.
pub async fn rotate_server_keys(
  server: &Server,
) -> anyhow::Result<()> {
  let periphery = periphery_client(server).await?;
  let public_key = periphery
    .request(api::keys::RotatePrivateKey {})
    .await
    .context("Failed to rotate Periphery private key")?
    .public_key;
  update_server_public_key(&server.id, &public_key).await?;
  Ok(())
}
