use std::str::FromStr;

use anyhow::Context;
use database::mungos::mongodb::{
  Collection,
  bson::{Bson, Document, doc, oid::ObjectId},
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
        .and_then(|connection| connection.proved_key()),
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

  /// A Periphery key another Server has is refused
  /// ([check_key_free]). Two Peripheries with one key file which
  /// onboard at once don't both get a Server.
  async fn pre_insert(
    info: &Self::Info,
    user: &User,
  ) -> anyhow::Result<Option<tokio::sync::MutexGuard<'static, ()>>>
  {
    if info.public_key.is_empty() {
      return Ok(None);
    }
    let pin = key_pin_lock().lock().await;
    check_key_free(&info.public_key, None, user).await?;
    Ok(Some(pin))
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
/// which is only its claim. In the form of [PeripheryKey::shown]:
/// with the fingerprint of the post-quantum key Periphery proved (or
/// which is pinned) behind it.
fn shown_public_key(
  logged_in: Option<String>,
  info: &ServerInfo,
) -> Option<String> {
  logged_in.or_else(|| {
    (!info.public_key.is_empty()).then(|| {
      PeripheryKey {
        public_key: &info.public_key,
        post_quantum: &info.public_key_post_quantum,
      }
      .shown()
    })
  })
}

/// A Periphery public key with the post-quantum key which goes with
/// it, as a Server stores the two (`public_key` and
/// `public_key_post_quantum`, or the `pending_` pair).
///
/// Its string form is how a side from v2.4 on tells a key
/// ([mogh_pki::pq::HybridPublicKey]): the X25519 public key, alone or
/// followed by a `.` and the fingerprint of its ML-DSA-65 key
/// (`<public key>.<fingerprint>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeripheryKey<'a> {
  /// The X25519 public key (base64 spki der).
  pub public_key: &'a str,
  /// The fingerprint of the ML-DSA-65 key, empty for none.
  pub post_quantum: &'a str,
}

impl<'a> PeripheryKey<'a> {
  /// Splits the string form. What follows the last `.` is the
  /// fingerprint when it reads as one. Nothing is checked to be a
  /// key: what isn't one matches no login, and what a user gives is
  /// parsed first (`HybridPublicKey::parse`).
  pub fn split(key: &'a str) -> PeripheryKey<'a> {
    let key = key.trim();
    match key.rsplit_once(mogh_pki::pq::HYBRID_SEPARATOR) {
      Some((public_key, post_quantum))
        if mogh_pki::pq::PqFingerprint::parse(post_quantum)
          .is_ok() =>
      {
        PeripheryKey {
          public_key,
          post_quantum,
        }
      }
      _ => PeripheryKey {
        public_key: key,
        post_quantum: "",
      },
    }
  }

  /// The string form.
  pub fn shown(self) -> String {
    if self.post_quantum.is_empty() {
      self.public_key.to_string()
    } else {
      format!(
        "{}{}{}",
        self.public_key,
        mogh_pki::pq::HYBRID_SEPARATOR,
        self.post_quantum
      )
    }
  }
}

/// Whether a Server with these keys has a post-quantum key pinned:
/// with its key, or with the next key of its rotation.
pub fn pins_post_quantum(info: &ServerInfo) -> bool {
  !info.public_key_post_quantum.is_empty()
    || !info.pending_public_key_post_quantum.is_empty()
}

/// Serializes giving a Server its Periphery public key with the check
/// that no other Server has that key ([check_key_free]): the pin of a
/// Server's first login ([crate::connection]), a Server created with
/// its key, and UpdateServerPublicKey. Two Servers logging in with
/// one key at once (eg. two Peripheries sharing a key file,
/// reconnecting together after Core restarts) must not both pin it.
/// Held for the check and the write only, never across a round trip
/// to a Periphery.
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

/// Sets the Periphery public key of the Server from its onboarding:
/// only this key is accepted from now on, also over the next key of a
/// key rotation in progress. `public_key` in its string form
/// ([PeripheryKey]): the post-quantum key pinned with the Server's
/// key is replaced too, by the one named with the key, or by none
/// (the next one Periphery proves is pinned then).
pub async fn update_server_public_key(
  server_id: &str,
  public_key: &str,
) -> anyhow::Result<()> {
  db_client()
    .servers
    .update_one(
      doc! { "_id": ObjectId::from_str(server_id)? },
      set_public_key_update(public_key),
    )
    .await
    .context("Failed to update Server public key on database")?;
  Ok(())
}

/// [update_server_public_key] by hand, for a `key` (with its
/// post-quantum key apart, as the Server stores them) which was
/// decided on the keys the Server had (`read`). Whether it still had
/// them: keys which changed meanwhile (a login which pinned its
/// post-quantum key, a step of a key rotation) are kept, and nothing
/// is stored.
pub async fn update_server_key(
  server_id: &str,
  read: &ServerInfo,
  key: PeripheryKey<'_>,
) -> anyhow::Result<bool> {
  let res = db_client()
    .servers
    .update_one(
      has_keys_filter(ObjectId::from_str(server_id)?, read),
      set_key_update(key),
    )
    .await
    .context("Failed to update Server public key on database")?;
  // Matched, rather than modified: the Server's own key may be saved
  // again.
  Ok(res.matched_count > 0)
}

/// The update giving a Server the Periphery `public_key` (string
/// form, [PeripheryKey]) as its only key.
fn set_public_key_update(public_key: &str) -> Document {
  set_key_update(PeripheryKey::split(public_key))
}

/// The update giving a Server the Periphery `key` as its only key.
fn set_key_update(key: PeripheryKey<'_>) -> Document {
  doc! { "$set": {
    "info.public_key": key.public_key,
    "info.public_key_post_quantum": key.post_quantum,
    "info.pending_public_key": "",
    "info.pending_public_key_post_quantum": "",
  } }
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
  /// Periphery runs a version before v2.4, which can't rotate its
  /// keys, with how Core knows ([periphery_before_v2_4]): nothing was
  /// asked of it. Asked, it didn't answer, and the rotation failed
  /// after 10 s. The daily rotation of all Servers skips it.
  PeripheryBeforeV2_4(String),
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
///
/// Periphery tells its keys with the fingerprint of their
/// post-quantum key ([PeripheryKey]): the next key is stored with
/// it, so its first login has to prove both.
///
/// Step 2 is stored on the keys of `server` as they were read: when
/// they changed since (set by hand, or pinned by a login), nothing
/// is stored and the key isn't rotated. So `server` is read right
/// before the rotation.
pub async fn rotate_server_keys(
  server: &Server,
) -> anyhow::Result<ServerKeyRotation> {
  let periphery = periphery_client(server).await?;
  // A Periphery before v2.4 doesn't answer the first request of the
  // rotation, which fails after 10 s: in the daily rotation of all
  // Servers, which goes through them one after another, for each
  // such Server.
  if let Some(known) = periphery_before_v2_4(server).await {
    return Ok(ServerKeyRotation::PeripheryBeforeV2_4(known));
  }
  rotate_keys(
    &ServerKeyRotationSteps {
      server_id: &server.id,
      periphery,
    },
    &server.info,
  )
  .await
}

/// How Core knows that the Periphery of `server` runs a version
/// before v2.4, which can't rotate its keys: from the login running
/// on its connection, or else from the version it reported when Core
/// last polled it. None when Core doesn't know: the rotation is tried,
/// as before.
async fn periphery_before_v2_4(server: &Server) -> Option<String> {
  let login = match periphery_connections().get(&server.id).await {
    Some(connection) => connection.before_v2_4(),
    None => None,
  };
  let status = server_status_cache().get(&server.id).await;
  let polled = status
    .as_ref()
    .and_then(|status| status.periphery_info.as_ref())
    .map(|info| info.version.as_str());
  before_v2_4(login, polled)
}

/// [periphery_before_v2_4] from whether the running login is that
/// of a version before v2.4 (`login`, None without one) and the
/// version last polled (`polled`). The login tells of the Periphery
/// which runs now, so it wins over a version polled before an update.
fn before_v2_4(
  login: Option<bool>,
  polled: Option<&str>,
) -> Option<String> {
  match login {
    Some(true) => Some(String::from(
      "it logged in with the handshake of a version before v2.4",
    )),
    Some(false) => None,
    None => {
      let version = polled?.trim();
      release_before_v2_4(version)
        .then(|| format!("it reported version {version}"))
    }
  }
}

/// Whether `version`, as a Periphery reports it (`2.3.4`, also with a
/// `v` before it or a suffix after a `-` or `+`), is a release before
/// v2.4. Not for a version which doesn't read like this, nor for
/// 0.0.0: the version of a Periphery built from source, which tells
/// nothing.
fn release_before_v2_4(version: &str) -> bool {
  let version = version.strip_prefix('v').unwrap_or(version);
  let release = version.split(['-', '+']).next().unwrap_or_default();
  let parts = release
    .split('.')
    .map(|part| part.parse::<u64>().ok())
    .collect::<Option<Vec<_>>>();
  let Some([major, minor, patch]) = parts
    .as_deref()
    .and_then(|parts| <[u64; 3]>::try_from(parts).ok())
  else {
    return false;
  };
  [major, minor, patch] != [0, 0, 0] && (major, minor) < (2, 4)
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
  /// it holds, with the post-quantum key it proved
  /// ([PeripheryKey]'s string form). The `current` key Periphery
  /// answers `begin` with is only its claim.
  fn logged_in_key(
    &self,
  ) -> impl Future<Output = Option<String>> + Send;
  /// Step 2: Core accepts `public_key` and `pending`, while the
  /// Server has the keys the rotation read (`read`). Whether it
  /// had: keys which changed meanwhile are kept, and nothing is
  /// stored.
  fn store_pending(
    &self,
    read: &ServerInfo,
    public_key: &str,
    pending: &str,
  ) -> impl Future<Output = anyhow::Result<bool>> + Send;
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
  /// Step 4: Core accepts only `public_key`, the pending one. Whether
  /// it is the Server's key now: a key set by hand while Periphery
  /// switched is kept.
  fn promote(
    &self,
    public_key: &str,
  ) -> impl Future<Output = anyhow::Result<bool>> + Send;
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
      .proved_key()
  }

  async fn store_pending(
    &self,
    read: &ServerInfo,
    public_key: &str,
    pending: &str,
  ) -> anyhow::Result<bool> {
    let (filter, update) = store_pending_public_key_update(
      ObjectId::from_str(self.server_id)?,
      read,
      public_key,
      pending,
    );
    let res = db_client().servers.update_one(filter, update).await?;
    // Matched, rather than modified: a rotation which is run again
    // stores the keys the Server has already.
    Ok(res.matched_count > 0)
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

  async fn promote(&self, public_key: &str) -> anyhow::Result<bool> {
    if promote_pending_public_key(self.server_id, public_key).await? {
      return Ok(true);
    }
    // Not the pending one anymore: a login with it made it the
    // Server's key already, or another key was set by hand.
    let with_key = db_client()
      .servers
      .find_one(doc! {
        "_id": ObjectId::from_str(self.server_id)?,
        "info.public_key": PeripheryKey::split(public_key).public_key,
      })
      .await
      .context("Failed to query the database for the Server's key")?;
    Ok(with_key.is_some())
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
  // yet, the reported one would be stored unchecked. So is the
  // post-quantum key stored with it the one the login proved.
  let current = PeripheryKey::split(&current).public_key;
  let logged_in = match steps.logged_in_key().await {
    Some(logged_in)
      if PeripheryKey::split(&logged_in).public_key == current =>
    {
      logged_in
    }
    other => {
      return Err(anyhow::anyhow!(
        "Periphery reports {current} as its key, but its connection logged in with {}: the key wasn't rotated",
        other.as_deref().unwrap_or("no key")
      ));
    }
  };
  if PeripheryKey::split(&next).public_key == current {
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
  // Step 2 stores the key the connection logged in with as the
  // Server's key, with the post-quantum key it proved: never in
  // place of one pinned on the Server which it didn't prove.
  if let Some(pinned) =
    unproved_post_quantum(info, PeripheryKey::split(&logged_in))
  {
    return Err(anyhow::anyhow!(
      "The Server has the post-quantum key {pinned} pinned, which the connection of its Periphery didn't prove (it logged in with {logged_in}): the key wasn't rotated, as that would put the key it logged in with in place of the pinned one. If that key is the Periphery's (eg. its post-quantum key is the one `periphery_public_keys` gives), save it on the Server, then rotate again"
    ));
  }
  // A rotation takes no post-quantum key off a Server: where the
  // key Periphery logs in with has one (proved by its connection,
  // or pinned on the Server), its next key is named with one too.
  if PeripheryKey::split(&next).post_quantum.is_empty()
    && (!PeripheryKey::split(&logged_in).post_quantum.is_empty()
      || pins_post_quantum(info))
  {
    return Err(anyhow::anyhow!(
      "Periphery named its next key {next} without a post-quantum key, while its current key has one: the key wasn't rotated, as the Server would lose its post-quantum key. A next key left beside Periphery's key file by a version which made none is named like this: remove it on the Periphery host (`<key file>.next`) and rotate again, Periphery then makes one with a post-quantum key"
    ));
  }
  let stored = steps
    .store_pending(info, &logged_in, &next)
    .await
    .context(
      "Failed to store the next Periphery public key: the key wasn't rotated, Periphery keeps logging in with its current key",
    )?;
  // A key set meanwhile is kept, never overwritten by the one the
  // connection logged in with. Periphery keeps its next key beside
  // its key file, and the next rotation resumes it.
  if !stored {
    return Err(anyhow::anyhow!(
      "The Server's public key changed while its key was rotated (set by hand or pinned by a login, or the Server was deleted): nothing was stored and the key wasn't rotated, Periphery keeps logging in with its current key. Rotate again"
    ));
  }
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
  let promoted = steps.promote(&next).await.context(
    "Periphery switched to its new key, but Core failed to store it as the Server's key: it accepts the previous key too, until Periphery logs in with the new one",
  )?;
  if !promoted {
    return Err(anyhow::anyhow!(
      "Periphery switched to its new key {next}, but another public key was saved on the Server meanwhile, which is kept (or the Server was deleted): Core refuses the Periphery's next login, until its new key is saved on the Server"
    ));
  }
  Ok(ServerKeyRotation::Rotated(next))
}

/// The post-quantum key pinned on a Server with the keys `info`
/// which a connection that logged in with `logged_in` didn't prove,
/// if there is one. Step 2 of a key rotation ([rotate_server_keys])
/// makes the key the connection logged in with the Server's key,
/// with the post-quantum key it proved: in place of this one, or
/// taking it off the Server.
fn unproved_post_quantum<'a>(
  info: &'a ServerInfo,
  logged_in: PeripheryKey<'_>,
) -> Option<&'a str> {
  // Pinned with the key it logged in with: the Server's key, or the
  // next key of an earlier rotation.
  let own = if logged_in.public_key == info.public_key {
    info.public_key_post_quantum.as_str()
  } else if logged_in.public_key == info.pending_public_key {
    info.pending_public_key_post_quantum.as_str()
  } else {
    ""
  };
  if !own.is_empty() && own != logged_in.post_quantum {
    return Some(own);
  }
  // The next key of an earlier rotation becomes the Server's key:
  // not without a post-quantum key when the key it replaces has one.
  let replaced = info.public_key_post_quantum.as_str();
  (logged_in.public_key != info.public_key
    && logged_in.post_quantum.is_empty()
    && !replaced.is_empty())
  .then_some(replaced)
}

/// A key or fingerprint of a Server as a filter finds it stored:
/// as it was read, where none is an empty field or no field (as in
/// the other filters which pin a key).
fn stored_as(read: &str) -> Bson {
  if read.is_empty() {
    Bson::Document(doc! { "$in": ["", null] })
  } else {
    Bson::String(read.to_string())
  }
}

/// The filter which finds the Server `id` only while it has the keys
/// `read`, each with its post-quantum key: for a write decided on
/// them.
fn has_keys_filter(id: ObjectId, read: &ServerInfo) -> Document {
  doc! {
    "_id": id,
    "info.public_key": stored_as(&read.public_key),
    "info.public_key_post_quantum":
      stored_as(&read.public_key_post_quantum),
    "info.pending_public_key": stored_as(&read.pending_public_key),
    "info.pending_public_key_post_quantum":
      stored_as(&read.pending_public_key_post_quantum),
  }
}

/// The update of step 2 of a key rotation ([rotate_server_keys]) on
/// the Server `id`: Core accepts `public_key`, the key Periphery logs
/// in with until it switches, and the next key `pending`. Both in
/// their string form ([PeripheryKey]), each stored with its
/// post-quantum key.
///
/// Only while the Server has the keys the rotation read (`read`),
/// each with its post-quantum key: a key set by hand meanwhile, or a
/// post-quantum key pinned by a login, is kept, and the rotation
/// then stores nothing.
fn store_pending_public_key_update(
  id: ObjectId,
  read: &ServerInfo,
  public_key: &str,
  pending: &str,
) -> (Document, Document) {
  let (key, pending) = (
    PeripheryKey::split(public_key),
    PeripheryKey::split(pending),
  );
  (
    has_keys_filter(id, read),
    doc! { "$set": {
      "info.public_key": key.public_key,
      "info.public_key_post_quantum": key.post_quantum,
      "info.pending_public_key": pending.public_key,
      "info.pending_public_key_post_quantum": pending.post_quantum,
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
  let key = PeripheryKey::split(public_key);
  (
    doc! { "_id": id, "info.pending_public_key": key.public_key },
    set_public_key_update(public_key),
  )
}

/// The update dropping `pending` from the Server `id`, the next key
/// of a rotation Periphery dropped: only while it is the pending one,
/// so the next key of a newer rotation is kept.
fn drop_pending_public_key_update(
  id: ObjectId,
  pending: &str,
) -> (Document, Document) {
  let pending = PeripheryKey::split(pending).public_key;
  (
    doc! { "_id": id, "info.pending_public_key": pending },
    doc! { "$set": {
      "info.pending_public_key": "",
      "info.pending_public_key_post_quantum": "",
    } },
  )
}

/// Makes a key rotation's next key the Server's key (step 4 of
/// [rotate_server_keys], or at Periphery's first login with it).
/// Whether it was still the pending key. `public_key` in its string
/// form ([PeripheryKey]): the key with the post-quantum key pinned
/// with it (as the rotation stored it, and as the login proved it).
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

  /// The fingerprint of a post-quantum key (of no real one: 32
  /// times `byte`).
  fn fp(byte: u8) -> String {
    data_encoding::BASE64.encode(&[byte; 32])
  }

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
    /// The keys the Server gets while the rotation runs, after it
    /// read them (`stored`'s form): set by hand, or pinned by a
    /// login.
    meanwhile: Mutex<Option<(String, String)>>,
    /// The keys the Server gets while Periphery switches to its next
    /// key (`stored`'s form).
    while_switching: Mutex<Option<(String, String)>>,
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
        meanwhile: Mutex::new(None),
        while_switching: Mutex::new(None),
      }
    }

    fn failing(&self, failure: Failure) -> &Self {
      *self.failure.lock().unwrap() = failure;
      self
    }

    fn fails(&self, failure: Failure) -> bool {
      *self.failure.lock().unwrap() == failure
    }

    /// The Server as the database has it: each stored key split
    /// from the post-quantum key stored with it.
    fn info(&self) -> ServerInfo {
      let (public_key, pending) = self.stored.lock().unwrap().clone();
      let (key, pending) = (
        PeripheryKey::split(&public_key),
        PeripheryKey::split(&pending),
      );
      ServerInfo {
        public_key: key.public_key.to_string(),
        public_key_post_quantum: key.post_quantum.to_string(),
        pending_public_key: pending.public_key.to_string(),
        pending_public_key_post_quantum: pending
          .post_quantum
          .to_string(),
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

  /// The keys of a Server, each with its post-quantum key.
  fn keys(info: &ServerInfo) -> [&str; 4] {
    [
      &info.public_key,
      &info.public_key_post_quantum,
      &info.pending_public_key,
      &info.pending_public_key_post_quantum,
    ]
  }

  impl KeyRotationSteps for Fake {
    async fn begin(
      &self,
    ) -> anyhow::Result<api::keys::BeginPrivateKeyRotationResponse>
    {
      if let Some(keys) = self.meanwhile.lock().unwrap().take() {
        *self.stored.lock().unwrap() = keys;
      }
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
      read: &ServerInfo,
      public_key: &str,
      pending: &str,
    ) -> anyhow::Result<bool> {
      if self.fails(Failure::StorePending) {
        return Err(anyhow::anyhow!("database error"));
      }
      // As the update's filter: only on the keys the rotation read.
      if keys(&self.info()) != keys(read) {
        return Ok(false);
      }
      *self.stored.lock().unwrap() =
        (public_key.to_string(), pending.to_string());
      Ok(true)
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
      if let Some(keys) = self.while_switching.lock().unwrap().take()
      {
        *self.stored.lock().unwrap() = keys;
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

    async fn promote(
      &self,
      public_key: &str,
    ) -> anyhow::Result<bool> {
      if self.fails(Failure::Promote) {
        return Err(anyhow::anyhow!("database error"));
      }
      let mut stored = self.stored.lock().unwrap();
      if stored.1 == public_key {
        *stored = (public_key.to_string(), String::new());
      }
      Ok(stored.0 == public_key)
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

  /// A key set by hand while Periphery switches to its next key is
  /// kept, and the rotation fails with what to do: Core refuses the
  /// Periphery's new key. Before, it said the key was rotated. A
  /// login with the new key, which made it the Server's key already,
  /// is a rotation which completed.
  #[tokio::test]
  async fn a_key_set_while_periphery_switches_is_no_rotation() {
    let keys = |key: &str| (key.to_string(), String::new());
    let fake = Fake::new("initial");
    *fake.while_switching.lock().unwrap() = Some(keys("set-by-hand"));
    let e = rotate(&fake).await.unwrap_err().to_string();
    assert!(e.contains("key-1"), "{e}");
    assert!(e.contains("saved on the Server meanwhile"), "{e}");
    assert_eq!(fake.periphery_key(), "key-1");
    assert_eq!(*fake.stored.lock().unwrap(), keys("set-by-hand"));

    let fake = Fake::new("initial");
    *fake.while_switching.lock().unwrap() = Some(keys("key-1"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::Rotated(String::from("key-1"))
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
        _: &ServerInfo,
        _: &str,
        _: &str,
      ) -> anyhow::Result<bool> {
        panic!("nothing to store")
      }
      async fn commit(
        &self,
        _: &str,
      ) -> anyhow::Result<api::keys::CommitPrivateKeyRotationResponse>
      {
        panic!("nothing to commit")
      }
      async fn promote(&self, _: &str) -> anyhow::Result<bool> {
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
    // With its post-quantum key, however the next key is named.
    for next in [String::from("next"), format!("next.{}", fp(2))] {
      let (filter, update) =
        drop_pending_public_key_update(id, &next);
      assert_eq!(
        filter,
        doc! { "_id": id, "info.pending_public_key": "next" }
      );
      assert_eq!(
        update,
        doc! { "$set": {
          "info.pending_public_key": "",
          "info.pending_public_key_post_quantum": "",
        } }
      );
    }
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
        "info.public_key_post_quantum": "",
        "info.pending_public_key": "",
        "info.pending_public_key_post_quantum": "",
      } }
    );
    let (filter, update) = store_pending_public_key_update(
      id,
      &ServerInfo::default(),
      "current",
      "next",
    );
    assert_eq!(filter.get_object_id("_id").unwrap(), id);
    assert_eq!(
      update,
      doc! { "$set": {
        "info.public_key": "current",
        "info.public_key_post_quantum": "",
        "info.pending_public_key": "next",
        "info.pending_public_key_post_quantum": "",
      } }
    );
  }

  /// The next key is stored on the Server while it has the keys the
  /// rotation read, each with its post-quantum key: a key without
  /// one is found as an empty field, or none.
  #[test]
  fn the_next_key_is_stored_on_the_keys_the_rotation_read() {
    let id = ObjectId::new();
    let none = doc! { "$in": ["", null] };
    let (current_fp, earlier_fp) = (fp(1), fp(2));
    // A Server without a key yet (its first login pins one).
    let (filter, _) = store_pending_public_key_update(
      id,
      &ServerInfo::default(),
      "current",
      "next",
    );
    assert_eq!(
      filter,
      doc! {
        "_id": id,
        "info.public_key": &none,
        "info.public_key_post_quantum": &none,
        "info.pending_public_key": &none,
        "info.pending_public_key_post_quantum": &none,
      }
    );
    // Its key alone, as a Periphery before v2.4 has it.
    let read = ServerInfo {
      public_key: String::from("current"),
      ..Default::default()
    };
    let (filter, _) =
      store_pending_public_key_update(id, &read, "current", "next");
    assert_eq!(
      filter,
      doc! {
        "_id": id,
        "info.public_key": "current",
        "info.public_key_post_quantum": &none,
        "info.pending_public_key": &none,
        "info.pending_public_key_post_quantum": &none,
      }
    );
    // With its post-quantum key, and the next key of an earlier
    // rotation with its own.
    let read = ServerInfo {
      public_key_post_quantum: current_fp.clone(),
      pending_public_key: String::from("earlier"),
      pending_public_key_post_quantum: earlier_fp.clone(),
      ..read
    };
    let (filter, update) = store_pending_public_key_update(
      id,
      &read,
      &format!("current.{current_fp}"),
      "next",
    );
    assert_eq!(
      filter,
      doc! {
        "_id": id,
        "info.public_key": "current",
        "info.public_key_post_quantum": &current_fp,
        "info.pending_public_key": "earlier",
        "info.pending_public_key_post_quantum": &earlier_fp,
      }
    );
    // What is read is only what the update is found by: the keys
    // stored are the one logged in with and the next one.
    assert_eq!(
      update,
      doc! { "$set": {
        "info.public_key": "current",
        "info.public_key_post_quantum": &current_fp,
        "info.pending_public_key": "next",
        "info.pending_public_key_post_quantum": "",
      } }
    );
  }

  /// Every update which gives a Server a key gives it the
  /// post-quantum key named with it too (or none): the two never
  /// come apart.
  #[test]
  fn a_key_is_stored_with_its_post_quantum_key() {
    let id = ObjectId::new();
    let (current_fp, next_fp) = (fp(1), fp(2));
    let current = format!("current.{current_fp}");
    let next = format!("next.{next_fp}");
    let (_, update) = store_pending_public_key_update(
      id,
      &ServerInfo::default(),
      &current,
      &next,
    );
    assert_eq!(
      update,
      doc! { "$set": {
        "info.public_key": "current",
        "info.public_key_post_quantum": &current_fp,
        "info.pending_public_key": "next",
        "info.pending_public_key_post_quantum": &next_fp,
      } }
    );
    // Found by the key alone, also when it is promoted with the
    // post-quantum key the login proved.
    let (filter, update) =
      promote_pending_public_key_update(id, &next);
    assert_eq!(
      filter,
      doc! { "_id": id, "info.pending_public_key": "next" }
    );
    let promoted = doc! { "$set": {
      "info.public_key": "next",
      "info.public_key_post_quantum": &next_fp,
      "info.pending_public_key": "",
      "info.pending_public_key_post_quantum": "",
    } };
    assert_eq!(update, promoted);
    // Set by hand (or by the onboarding fix): the same update.
    assert_eq!(set_public_key_update(&next), promoted);
    // The key alone clears the post-quantum key pinned before.
    assert_eq!(
      set_public_key_update("next"),
      doc! { "$set": {
        "info.public_key": "next",
        "info.public_key_post_quantum": "",
        "info.pending_public_key": "",
        "info.pending_public_key_post_quantum": "",
      } }
    );
  }

  /// The string form of a key splits at the fingerprint only: what
  /// follows a `.` and reads as none is part of the key (which then
  /// matches no login), and nothing is checked to be a key.
  #[test]
  fn a_periphery_key_splits_at_its_fingerprint() {
    let fingerprint = fp(7);
    let hybrid = format!("MCow.{fingerprint}");
    let key = PeripheryKey::split(&hybrid);
    assert_eq!(key.public_key, "MCow");
    assert_eq!(key.post_quantum, fingerprint);
    assert_eq!(key.shown(), hybrid);
    assert_eq!(PeripheryKey::split(&format!(" {hybrid}\n")), key);
    for alone in ["MCow", "MCow.", "MCow.short", "new-key", ""] {
      let key = PeripheryKey::split(alone);
      assert_eq!(key.public_key, alone);
      assert_eq!(key.post_quantum, "");
      assert_eq!(key.shown(), alone);
    }
  }

  /// A Periphery tells its keys with their post-quantum keys: the
  /// rotation stores the next key with the one told for it, and the
  /// current key with the one its login proved, never the one told.
  #[tokio::test]
  async fn a_rotation_stores_the_post_quantum_keys() {
    let (current_fp, next_fp, told_fp) = (fp(1), fp(2), fp(3));
    let current = format!("periphery.{current_fp}");
    let next = format!("next.{next_fp}");
    let fake = Fake::new(&current);
    *fake.next.lock().unwrap() = Some(next.clone());
    // Stops after Core stored both keys.
    fake.failing(Failure::Commit);
    assert!(rotate(&fake).await.is_err());
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (current.clone(), next.clone())
    );
    let info = fake.info();
    assert_eq!(info.public_key, "periphery");
    assert_eq!(info.public_key_post_quantum, current_fp);
    assert_eq!(info.pending_public_key, "next");
    assert_eq!(info.pending_public_key_post_quantum, next_fp);
    // Carried through: the next key is the key, with its own.
    fake.failing(Failure::None);
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::Rotated(next.clone())
    );
    assert_eq!(*fake.stored.lock().unwrap(), (next, String::new()));

    // The current key told with another post-quantum key than the
    // login proved: the proved one is stored.
    let fake = Fake::new(&current);
    *fake.reported.lock().unwrap() =
      Some(format!("periphery.{told_fp}"));
    fake.failing(Failure::Commit);
    assert!(rotate(&fake).await.is_err());
    assert_eq!(fake.stored.lock().unwrap().0, current);
    // Told as another key: refused, as without post-quantum keys.
    let fake = Fake::new(&current);
    *fake.reported.lock().unwrap() =
      Some(format!("attacker.{current_fp}"));
    let e = rotate(&fake).await.unwrap_err();
    assert!(
      e.to_string().contains("Periphery reports attacker"),
      "{e}"
    );
  }

  /// A rotation takes no post-quantum key off a Server: a next key
  /// named without one is not stored when the key Periphery logs in
  /// with has one, proved by its connection or pinned on the Server.
  /// Where no post-quantum key is in play, it rotates as before.
  #[tokio::test]
  async fn a_rotation_keeps_the_post_quantum_key() {
    let (current_fp, next_fp) = (fp(1), fp(2));
    let current = format!("periphery.{current_fp}");
    let alone = String::from("periphery");
    for (logged_in, stored) in [
      // Proved by the connection, and pinned.
      (&current, (current.clone(), String::new())),
      // Proved, and not pinned yet.
      (&current, (alone.clone(), String::new())),
      // Pinned with the next key of an earlier rotation.
      (&alone, (alone.clone(), format!("earlier.{next_fp}"))),
    ] {
      let fake = Fake::new(logged_in);
      *fake.stored.lock().unwrap() = stored.clone();
      *fake.next.lock().unwrap() = Some(String::from("next"));
      let e = rotate(&fake).await.unwrap_err().to_string();
      assert!(
        e.starts_with(
          "Periphery named its next key next without a post-quantum key, while its current key has one: the key wasn't rotated"
        ),
        "{e}"
      );
      assert_eq!(*fake.stored.lock().unwrap(), stored);
      assert_eq!(fake.periphery_key(), *logged_in);
      // Named with one, it is rotated.
      let next = format!("next.{next_fp}");
      *fake.next.lock().unwrap() = Some(next.clone());
      assert_eq!(
        rotate(&fake).await.unwrap(),
        ServerKeyRotation::Rotated(next.clone())
      );
      assert_eq!(*fake.stored.lock().unwrap(), (next, String::new()));
    }
    // No post-quantum key in play (a Periphery whose key has none).
    let fake = Fake::new("periphery");
    *fake.next.lock().unwrap() = Some(String::from("next"));
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::Rotated(String::from("next"))
    );
    assert_eq!(
      *fake.stored.lock().unwrap(),
      (String::from("next"), String::new())
    );
  }

  /// The rotation makes the key the connection logged in with the
  /// Server's key, with the post-quantum key it proved: never in
  /// place of one pinned on the Server which it didn't prove. The
  /// key isn't rotated, and nothing is stored.
  #[tokio::test]
  async fn a_rotation_replaces_no_pinned_post_quantum_key() {
    let (proved_fp, pinned_fp, next_fp) = (fp(1), fp(2), fp(3));
    let proved = format!("periphery.{proved_fp}");
    let pinned = format!("periphery.{pinned_fp}");
    let earlier = String::from("earlier");
    for (logged_in, stored) in [
      // Another one pinned with the Server's key, or one pinned
      // while none was proved.
      (proved.as_str(), (pinned.clone(), String::new())),
      ("periphery", (pinned.clone(), String::new())),
      // The same, logged in with the next key of an earlier
      // rotation.
      (proved.as_str(), (earlier.clone(), pinned.clone())),
      ("periphery", (earlier.clone(), pinned.clone())),
      // That next key, without a post-quantum key, in place of a
      // key which has one.
      (
        "periphery",
        (format!("earlier.{pinned_fp}"), String::from("periphery")),
      ),
    ] {
      let fake = Fake::new(logged_in);
      *fake.stored.lock().unwrap() = stored.clone();
      *fake.next.lock().unwrap() = Some(format!("next.{next_fp}"));
      let e = rotate(&fake).await.unwrap_err().to_string();
      assert!(
        e.starts_with(&format!(
          "The Server has the post-quantum key {pinned_fp} pinned, which the connection of its Periphery didn't prove (it logged in with {logged_in}): the key wasn't rotated"
        )),
        "{e}"
      );
      assert_eq!(*fake.stored.lock().unwrap(), stored);
      assert_eq!(fake.periphery_key(), logged_in);
    }
  }

  /// A post-quantum key a connection proved, or none pinned with
  /// the key it logged in with: nothing the rotation would replace.
  #[test]
  fn a_proved_post_quantum_key_is_none_a_rotation_replaces() {
    let (a, b) = (fp(1), fp(2));
    let info =
      |key: &str, pq: &str, pending: &str, pending_pq: &str| {
        ServerInfo {
          public_key: key.to_string(),
          public_key_post_quantum: pq.to_string(),
          pending_public_key: pending.to_string(),
          pending_public_key_post_quantum: pending_pq.to_string(),
          ..Default::default()
        }
      };
    for (logged_in, info) in [
      // The Server's key: pinned and proved, proved and not pinned
      // yet, none in play.
      (format!("key.{a}"), info("key", &a, "", "")),
      (format!("key.{a}"), info("key", "", "", "")),
      (String::from("key"), info("key", "", "", "")),
      // The one of its next key is not the one of its key.
      (String::from("key"), info("key", "", "next", &b)),
      (format!("key.{a}"), info("key", &a, "next", &b)),
      // The next key of an earlier rotation: pinned and proved,
      // proved and not pinned, none in play.
      (format!("next.{b}"), info("key", &a, "next", &b)),
      (format!("next.{b}"), info("key", &a, "next", "")),
      (format!("next.{b}"), info("key", "", "next", "")),
      (String::from("next"), info("key", "", "next", "")),
      // A Server without a key yet.
      (format!("key.{a}"), info("", "", "", "")),
      (String::from("key"), info("", "", "", "")),
    ] {
      assert_eq!(
        unproved_post_quantum(&info, PeripheryKey::split(&logged_in)),
        None,
        "{logged_in} {info:?}"
      );
    }
    // Not proved: the one pinned is told.
    assert_eq!(
      unproved_post_quantum(
        &info("key", &a, "next", &b),
        PeripheryKey::split(&format!("key.{b}"))
      ),
      Some(a.as_str())
    );
    assert_eq!(
      unproved_post_quantum(
        &info("key", &a, "next", &b),
        PeripheryKey::split(&format!("next.{a}"))
      ),
      Some(b.as_str())
    );
    assert_eq!(
      unproved_post_quantum(
        &info("key", &a, "next", ""),
        PeripheryKey::split("next")
      ),
      Some(a.as_str())
    );
  }

  /// The next key is stored on the keys the rotation read: a key
  /// the Server got since (set by hand, or pinned by a login) is
  /// kept, and the key isn't rotated.
  #[tokio::test]
  async fn a_key_set_while_the_rotation_runs_is_kept() {
    let (proved_fp, set_fp, next_fp) = (fp(1), fp(2), fp(3));
    let proved = format!("periphery.{proved_fp}");
    let alone = String::from("periphery");
    let next = format!("next.{next_fp}");
    let none = String::new;
    for (read, meanwhile) in [
      // Another key, set by hand.
      ((proved.clone(), none()), (String::from("by-hand"), none())),
      // The same key with another post-quantum key, without one,
      // or no key at all.
      (
        (proved.clone(), none()),
        (format!("periphery.{set_fp}"), none()),
      ),
      ((proved.clone(), none()), (alone.clone(), none())),
      ((proved.clone(), none()), (none(), none())),
      // Its post-quantum key pinned by a login.
      ((alone.clone(), none()), (proved.clone(), none())),
      // The next key of an earlier rotation: dropped, or stored.
      (
        (proved.clone(), format!("earlier.{set_fp}")),
        (proved.clone(), none()),
      ),
      (
        (proved.clone(), none()),
        (proved.clone(), format!("earlier.{set_fp}")),
      ),
    ] {
      let fake = Fake::new(&proved);
      *fake.stored.lock().unwrap() = read;
      *fake.next.lock().unwrap() = Some(next.clone());
      *fake.meanwhile.lock().unwrap() = Some(meanwhile.clone());
      let e = rotate(&fake).await.unwrap_err().to_string();
      assert!(
        e.starts_with(
          "The Server's public key changed while its key was rotated"
        ),
        "{e}"
      );
      assert_eq!(*fake.stored.lock().unwrap(), meanwhile);
      assert_eq!(fake.periphery_key(), proved);
    }

    // Run again, the rotation reads the keys the Server has now. A
    // post-quantum key pinned meanwhile is the one the connection
    // proved: rotated.
    let fake = Fake::new(&proved);
    *fake.stored.lock().unwrap() = (alone.clone(), none());
    *fake.next.lock().unwrap() = Some(next.clone());
    *fake.meanwhile.lock().unwrap() = Some((proved.clone(), none()));
    assert!(rotate(&fake).await.is_err());
    assert_eq!(
      rotate(&fake).await.unwrap(),
      ServerKeyRotation::Rotated(next.clone())
    );
    assert_eq!(*fake.stored.lock().unwrap(), (next.clone(), none()));
    // Another one set meanwhile stays, whichever way it is run.
    let fake = Fake::new(&proved);
    let set = (format!("periphery.{set_fp}"), none());
    *fake.next.lock().unwrap() = Some(next.clone());
    *fake.meanwhile.lock().unwrap() = Some(set.clone());
    assert!(rotate(&fake).await.is_err());
    let e = rotate(&fake).await.unwrap_err().to_string();
    assert!(
      e.starts_with(&format!(
        "The Server has the post-quantum key {set_fp} pinned"
      )),
      "{e}"
    );
    assert_eq!(*fake.stored.lock().unwrap(), set);
    assert_eq!(fake.periphery_key(), proved);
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
    // With the post-quantum key: the one the login proved, else the
    // one pinned with the key.
    let fingerprint = fp(1);
    let info = ServerInfo {
      public_key_post_quantum: fingerprint.clone(),
      ..info
    };
    let pinned = format!("pinned.{fingerprint}");
    assert_eq!(shown_public_key(None, &info), Some(pinned.clone()));
    assert_eq!(
      shown_public_key(Some(pinned.clone()), &info),
      Some(pinned)
    );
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

  /// On a real MongoDB: the next key of a rotation is stored only
  /// while the Server has the keys the rotation read. A key it
  /// doesn't have is found whether its field is empty or missing (a
  /// Server stored before v2.4 has none of the newer fields).
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn the_next_key_is_stored_on_the_keys_read_on_mongodb() {
    let db = crate::helpers::index_use::live_database(
      "server_store_pending",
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
          ..Default::default()
        },
        ..Default::default()
      })
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap();
    // As stored before v2.4: without the newer fields.
    client
      .servers
      .update_one(
        doc! { "_id": id },
        doc! { "$unset": {
          "info.public_key_post_quantum": "",
          "info.pending_public_key": "",
          "info.pending_public_key_post_quantum": "",
        } },
      )
      .await
      .unwrap();
    let info = async || {
      client
        .servers
        .find_one(doc! { "_id": id })
        .await
        .unwrap()
        .unwrap()
        .info
    };
    let store =
      async |read: &ServerInfo, public_key: &str, pending: &str| {
        let (filter, update) = store_pending_public_key_update(
          id, read, public_key, pending,
        );
        client
          .servers
          .update_one(filter, update)
          .await
          .unwrap()
          .matched_count
      };
    let (a, b) = (fp(1), fp(2));
    let read = info().await;
    assert_eq!(keys(&read), ["current", "", "", ""]);
    // Other keys than the Server has: nothing is stored.
    for other in [
      ServerInfo::default(),
      ServerInfo {
        public_key: String::from("other"),
        ..Default::default()
      },
      ServerInfo {
        public_key_post_quantum: a.clone(),
        ..read.clone()
      },
      ServerInfo {
        pending_public_key: String::from("earlier"),
        ..read.clone()
      },
      ServerInfo {
        pending_public_key_post_quantum: b.clone(),
        ..read.clone()
      },
    ] {
      assert_eq!(store(&other, "current", "next").await, 0);
      assert_eq!(keys(&info().await), ["current", "", "", ""]);
    }
    // The keys it has, the missing fields found as no key.
    let (current, next) =
      (format!("current.{a}"), format!("next.{b}"));
    assert_eq!(store(&read, &current, &next).await, 1);
    let stored = info().await;
    assert_eq!(
      keys(&stored),
      ["current", a.as_str(), "next", b.as_str()]
    );
    // Stored again by a rotation which is run again: found, though
    // nothing changes.
    assert_eq!(store(&stored, &current, &next).await, 1);
    // The keys as they were read before are no longer found.
    assert_eq!(store(&read, "current", "newer").await, 0);
    assert_eq!(
      keys(&info().await),
      ["current", a.as_str(), "next", b.as_str()]
    );
    db.drop().await.unwrap();
  }

  /// K-B-5 on a real MongoDB: a key saved by hand is written only on
  /// the keys it was decided on. The post-quantum key a login pins
  /// meanwhile stays, and the key is saved once it is decided on the
  /// keys the Server has now.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn a_key_is_saved_on_the_keys_read_on_mongodb() {
    use crate::connection::{LoginKeyStore as _, ServerKeys};
    let db =
      crate::state::init_test_db_client("server_save_key").await;
    let id = db
      .servers
      .insert_one(Server {
        name: String::from("web-1"),
        info: ServerInfo {
          public_key: String::from("key"),
          ..Default::default()
        },
        ..Default::default()
      })
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap()
      .to_hex();
    let stored =
      async || ServerKeys.stored(&id).await.unwrap().unwrap();
    let alone = PeripheryKey {
      public_key: "key",
      post_quantum: "",
    };
    let pinned = fp(1);
    let read = stored().await;

    // The Server's Periphery logs in, and proves a post-quantum key
    // for the first time.
    let logged_in = PeripheryKey {
      post_quantum: &pinned,
      ..alone
    };
    assert!(
      ServerKeys
        .pin_post_quantum(&id, logged_in, false)
        .await
        .unwrap()
    );
    assert!(!update_server_key(&id, &read, alone).await.unwrap());
    assert_eq!(
      keys(&stored().await),
      ["key", pinned.as_str(), "", ""]
    );

    let read = stored().await;
    assert!(update_server_key(&id, &read, logged_in).await.unwrap());
    // The keys the Server has, saved again: written, though nothing
    // changes.
    assert!(update_server_key(&id, &read, logged_in).await.unwrap());
    assert!(update_server_key(&id, &read, alone).await.unwrap());
    assert_eq!(keys(&stored().await), ["key", "", "", ""]);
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

  /// O-K-18: the versions a Periphery reports which are releases
  /// before v2.4. One built from source reports 0.0.0, which tells
  /// nothing, as a version which doesn't read as one.
  #[test]
  fn releases_before_v2_4_are_told_from_the_version() {
    for (version, before) in [
      ("2.3.4", true),
      ("v2.3.4", true),
      ("2.3.4-dev", true),
      ("2.3.4+build.7", true),
      ("2.0.0", true),
      ("1.19.5", true),
      ("2.4.0", false),
      ("2.4.0-rc.1", false),
      ("2.10.0", false),
      ("3.0.0", false),
      ("0.0.0", false),
      ("", false),
      ("2.3", false),
      ("2.3.4.5", false),
      ("2.x.4", false),
      ("latest", false),
    ] {
      assert_eq!(release_before_v2_4(version), before, "{version}");
    }
  }

  /// O-K-18: the keys of a Server whose Periphery runs a version
  /// before v2.4 aren't rotated, which Core tells at once, without a
  /// request: that Periphery didn't answer the first one, and the
  /// rotation failed after 10 s. Core knows it from the login on the
  /// connection, else from the version Periphery reported when polled.
  /// A login of v2.4 or newer tells it can rotate, whatever was polled
  /// before. Not known: the rotation is tried, as before.
  #[tokio::test(start_paused = true)]
  async fn a_periphery_before_v2_4_is_not_asked_to_rotate() {
    use std::{sync::Arc, time::Duration};

    use komodo_client::entities::server::{
      PeripheryInformation, ServerState,
    };

    use crate::{
      connection::PeripheryConnectionArgs, state::CachedServerStatus,
    };

    // What the login on the connection tells (None: no login), the
    // version polled, and what the rotation says it knows, if it is
    // skipped.
    for (n, (login, polled, skipped)) in [
      (Some(true), None, Some("handshake of a version before v2.4")),
      (
        Some(true),
        Some("2.4.0"),
        Some("handshake of a version before v2.4"),
      ),
      (None, Some("2.3.4"), Some("reported version 2.3.4")),
      (Some(false), Some("2.3.4"), None),
      (None, Some("0.0.0"), None),
      (None, None, None),
    ]
    .into_iter()
    .enumerate()
    {
      let mut server = Server {
        id: format!("o-k-18-{n}"),
        ..Default::default()
      };
      server.config.enabled = true;
      server.info.public_key = String::from("key");
      let (connection, mut receiver) = periphery_connections()
        .insert(
          server.id.clone(),
          PeripheryConnectionArgs::from_server(&server),
        )
        .await;
      connection.set_connected(true);
      connection.set_before_v2_4(login);
      if let Some(version) = polled {
        server_status_cache()
          .insert(
            server.id.clone(),
            Arc::new(CachedServerStatus {
              id: server.id.clone(),
              state: ServerState::Ok,
              periphery_info: Some(PeripheryInformation {
                version: version.to_string(),
                ..Default::default()
              }),
              ..Default::default()
            }),
          )
          .await;
      }

      let started = tokio::time::Instant::now();
      let rotation = rotate_server_keys(&server).await;
      let took = started.elapsed();
      let asked = tokio::time::timeout(
        Duration::from_millis(1),
        receiver.recv(),
      )
      .await
      .is_ok();
      match skipped {
        Some(says) => {
          let Ok(ServerKeyRotation::PeripheryBeforeV2_4(known)) =
            &rotation
          else {
            panic!("{n}: {rotation:?}");
          };
          assert!(known.contains(says), "{n}: {known}");
          assert_eq!(took, Duration::ZERO, "{n}");
          assert!(!asked, "{n}");
        }
        None => {
          // Asked to begin the rotation, which no one answers here.
          assert!(asked, "{n}");
          assert!(rotation.is_err(), "{n}: {rotation:?}");
        }
      }

      periphery_connections().remove(&server.id).await;
      server_status_cache().remove(&server.id).await;
    }
  }
}
