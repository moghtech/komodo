//! Core's Action listener: a listener of its own, on a loopback
//! address only (`action_listen_address`), which serves the Komodo api
//! to the scripts of Action runs. RunAction points each script's
//! client at it ([listening]).
//!
//! It accepts the credentials of running Actions, and nothing else,
//! while the public listener refuses them ([crate::auth::action_key]).
//! A proxy in front of Core forwards to the public listener, so an
//! Action credential is of no use through one, whatever forwarding
//! headers the proxy adds or leaves out (K1-10).
//!
//! It is plain http, as its requests never leave Core's host, and it
//! never trusts forwarding headers: the client ip is the socket peer.

use std::{
  net::{IpAddr, SocketAddr},
  sync::OnceLock,
};

use anyhow::{Context as _, anyhow};
use axum::{Extension, Router, routing::get};
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_server::{TrustedProxies, axum_server::Handle};
use tokio::task::JoinError;
use tracing::Instrument as _;

use crate::{auth::ApiListener, config::core_config, ts_client};

use super::{execute, read, terminal, user_router, write, ws};

/// Where the running Action listener listens.
pub struct ActionApi {
  /// The loopback address, with the port picked for `0`.
  pub address: SocketAddr,
  /// `http://<address>`, the url Action runs reach Core at.
  pub url: String,
}

static ACTION_API: OnceLock<ActionApi> = OnceLock::new();

/// Starts the Action listener at `action_listen_address`, and waits
/// until it listens: Actions run only after. An address which isn't a
/// loopback one, or one which can't be listened on, stops Core.
pub async fn serve() -> anyhow::Result<()> {
  let address = listen_address(&core_config().action_listen_address)
    .context("Invalid 'action_listen_address' config")?;
  let address = serve_at(router(), address).await?;
  let url = format!("http://{address}");
  info!("Action listener on {url} (loopback only, for Action runs)");
  ACTION_API
    .set(ActionApi { address, url })
    .map_err(|_| anyhow!("The Action listener is already running"))
}

/// Where Action runs reach Core: the running Action listener.
pub fn listening() -> anyhow::Result<&'static ActionApi> {
  ACTION_API
    .get()
    .context("The Action listener is not running")
}

/// The Komodo api the script of an Action run uses: its client's
/// routes, and the client itself, which the script imports from here.
/// Every request is marked as the Action listener's, so only Action
/// credentials authenticate.
fn router() -> Router {
  on_action_listener(
    Router::new()
      .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
      .nest("/user", user_router())
      .nest("/read", read::router())
      .nest("/write", write::router())
      .nest("/execute", execute::router())
      .nest("/terminal", terminal::router())
      .nest("/ws", ws::user_router())
      .nest("/client", ts_client::router())
      .fallback(not_served),
  )
}

/// Marks every request of `router` as the Action listener's. The
/// outermost layer, so the authentication of each route sees it.
fn on_action_listener(router: Router) -> Router {
  router.layer(Extension(ApiListener::Action))
}

async fn not_served() -> mogh_error::Result<()> {
  Err(
    anyhow!(
      "Not found. The Action listener only serves the Komodo api \
      to Action runs: /read, /write, /execute, /user, /terminal, \
      /ws/update, /ws/terminal and /client."
    )
    .status_code(StatusCode::NOT_FOUND),
  )
}

/// The configured `action_listen_address`: an ip and port, the ip a
/// loopback one, the port `0` for a free one. Eg. `127.0.0.1:0` (the
/// default) or `[::1]:9121`.
fn listen_address(configured: &str) -> anyhow::Result<SocketAddr> {
  let address =
    configured.trim().parse::<SocketAddr>().with_context(|| {
      format!(
        "'{configured}' is not an ip address and port, \
        eg. 127.0.0.1:0"
      )
    })?;
  // An ipv4 address mapped to ipv6 is listened on as ipv4.
  let ip = address.ip().to_canonical();
  if !ip.is_loopback() {
    return Err(anyhow!(
      "{address} is not a loopback address. The credentials of \
      Action runs must only be accepted from Core's own host, \
      eg. 127.0.0.1:0"
    ));
  }
  Ok(SocketAddr::new(ip, address.port()))
}

/// The Action listener's server: the [mogh_server::ServerConfig]
/// defaults (header / body timeouts, security headers), plain http,
/// no forwarding headers trusted.
struct ActionListenerConfig {
  bind_ip: String,
  port: u16,
}

impl ActionListenerConfig {
  fn new(address: SocketAddr) -> Self {
    let bind_ip = match address.ip() {
      IpAddr::V4(ip) => ip.to_string(),
      IpAddr::V6(ip) => format!("[{ip}]"),
    };
    ActionListenerConfig {
      bind_ip,
      port: address.port(),
    }
  }
}

impl mogh_server::ServerConfig for ActionListenerConfig {
  fn bind_ip(&self) -> &str {
    &self.bind_ip
  }
  fn port(&self) -> u16 {
    self.port
  }
  fn trusted_proxies(&self) -> anyhow::Result<TrustedProxies> {
    Ok(TrustedProxies::None)
  }
}

