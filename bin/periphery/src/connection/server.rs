use std::{
  net::{IpAddr, SocketAddr},
  sync::{Arc, OnceLock},
  time::Duration,
};

use anyhow::{Context, anyhow};
use axum::{
  Router,
  body::Body,
  extract::{ConnectInfo, Query, WebSocketUpgrade},
  http::{HeaderMap, Request, StatusCode},
  middleware::{self, Next},
  response::Response,
  routing::get,
};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_rate_limit::{RateLimiter, WithFailureRateLimit as _};
use periphery_client::{
  api::CoreConnectionQuery, transport::LoginMessage,
};
use transport::{
  auth::{
    ConnectionIdentifiers, HeaderConnectionIdentifiers,
    ServerLoginFlow, is_binding_failure,
  },
  websocket::{
    axum::{AxumWebsocket, limit_message_size},
    session::SessionWebsocket,
  },
};

use crate::{config::periphery_config, state::core_connections};

#[instrument("RunCoreConnectionServer")]
pub async fn run()
-> anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>> {
  let config = periphery_config();

  if config.ssl_enabled {
    crate::helpers::ensure_ssl_certs().await;
  }

  let app = Router::new()
    .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
    .route("/", get(crate::connection::server::handler))
    .layer(middleware::from_fn(guard_request_by_ip));

  let handle = tokio::spawn(async move {
    mogh_server::serve_app(app, config, None).await
  });

  Ok(handle)
}

/// Failed Core logins allowed from one peer (an IPv4 address, or an
/// IPv6 /64) within [LOGIN_FAILURE_WINDOW]. Past it, the peer's logins
/// are refused before the handshake until failures leave the window,
/// which bounds the handshakes and log lines one peer can cause.
/// A Core with the wrong key is refused anyway, and gets in within
/// the window of its key being fixed.
const MAX_LOGIN_FAILURES: usize = 10;
const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);

fn login_limiter() -> &'static RateLimiter {
  static LOGIN_LIMITER: OnceLock<Arc<RateLimiter>> = OnceLock::new();
  LOGIN_LIMITER.get_or_init(|| {
    RateLimiter::new(false, MAX_LOGIN_FAILURES, LOGIN_FAILURE_WINDOW)
  })
}

/// Refuses a peer whose failed logins used up its budget, with 429,
/// before the upgrade: checked by an attempt which can't fail.
async fn check_login_budget(peer: &IpAddr) -> mogh_error::Result<()> {
  async { mogh_error::Result::Ok(()) }
    .with_failure_rate_limit_using_ip(login_limiter(), peer)
    .await
}

/// Runs the login, a failure counting against the peer's budget.
/// Refused (not run) while the budget is used up.
///
/// Every failure is a `401`: the limiter doesn't count server errors
/// (mogh_rate_limit 3), which the login's own errors would be.
async fn limited_login(
  peer: &IpAddr,
  login: impl Future<Output = anyhow::Result<()>>,
) -> mogh_error::Result<()> {
  async { login.await.status_code(StatusCode::UNAUTHORIZED) }
    .with_strict_failure_rate_limit_using_ip(login_limiter(), peer)
    .await
}

async fn handler(
  Query(CoreConnectionQuery { core }): Query<CoreConnectionQuery>,
  ConnectInfo(peer): ConnectInfo<SocketAddr>,
  mut headers: HeaderMap,
  ws: WebSocketUpgrade,
) -> mogh_error::Result<Response> {
  let peer = peer.ip();
  check_login_budget(&peer).await.inspect_err(|e| {
    debug!("Refused Core login from {peer} | {:#}", e.error)
  })?;

  let identifiers =
    login_identifiers(&mut headers, periphery_config().ssl_enabled)
      .status_code(StatusCode::UNAUTHORIZED)?;
  let ws = limit_message_size(ws);

  let channel = core_connections().get_or_insert_default(&core).await;

  // Ensure the receiver is free before upgrading connection.
  // Due to ownership, it needs to be re-locked inside the ws handler,
  // opening up a possible timing edge case, but should be good enough.
  drop(
    channel
      .receiver()
      .with_context(|| {
        format!("Connection for {core} is already active")
      })
      .inspect_err(|e| warn!("{e:#}"))?,
  );

  Ok(ws.on_upgrade(move |socket| async move {
    let mut socket = SessionWebsocket::new(AxumWebsocket(socket));

    // Make sure receiver locked over the login.
    let mut receiver = match channel.receiver() {
      Ok(receiver) => receiver,
      Err(e) => {
        warn!("Failed to forward connection | {e:#}");

        if let Err(e) = socket
          .send_login_error(&e)
          .await
          .context("Failed to send forward failed to client")
        {
          // Log additional error
          warn!("{e:#}");
        }

        // Close socket
        let _ = socket.close().await;

        return;
      }
    };

    let query = format!("core={}", urlencoding::encode(&core));

    debug!(
      host = identifiers.host(),
      query,
      sec_websocket_accept = identifiers.accept,
      "[CORE AUTH] Zero trust identifiers"
    );

    // Every failure counts against the peer's budget, and is logged
    // with the peer: bounded by the limiter, so it can't flood.
    let login = limited_login(
      &peer,
      handle_login(&mut socket, identifiers.build(query.as_bytes())),
    )
    .await;
    if let Err(e) = login {
      if is_binding_failure(&e.error) {
        warn!(
          "Core login from {peer} failed on the host the handshake binds: {} | {:#} | Periphery reads the host from the Host header only: if Core connects through a reverse proxy, have it pass the Host header through unchanged (eg. nginx 'proxy_set_header Host $host;')",
          identifiers.binding_hint(),
          e.error
        );
      } else {
        warn!("Core login from {peer} failed | {:#}", e.error);
      }
      // End the connection
      return;
    }

    super::handle_socket(
      socket,
      &core,
      &channel.sender,
      &mut receiver,
    )
    .await
  }))
}

