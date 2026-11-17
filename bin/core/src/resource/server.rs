use std::str::FromStr;

use anyhow::Context;
use database::mungos::mongodb::{
  Collection,
  bson::{Document, doc, oid::ObjectId},
};
use indexmap::IndexSet;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant, komodo_timestamp,
  optional_string,
  permission::{PermissionLevel, SpecificPermission},
  resource::Resource,
  server::{
    PartialServerConfig, Server, ServerConfig, ServerConfigDiff,
    ServerInfo, ServerListItem, ServerListItemInfo,
    ServerQuerySpecifics,
  },
  update::Update,
  user::{User, system_user},
};
use periphery_client::api;

use crate::{
  config::core_config,
  helpers::{periphery_client, status::conflict},
  monitor::{forget_server, refresh_server_cache},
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

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.servers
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
      public_ip,
      terminals_disabled,
      container_terminals_disabled,
    ) = match periphery_info {
      Some(info) => (
        Some(info.version.clone()),
        info.public_ip.clone(),
        info.terminals_disabled,
        info.container_terminals_disabled,
      ),
      None => (None, None, true, true),
    };
    let public_key = shown_public_key(
      periphery_connections()
        .get(&server.id)
        .await
        .and_then(|connection| connection.logged_in_key()),
      &server.info,
    );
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
      forget_server(&resource.id),
    );
    Ok(())
  }
}

/// The Periphery public key shown for a Server: the one its
/// connection logged in with (Periphery proved it holds it), else the
/// one pinned on it. Never the key Periphery reports in its status,
/// which is only its claim.
fn shown_public_key(
  logged_in: Option<String>,
  info: &ServerInfo,
) -> Option<String> {
  logged_in.or_else(|| optional_string(&info.public_key))
}

/// Serializes giving a Server its Periphery public key with the check
/// that no other Server has that key ([check_key_free]): the pin of a
/// Server's first login ([crate::connection]) and
/// UpdateServerPublicKey. Two Servers logging in with one key at once
/// (eg. two Peripheries sharing a key file, reconnecting together
/// after Core restarts) must not both pin it. Held for the check and
/// the write only, never across a round trip to a Periphery.
pub fn key_pin_lock() -> &'static tokio::sync::Mutex<()> {
  static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();
  LOCK.get_or_init(Default::default)
}

/// The Servers other than `except` which have `public_key`, as their
/// key or as the next key of their key rotation (the key their
/// Periphery switches to).
fn servers_with_key_filter(
  public_key: &str,
  except: Option<ObjectId>,
) -> Document {
  let mut filter = doc! {
    "$or": [
      { "info.public_key": public_key },
      { "info.pending_public_key": public_key },
    ]
  };
  if let Some(except) = except {
    filter.insert("_id", doc! { "$ne": except });
  }
  filter
}

/// A Server other than `except` which has the Periphery `public_key`
/// ([servers_with_key_filter]), in `servers`. None for no key.
pub async fn server_with_key_in(
  servers: &Collection<Server>,
  public_key: &str,
  except: Option<&str>,
) -> anyhow::Result<Option<Server>> {
  if public_key.is_empty() {
    return Ok(None);
  }
  let except = except
    .map(ObjectId::from_str)
    .transpose()
    .context("Invalid Server id")?;
  servers
    .find_one(servers_with_key_filter(public_key, except))
    .await
    .context("Failed to query the database for a Server with the key")
}

/// [server_with_key_in] Core's Servers.
pub async fn server_with_key(
  public_key: &str,
  except: Option<&str>,
) -> anyhow::Result<Option<Server>> {
  server_with_key_in(&db_client().servers, public_key, except).await
}

/// The refusal (`409`) of a write giving a Server the Periphery
/// `public_key`, which another Server has: a Periphery is the identity
/// of one Server. That Server is named (`holder`) only for a user who
/// can read it ([may_name_server]).
pub fn key_taken(
  public_key: &str,
  holder: Option<&str>,
) -> anyhow::Error {
  let holder = match holder {
    Some(name) => format!("the Server '{name}'"),
    None => String::from("another Server"),
  };
  conflict(format!(
    "The Periphery public key {public_key} is the key of {holder} already. A Periphery is the identity of one Server: give each Periphery a key of its own"
  ))
}

/// Whether the name of the Server `id` may be given to `user` in an
/// error: when they can read it (an admin can). Never to the System
/// user, whose errors (a Server onboarding) go to the Periphery
/// onboarding.
pub async fn may_name_server(user: &User, id: &str) -> bool {
  user.id != system_user().id
    && crate::permission::get_check_permissions::<Server>(
      id,
      user,
      PermissionLevel::Read.into(),
    )
    .await
    .is_ok()
}

