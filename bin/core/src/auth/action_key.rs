//! The credentials of running Actions, held only in Core's memory.
//!
//! An Action run hands its script an api key which authenticates as
//! the built in Action user (an admin). It is never stored on the
//! database: Core refuses any database credential naming a built in
//! admin user ([super::get_credential_user]), so an api key record
//! written to the database by other means can't take this identity.
//!
//! A credential:
//!
//! - Lives as long as its run: [ActionCredential] removes it when
//!   dropped, however the run ends. None survive a restart.
//! - Is only accepted on Core's Action listener
//!   ([ApiListener::Action], see [crate::api::action_listener]): a
//!   listener of its own on a loopback address, which the run's
//!   script is pointed at, and which accepts nothing else. The public
//!   listener refuses it like any api key which doesn't authenticate,
//!   and every request a proxy in front of Core forwards arrives
//!   there, so a leaked credential is of no use from another host,
//!   whatever forwarding headers the proxy adds or leaves out (K1-10).
//!   Telling requests "from this host" by a loopback peer without
//!   forwarding headers was not enough: a proxy on Core's host which
//!   adds no `X-Forwarded-For` (nginx's default `proxy_pass`, service
//!   mesh sidecars) makes every client look like that.
//! - Can't use the auth api, which only the public listener serves.

use std::{
  collections::HashMap,
  convert::Infallible,
  sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use anyhow::anyhow;
use axum::{
  extract::FromRequestParts,
  http::{Extensions, request::Parts},
};
use mogh_auth_server::rand::random_string;
use mogh_error::{AddStatusCodeError as _, StatusCode};
use sha2::{Digest as _, Sha256};

/// Length of the random part of the key and the secret,
/// like the auth server's api keys.
const RANDOM_LENGTH: usize = 40;

type SecretHash = [u8; 32];

/// The hash of each running Action's secret, by its key.
static CREDENTIALS: LazyLock<Mutex<HashMap<String, SecretHash>>> =
  LazyLock::new(Default::default);

fn credentials() -> MutexGuard<'static, HashMap<String, SecretHash>> {
  CREDENTIALS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hash_secret(secret: &str) -> SecretHash {
  Sha256::digest(secret.as_bytes()).into()
}

/// Compares in time independent of where the hashes differ.
fn hashes_equal(a: &SecretHash, b: &SecretHash) -> bool {
  a.iter().zip(b).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// The credential of one Action run. Authenticates as the
/// built in Action user until dropped.
pub struct ActionCredential {
  key: String,
  secret: String,
}

impl ActionCredential {
  pub fn issue() -> ActionCredential {
    let key = format!("K_{}_K", random_string(RANDOM_LENGTH));
    let secret = format!("S_{}_S", random_string(RANDOM_LENGTH));
    credentials().insert(key.clone(), hash_secret(&secret));
    ActionCredential { key, secret }
  }

  pub fn key(&self) -> &str {
    &self.key
  }

  pub fn secret(&self) -> &str {
    &self.secret
  }
}

impl Drop for ActionCredential {
  fn drop(&mut self) {
    credentials().remove(&self.key);
  }
}

/// Authenticates an api key `key` / `secret` as the credential of a
/// running Action, for a request on the Action listener. A key which
/// is no running Action's, or a wrong secret, is `401`: the Action
/// listener never looks keys up on the database.
pub fn authenticate(
  key: &str,
  secret: &str,
) -> mogh_error::Result<()> {
  let expected = credentials().get(key).copied();
  match expected {
    Some(expected)
      if hashes_equal(&expected, &hash_secret(secret)) =>
    {
      Ok(())
    }
    _ => Err(
      anyhow!("Invalid user credentials")
        .status_code(StatusCode::UNAUTHORIZED),
    ),
  }
}

/// Whether `key` is the credential of a run which hasn't ended: a
/// connection opened with it (a websocket) closes once the run ends.
pub fn is_running(key: &str) -> bool {
  credentials().contains_key(key)
}

/// Which of Core's listeners a request came in on. The Action
/// listener's router marks its requests with [ApiListener::Action]
/// (a request extension, which a client can't set), every other
/// request is on the public listener.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ApiListener {
  /// The listener at `bind_ip` / `port`, which users, the UI, `km`
  /// and proxies reach: every credential but a running Action's.
  #[default]
  Public,
  /// The loopback only listener at `action_listen_address`, which
  /// the scripts of Action runs are pointed at: a running Action's
  /// credential only.
  Action,
}

impl ApiListener {
  pub fn of(extensions: &Extensions) -> Self {
    extensions.get::<ApiListener>().copied().unwrap_or_default()
  }
}

impl<S: Send + Sync> FromRequestParts<S> for ApiListener {
  type Rejection = Infallible;

  async fn from_request_parts(
    parts: &mut Parts,
    _: &S,
  ) -> Result<Self, Self::Rejection> {
    Ok(ApiListener::of(&parts.extensions))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn authenticates_while_issued() {
    assert!(!is_running("K_never_issued_K"));
    let credential = ActionCredential::issue();
    let key = credential.key().to_string();
    authenticate(&key, credential.secret()).unwrap();
    assert!(is_running(&key));
    drop(credential);
    // Dropped with the run: no longer an action credential.
    let e = authenticate(&key, "S_anything_S").unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    assert!(!is_running(&key));
  }

  #[test]
  fn refuses_a_wrong_secret() {
    let credential = ActionCredential::issue();
    let other = ActionCredential::issue();
    for secret in [other.secret(), ""] {
      let e = authenticate(credential.key(), secret).unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    }
  }

  #[test]
  fn other_keys_are_not_action_credentials() {
    let e = authenticate("K_unknown_K", "S_unknown_S").unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }

  /// Only the Action listener's router marks a request, a request
  /// without the mark is on the public listener.
  #[test]
  fn requests_are_on_the_public_listener_unless_marked() {
    let mut extensions = Extensions::new();
    assert_eq!(ApiListener::of(&extensions), ApiListener::Public);
    extensions.insert(ApiListener::Action);
    assert_eq!(ApiListener::of(&extensions), ApiListener::Action);
  }
}