/// Serves `router` at `address`, giving the address it listens at
/// (the port picked for `0`) once it does, or why it can't.
async fn serve_at(
  router: Router,
  address: SocketAddr,
) -> anyhow::Result<SocketAddr> {
  let handle = Handle::new();
  let mut server = tokio::spawn(
    mogh_server::serve_app(
      router,
      ActionListenerConfig::new(address),
      handle.clone(),
    )
    // Tells its log lines ("Server starting on ...") from the public
    // listener's.
    .instrument(info_span!("ActionListener")),
  );
  let bound = tokio::select! {
    bound = handle.listening() => bound,
    // Ended before it listened: its error says why.
    res = &mut server => return Err(server_ended(res, address)),
  };
  let Some(bound) = bound else {
    // Failed to bind, eg. the port is taken.
    return Err(server_ended(server.await, address));
  };
  tokio::spawn(async move {
    // Serves as long as Core runs, so this only logs a failure.
    let res = server.await;
    error!("{:#}", server_ended(res, address));
  });
  Ok(bound)
}

fn server_ended(
  res: Result<anyhow::Result<()>, JoinError>,
  address: SocketAddr,
) -> anyhow::Error {
  let e = match res {
    Ok(Err(e)) => e,
    Ok(Ok(())) => anyhow!("The server stopped"),
    Err(e) => anyhow!("The server task failed | {e:?}"),
  };
  e.context(format!("Action listener at {address}"))
}

#[cfg(test)]
mod tests {
  use axum::http::StatusCode;

  use super::*;

  #[test]
  fn only_loopback_addresses_are_listened_on() {
    for (configured, listened) in [
      ("127.0.0.1:0", "127.0.0.1:0"),
      (" 127.0.0.1:9121 ", "127.0.0.1:9121"),
      ("127.1.2.3:9121", "127.1.2.3:9121"),
      ("[::1]:0", "[::1]:0"),
      ("[::ffff:127.0.0.1]:9121", "127.0.0.1:9121"),
    ] {
      assert_eq!(
        listen_address(configured).unwrap().to_string(),
        listened,
        "{configured}"
      );
    }
    for configured in [
      "0.0.0.0:0",
      "[::]:0",
      "192.168.1.10:9121",
      "[::ffff:10.0.0.1]:9121",
      "localhost:0",
      "127.0.0.1",
      "",
    ] {
      let e = listen_address(configured).unwrap_err();
      assert!(
        format!("{e:#}").contains("eg. 127.0.0.1:0"),
        "{configured}: {e:#}"
      );
    }
  }

  async fn fetch(
    address: SocketAddr,
    path: &str,
  ) -> (StatusCode, String) {
    let res = reqwest::Client::builder()
      .no_proxy()
      .build()
      .unwrap()
      .get(format!("http://{address}{path}"))
      .send()
      .await
      .unwrap();
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
    (status, res.text().await.unwrap())
  }

  /// The listener picks a free loopback port for `0`, and every
  /// request it serves is marked as the Action listener's: the mark
  /// Action credentials are accepted by. The same routes served
  /// unmarked are on the public listener.
  #[tokio::test]
  async fn the_action_listener_marks_its_requests() {
    let probe = || {
      Router::new().route(
        "/probe",
        get(|listener: ApiListener| async move {
          format!("{listener:?}")
        }),
      )
    };
    let address = listen_address("127.0.0.1:0").unwrap();
    let marked = serve_at(on_action_listener(probe()), address)
      .await
      .unwrap();
    assert!(marked.ip().is_loopback());
    assert_ne!(marked.port(), 0);
    assert_eq!(
      fetch(marked, "/probe").await,
      (StatusCode::OK, String::from("Action"))
    );
    let unmarked = serve_at(probe(), address).await.unwrap();
    assert_ne!(unmarked.port(), marked.port());
    assert_eq!(
      fetch(unmarked, "/probe").await,
      (StatusCode::OK, String::from("Public"))
    );
  }

  /// The Action listener serves the api routes the client uses, and
  /// nothing else (eg. not the UI, the auth api or Periphery's
  /// socket): the rest is `404`.
  #[tokio::test]
  async fn the_action_listener_serves_the_api_only() {
    let address =
      serve_at(router(), listen_address("127.0.0.1:0").unwrap())
        .await
        .unwrap();
    let (status, version) = fetch(address, "/version").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    for path in ["/", "/auth/login/LoginLocalUser", "/ws/periphery"] {
      let (status, body) = fetch(address, path).await;
      assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
      assert!(body.contains("Action listener"), "{path}: {body}");
    }
  }

  /// A taken port stops the start with the reason, it never waits.
  #[tokio::test]
  async fn a_taken_port_is_an_error() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();
    let e = serve_at(Router::new(), address).await.unwrap_err();
    let e = format!("{e:#}");
    assert!(e.contains(&address.to_string()), "{e}");
  }
}
