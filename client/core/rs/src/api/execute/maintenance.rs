use clap::Parser;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use crate::entities::update::Update;

use super::KomodoExecuteRequest;

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/ClearRepoCache",
  description = "Clears all repos from the Core repo cache.",
  request_body(content = ClearRepoCache),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn clear_repo_cache() {}

/// **Admin only.** Clears all repos from the Core repo cache.
/// Response: [Update]
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct ClearRepoCache {}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/BackupCoreDatabase",
  description = "Backs up the Komodo Core database to compressed jsonl files.",
  request_body(content = BackupCoreDatabase),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn backup_core_database() {}

/// **Admin only.** Backs up the Komodo Core database to compressed jsonl files.
/// Response: [Update]. Aliases: `backup-database`, `backup-db`, `backup`.
///
/// Mount a folder to `/backups`, and Core will use it to create
/// timestamped database dumps, which can be restored using
/// the Komodo CLI.
///
/// https://komo.do/docs/setup/backup
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct BackupCoreDatabase {}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/GlobalAutoUpdate",
  description = "Trigger a global poll for image updates on Stacks and Deployments.",
  request_body(content = GlobalAutoUpdate),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn global_auto_update() {}

/// **Admin only.** Trigger a global poll for image updates on Stacks and Deployments
/// with `poll_for_updates` or `auto_update` enabled.
/// Response: [Update]. Alias: `auto-update`.
///
/// 1. Run CheckStackForUpdate / CheckDeploymentForUpdate any Stacks / Deployments with `poll_for_updates` or `auto_update` enabled.
///    This will pick up any available updates.
/// 2. Redeploy Stacks / Deployments that have updates found and 'auto_update' enabled.
///      - Skip this using 'skip_auto_update', preferring to only alert even for 'auto_update' resources.
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct GlobalAutoUpdate {
  /// Normally resources with 'auto_update' will be
  /// redeployed immediately if updates are found.
  /// With this enabled, convert this into an UpdateAvailable alert.
  #[serde(default)]
  #[arg(long, short = 's', default_value_t = false)]
  pub skip_auto_update: bool,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/RotateAllServerKeys",
  description = "Rotates all connected Server keys.",
  request_body(content = RotateAllServerKeys),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn rotate_all_server_keys() {}

/// **Admin only.** Rotates all connected Server keys.
/// Response: [Update]. Alias: `rotate-keys`.
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct RotateAllServerKeys {}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/RotateCoreKeys",
  description = "Rotates the Core private key, in two phases: every reachable Server's Periphery first accepts the next Core public key, then Core switches to it. Fails before anything changes while a Server is NotOk, unless `force`; a Server which can't take the next key aborts the rotation, and Core keeps its key.",
  request_body(content = RotateCoreKeys),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn rotate_core_keys() {}

/// **Admin only.** Rotates the Core private key, in two phases: every
/// reachable Server's Periphery first accepts Core's next public key
/// too, then Core switches to it, and the Peripheries drop the
/// previous one. A reachable Server which can't take the next key (an
/// error, or a Periphery older than Core) aborts the rotation: Core
/// keeps its key. A Core restart at any point leaves every Periphery
/// able to log in.
/// Response: [Update].
///
/// If any Server is `NotOk`, this will fail before anything changes.
/// To proceed anyways, pass `force: true`: the Servers not reached are
/// named in the Update, their Peripheries need the new key by hand.
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct RotateCoreKeys {
  /// Force the rotation to proceed even if a Server is `NotOk`.
  /// The Core Public Key in Periphery config may have to be updated manually.
  /// (alias: `f`)
  #[serde(default)]
  #[clap(long, short, alias = "f", default_value_t = false)]
  pub force: bool,
}

//

#[cfg(feature = "utoipa")]
#[utoipa::path(
  post,
  path = "/RotateEncryptionKey",
  description = "Rotates the database encryption key, when encryption_key is a `file:` path.",
  request_body(content = RotateEncryptionKey),
  responses(
    (status = 200, description = "The update", body = Update),
  ),
)]
pub fn rotate_encryption_key() {}

/// **Admin only.** Rotates the database encryption key
/// when `encryption_key` is a `file:` path (the default).
/// Response: [Update].
///
/// Generates a new key, writes it to the key file, keeps the
/// previous key at `<key file>.old`, and re-encrypts every
/// stored secret under the new key. Back up the new key file
/// afterwards. The previous key at `<key file>.old` is needed to
/// restore database backups taken before the rotation.
///
/// A key given directly in the config is rotated through the
/// config instead: set `last_encryption_key` to the current key and
/// `encryption_key` to the new one, then restart Core.
#[typeshare]
#[derive(
  Debug, Clone, PartialEq, Serialize, Deserialize, Resolve, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[empty_traits(KomodoExecuteRequest)]
#[response(Update)]
#[error(mogh_error::Error)]
pub struct RotateEncryptionKey {}
