//! The token issuers trusted for workload identity, see [workload](super::workload).
//!
//! The issuers live in the `TrustedIssuer` collection, managed by
//! super admins over the auth api (unlike the login providers, none
//! come from the Core config), and are stored as they arrive.
//!
//! Komodo does not offer the TokenReview key source (D-K5, L6-2 /
//! L4-6): the cluster which issued a token verifying it through its
//! TokenReview API, with a reviewer credential Core would hold. Its
//! docs list Discovery, JWKS url and Static only, and its auth api
//! answers a review through a device with 501. Creating or updating
//! an issuer with that source is refused ([refuse_token_review]), and
//! one stored before the refusal (a development database of 2.4) is
//! handed out disabled ([open_issuer]): no exchange uses it, and its
//! workload users are refused. The startup encryption sweep keeps its
//! stored credential encrypted all the same.

use std::time::Duration;

use anyhow::Context as _;
use database::{bson::doc, mungos::find::find_collect};
use komodo_client::entities::{
  Operation, komodo_timestamp, trusted_issuer::TrustedIssuerRecord,
};
use mogh_auth_client::config::{TrustedIssuer, TrustedIssuerKeys};
use mogh_auth_server::provider::workload::list_trusted_issuers;
use mogh_cache::LoadCache;
use mogh_error::{
  AddStatusCodeError as _, StatusCode, anyhow::anyhow,
};
use zeroize::Zeroize as _;

use crate::{
  auth::{
    KomodoAuthImpl, audit, workload::delete_workload_users,
    workload_access,
  },
  state::db_client,
};

/// The auth server asks for the stored issuers on every
/// (unauthenticated) token exchange, and Core on every request
/// of a workload user ([workload_access::check_workload_user]).
static CACHE: LoadCache<OpenedIssuers> =
  LoadCache::new(Duration::from_secs(30));

/// The stored issuers, as handed out ([open_issuer]). They hold no
/// reviewer credential; one would be wiped when the cache entry is
/// replaced or dropped.
struct OpenedIssuers(Vec<TrustedIssuer>);

impl Drop for OpenedIssuers {
  fn drop(&mut self) {
    for issuer in &mut self.0 {
      if let Some(token) = issuer.keys.review_token_mut() {
        token.zeroize();
      }
    }
  }
}

async fn load_issuers() -> mogh_error::Result<OpenedIssuers> {
  let records =
    find_collect(&db_client().trusted_issuers, None, None)
      .await
      .context("Failed to query database for trusted issuers")?;
  Ok(OpenedIssuers(
    records
      .into_iter()
      .map(|record| open_issuer(record.issuer))
      .collect(),
  ))
}

/// The auth server's issuer for a stored one. A TokenReview issuer,
/// which Komodo does not offer (see the module docs), is handed out
/// disabled and without its reviewer credential, which is never
/// opened: the auth server skips disabled issuers in an exchange, and
/// the workload users of a disabled issuer are refused. Super admins
/// still see it, to give it another key source or delete it.
fn open_issuer(mut issuer: TrustedIssuer) -> TrustedIssuer {
  if is_token_review(&issuer) {
    warn!(
      "Trusted issuer '{}' ({}) uses the TokenReview key source, which Komodo \
      does not offer: it is disabled. Give it another key source, or delete it.",
      issuer.name, issuer.id
    );
    if let Some(token) = issuer.keys.review_token_mut() {
      token.zeroize();
    }
    issuer.enabled = false;
  }
  issuer
}

fn is_token_review(issuer: &TrustedIssuer) -> bool {
  matches!(issuer.keys, TrustedIssuerKeys::TokenReview(_))
}

/// Refuses (400) an issuer the auth api would store with the
/// TokenReview key source, which Komodo does not offer (see the
/// module docs). The reviewer credential the request carried is
/// wiped.
fn refuse_token_review(
  issuer: &mut TrustedIssuer,
) -> mogh_error::Result<()> {
  if !is_token_review(issuer) {
    return Ok(());
  }
  if let Some(token) = issuer.keys.review_token_mut() {
    token.zeroize();
  }
  Err(
    anyhow!(
      "Komodo does not offer token review issuers. \
      Use the Discovery, JWKS url or Static key source."
    )
    .status_code(StatusCode::BAD_REQUEST),
  )
}

pub async fn list_issuers() -> mogh_error::Result<Vec<TrustedIssuer>>
{
  CACHE
    .read_or_load(load_issuers, |issuers| issuers.0.clone())
    .await
}

