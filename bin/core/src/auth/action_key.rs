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
//! - Is only accepted from a request straight from Core's own host
//!   ([RequestOrigin::ThisHost]). The script reaches Core on
//!   `localhost`, so the Core process which issued the credential is
//!   the one which checks it (also with several replicas), and a
//!   leaked one is of no use from another host.
//! - Can't use the auth api, only the Komodo apis
//!   ([super::KomodoAuthImpl]'s `get_user_id_from_request_authentication`).

use std::{
  collections::HashMap,
  convert::Infallible,
  net::SocketAddr,
  sync::{LazyLock, Mutex, MutexGuard, PoisonError},
};

use anyhow::anyhow;
use axum::{
  extract::{ConnectInfo, FromRequestParts},
  http::{Extensions, HeaderMap, request::Parts},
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
/// running Action. `None` when `key` is no running Action's (it may
/// be an api key on the database). The request must also be
/// [check_origin]'s.
pub fn authenticate(
  key: &str,
  secret: &str,
) -> Option<mogh_error::Result<()>> {
  let expected = *credentials().get(key)?;
  if hashes_equal(&expected, &hash_secret(secret)) {
    Some(Ok(()))
  } else {
    Some(Err(
      anyhow!("Invalid user credentials")
        .status_code(StatusCode::UNAUTHORIZED),
    ))
  }
}

/// Headers a proxy adds to a request it forwards.
const FORWARDING_HEADERS: [&str; 3] =
  ["forwarded", "x-forwarded-for", "x-real-ip"];

/// Where a request came from, for Action credentials.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RequestOrigin {
  /// Straight from a process on Core's own host: over a loopback
  /// socket, without the headers which a proxy adds.
  ThisHost,
  /// Anywhere else, or forwarded by a proxy.
  Other,
}

impl RequestOrigin {
  /// Reads the socket peer itself, not the client ip, which a
  /// trusted proxy's forwarding headers name: a client sets those
  /// itself when it reaches Core from a trusted (eg. private) range.
  pub fn of(headers: &HeaderMap, extensions: &Extensions) -> Self {
    let loopback_peer = extensions
      .get::<ConnectInfo<SocketAddr>>()
      // Also an ipv4 address mapped to ipv6, eg. `::ffff:127.0.0.1`.
      .is_some_and(|peer| peer.0.ip().to_canonical().is_loopback());
    let forwarded = FORWARDING_HEADERS
      .iter()
      .any(|header| headers.contains_key(*header));
    if loopback_peer && !forwarded {
      RequestOrigin::ThisHost
    } else {
      RequestOrigin::Other
    }
  }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestOrigin {
  type Rejection = Infallible;

  async fn from_request_parts(
    parts: &mut Parts,
    _: &S,
  ) -> Result<Self, Self::Rejection> {
    Ok(RequestOrigin::of(&parts.headers, &parts.extensions))
  }
}

/// Refuses (403) an Action credential used other than straight
/// from Core's own host.
pub fn check_origin(origin: RequestOrigin) -> mogh_error::Result<()> {
  match origin {
    RequestOrigin::ThisHost => Ok(()),
    RequestOrigin::Other => Err(
      anyhow!(
        "Action credentials are only accepted from localhost, \
        not through a proxy"
      )
      .status_code(StatusCode::FORBIDDEN),
    ),
  }
}

#[cfg(test)]
mod tests {
  use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

  use axum::http::HeaderValue;

  use super::*;

  #[test]
  fn authenticates_while_issued() {
    let credential = ActionCredential::issue();
    let key = credential.key().to_string();
    assert!(matches!(
      authenticate(&key, credential.secret()),
      Some(Ok(()))
    ));
    drop(credential);
    // Dropped with the run: no longer an action credential.
    assert!(authenticate(&key, "S_anything_S").is_none());
  }

  #[test]
  fn refuses_a_wrong_secret() {
    let credential = ActionCredential::issue();
    let other = ActionCredential::issue();
    for secret in [other.secret(), ""] {
      let e = authenticate(credential.key(), secret)
        .expect("is an action credential")
        .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    }
  }

  #[test]
  fn other_keys_are_not_action_credentials() {
    assert!(authenticate("K_unknown_K", "S_unknown_S").is_none());
  }

  fn origin(
    peer: Option<IpAddr>,
    header: Option<&'static str>,
  ) -> RequestOrigin {
    let mut extensions = Extensions::new();
    if let Some(ip) = peer {
      extensions.insert(ConnectInfo(SocketAddr::new(ip, 50000)));
    }
    let mut headers = HeaderMap::new();
    if let Some(header) = header {
      headers.insert(header, HeaderValue::from_static("127.0.0.1"));
    }
    RequestOrigin::of(&headers, &extensions)
  }

  #[test]
  fn only_unforwarded_loopback_requests_are_from_this_host() {
    for ip in [
      IpAddr::V4(Ipv4Addr::LOCALHOST),
      IpAddr::V6(Ipv6Addr::LOCALHOST),
      IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
    ] {
      assert_eq!(
        origin(Some(ip), None),
        RequestOrigin::ThisHost,
        "{ip}"
      );
      // A proxy on this host forwarding another client.
      for header in FORWARDING_HEADERS {
        assert_eq!(
          origin(Some(ip), Some(header)),
          RequestOrigin::Other,
          "{ip} {header}"
        );
      }
    }
    let lan = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    assert_eq!(origin(Some(lan), None), RequestOrigin::Other);
    // Claiming to be loopback through a forwarding header.
    assert_eq!(
      origin(Some(lan), Some("x-forwarded-for")),
      RequestOrigin::Other
    );
    // Socket peer unknown.
    assert_eq!(origin(None, None), RequestOrigin::Other);
  }

  #[test]
  fn check_origin_refuses_other_origins() {
    assert!(check_origin(RequestOrigin::ThisHost).is_ok());
    assert_eq!(
      check_origin(RequestOrigin::Other).unwrap_err().status,
      StatusCode::FORBIDDEN
    );
  }
}
