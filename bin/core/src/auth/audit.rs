//! The audit trail of the auth server:
//!
//! - Every login is recorded as a [LoginRecord], in its own
//!   collection rather than as an Update, as workload logins
//!   (a CI job's token exchange) can be frequent.
//! - Changes to login providers and trusted issuers are recorded
//!   as System Updates. The auth server doesn't pass the operator
//!   to those hooks, so the user id authenticated for the request
//!   is kept for the request's duration ([layer], [set_actor]).

use std::cell::RefCell;

use axum::{extract::Request, middleware::Next, response::Response};
use komodo_client::entities::{
  Operation, ResourceTarget, komodo_timestamp,
  login_record::{LoginRecord, LoginRecordKind, LoginSecondFactor},
  user::system_user,
};
use mogh_auth_server::{Login, LoginKind, SecondFactor};

use crate::{
  auth::{JWT_PROVIDER, trusted_issuer},
  helpers::{
    query::get_user,
    update::{add_update, make_update},
  },
  state::db_client,
};

tokio::task_local! {
  static ACTOR: RefCell<Option<String>>;
}

/// Middleware on the auth router, giving each request
/// a slot for the user it is authenticated as.
pub async fn layer(req: Request, next: Next) -> Response {
  ACTOR.scope(RefCell::new(None), next.run(req)).await
}

/// Record the user the current auth request is authenticated as.
pub fn set_actor(user_id: &str) {
  let _ = ACTOR.try_with(|actor| {
    *actor.borrow_mut() = Some(user_id.to_string())
  });
}

fn actor() -> Option<String> {
  ACTOR
    .try_with(|actor| actor.borrow().clone())
    .ok()
    .flatten()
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
    } => {
      let expires_at =
        workload_token_expiry(ts, &issuer_id, &rule_id).await;
      LoginRecordKind::Workload {
        issuer_id,
        issuer_name,
        rule_id,
        rule_name,
        expires_at,
      }
    }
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

/// When the token issued for a workload exchange expires: the login
/// time plus the rule's `token_ttl_secs`, `0` and anything above the
/// `jwt_ttl` meaning the `jwt_ttl` — the TTL the auth server gives
/// the token itself. The auth server computes it after this hook
/// returns and doesn't pass it, so it is recomputed from the same
/// cached rule the exchange matched. Without the rule (changed in
/// between, lookup failed), the `jwt_ttl` cap alone is used.
async fn workload_token_expiry(
  ts: i64,
  issuer_id: &str,
  rule_id: &str,
) -> i64 {
  let rule_ttl_ms =
    trusted_issuer::read_issuers(|static_issuers, stored| {
      // Static issuers first, like the auth server resolves them.
      static_issuers
        .iter()
        .chain(stored)
        .find(|issuer| issuer.id == issuer_id)
        .and_then(|issuer| {
          issuer.rules.iter().find(|rule| rule.id == rule_id)
        })
        .map(|rule| u128::from(rule.token_ttl_secs) * 1000)
    })
    .await
    .ok()
    .flatten();
  let default_ttl_ms = JWT_PROVIDER.ttl_ms();
  let ttl_ms = match rule_ttl_ms {
    None | Some(0) => default_ttl_ms,
    Some(ttl_ms) => ttl_ms.min(default_ttl_ms),
  };
  ts.saturating_add(i64::try_from(ttl_ms).unwrap_or(i64::MAX))
}
