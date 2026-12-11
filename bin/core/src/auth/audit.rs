//! The audit trail of the auth server:
//!
//! - Every login is recorded as a [LoginRecord], in its own
//!   collection rather than as an Update, as workload logins
//!   (a CI job's token exchange) can be frequent.
//! - Changes to login providers and trusted issuers are recorded
//!   as System Updates, attributed to the user the request
//!   authenticated as: the auth server doesn't pass the operator to
//!   those hooks, it keeps the request's context
//!   (`mogh_auth_server::request_context`), also for the hooks it
//!   runs in a task of its own (a trusted issuer's store and sync).

use komodo_client::entities::{
  Operation, ResourceTarget, komodo_timestamp,
  login_record::{LoginRecord, LoginRecordKind, LoginSecondFactor},
  user::system_user,
};
use mogh_auth_server::{Login, LoginKind, SecondFactor};

use crate::{
  helpers::{
    query::get_user,
    update::{add_update, make_update},
  },
  state::db_client,
};

/// The user the auth api request this runs in authenticated as.
fn actor() -> Option<String> {
  mogh_auth_server::request_context()?.user_id
}

/// Records a change made through the auth api as a System Update,
/// attributed to the user the request is authenticated as.
/// Failures are logged, the change is already made.
pub async fn record_update(
  operation: Operation,
  stage: &str,
  log: String,
) {
  let user = match actor() {
    Some(user_id) => get_user(&user_id)
      .await
      .unwrap_or_else(|_| system_user().to_owned()),
    None => system_user().to_owned(),
  };
  let mut update =
    make_update(ResourceTarget::system(), operation, &user);
  update.push_simple_log(stage, log);
  update.finalize();
  if let Err(e) = add_update(update).await {
    error!("Failed to add update for {operation} | {e:#}");
  }
}

/// Stores the record of a login. Never fails the login,
/// errors are logged: by now a one time credential
/// (TOTP step, recovery code) may have been consumed.
pub async fn record_login(login: Login) {
  let ts = komodo_timestamp();
  let kind = match login.kind {
    LoginKind::Local => LoginRecordKind::Local {},
    LoginKind::Provider {
      provider_id,
      provider_name,
    } => LoginRecordKind::Provider {
      provider_id,
      provider_name,
    },
    LoginKind::Workload {
      issuer_id,
      issuer_name,
      rule_id,
      rule_name,
    } => LoginRecordKind::Workload {
      issuer_id,
      issuer_name,
      rule_id,
      rule_name,
      // When the issued token expires: stamped by the auth server
      // ([Login::token_expires], the rule's `token_ttl_secs`
      // capped at the `jwt_ttl`) in unix seconds, as komodo ms.
      expires_at: i64::try_from(login.token_expires)
        .unwrap_or(i64::MAX)
        .saturating_mul(1000),
    },
  };
  let second_factor =
    login
      .second_factor
      .map(|second_factor| match second_factor {
        SecondFactor::Passkey => LoginSecondFactor::Passkey,
        SecondFactor::Totp => LoginSecondFactor::Totp,
        SecondFactor::TotpRecovery => LoginSecondFactor::TotpRecovery,
      });
  let record = LoginRecord {
    id: Default::default(),
    user_id: login.user_id,
    username: login.username,
    ip: login.ip.to_string(),
    ts,
    kind,
    second_factor,
  };
  if let Err(e) = db_client().login_records.insert_one(&record).await
  {
    error!(
      "Failed to record login of user {} ({}) | {e:#}",
      record.username, record.user_id
    );
  }
}

#[cfg(test)]
mod tests {
  use std::net::{IpAddr, Ipv4Addr};

  use mogh_auth_server::{RequestContext, scope_request_context};

  use super::*;

  /// The actor is the user the auth server's request context names,
  /// none outside of a request (or before it authenticated).
  #[tokio::test]
  async fn the_actor_is_the_requests_user() {
    assert_eq!(actor(), None);
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let context = |user_id: Option<&str>| {
      RequestContext::new(
        ip,
        "UpdateTrustedIssuer",
        user_id.map(str::to_string),
      )
    };
    scope_request_context(context(Some("user-1")), async {
      assert_eq!(actor().as_deref(), Some("user-1"));
    })
    .await;
    scope_request_context(context(None), async {
      assert_eq!(actor(), None);
    })
    .await;
  }
}