/// Refuses ([key_taken], `409`) to give the Server `except` (None for
/// a Server being created) the Periphery `public_key` when another
/// Server in `servers` has it already. `may_name` tells whether the
/// error names that Server. Servers which share a key already (pinned
/// before this check existed) keep it: only setting a key is checked.
pub async fn check_key_free_in(
  servers: &Collection<Server>,
  public_key: &str,
  except: Option<&str>,
  may_name: impl AsyncFnOnce(&Server) -> bool,
) -> anyhow::Result<()> {
  let Some(holder) =
    server_with_key_in(servers, public_key, except).await?
  else {
    return Ok(());
  };
  let named = may_name(&holder).await;
  Err(key_taken(public_key, named.then_some(holder.name.as_str())))
}

/// [check_key_free_in] Core's Servers, for a write by `user`.
pub async fn check_key_free(
  public_key: &str,
  except: Option<&str>,
  user: &User,
) -> anyhow::Result<()> {
  check_key_free_in(
    &db_client().servers,
    public_key,
    except,
    async |holder: &Server| may_name_server(user, &holder.id).await,
  )
  .await
}

/// Sets the Periphery public key of the Server by hand (or from its
/// onboarding): only this key is accepted from now on, also over the
/// next key of a key rotation in progress.
pub async fn update_server_public_key(
  server_id: &str,
  public_key: &str,
) -> anyhow::Result<()> {
  db_client()
    .servers
    .update_one(
      doc! { "_id": ObjectId::from_str(server_id)? },
      doc! { "$set": {
        "info.public_key": public_key,
        "info.pending_public_key": "",
      } },
    )
    .await
    .context("Failed to update Server public key on database")?;
  Ok(())
}

/// Serializes the key rotations of Core and the Servers
/// (RotateCoreKeys, RotateAllServerKeys, RotateServerKeys).
/// Overlapping rotations can store a Server public key which
/// isn't the one its Periphery ends up with, disconnecting it.
fn key_rotation_lock() -> &'static tokio::sync::Mutex<()> {
  static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();
  LOCK.get_or_init(Default::default)
}

/// Takes the [key_rotation_lock] for a rotation, held until its new
/// public key is stored. While another rotation holds it, the
/// rotation is refused with a [conflict] (`409`): nothing failed, a
/// retry once the other finishes goes through.
pub fn lock_key_rotation()
-> anyhow::Result<tokio::sync::MutexGuard<'static, ()>> {
  key_rotation_lock().try_lock().map_err(|_| {
    conflict(
      "Key rotation already in progress, try again once it finishes",
    )
  })
}

/// What a Server key rotation did, see [rotate_server_keys].
#[derive(Debug, PartialEq)]
pub enum ServerKeyRotation {
  /// Periphery switched to this new public key, which Core stored.
  Rotated(String),
  /// Periphery's private key is given inline, not in a key file, so
  /// it isn't rotated.
  NotRotatable,
  /// Periphery's key file can't be rotated where it is (eg. a
  /// read-only secret mount), with Periphery's reason: nothing
  /// changed, and Core keeps no next key for it. The daily rotation
  /// of all Servers skips it, as a key given inline (which such a key
  /// file was before v2.4).
  KeyFileNotRotatable(String),
}

/// Rotates the Periphery key pair of the Server in two phases, without
/// making an Update. The private key never leaves Periphery:
///
/// 1. Periphery generates its next key pair beside its key file
///    (`BeginPrivateKeyRotation`), still logging in with its current
///    key, and answers with both public keys.
/// 2. Core stores the next key as `pending_public_key`, which it
///    accepts as well as the current `public_key`.
/// 3. Periphery switches to the next key (`CommitPrivateKeyRotation`).
/// 4. Core makes it the `public_key`, the previous key no longer
///    accepted.
///
/// So whichever step fails (a response which doesn't arrive, a
/// connection which drops, Core restarting, a database write which
/// fails), Core accepts the key Periphery logs in with: the Server
/// stays reachable. After 2, the next key becomes the `public_key`
/// at Periphery's next login with it, or the next rotation completes
/// it (Periphery resumes its next key until it switched).
pub async fn rotate_server_keys(
  server: &Server,
) -> anyhow::Result<ServerKeyRotation> {
  let periphery = periphery_client(server).await?;
  rotate_keys(
    &ServerKeyRotationSteps {
      server_id: &server.id,
      periphery,
    },
    &server.info,
  )
  .await
}

