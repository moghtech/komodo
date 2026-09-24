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
use mogh_error::{
  AddStatusCodeError as _, StatusCode, anyhow::anyhow,
};

use crate::{
  auth::{
    audit,
    load_cache::LoadCache,
    workload::{
      apply_workload_rules, delete_workload_users,
      prune_workload_users,
    },
  },
  config::core_config,
  state::db_client,
};

/// The auth server asks for the stored issuers on
/// every (unauthenticated) token exchange.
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

/// Replaces the stored issuer. The users of rules removed from it
/// are deleted, and the remaining rules are applied to their users.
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
  let res = db
    .trusted_issuers
    .replace_one(doc! { "issuer_id": &issuer.id }, &record)
    .await
    .context("Failed to update trusted issuer on database");
  CACHE.invalidate();
  res?;

  let rules = issuer
    .rules
    .iter()
    .map(|rule| rule.id.clone())
    .collect::<Vec<_>>();
  match delete_workload_users(&issuer.id, Some(&rules)).await {
    Ok(0) => {}
    Ok(deleted) => info!(
      "Deleted {deleted} user(s) of rules removed from trusted issuer '{}' ({})",
      issuer.name, issuer.id
    ),
    Err(e) => warn!(
      "Failed to delete users of removed rules of trusted issuer '{}' ({}) | {e:#}",
      issuer.name, issuer.id
    ),
  }
  if let Err(e) = apply_workload_rules(&issuer).await {
    warn!(
      "Failed to apply the rules of trusted issuer '{}' ({}) | {e:#}",
      issuer.name, issuer.id
    );
  }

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

/// Deletes the stored issuer and the users of its rules.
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
  let res = db
    .trusted_issuers
    .delete_one(doc! { "issuer_id": &issuer_id })
    .await
    .context("Failed to delete trusted issuer from database");
  CACHE.invalidate();
  res?;
  match delete_workload_users(&issuer_id, None).await {
    Ok(0) => {}
    Ok(deleted) => {
      info!(
        "Deleted {deleted} user(s) of trusted issuer '{issuer_id}'"
      )
    }
    Err(e) => warn!(
      "Failed to delete users of trusted issuer '{issuer_id}' | {e:#}"
    ),
  }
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

/// Brings the workload users in line with the trusted issuers at
/// startup. Changes to the issuers of the Core config are only seen
/// here: the users of rules taken out of it are deleted, and the
/// ones of the rules still there get what the rule grants now.
/// Failures are logged, the next exchange applies the rule anyways.
pub async fn sync_static_workload_users() {
  let static_issuers = static_issuers();
  for issuer in &static_issuers {
    match apply_workload_rules(issuer).await {
      Ok(_) => {}
      Err(e) => warn!(
        "Failed to apply the rules of trusted issuer '{}' ({}) | {e:#}",
        issuer.name, issuer.id
      ),
    }
  }
  let stored = match load_issuers().await {
    Ok(stored) => stored,
    Err(e) => {
      warn!(
        "Failed to load trusted issuers to prune workload users | {:#}",
        e.error
      );
      return;
    }
  };
  let all =
    static_issuers.into_iter().chain(stored).collect::<Vec<_>>();
  match prune_workload_users(&all).await {
    Ok(0) => {}
    Ok(pruned) => info!(
      "Deleted {pruned} workload user(s) whose rule no longer exists"
    ),
    Err(e) => warn!("Failed to prune stale workload users | {e:#}"),
  }
}