/// Reads the (cached) stored issuers, without copying them.
pub async fn read_issuers<R>(
  read: impl Fn(&[TrustedIssuer]) -> R,
) -> mogh_error::Result<R> {
  CACHE
    .read_or_load(load_issuers, |stored| read(&stored.0))
    .await
}

/// Every trusted issuer, as the auth server resolves them (invalid
/// and duplicate ids skipped), loaded from the database rather than
/// the cache: an issuer created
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
  mut issuer: TrustedIssuer,
) -> mogh_error::Result<()> {
  refuse_token_review(&mut issuer)?;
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
/// users of removed rules), under the issuer's lock, in a task of its
/// own which a request ending early doesn't stop.
///
/// A store which reports an error may have been written all the same,
/// and the auth server doesn't sync after an error: the issuer is
/// marked out of sync ([workload_access::update_store_failed]), so
/// its users don't keep what the stored rules no longer grant.
///
/// [AuthImpl::sync_workload_users]: mogh_auth_server::AuthImpl::sync_workload_users
pub async fn update_issuer(
  mut issuer: TrustedIssuer,
) -> mogh_error::Result<()> {
  refuse_token_review(&mut issuer)?;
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
    issuer,
    created_at: existing.created_at,
    updated_at: komodo_timestamp(),
  };
  let res = db
    .trusted_issuers
    .replace_one(doc! { "issuer_id": &record.issuer_id }, &record)
    .await
    .context("Failed to update trusted issuer on database");
  CACHE.invalidate();
  if res.is_err() {
    workload_access::update_store_failed(&record.issuer_id);
  }
  res?;

  audit::record_update(
    Operation::UpdateTrustedIssuer,
    "Update Trusted Issuer",
    format!(
      "Updated trusted issuer '{}' ({})",
      record.issuer.name, record.issuer_id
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

#[cfg(test)]
mod tests {
  use mogh_auth_client::config::TokenReviewConfig;

  use super::*;

  const ID: &str = "aB3dE5fG7hJ9kL1m";

  fn issuer(keys: TrustedIssuerKeys) -> TrustedIssuer {
    TrustedIssuer {
      id: ID.to_string(),
      name: String::from("k3s"),
      enabled: true,
      issuer: String::from("https://kubernetes.default.svc"),
      keys,
      audiences: vec![String::from("komodo")],
      max_token_age_secs: 0,
      rules: Vec::new(),
    }
  }

  fn token_reviews() -> [TrustedIssuer; 2] {
    [
      issuer(TrustedIssuerKeys::TokenReview(TokenReviewConfig {
        url: String::from("https://10.0.0.1:6443"),
        token: String::from("reviewer-secret"),
        ..Default::default()
      })),
      issuer(TrustedIssuerKeys::TokenReview(TokenReviewConfig {
        in_cluster: true,
        ..Default::default()
      })),
    ]
  }

  fn with_keys() -> [TrustedIssuer; 3] {
    [
      issuer(TrustedIssuerKeys::Discovery {}),
      issuer(TrustedIssuerKeys::JwksUri(String::from(
        "https://issuer/jwks",
      ))),
      issuer(TrustedIssuerKeys::Static(String::from(
        r#"{"keys":[]}"#,
      ))),
    ]
  }

  /// Creating or updating an issuer with the TokenReview key source
  /// is a bad request (it was stored, and its exchanges failed), its
  /// credential wiped; the other key sources pass.
  #[test]
  fn token_review_issuers_are_refused() {
    for mut issuer in token_reviews() {
      let e = refuse_token_review(&mut issuer).unwrap_err();
      assert_eq!(e.status, StatusCode::BAD_REQUEST);
      assert_eq!(
        e.error.to_string(),
        "Komodo does not offer token review issuers. \
        Use the Discovery, JWKS url or Static key source."
      );
      assert_eq!(issuer.keys.review_token(), Some(""));
    }
    for mut issuer in with_keys() {
      let unchanged = issuer.clone();
      refuse_token_review(&mut issuer).unwrap();
      assert_eq!(issuer, unchanged);
    }
  }

  /// A TokenReview issuer on the database (a development database of
  /// 2.4) is handed out disabled and without its credential (it was
  /// handed out enabled, its credential opened); the others as they
  /// are stored.
  #[test]
  fn stored_token_review_issuers_are_disabled() {
    for stored in token_reviews() {
      let opened = open_issuer(stored.clone());
      assert!(!opened.enabled);
      assert_eq!(opened.keys.review_token(), Some(""));
      assert_eq!(
        TrustedIssuer {
          enabled: true,
          keys: stored.keys.clone(),
          ..opened
        },
        stored
      );
    }
    for stored in with_keys() {
      assert_eq!(open_issuer(stored.clone()), stored);
    }
  }
}