/// The steps of a Server key rotation, see [rotate_server_keys]:
/// Periphery's requests and Core's database writes.
pub(crate) trait KeyRotationSteps {
  /// Step 1, Periphery's current and next public key.
  fn begin(
    &self,
  ) -> impl Future<
    Output = anyhow::Result<
      api::keys::BeginPrivateKeyRotationResponse,
    >,
  > + Send;
  /// The key the connection logged in with, the one Periphery proved
  /// it holds. The `current` key Periphery answers `begin` with is
  /// only its claim.
  fn logged_in_key(
    &self,
  ) -> impl Future<Output = Option<String>> + Send;
  /// Step 2: Core accepts `public_key` and `pending`.
  fn store_pending(
    &self,
    public_key: &str,
    pending: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Step 3: Periphery switches to `public_key`, or answers that it
  /// couldn't and aborted the rotation (`aborted`).
  fn commit(
    &self,
    public_key: &str,
  ) -> impl Future<
    Output = anyhow::Result<
      api::keys::CommitPrivateKeyRotationResponse,
    >,
  > + Send;
  /// Step 4: Core accepts only `public_key`, the pending one.
  fn promote(
    &self,
    public_key: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Core no longer accepts `pending`, the next key of a rotation
  /// Periphery dropped (it answered that its key isn't rotated),
  /// while it is the pending one.
  fn drop_pending(
    &self,
    pending: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
}

struct ServerKeyRotationSteps<'a> {
  server_id: &'a str,
  periphery: crate::periphery::PeripheryClient,
}

impl KeyRotationSteps for ServerKeyRotationSteps<'_> {
  async fn begin(
    &self,
  ) -> anyhow::Result<api::keys::BeginPrivateKeyRotationResponse> {
    self
      .periphery
      .request(api::keys::BeginPrivateKeyRotation {})
      .await
  }

  async fn logged_in_key(&self) -> Option<String> {
    periphery_connections()
      .get(&self.periphery.id)
      .await?
      .logged_in_key()
  }

  async fn store_pending(
    &self,
    public_key: &str,
    pending: &str,
  ) -> anyhow::Result<()> {
    let (filter, update) = store_pending_public_key_update(
      ObjectId::from_str(self.server_id)?,
      public_key,
      pending,
    );
    db_client().servers.update_one(filter, update).await?;
    Ok(())
  }

  async fn commit(
    &self,
    public_key: &str,
  ) -> anyhow::Result<api::keys::CommitPrivateKeyRotationResponse> {
    self
      .periphery
      .request(api::keys::CommitPrivateKeyRotation {
        public_key: public_key.to_string(),
      })
      .await
  }

  async fn promote(&self, public_key: &str) -> anyhow::Result<()> {
    promote_pending_public_key(self.server_id, public_key).await?;
    Ok(())
  }

  async fn drop_pending(&self, pending: &str) -> anyhow::Result<()> {
    let (filter, update) = drop_pending_public_key_update(
      ObjectId::from_str(self.server_id)?,
      pending,
    );
    db_client()
      .servers
      .update_one(filter, update)
      .await
      .context("Failed to update Server public key on database")?;
    Ok(())
  }
}

/// [rotate_server_keys] over its steps, for the Server with `info`.
pub(crate) async fn rotate_keys(
  steps: &impl KeyRotationSteps,
  info: &ServerInfo,
) -> anyhow::Result<ServerKeyRotation> {
  let api::keys::BeginPrivateKeyRotationResponse {
    public_key: current,
    next_public_key: next,
    not_rotatable,
  } = steps.begin().await.context(
    "Failed to begin the Periphery key rotation (nothing changed)",
  )?;
  // The key stored as the Server's is the one Periphery logged in
  // with, not the one it reports: for a Server without a key pinned
  // yet, the reported one would be stored unchecked.
  let logged_in = steps.logged_in_key().await;
  if logged_in.as_deref() != Some(current.as_str()) {
    return Err(anyhow::anyhow!(
      "Periphery reports {current} as its key, but its connection logged in with {}: the key wasn't rotated",
      logged_in.as_deref().unwrap_or("no key")
    ));
  }
  if next == current {
    // Not rotated: a next key Core still has from an earlier
    // rotation, which Periphery dropped (or never switched to), is
    // one no Periphery logs in with. Kept, it would also count as
    // taken for any other Server (D-K7).
    if !info.pending_public_key.is_empty()
      && info.pending_public_key != current
    {
      steps.drop_pending(&info.pending_public_key).await.context(
        "Periphery's key isn't rotated, but Core failed to drop the next key of an earlier rotation",
      )?;
    }
    return Ok(match not_rotatable {
      Some(reason) => ServerKeyRotation::KeyFileNotRotatable(reason),
      None => ServerKeyRotation::NotRotatable,
    });
  }
  // The connection logged in with a key Core accepts, so this is one
  // (unless the Server's key was set by hand since).
  if !info.public_key.is_empty()
    && current != info.public_key
    && current != info.pending_public_key
  {
    return Err(anyhow::anyhow!(
      "Periphery logs in with {current}, which isn't the Server's public key: the key wasn't rotated"
    ));
  }
  steps.store_pending(&current, &next).await.context(
    "Failed to store the next Periphery public key: the key wasn't rotated, Periphery keeps logging in with its current key",
  )?;
  let committed = steps.commit(&next).await.context(
    "Failed to switch Periphery to its next key. Core accepts both its current and its next key, so the Server stays reachable: the next key becomes its key at its next login with it, or with the next rotation",
  )?;
  // Periphery couldn't put the next key in place of its key file,
  // and dropped it: so does Core, which keeps no next key it can
  // never switch to.
  if let Some(reason) = committed.aborted {
    steps.drop_pending(&next).await.context(
      "Periphery couldn't switch to its next key and dropped it, but Core failed to drop it too: it accepts both keys until the next rotation",
    )?;
    return Ok(ServerKeyRotation::KeyFileNotRotatable(reason));
  }
  steps.promote(&next).await.context(
    "Periphery switched to its new key, but Core failed to store it as the Server's key: it accepts the previous key too, until Periphery logs in with the new one",
  )?;
  Ok(ServerKeyRotation::Rotated(next))
}

/// The update of step 2 of a key rotation ([rotate_server_keys]) on
/// the Server `id`: Core accepts `public_key`, the key Periphery logs
/// in with until it switches, and the next key `pending`.
fn store_pending_public_key_update(
  id: ObjectId,
  public_key: &str,
  pending: &str,
) -> (Document, Document) {
  (
    doc! { "_id": id },
    doc! { "$set": {
      "info.public_key": public_key,
      "info.pending_public_key": pending,
    } },
  )
}

/// The update making a key rotation's next key, `public_key`, the key
/// of the Server `id`: only while it is the pending one, so a key set
/// by hand meanwhile (which drops the pending one), or the next key of
/// a newer rotation, is kept.
fn promote_pending_public_key_update(
  id: ObjectId,
  public_key: &str,
) -> (Document, Document) {
  (
    doc! { "_id": id, "info.pending_public_key": public_key },
    doc! { "$set": {
      "info.public_key": public_key,
      "info.pending_public_key": "",
    } },
  )
}

/// The update dropping `pending` from the Server `id`, the next key
/// of a rotation Periphery dropped: only while it is the pending one,
/// so the next key of a newer rotation is kept.
fn drop_pending_public_key_update(
  id: ObjectId,
  pending: &str,
) -> (Document, Document) {
  (
    doc! { "_id": id, "info.pending_public_key": pending },
    doc! { "$set": { "info.pending_public_key": "" } },
  )
}

/// Makes a key rotation's next key the Server's key (step 4 of
/// [rotate_server_keys], or at Periphery's first login with it).
/// Whether it was still the pending key.
pub async fn promote_pending_public_key(
  server_id: &str,
  public_key: &str,
) -> anyhow::Result<bool> {
  let (filter, update) = promote_pending_public_key_update(
    ObjectId::from_str(server_id)?,
    public_key,
  );
  let res = db_client()
    .servers
    .update_one(filter, update)
    .await
    .context("Failed to update Server public key on database")?;
  Ok(res.modified_count > 0)
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex;

  use super::*;

  /// Where a fake rotation step fails.
  #[derive(Clone, Copy, PartialEq)]
  enum Failure {
    None,
    /// Periphery began, its response didn't arrive.
    BeginResponse,
    StorePending,
    /// The commit didn't reach Periphery.
    Commit,
    /// Periphery switched, its response didn't arrive.
    CommitResponse,
    Promote,
  }

  /// A Periphery (its current and next key) and a Server on the
  /// database (the keys Core accepts).
  struct Fake {
    current: Mutex<String>,
    next: Mutex<Option<String>>,
    /// `(public_key, pending_public_key)`.
    stored: Mutex<(String, String)>,
    failure: Mutex<Failure>,
    keys: Mutex<u32>,
    /// The current key `begin` reports, when not the one it logged
    /// in with.
    reported: Mutex<Option<String>>,
    /// Why Periphery's key file isn't rotated, which `begin` answers.
    not_rotatable: Mutex<Option<String>>,
    /// Why Periphery couldn't switch, which `commit` answers after
    /// dropping its next key.
    commit_aborts: Mutex<Option<String>>,
  }

  impl Fake {
    fn new(key: &str) -> Fake {
      Fake {
        current: Mutex::new(key.to_string()),
        next: Mutex::new(None),
        stored: Mutex::new((key.to_string(), String::new())),
        failure: Mutex::new(Failure::None),
        keys: Mutex::new(0),
        reported: Mutex::new(None),
        not_rotatable: Mutex::new(None),
        commit_aborts: Mutex::new(None),
      }
    }

    fn failing(&self, failure: Failure) -> &Self {
      *self.failure.lock().unwrap() = failure;
      self
    }

    fn fails(&self, failure: Failure) -> bool {
      *self.failure.lock().unwrap() == failure
    }

    fn info(&self) -> ServerInfo {
      let (public_key, pending_public_key) =
        self.stored.lock().unwrap().clone();
      ServerInfo {
        public_key,
        pending_public_key,
        ..Default::default()
      }
    }

    /// Whether Core accepts the key Periphery logs in with.
    fn reachable(&self) -> bool {
      let current = self.current.lock().unwrap().clone();
      let (public_key, pending) = self.stored.lock().unwrap().clone();
      current == public_key || current == pending
    }

    fn periphery_key(&self) -> String {
      self.current.lock().unwrap().clone()
    }
  }

  impl KeyRotationSteps for Fake {
    async fn begin(
      &self,
    ) -> anyhow::Result<api::keys::BeginPrivateKeyRotationResponse>
    {
      if let Some(reason) = self.not_rotatable.lock().unwrap().clone()
      {
        // Writes nothing, drops a next key left from before.
        *self.next.lock().unwrap() = None;
        return Ok(api::keys::BeginPrivateKeyRotationResponse {
          public_key: self.periphery_key(),
          next_public_key: self.periphery_key(),
          not_rotatable: Some(reason),
        });
      }
      let next = self
        .next
        .lock()
        .unwrap()
        .get_or_insert_with(|| {
          let mut keys = self.keys.lock().unwrap();
          *keys += 1;
          format!("key-{keys}")
        })
        .clone();
      if self.fails(Failure::BeginResponse) {
        return Err(anyhow::anyhow!("no response"));
      }
      let reported = self.reported.lock().unwrap().clone();
      Ok(api::keys::BeginPrivateKeyRotationResponse {
        public_key: reported.unwrap_or_else(|| self.periphery_key()),
        next_public_key: next,
        not_rotatable: None,
      })
    }

    async fn logged_in_key(&self) -> Option<String> {
      Some(self.periphery_key())
    }

    async fn store_pending(
      &self,
      public_key: &str,
      pending: &str,
    ) -> anyhow::Result<()> {
      if self.fails(Failure::StorePending) {
        return Err(anyhow::anyhow!("database error"));
      }
      *self.stored.lock().unwrap() =
        (public_key.to_string(), pending.to_string());
      Ok(())
    }

    async fn commit(
      &self,
      public_key: &str,
    ) -> anyhow::Result<api::keys::CommitPrivateKeyRotationResponse>
    {
      if self.fails(Failure::Commit) {
        return Err(anyhow::anyhow!("not delivered"));
      }
      let mut next = self.next.lock().unwrap();
      if let Some(reason) = self.commit_aborts.lock().unwrap().clone()
      {
        // Switched nothing, dropped its next key.
        *next = None;
        return Ok(api::keys::CommitPrivateKeyRotationResponse {
          aborted: Some(reason),
        });
      }
      if next.as_deref() == Some(public_key) {
        *self.current.lock().unwrap() = public_key.to_string();
        *next = None;
      } else if self.periphery_key() != public_key {
        return Err(anyhow::anyhow!("not the next key"));
      }
      if self.fails(Failure::CommitResponse) {
        return Err(anyhow::anyhow!("no response"));
      }
      Ok(Default::default())
    }

    async fn promote(&self, public_key: &str) -> anyhow::Result<()> {
      if self.fails(Failure::Promote) {
        return Err(anyhow::anyhow!("database error"));
      }
      let mut stored = self.stored.lock().unwrap();
      if stored.1 == public_key {
        *stored = (public_key.to_string(), String::new());
      }
      Ok(())
    }

    async fn drop_pending(
      &self,
      pending: &str,
    ) -> anyhow::Result<()> {
      let mut stored = self.stored.lock().unwrap();
      if stored.1 == pending {
        stored.1 = String::new();
      }
      Ok(())
    }
  }

  async fn rotate(fake: &Fake) -> anyhow::Result<ServerKeyRotation> {
    rotate_keys(fake, &fake.info()).await
  }

  /// Whichever step fails, Core accepts the key Periphery logs in
  /// with, and the next rotation completes the key change.
  #[tokio::test]
  async fn a_failed_step_leaves_the_server_reachable() {
    for failure in [
      Failure::BeginResponse,
      Failure::StorePending,
      Failure::Commit,
      Failure::CommitResponse,
      Failure::Promote,
    ] {
      let fake = Fake::new("initial");
      assert!(rotate(fake.failing(failure)).await.is_err());
      assert!(fake.reachable());
      let rotated =
        rotate(fake.failing(Failure::None)).await.unwrap();
      assert_eq!(
        rotated,
        ServerKeyRotation::Rotated(fake.periphery_key())
      );
      assert!(fake.reachable());
      // Only the new key is accepted.
      assert_eq!(
        *fake.stored.lock().unwrap(),
        (fake.periphery_key(), String::new())
      );
      assert_ne!(fake.periphery_key(), "initial");
    }
  }

  /// A rotation which completes: Periphery on its new key, which is
  /// the only one Core accepts.
  #[tokio::test]
  async fn a_rotation_switches_both_sides() {
    let fake = Fake::new("initial");
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::Rotated(String::from("key-1"))
    );
    assert_eq!(fake.periphery_key(), "key-1");
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("key-1"), String::new())
    );
    // A begin whose response was lost is resumed: the same next key.
    let fake = Fake::new("initial");
    assert!(
      rotate(fake.failing(Failure::BeginResponse)).await.is_err()
    );
    rotate(fake.failing(Failure::None)).await.unwrap();
    assert_eq!(fake.periphery_key(), "key-1");
  }

  /// A Periphery which switched while Core didn't hear back logs in
  /// with its new key, which becomes the Server's key.
  #[tokio::test]
  async fn a_login_with_the_pending_key_completes_the_rotation() {
    let fake = Fake::new("initial");
    assert!(
      rotate(fake.failing(Failure::CommitResponse)).await.is_err()
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("initial"), String::from("key-1"))
    );
    // What a login with the pending key does.
    fake.failing(Failure::None).promote("key-1").await.unwrap();
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("key-1"), String::new())
    );
    assert!(fake.reachable());
  }

  /// An inline Periphery key isn't rotated, and a Periphery logging in
  /// with a key the Server doesn't have isn't rotated either.
  #[tokio::test]
  async fn keys_which_cannot_be_rotated_change_nothing() {
    struct Inline;
    impl KeyRotationSteps for Inline {
      async fn begin(
        &self,
      ) -> anyhow::Result<api::keys::BeginPrivateKeyRotationResponse>
      {
        Ok(api::keys::BeginPrivateKeyRotationResponse {
          public_key: String::from("inline"),
          next_public_key: String::from("inline"),
          not_rotatable: None,
        })
      }
      async fn logged_in_key(&self) -> Option<String> {
        Some(String::from("inline"))
      }
      async fn store_pending(
        &self,
        _: &str,
        _: &str,
      ) -> anyhow::Result<()> {
        panic!("nothing to store")
      }
      async fn commit(
        &self,
        _: &str,
      ) -> anyhow::Result<api::keys::CommitPrivateKeyRotationResponse>
      {
        panic!("nothing to commit")
      }
      async fn promote(&self, _: &str) -> anyhow::Result<()> {
        panic!("nothing to promote")
      }
      async fn drop_pending(&self, _: &str) -> anyhow::Result<()> {
        panic!("nothing to drop")
      }
    }
    let info = ServerInfo {
      public_key: String::from("inline"),
      ..Default::default()
    };
    assert_eq!(
      rotate_keys(&Inline, &info).await.unwrap(),
      ServerKeyRotation::NotRotatable
    );

    let fake = Fake::new("periphery");
    *fake.stored.lock().unwrap() =
      (String::from("set-by-hand"), String::new());
    assert!(rotate(&fake).await.is_err());
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("set-by-hand"), String::new())
    );
    assert_eq!(fake.periphery_key(), "periphery");
  }

  /// K-C-1: a key file Periphery can't rotate where it is (a
  /// read-only secret mount) is skipped with Periphery's reason, as a
  /// key given inline: nothing is stored, the Server keeps its key.
  /// A next key left from an earlier rotation (eg. one whose commit
  /// failed, before this) is dropped. Before, the begin failed, and
  /// the daily "Rotate Server Keys" with it.
  #[tokio::test]
  async fn a_key_file_which_cannot_be_rotated_is_skipped() {
    let fake = Fake::new("periphery");
    *fake.not_rotatable.lock().unwrap() =
      Some(String::from("read-only directory"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::KeyFileNotRotatable(String::from(
        "read-only directory"
      ))
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("periphery"), String::new())
    );

    // A next key Core still had: dropped.
    *fake.stored.lock().unwrap() =
      (String::from("periphery"), String::from("stale-next"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::KeyFileNotRotatable(String::from(
        "read-only directory"
      ))
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("periphery"), String::new())
    );
    assert!(fake.reachable());
    assert_eq!(fake.periphery_key(), "periphery");
  }

  /// K-C-1: a commit Periphery couldn't make (its key file turned out
  /// not replaceable at the switch) is aborted on both sides: Core
  /// drops the next key it stored, so no pending key stays on the
  /// Server, and answers the reason as a key file not rotated. The
  /// next run, which Periphery answers as not rotatable, is skipped.
  #[tokio::test]
  async fn a_commit_periphery_aborts_leaves_no_pending_key() {
    let fake = Fake::new("periphery");
    *fake.commit_aborts.lock().unwrap() =
      Some(String::from("read-only single file mount"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::KeyFileNotRotatable(String::from(
        "read-only single file mount"
      ))
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("periphery"), String::new())
    );
    assert_eq!(fake.periphery_key(), "periphery");
    assert!(fake.reachable());

    *fake.not_rotatable.lock().unwrap() =
      Some(String::from("read-only single file mount"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::KeyFileNotRotatable(String::from(
        "read-only single file mount"
      ))
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("periphery"), String::new())
    );
  }

  #[test]
  fn a_dropped_next_key_is_dropped_only_while_pending() {
    let id = ObjectId::new();
    let (filter, update) = drop_pending_public_key_update(id, "next");
    assert_eq!(
      filter,
      doc! { "_id": id, "info.pending_public_key": "next" }
    );
    assert_eq!(
      update,
      doc! { "$set": { "info.pending_public_key": "" } }
    );
  }

  /// K4-2: the key stored is the one the connection logged in with.
  /// A Periphery reporting another one as its current key isn't
  /// rotated, whether the Server has a key pinned or not.
  #[tokio::test]
  async fn a_reported_key_other_than_the_logged_in_one_is_refused() {
    let pinned = || (String::from("periphery"), String::new());
    // Without a pinned key, the reported key would be stored as is.
    for stored in [pinned(), (String::new(), String::new())] {
      let fake = Fake::new("periphery");
      *fake.stored.lock().unwrap() = stored.clone();
      *fake.reported.lock().unwrap() = Some(String::from("attacker"));
      let e = rotate(&fake).await.unwrap_err();
      assert_eq!(
        e.to_string(),
        "Periphery reports attacker as its key, but its connection logged in with periphery: the key wasn't rotated"
      );
      assert_eq!(*fake.stored.lock().unwrap(), stored);
      assert_eq!(fake.periphery_key(), "periphery");
      // Reporting the key it logged in with, it is rotated.
      *fake.reported.lock().unwrap() = None;
      assert_eq!(
        rotate(&fake).await.unwrap(),
        ServerKeyRotation::Rotated(String::from("key-1"))
      );
    }
    // A pending key accepted at login, while the pinned one is
    // reported: refused too.
    let fake = Fake::new("pending");
    *fake.stored.lock().unwrap() =
      (String::from("pinned"), String::from("pending"));
    *fake.reported.lock().unwrap() = Some(String::from("pinned"));
    assert!(rotate(&fake).await.is_err());
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("pinned"), String::from("pending"))
    );
  }

  #[test]
  fn the_pending_key_is_promoted_only_while_pending() {
    let id = ObjectId::new();
    let (filter, update) =
      promote_pending_public_key_update(id, "next");
    assert_eq!(
      filter,
      doc! { "_id": id, "info.pending_public_key": "next" }
    );
    assert_eq!(
      update,
      doc! { "$set": {
        "info.public_key": "next",
        "info.pending_public_key": "",
      } }
    );
    let (filter, update) =
      store_pending_public_key_update(id, "current", "next");
    assert_eq!(filter, doc! { "_id": id });
    assert_eq!(
      update,
      doc! { "$set": {
        "info.public_key": "current",
        "info.pending_public_key": "next",
      } }
    );
  }

  /// D-K7, K4-2: the public key shown for a Server is the one its
  /// connection logged in with, else the one pinned on it.
  #[test]
  fn the_shown_key_is_the_one_logged_in_with() {
    let info = ServerInfo {
      public_key: String::from("pinned"),
      ..Default::default()
    };
    assert_eq!(
      shown_public_key(Some(String::from("logged-in")), &info)
        .as_deref(),
      Some("logged-in")
    );
    assert_eq!(
      shown_public_key(None, &info).as_deref(),
      Some("pinned")
    );
    assert_eq!(shown_public_key(None, &ServerInfo::default()), None);
  }

  /// D-K7: the Servers which have a key: as their key, or as the
  /// next key of their rotation, other than the one being given it.
  #[test]
  fn a_key_is_looked_up_on_every_other_server() {
    let id = ObjectId::new();
    assert_eq!(
      servers_with_key_filter("key", Some(id)),
      doc! {
        "$or": [
          { "info.public_key": "key" },
          { "info.pending_public_key": "key" },
        ],
        "_id": { "$ne": id },
      }
    );
    assert_eq!(
      servers_with_key_filter("key", None),
      doc! {
        "$or": [
          { "info.public_key": "key" },
          { "info.pending_public_key": "key" },
        ],
      }
    );
  }

  /// D-K7: a write giving a Server a key another Server has is a
  /// `409`, naming that Server only when asked to.
  #[test]
  fn a_taken_key_is_a_conflict() {
    for (holder, named) in [
      (None, "another Server"),
      (Some("prod-db"), "the Server 'prod-db'"),
    ] {
      let e = key_taken("MCowBQ...", holder);
      assert_eq!(
        e.to_string(),
        format!(
          "The Periphery public key MCowBQ... is the key of {named} already. A Periphery is the identity of one Server: give each Periphery a key of its own"
        )
      );
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::CONFLICT
      );
    }
  }

  /// K-C-1 on a real MongoDB: dropping the next key of a rotation
  /// Periphery dropped clears it only while it is the pending one,
  /// and leaves the Server's key; a newer rotation's next key stays.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn dropped_next_keys_are_dropped_on_mongodb() {
    let db = crate::helpers::index_use::live_database(
      "server_dropped_next_keys",
    )
    .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let id = client
      .servers
      .insert_one(Server {
        name: String::from("web-1"),
        info: ServerInfo {
          public_key: String::from("current"),
          pending_public_key: String::from("next"),
          ..Default::default()
        },
        ..Default::default()
      })
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap();
    let stored = async || {
      let info = client
        .servers
        .find_one(doc! { "_id": id })
        .await
        .unwrap()
        .unwrap()
        .info;
      (info.public_key, info.pending_public_key)
    };
    let drop = async |pending: &str| {
      let (filter, update) =
        drop_pending_public_key_update(id, pending);
      client.servers.update_one(filter, update).await.unwrap();
    };
    // Not the pending one (a newer rotation's): kept.
    drop("older").await;
    assert_eq!(
      stored().await,
      (String::from("current"), String::from("next"))
    );
    drop("next").await;
    assert_eq!(
      stored().await,
      (String::from("current"), String::new())
    );
    db.drop().await.unwrap();
  }

  /// D-K7 on a real MongoDB: a key another Server has (as its key or
  /// its pending one) is refused with a `409`, which names that
  /// Server only when `may_name` says so; the Server's own key, no
  /// key, and a key nobody has are free. Servers sharing a key
  /// already are left as they are.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn taken_keys_are_refused_on_mongodb() {
    let db =
      crate::helpers::index_use::live_database("server_keys").await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let insert = async |name: &str, key: &str, pending: &str| {
      client
        .servers
        .insert_one(Server {
          name: name.to_string(),
          info: ServerInfo {
            public_key: key.to_string(),
            pending_public_key: pending.to_string(),
            ..Default::default()
          },
          ..Default::default()
        })
        .await
        .unwrap()
        .inserted_id
        .as_object_id()
        .unwrap()
        .to_hex()
    };
    let prod = insert("prod-db", "prod-key", "").await;
    let rotating = insert("rotating", "old-key", "next-key").await;
    let mine = insert("mine", "", "").await;
    // Shared before the check: both keep it.
    let shared_a = insert("shared-a", "shared-key", "").await;
    let shared_b = insert("shared-b", "shared-key", "").await;

    let check = async |key: &str,
                       except: Option<&str>,
                       name: bool| {
      check_key_free_in(&client.servers, key, except, async |_| name)
        .await
    };
    // Another Server's key, or the next key of its rotation.
    for (key, holder) in
      [("prod-key", "prod-db"), ("next-key", "rotating")]
    {
      for except in [None, Some(mine.as_str())] {
        let e = check(key, except, false).await.unwrap_err();
        assert!(e.to_string().contains("another Server"), "{e}");
        assert!(!e.to_string().contains(holder), "{e}");
        let e = check(key, except, true).await.unwrap_err();
        assert!(
          e.to_string().contains(&format!("the Server '{holder}'")),
          "{e}"
        );
      }
    }
    // The Server's own keys, no key, a key nobody has.
    check("prod-key", Some(&prod), true).await.unwrap();
    check("next-key", Some(&rotating), true).await.unwrap();
    check("", Some(&mine), true).await.unwrap();
    check("", None, true).await.unwrap();
    check("new-key", Some(&mine), true).await.unwrap();
    // A shared key is still refused to a third Server, and each of
    // the two finds the other.
    assert!(check("shared-key", Some(&mine), false).await.is_err());
    let found = server_with_key_in(
      &client.servers,
      "shared-key",
      Some(&shared_a),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(found.id, shared_b);
  }

  /// K2-4: a rotation while another one holds the lock is a `409`
  /// (nothing failed, a retry goes through), and the lock is free
  /// again once the rotation holding it ends.
  #[test]
  fn overlapping_key_rotations_are_conflicts() {
    let held = lock_key_rotation().unwrap();
    let e = lock_key_rotation().unwrap_err();
    assert_eq!(
      e.to_string(),
      "Key rotation already in progress, try again once it finishes"
    );
    assert_eq!(
      crate::helpers::status::marked_status(e.into()).status,
      mogh_error::StatusCode::CONFLICT
    );
    drop(held);
    drop(lock_key_rotation().unwrap());
  }
}
