use std::str::FromStr;

use anyhow::Context;
use database::encryption::FieldId;
use database::mungos::mongodb::{
  Collection,
  bson::{Document, doc, oid::ObjectId},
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
      forget_server(&resource.id),
    );
    Ok(())
  }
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
pub fn key_rotation_lock() -> &'static tokio::sync::Mutex<()> {
  static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
    std::sync::OnceLock::new();
  LOCK.get_or_init(Default::default)
}

/// What a Server key rotation did, see [rotate_server_keys].
#[derive(Debug, PartialEq)]
pub enum ServerKeyRotation {
  /// Periphery switched to this new public key, which Core stored.
  Rotated(String),
  /// Periphery's private key is given inline, not in a key file, so
  /// it isn't rotated.
  NotRotatable,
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
  /// Step 2: Core accepts `public_key` and `pending`.
  fn store_pending(
    &self,
    public_key: &str,
    pending: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Step 3: Periphery switches to `public_key`.
  fn commit(
    &self,
    public_key: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Step 4: Core accepts only `public_key`, the pending one.
  fn promote(
    &self,
    public_key: &str,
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

  async fn commit(&self, public_key: &str) -> anyhow::Result<()> {
    self
      .periphery
      .request(api::keys::CommitPrivateKeyRotation {
        public_key: public_key.to_string(),
      })
      .await?;
    Ok(())
  }

  async fn promote(&self, public_key: &str) -> anyhow::Result<()> {
    promote_pending_public_key(self.server_id, public_key).await?;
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
  } = steps.begin().await.context(
    "Failed to begin the Periphery key rotation (nothing changed)",
  )?;
  if next == current {
    return Ok(ServerKeyRotation::NotRotatable);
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
  steps.commit(&next).await.context(
    "Failed to switch Periphery to its next key. Core accepts both its current and its next key, so the Server stays reachable: the next key becomes its key at its next login with it, or with the next rotation",
  )?;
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
  }

  impl Fake {
    fn new(key: &str) -> Fake {
      Fake {
        current: Mutex::new(key.to_string()),
        next: Mutex::new(None),
        stored: Mutex::new((key.to_string(), String::new())),
        failure: Mutex::new(Failure::None),
        keys: Mutex::new(0),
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
      Ok(api::keys::BeginPrivateKeyRotationResponse {
        public_key: self.periphery_key(),
        next_public_key: next,
      })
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

    async fn commit(&self, public_key: &str) -> anyhow::Result<()> {
      if self.fails(Failure::Commit) {
        return Err(anyhow::anyhow!("not delivered"));
      }
      let mut next = self.next.lock().unwrap();
      if next.as_deref() == Some(public_key) {
        *self.current.lock().unwrap() = public_key.to_string();
        *next = None;
      } else if self.periphery_key() != public_key {
        return Err(anyhow::anyhow!("not the next key"));
      }
      if self.fails(Failure::CommitResponse) {
        return Err(anyhow::anyhow!("no response"));
      }
      Ok(())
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
        })
      }
      async fn store_pending(
        &self,
        _: &str,
        _: &str,
      ) -> anyhow::Result<()> {
        panic!("nothing to store")
      }
      async fn commit(&self, _: &str) -> anyhow::Result<()> {
        panic!("nothing to commit")
      }
      async fn promote(&self, _: &str) -> anyhow::Result<()> {
        panic!("nothing to promote")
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
}