/// The connection identifiers of a Core login: the host bound is the
/// `Host` header, never `X-Forwarded-Host`. Periphery has no trusted
/// proxies setting, so whoever sent it could choose the host: a
/// server Core connects to by mistake could relay Core's handshake on
/// to this Periphery. `X-Forwarded-Proto` only tells which default
/// port Core left out of the host it bound (a proxy terminating TLS
/// in front of Periphery, with `:443` in the Server address), see
/// [HeaderConnectionIdentifiers::extract] for why that is safe.
fn login_identifiers(
  headers: &mut HeaderMap,
  tls: bool,
) -> anyhow::Result<HeaderConnectionIdentifiers> {
  HeaderConnectionIdentifiers::extract(headers, tls, false)
}

/// The Core -> Periphery side only login wrapper.
///
/// Core waits for the `V1PasskeyFlow` message before the key login.
/// It used to pick the legacy passkey login, removed in v2.4: it is
/// always `false`, and still sent so a Core of any v2 version can
/// log in.
#[instrument(
  "CoreLogin",
  skip(socket, identifiers),
  fields(direction = "CoreToPeriphery")
)]
async fn handle_login(
  socket: &mut SessionWebsocket<AxumWebsocket>,
  identifiers: ConnectionIdentifiers<'_>,
) -> anyhow::Result<()> {
  socket
    .send_message(LoginMessage::V1PasskeyFlow(false))
    .await
    .context("Failed to send Login V1PasskeyFlow message")?;
  super::handle_login::<_, ServerLoginFlow>(socket, identifiers, true)
    .await
}

async fn guard_request_by_ip(
  req: Request<Body>,
  next: Next,
) -> mogh_error::Result<Response> {
  if periphery_config().allowed_ips.is_empty() {
    return Ok(next.run(req).await);
  }
  let ConnectInfo(socket_addr) = req
    .extensions()
    .get::<ConnectInfo<SocketAddr>>()
    .context("could not get ConnectionInfo of request")
    .status_code(StatusCode::UNAUTHORIZED)?;
  let ip = socket_addr.ip();

  // IPv4 clients over IPv6 (`::ffff:a.b.c.d`) match in IPv4 form.
  if periphery_config().allowed_ips.contains(ip) {
    Ok(next.run(req).await)
  } else {
    Err(
      anyhow!("requesting ip {ip} not allowed")
        .status_code(StatusCode::UNAUTHORIZED),
    )
  }
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{self, AtomicBool};

  use super::*;

  /// A peer's failed logins are limited: past the budget, it is
  /// refused (429) before any credential is checked, while another
  /// peer logs in.
  #[tokio::test]
  async fn failed_logins_are_limited_per_peer() {
    // Addresses no other test uses (the limiter is process wide).
    let peer: IpAddr = "192.0.2.10".parse().unwrap();
    let other: IpAddr = "192.0.2.11".parse().unwrap();
    for _ in 0..MAX_LOGIN_FAILURES {
      check_login_budget(&peer).await.unwrap();
      let e = limited_login(&peer, async {
        Err(anyhow!("Invalid public key"))
      })
      .await
      .unwrap_err();
      assert!(
        format!("{:#}", e.error).contains("Invalid public key")
      );
    }
    let e = check_login_budget(&peer).await.unwrap_err();
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    let checked = AtomicBool::new(false);
    let e = limited_login(&peer, async {
      checked.store(true, atomic::Ordering::Relaxed);
      Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!checked.load(atomic::Ordering::Relaxed));

    check_login_budget(&other).await.unwrap();
    limited_login(&other, async { Ok(()) }).await.unwrap();
  }

  /// K-C-2: behind a proxy terminating TLS (Periphery serving plain
  /// http), with the Server address written `https://<host>:443`,
  /// the proxy's X-Forwarded-Proto says `:443` is the default port,
  /// which Core left out of the host it bound. It was ignored, and
  /// every login failed on the host.
  #[test]
  fn a_tls_proxy_tells_the_default_port() {
    let mut headers = HeaderMap::new();
    for (name, value) in [
      ("host", "periphery.example.com:443"),
      ("x-forwarded-proto", "https"),
      ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
    ] {
      headers.insert(name, value.parse().unwrap());
    }
    let identifiers = login_identifiers(&mut headers, false).unwrap();
    assert_eq!(identifiers.host(), "periphery.example.com");
  }

  /// D-K13: Periphery binds the Host header, whatever forwarded
  /// hosts a peer sends: it has no trusted proxies.
  #[test]
  fn core_logins_bind_the_host_header_only() {
    for tls in [false, true] {
      let mut headers = HeaderMap::new();
      for (name, value) in [
        ("host", "periphery.lan:8120"),
        ("x-forwarded-host", "relay.example.net"),
        ("x-forwarded-proto", "https"),
        ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
      ] {
        headers.insert(name, value.parse().unwrap());
      }
      let identifiers = login_identifiers(&mut headers, tls).unwrap();
      assert_eq!(identifiers.host(), "periphery.lan:8120");
      assert!(
        identifiers
          .binding_hint()
          .contains("ignored X-Forwarded-Host \"relay.example.net\"")
      );
    }
  }
}
