//! The token issuers trusted for workload identity, see [workload](super::workload).
//!
//! Like the login providers, two sources merged by the auth server
//! (static first): the `trusted_issuers` of the Core config (read
//! only over the api), and the `TrustedIssuer` collection, managed
//! by super admins over the auth api. Nothing about an issuer is
//! secret, so it is stored as it arrives.

use std::time::Duration;

use anyhow::Context as _;
use database::{bson::doc, mungos::find::find_collect};
use komodo_client::entities::{
  Operation, komodo_timestamp, trusted_issuer::TrustedIssuerRecord,
};
use mogh_auth_client::config::TrustedIssuer;
use mogh_auth_server::provider::workload::list_trusted_issuers;
use mogh_error::{
  AddStatusCodeError as _, StatusCode, anyhow::anyhow,
};

use crate::{
  auth::{
    KomodoAuthImpl, audit, load_cache::LoadCache,
    workload::delete_workload_users, workload_access,
  },
  config::core_config,
  state::db_client,
};

/// The auth server asks for the stored issuers on every
/// (unauthenticated) token exchange, and Core on every request
/// of a workload user ([workload_access::check_workload_user]).
static CACHE: LoadCache<Vec<TrustedIssuer>> =
  LoadCache::new(Duration::from_secs(30));

pub fn static_issuers() -> Vec<TrustedIssuer> {
  core_config().trusted_issuers.clone()
}

async fn load_issuers() -> mogh_error::Result<Vec<TrustedIssuer>> {
  let records =
    find_collect(&db_client().trusted_issuers, None, None)
      .await
      .context("Failed to query database for trusted issuers")?;
  Ok(records.into_iter().map(|record| record.issuer).collect())
}

pub async fn list_issuers() -> mogh_error::Result<Vec<TrustedIssuer>>
{
  CACHE.read_or_load(load_issuers, Vec::clone).await
}

/// Reads the issuers of the Core config and the (cached) stored
/// issuers, without copying them.
pub async fn read_issuers<R>(
  read: impl Fn(&[TrustedIssuer], &[TrustedIssuer]) -> R,
) -> mogh_error::Result<R> {
  let static_issuers = core_config().trusted_issuers.as_slice();
  CACHE
    .read_or_load(load_issuers, |stored| read(static_issuers, stored))
    .await
}

/// Every trusted issuer, as the auth server resolves them (static
/// first, invalid and duplicate ids skipped), with the stored ones
/// loaded from the database rather than the cache: an issuer created
/// or updated on another Core is included as it is now.
pub async fn fresh_issuers() -> anyhow::Result<Vec<TrustedIssuer>> {
  CACHE.invalidate();
  let issuers = list_trusted_issuers(&KomodoAuthImpl)
    .await
    .map_err(|e| e.error)?;
  Ok(
    issuers
      .into_iter()
      .map(|resolved| resolved.issuer)
      .collect(),
  )
}

pub async fn create_issuer(
  issuer: TrustedIssuer,
) -> mogh_error::Result<()> {
  let now = komodo_timestamp();
  let name = issuer.name.clone();
  let record = TrustedIssuerRecord {
    id: Default::default(),
    issuer_id: issuer.id.clone(),
    issuer,
    created_at: now,
    updated_at: now,
  };
  let res = db_client()
    .trusted_issuers
    .insert_one(&record)
    .await
    .context("Failed to create trusted issuer on database");
  CACHE.invalidate();
  res?;
  audit::record_update(
    Operation::CreateTrustedIssuer,
    "Create Trusted Issuer",
    format!("Created trusted issuer '{name}' ({})", record.issuer_id),
  )
  .await;
  Ok(())
}

/// Replaces the stored issuer. The auth server then syncs the users
/// of its rules ([AuthImpl::sync_workload_users], which deletes the
/// users of removed rules), under the issuer's lock.
///
/// The issuer is marked out of sync before it is stored, until that
/// sync succeeds ([workload_access::mark_updating]): the request can
/// end before the sync (the client disconnecting drops it), or the
/// store report an error though it was written, and the users would
/// otherwise keep what the rules no longer grant.
///
/// [AuthImpl::sync_workload_users]: mogh_auth_server::AuthImpl::sync_workload_users
pub async fn update_issuer(
  issuer: TrustedIssuer,
) -> mogh_error::Result<()> {
  let db = db_client();
  let Some(existing) = db
    .trusted_issuers
    .find_one(doc! { "issuer_id": &issuer.id })
    .await
    .context("Failed to query database for trusted issuer")?
  else {
    return Err(
      anyhow!("No trusted issuer found with given id")
        .status_code(StatusCode::NOT_FOUND),
    );
  };
  let record = TrustedIssuerRecord {
    id: existing.id,
    issuer_id: issuer.id.clone(),
    issuer: issuer.clone(),
    created_at: existing.created_at,
    updated_at: komodo_timestamp(),
  };
  workload_access::mark_updating(&issuer.id);
  let res = db
    .trusted_issuers
    .replace_one(doc! { "issuer_id": &issuer.id }, &record)
    .await
    .context("Failed to update trusted issuer on database");
  CACHE.invalidate();
  res?;

  audit::record_update(
    Operation::UpdateTrustedIssuer,
    "Update Trusted Issuer",
    format!(
      "Updated trusted issuer '{}' ({})",
      issuer.name, issuer.id
    ),
  )
  .await;
  Ok(())
}

/// Deletes the users of the issuers rules, then the stored issuer.
/// The users go first: failing to delete them fails the request
/// with the issuer still there, to be deleted again. The other way
/// around, the users (and their tokens) would outlive the issuer
/// until the next startup. The auth server holds the issuers lock,
/// so its exchanges can't create a user in between.
pub async fn delete_issuer(
  issuer_id: String,
) -> mogh_error::Result<()> {
  let db = db_client();
  let Some(existing) = db
    .trusted_issuers
    .find_one(doc! { "issuer_id": &issuer_id })
    .await
    .context("Failed to query database for trusted issuer")?
  else {
    return Err(
      anyhow!("No trusted issuer found with given id")
        .status_code(StatusCode::NOT_FOUND),
    );
  };
  let deleted = delete_workload_users(&issuer_id, None)
    .await
    .context("Failed to delete the users of the trusted issuer")?;
  if deleted > 0 {
    info!("Deleted {deleted} user(s) of trusted issuer '{issuer_id}'")
  }
  let res = db
    .trusted_issuers
    .delete_one(doc! { "issuer_id": &issuer_id })
    .await
    .context("Failed to delete trusted issuer from database");
  CACHE.invalidate();
  res?;
  workload_access::issuer_deleted(&issuer_id);
  audit::record_update(
    Operation::DeleteTrustedIssuer,
    "Delete Trusted Issuer",
    format!(
      "Deleted trusted issuer '{}' ({issuer_id})",
      existing.issuer.name
    ),
  )
  .await;
  Ok(())
}
