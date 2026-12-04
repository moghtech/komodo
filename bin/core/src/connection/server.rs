use std::{
  collections::HashMap,
  net::{IpAddr, SocketAddr},
  str::FromStr,
  sync::{Arc, OnceLock},
  time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use axum::{
  extract::{ConnectInfo, FromRequestParts, Query, WebSocketUpgrade},
  http::{HeaderMap, StatusCode, request::Parts},
  response::Response,
};
use database::mungos::mongodb::bson::{doc, oid::ObjectId};
use formatting::{bold, format_serror};
use komodo_client::{
  api::write::{
    CreateBuilder, CreateServer, UpdateResourceMeta, UpdateServer,
  },
  entities::{
    Operation,
    builder::{PartialBuilderConfig, PartialServerBuilderConfig},
    komodo_timestamp,
    onboarding_key::OnboardingKey,
    server::{PartialServerConfig, Server, ServerInfo},
    update::Update,
    user::system_user,
  },
};
use mogh_auth_server::request_ip::{RequestIp, TrustedProxies};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_pki::{
  PkiKind, SpkiPublicKey,
  pq::{HybridPublicKey, PinVerdict, PqFingerprint},
};
use mogh_rate_limit::{RateLimiter, WithFailureRateLimit as _};
use mogh_resolver::Resolve;
use partial_derive2::MaybeNone;
use periphery_client::{
  api::PeripheryConnectionQuery, transport::LoginMessage,
};
use tracing::Instrument;
use transport::{
  auth::{
    HeaderConnectionIdentifiers, LoginFlow, LoginFlowArgs,
    PublicKeyValidator, ServerLoginFlow, is_binding_failure,
  },
  websocket::{
    Websocket,
    axum::{AxumWebsocket, limit_message_size},
    session::SessionWebsocket,
  },
};

use crate::{
  api::write::WriteArgs,
  config::{core_config, core_keys},
  helpers::{
    query::id_or_name_filter,
    update::{add_update, make_update},
  },
  monitor::refresh_server_cache,
  resource::{
    self, KomodoResource, PeripheryKey, key_pin_lock, key_taken,
    pins_post_quantum, server_with_key, update_server_public_key,
  },
  state::{db_client, periphery_connections},
};

use super::{
  LoginKeyStore as _, PeripheryConnectionArgs, ServerKeys,
};

/// Refused Periphery logins allowed from one client ip (an IPv4
/// address, or an IPv6 /64) within [LOGIN_FAILURE_WINDOW]. Past it,
/// the client's logins are refused (`429`) before the upgrade, so
/// before any Server lookup, connection replacement, handshake or
/// `attempted_public_key` write, until failures leave the window.
///
/// Far above honest traffic, which must never reach it: a Periphery
/// waiting for its new key to be confirmed is refused at every retry
/// (every few seconds), and many Peripheries can share one NAT
/// address.
const MAX_LOGIN_FAILURES: usize = 300;
const LOGIN_FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// The failed Periphery login limiter, off with Core's
/// `auth_rate_limit_disabled`.
fn login_limiter() -> &'static RateLimiter {
  static LOGIN_LIMITER: OnceLock<Arc<RateLimiter>> = OnceLock::new();
  LOGIN_LIMITER.get_or_init(|| {
    RateLimiter::new(
      core_config().auth_rate_limit_disabled,
      MAX_LOGIN_FAILURES,
      LOGIN_FAILURE_WINDOW,
    )
  })
}

/// Refuses a client whose refused logins used up its budget, with
/// `429`, before the upgrade: checked by an attempt which can't fail,
/// so a refusal before the upgrade never counts.
async fn check_login_budget(
  limiter: &RateLimiter,
  ip: &IpAddr,
) -> mogh_error::Result<()> {
  async { mogh_error::Result::Ok(()) }
    .with_failure_rate_limit_using_ip(limiter, ip)
    .await
}

/// Runs a login (the key checks, up to the client being either let
/// in or refused), a refusal counting against the client's budget.
/// Not run while the budget is used up. What follows a login which
/// went through (eg. a Server fix which fails) doesn't count.
///
/// Every refusal is a `401`: the limiter doesn't count server errors
/// (mogh_rate_limit 3), which the login's own errors would be.
async fn limited_login<T>(
  limiter: &RateLimiter,
  ip: &IpAddr,
  login: impl Future<Output = anyhow::Result<T>>,
) -> mogh_error::Result<T> {
  async { login.await.status_code(StatusCode::UNAUTHORIZED) }
    .with_strict_failure_rate_limit_using_ip(limiter, ip)
    .await
}

/// Whether the peer of a request may set the host the Periphery login
/// binds (`X-Forwarded-Host`, and the scheme `X-Forwarded-Proto`): one
/// of Core's `trusted_proxies`, the rule [RequestIp] applies to
/// `X-Forwarded-For`. Any other peer could name its own host, and
/// relay the handshake of a Periphery which connected to it on to
/// Core.
pub struct ForwardedHostTrusted(pub bool);

impl<S: Send + Sync> FromRequestParts<S> for ForwardedHostTrusted {
  type Rejection = std::convert::Infallible;

  async fn from_request_parts(
    parts: &mut Parts,
    _: &S,
  ) -> Result<Self, Self::Rejection> {
    let peer = parts
      .extensions
      .get::<ConnectInfo<SocketAddr>>()
      .map(|info| info.0.ip());
    Ok(ForwardedHostTrusted(peer_trusted(
      peer,
      TrustedProxies::from_extensions(&parts.extensions),
    )))
  }
}

/// Whether `trusted_proxies` trust the socket `peer` (None: unknown,
/// never trusted, unless every peer is).
fn peer_trusted(
  peer: Option<IpAddr>,
  trusted_proxies: &TrustedProxies,
) -> bool {
  match (trusted_proxies, peer) {
    (TrustedProxies::All, _) => true,
    (_, None) => false,
    (trusted, Some(peer)) => trusted.trusts(peer.to_canonical()),
  }
}

/// Logs a Periphery login which failed on the host the handshake
/// binds ([is_binding_failure]) as a warning, naming the host each
/// side bound (the error holds Periphery's) and how to fix it. Other
/// failures are logged as `debug`, as before.
fn log_failed_login(
  ip: &IpAddr,
  server_query: &str,
  identifiers: &HeaderConnectionIdentifiers,
  e: &anyhow::Error,
) {
  if is_binding_failure(e) {
    warn!(
      "Periphery login from {ip} as Server {server_query} failed on the host the handshake binds: {} | {e:#} | If Periphery connects through a reverse proxy, have it pass the Host header through unchanged (eg. nginx 'proxy_set_header Host $host;'), or list the proxy in Core's 'trusted_proxies' (KOMODO_TRUSTED_PROXIES) for its X-Forwarded-Host to be used",
      identifiers.binding_hint()
    );
  } else {
    debug!(
      "Refused Periphery login from {ip} as Server {server_query} | {e:#}"
    );
  }
}

/// Logs an onboarding login of a Periphery before v2.4 as a warning.
/// That version knows no session ([SessionWebsocket::legacy]), so
/// the public key it sends after the login, which Core stores for
/// the Server, crosses as it is: whoever sits between the two can
/// put its own in its place, as in every version before v2.4. The
/// connection of such a Periphery is logged the same way
/// ([super::PeripheryConnection::handle_socket]).
fn warn_onboarding_without_session<W: Websocket>(
  socket: &SessionWebsocket<W>,
  ip: &IpAddr,
  server_query: &str,
) {
  if socket.legacy() {
    warn!(
      "The Periphery at {ip} onboarding as Server {server_query} runs a version before v2.4, which doesn't encrypt the connection with the keys of the login: the public key it sends for the Server is protected by TLS alone. Update Periphery to v2.4 or newer."
    );
  }
}

pub async fn handler(
  Query(PeripheryConnectionQuery {
    server: server_query,
  }): Query<PeripheryConnectionQuery>,
  RequestIp(ip): RequestIp,
  ForwardedHostTrusted(forwarded_trusted): ForwardedHostTrusted,
  mut headers: HeaderMap,
  ws: WebSocketUpgrade,
) -> mogh_error::Result<Response> {
  check_login_budget(login_limiter(), &ip).await.inspect_err(
    |e| debug!("Refused Periphery login from {ip} | {:#}", e.error),
  )?;

  let identifiers = HeaderConnectionIdentifiers::extract(
    &mut headers,
    core_config().ssl_enabled,
    forwarded_trusted,
  )
  .status_code(StatusCode::UNAUTHORIZED)?;
  let ws = limit_message_size(ws);

  if server_query.is_empty() {
    return Err(
      anyhow!("Must provide non-empty server specifier")
        .status_code(StatusCode::UNAUTHORIZED),
    );
  }

  // Handle connection vs. onboarding flow.
  match Server::coll()
    .find_one(id_or_name_filter(&server_query))
    .await
    .context("Failed to query database for Server")?
  {
    Some(server) => {
      let connections = periphery_connections();

      // Ensure connected server can't get bumped off the connection.
      if let Some(existing_connection) = connections.get(&server.id).await
        && existing_connection.connected()
      {
        return Err(
          anyhow!("A Server '{server_query}' is already connected")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }

      if server.config.enabled && server.config.address.is_empty() {
        existing_server_handler(
          server_query,
          server,
          identifiers,
          ip,
          ws,
        )
        .await
      } else {
        fix_existing_server_handler(
          server_query,
          server,
          identifiers,
          ip,
          ws,
        )
        .await
      }
    }
    None if ObjectId::from_str(&server_query).is_err() => {
      onboard_new_server_handler(server_query, identifiers, ip, ws)
        .await
    }
    None => Err(
      anyhow!("Must provide name based Server specifier for onboarding flow, name cannot be valid ObjectId (hex)")
        .status_code(StatusCode::UNAUTHORIZED),
    ),
  }
}

async fn existing_server_handler(
  server_query: String,
  server: Server,
  identifiers: HeaderConnectionIdentifiers,
  ip: IpAddr,
  ws: WebSocketUpgrade,
) -> mogh_error::Result<Response> {
  let (connection, mut receiver) = periphery_connections()
    .insert(
      server.id.clone(),
      PeripheryConnectionArgs::from_server(&server),
    )
    .await;

  Ok(ws.on_upgrade(move |socket| async move {
    let query =
      format!("server={}", urlencoding::encode(&server_query));
    let mut socket = SessionWebsocket::new(AxumWebsocket(socket));

    if let Err(e) = socket
      .send_message(LoginMessage::OnboardingFlow(false))
      .await
      .context("Failed to send Login OnboardingFlow false message")
    {
      connection.set_error(e).await;
      return;
    };

    debug!(
      host = identifiers.host(),
      query,
      sec_websocket_accept = identifiers.accept,
      resource_id = &server.id,
      "[PERIPHERY AUTH] Zero trust identifiers"
    );

    let span = info_span!(
      "PeripheryLogin",
      server_id = server.id,
      direction = "PeripheryToCore"
    );
    // The key login, then (refused) the privileged onboarding key
    // login: refused by both, it counts as one refused login.
    let login = limited_login(login_limiter(), &ip, async {
      let login = async {
        connection
          .handle_login::<_, ServerLoginFlow>(
            &mut socket,
            identifiers.build(query.as_bytes()),
            false,
          )
          .await
      }
      .instrument(span)
      .await;
      let Err(login_error) = login else {
        return Ok(None);
      };
      // The onboarding key login which follows binds the same host.
      if is_binding_failure(&login_error) {
        log_failed_login(&ip, &server_query, &identifiers, &login_error);
      }
      // The refused login left the socket open and ready (it took
      // Periphery's answer to the refusal off it), so Periphery can
      // log in again on it with its onboarding key. From v2.4 on
      // that login runs inside the session of the refused one.
      match ServerLoginFlow::login(LoginFlowArgs {
        socket: &mut socket,
        identifiers: identifiers.build(query.as_bytes()),
        private_key: core_keys().load().private.as_str(),
        public_key_validator: OnboardingKeyValidator {
          privileged_required: true,
        },
        should_close: true,
      })
      .await
      {
        Ok(onboarding_key) => Ok(Some((login_error, onboarding_key))),
        Err(e) => {
          debug!("Server {server_query} has invalid public key and failed to onboard | {e:#}");
          connection.set_error(login_error).await;
          Err(e)
        }
      }
    })
    .await;

    let onboarding = match login {
      // Logged in with the Server's key: a refusal of a fix of it
      // later on is something new, logged again.
      Ok(None) => {
        refused_fixes().forget(&server.id);
        None
      }
      // Logged in with a privileged onboarding key.
      Ok(Some(onboarding)) => Some(onboarding),
      Err(e) => {
        debug!(
          "Refused Periphery login from {ip} as Server {server_query} | {:#}",
          e.error
        );
        return;
      }
    };

    if let Some((login_error, onboarding_key)) = onboarding {
      warn_onboarding_without_session(&socket, &ip, &server_query);

      // Post onboarding login 1: Receive public key
      let Some(public_key) =
        recv_server_public_key(&mut socket, &server_query).await
      else {
        connection.set_error(login_error).await;
        return;
      };

      let fixed =
        fix_server(&DatabaseFix, server, public_key, &onboarding_key)
          .await;
      answer_fix(&mut socket, &server_query, fixed).await;

      return;
    }

    // Waits until after connection is handled then
    // force refreshes the server cache.
    tokio::spawn(async move {
      tokio::time::sleep(Duration::from_millis(100)).await;
      refresh_server_cache(&server, true).await;
    });

    connection.handle_socket(socket, &mut receiver).await
  }))
}

async fn fix_existing_server_handler(
  server_query: String,
  server: Server,
  identifiers: HeaderConnectionIdentifiers,
  ip: IpAddr,
  ws: WebSocketUpgrade,
) -> mogh_error::Result<Response> {
  Ok(ws.on_upgrade(move |socket| async move {
    let query =
      format!("server={}", urlencoding::encode(&server_query));
    let mut socket = SessionWebsocket::new(AxumWebsocket(socket));

    if let Err(e) = socket
      .send_message(LoginMessage::OnboardingFlow(true))
      .await
      .context("Failed to send Login OnboardingFlow true message")
      .context("Server onboarding error")
    {
      warn!("{e:#}");
      return;
    };

    let login = limited_login(
      login_limiter(),
      &ip,
      ServerLoginFlow::login(LoginFlowArgs {
        socket: &mut socket,
        identifiers: identifiers.build(query.as_bytes()),
        private_key: core_keys().load().private.as_str(),
        public_key_validator: OnboardingKeyValidator {
          privileged_required: true,
        },
        should_close: true,
      }),
    )
    .await;
    let onboarding_key = match login {
      Ok(onboarding_key) => onboarding_key,
      Err(e) => {
        log_failed_login(&ip, &server_query, &identifiers, &e.error);
        return;
      }
    };
    warn_onboarding_without_session(&socket, &ip, &server_query);

    // Post onboarding login 1: Receive public key
    let Some(public_key) =
      recv_server_public_key(&mut socket, &server_query).await
    else {
      return;
    };

    let fixed =
      fix_server(&DatabaseFix, server, public_key, &onboarding_key)
        .await;
    if !answer_fix(&mut socket, &server_query, fixed).await {
      return;
    }

    // Server fixed, close and trigger reconnect.
    // The next time the server connects it should work.
    let _ = socket.close().await;
  }))
}

/// Post onboarding login 1: receives the public key the Periphery
/// logs in with as the Server from now on ([server_public_key]). A
/// failure is logged, and what is no public key is told to the
/// Periphery too: `None` then.
async fn recv_server_public_key<W: Websocket>(
  socket: &mut SessionWebsocket<W>,
  server_query: &str,
) -> Option<String> {
  let public_key = match socket.recv_login_public_key().await {
    Ok(public_key) => public_key,
    Err(e) => {
      warn!(
        "Server {server_query} failed to onboard | failed to receive Server public key | {e:#}"
      );
      return None;
    }
  };
  match server_public_key(public_key.as_str()) {
    Ok(public_key) => Some(public_key),
    Err(e) => {
      warn!("Server {server_query} failed to onboard | {e:#}");
      if let Err(e) = socket.send_login_error(&e).await {
        warn!(
          "Server {server_query} onboarding notice | Failed to send onboarding error to Periphery | {e:#}"
        )
      }
      None
    }
  }
}

/// The public key a Periphery sent after its onboarding login, in
/// the form a Server keeps it ([PeripheryKey]): its X25519 key, with
/// the fingerprint of its post-quantum key behind it when it named
/// one (a Periphery from v2.4 on whose key carries one). It is the
/// Periphery's word, as the key itself: whoever holds the onboarding
/// key decides which Periphery the Server is. What is no public key
/// is refused, never stored: it could match no login.
fn server_public_key(public_key: &str) -> anyhow::Result<String> {
  HybridPublicKey::parse(PkiKind::Mutual, public_key)
    .map(|key| key.to_string())
    .context(
      "Periphery sent a Server public key which is no X25519 public key",
    )
}

/// Answers Periphery's onboarding login with the outcome of
/// [fix_server]: `Success`, or the error, which Periphery logs as a
/// failed onboarding (and tries again). A failed fix must never
/// reach it as `Success`. Whether the fix succeeded. A refused fix
/// ([FixFailed::Refused]) was logged by [fix_server] (once, not at
/// every retry).
async fn answer_fix<W: Websocket>(
  socket: &mut SessionWebsocket<W>,
  server_query: &str,
  fixed: Result<(), FixFailed>,
) -> bool {
  let e = match fixed {
    Ok(()) => {
      if let Err(e) = socket.send_message(LoginMessage::Success).await
      {
        warn!(
          "Server {server_query} onboarding notice | Failed to send onboarding successful | {e:#}"
        )
      }
      return true;
    }
    Err(FixFailed::Refused(e)) => e,
    Err(FixFailed::Other(e)) => {
      warn!(
        "Server {server_query} failed to onboard | Failed to fix Server config on database | {e:#}"
      );
      e
    }
  };
  if let Err(e) = socket.send_login_error(&e).await {
    warn!(
      "Server {server_query} onboarding notice | Failed to send onboarding error to Periphery | {e:#}"
    )
  }
  false
}

/// Why [fix_server] didn't fix the Server.
#[derive(Debug)]
enum FixFailed {
  /// Refused, nothing written and no Update recorded: another Server
  /// has the key the Periphery logged in with (a Periphery is the
  /// identity of one Server, `409`, D-K7), the Server is disabled
  /// with nothing to fix (D-K11), or the onboarding key has no
  /// post-quantum key while the Server has one pinned. Periphery
  /// tries the fix again every few seconds, so [fix_server] logs it
  /// once per Server and reason ([RefusedFixes]), not at each try.
  Refused(anyhow::Error),
  /// Anything else, recorded on the fix's Update as before.
  Other(anyhow::Error),
}

/// What the fix flow changes on an existing Server which a Periphery
/// logged in to with a privileged onboarding key: its public key, when
/// another, and an address it has (cleared: the Periphery connects to
/// Core from now on; kept as the external address when that is
/// empty, for the container links). Never `enabled`: a Server an admin
/// disabled stays disabled.
///
/// The public key in its string form ([PeripheryKey]), and another
/// one also when only the post-quantum key differs from the one
/// pinned with the Server's key: the Periphery named another one, or
/// none (one before v2.4, or one whose private key lost it), which a
/// login refused for it is fixed by.
#[derive(Debug, Default)]
struct ServerFix {
  public_key: Option<String>,
  config: PartialServerConfig,
}

/// The Periphery public key of `server`, with the post-quantum key
/// pinned with it.
fn pinned_key(server: &Server) -> PeripheryKey<'_> {
  PeripheryKey {
    public_key: &server.info.public_key,
    post_quantum: &server.info.public_key_post_quantum,
  }
}

impl ServerFix {
  fn of(server: &Server, public_key: &str) -> ServerFix {
    let address = &server.config.address;
    let key = PeripheryKey::split(public_key);
    ServerFix {
      public_key: (pinned_key(server) != key).then(|| key.shown()),
      config: PartialServerConfig {
        address: (!address.is_empty()).then(String::new),
        external_address: (server.config.external_address.is_empty()
          && !address.is_empty())
        .then(|| address.clone()),
        ..Default::default()
      },
    }
  }

  fn is_none(&self) -> bool {
    self.public_key.is_none() && self.config.is_none()
  }

  /// The Update log of the fix of `server`: what it changes.
  fn log(&self, server: &Server) -> String {
    let mut log = String::from(
      "Periphery logged in as this Server with a privileged onboarding key. Changed:",
    );
    if let Some(public_key) = &self.public_key {
      let previous = if server.info.public_key.is_empty() {
        String::from("none")
      } else {
        pinned_key(server).shown()
      };
      log.push_str(&format!(
        "\n- Periphery public key: {previous} -> {}",
        bold(public_key)
      ));
    }
    if self.config.address.is_some() {
      log.push_str(&format!(
        "\n- Address {} cleared: Periphery connects to Core",
        bold(&server.config.address)
      ));
    }
    if let Some(external_address) = &self.config.external_address {
      log.push_str(&format!(
        "\n- External address set to {}",
        bold(external_address)
      ));
    }
    if !server.config.enabled {
      log.push_str(
        "\nThe Server stays disabled: enable it for Periphery to connect.",
      );
    }
    log
  }
}

/// Fixes the existing `server` a Periphery logged in to with a
/// privileged onboarding key ([ServerFix]), recording what changed on
/// an Update (operator System) in `store`. Nothing to fix on a
/// disabled Server is an error which says so: Periphery logs it,
/// rather than a success followed by a login which never gets in.
///
/// An `onboarding_key` without a post-quantum key (a private key of
/// 32 characters, or one made by a Core before v2.4) changes no key
/// of a Server which has a post-quantum key pinned, with its key or
/// with the next one of its rotation: the X25519 key alone is all it
/// takes to log in with such an onboarding key, which is what the
/// Server's pin is there not to rely on.
///
/// That, a disabled Server with nothing to fix and a key another
/// Server has are refused before anything is written or recorded
/// ([FixFailed::Refused]), and logged once per Server and reason
/// ([refused_fixes]): Periphery tries the fix again every few
/// seconds, and an Update (or a warning) at each try would fill the
/// Updates and the log for as long as it does.
async fn fix_server(
  store: &impl FixStore,
  server: Server,
  public_key: String,
  onboarding_key: &OnboardingKey,
) -> Result<(), FixFailed> {
  let fix = ServerFix::of(&server, &public_key);
  if fix.is_none() {
    if !server.config.enabled {
      let e = anyhow!(
        "Server '{}' is disabled in Komodo: an admin enables it for this Periphery to connect",
        server.name
      );
      log_refused_fix(&server, "disabled", &e);
      return Err(FixFailed::Refused(e));
    }
    refused_fixes().forget(&server.id);
    return Ok(());
  }

  let mut update =
    make_update(&server, Operation::UpdateServer, system_user());
  update.push_simple_log("Fix Server", fix.log(&server));
  let ServerFix {
    public_key: new_key,
    config,
  } = fix;

  let key_written = match new_key {
    Some(new_key) => {
      // The check and the write under one lock, as
      // UpdateServerPublicKey: a key another Server has is refused.
      // The key the Server has already (with another post-quantum
      // key) is no change of it, also when another Server shares it.
      let _pin = key_pin_lock().lock().await;
      let key = PeripheryKey::split(&new_key).public_key;
      // What the Server pins now, not when the Periphery connected:
      // its own Periphery may have logged in since.
      let pinned = if onboarding_key.post_quantum.is_empty() {
        store.stored_keys(&server.id).await.map(|stored| {
          stored.as_ref().is_some_and(pins_post_quantum)
        })
      } else {
        Ok(false)
      };
      let holder = match pinned {
        Ok(true) => {
          log_refused_fix(
            &server,
            "onboarding key without post-quantum key",
            format_args!(
              "Its Periphery logged in with the privileged onboarding key {}, which has no post-quantum key, and the public key {new_key}. The Server has a post-quantum key pinned, which only an onboarding key with one replaces. Create a privileged onboarding key which Komodo generates (v2.4 or later: it comes with a post-quantum key), or set the Periphery's public key on the Server's page, after comparing it with the one the Periphery logs at startup",
              onboarding_key.public_key
            ),
          );
          return Err(FixFailed::Refused(
            onboarding_key_without_post_quantum(&server),
          ));
        }
        Ok(false) if key == server.info.public_key => Ok(None),
        Ok(false) => store.key_holder(key, &server.id).await,
        Err(e) => Err(e),
      };
      match holder {
        Ok(Some(_)) => {
          log_refused_fix(
            &server,
            &format!("key taken: {key}"),
            format_args!(
              "Its Periphery logged in with a privileged onboarding key and the public key {key}, which another Server has already: a Periphery is the identity of one Server, so it isn't given this one. Give that Periphery a key of its own (move its key file away and restart it), or remove the onboarding key from its config"
            ),
          );
          // Named for no one: the error goes to the Periphery.
          return Err(FixFailed::Refused(key_taken(key, None)));
        }
        Ok(None) => store.write_key(&server.id, &new_key).await,
        Err(e) => Err(e),
      }
    }
    None => Ok(()),
  };
  refused_fixes().forget(&server.id);

  let applied = match key_written {
    Ok(()) if !config.is_none() => {
      store.update_config(&server.id, config).await
    }
    written => written,
  };
  if let Err(e) = &applied {
    update.push_error_log("Fix Server", format_serror(&e.into()));
  }
  update.finalize();
  if let Err(e) = store.record(update).await {
    warn!(
      "Failed to record the fix of Server {} on an Update | {e:#}",
      server.name
    );
  }
  applied.map_err(FixFailed::Other)
}

/// What a Periphery is told whose onboarding key has no post-quantum
/// key, when the fix would change a key of `server`, which has one
/// pinned ([fix_server]).
fn onboarding_key_without_post_quantum(
  server: &Server,
) -> anyhow::Error {
  anyhow!(
    "This onboarding key has no post-quantum key, and Server '{}' has one pinned, which only an onboarding key with one replaces: create a privileged onboarding key which Komodo generates (v2.4 or later: it comes with a post-quantum key), or set this Periphery's public key on the Server's page in Komodo",
    server.name
  )
}

/// Logs the refusal of the fix of `server` (`message`), unless it was
/// logged for this Server and `reason` within
/// [REFUSED_FIX_LOG_INTERVAL].
fn log_refused_fix(
  server: &Server,
  reason: &str,
  message: impl std::fmt::Display,
) {
  if refused_fixes().should_log(&server.id, reason, Instant::now()) {
    warn!(
      "Server {} failed to onboard | {message:#} | Periphery tries again every few seconds: logged again in an hour if it still does",
      server.name
    );
  }
}

/// How often a fix refused for the same Server and reason is logged
/// again while Periphery keeps retrying it.
const REFUSED_FIX_LOG_INTERVAL: Duration =
  Duration::from_secs(60 * 60);

/// The refused fixes ([FixFailed::Refused]), by Server id: the reason
/// (eg. the key taken), and when the refusal was last logged.
#[derive(Default)]
struct RefusedFixes(
  std::sync::Mutex<HashMap<String, (String, Instant)>>,
);

impl RefusedFixes {
  /// Whether the refusal of the fix of the Server `server_id` for
  /// `reason` is logged at `now`: the first time, for another reason
  /// than the last one, or [REFUSED_FIX_LOG_INTERVAL] after it was
  /// last logged.
  fn should_log(
    &self,
    server_id: &str,
    reason: &str,
    now: Instant,
  ) -> bool {
    let mut refused =
      self.0.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((last, logged)) = refused.get(server_id)
      && last == reason
      && now.duration_since(*logged) < REFUSED_FIX_LOG_INTERVAL
    {
      return false;
    }
    refused.insert(server_id.to_string(), (reason.to_string(), now));
    true
  }

  /// The Server `server_id` was fixed (or needed nothing), or its
  /// Periphery logged in: a later refusal is logged again.
  fn forget(&self, server_id: &str) {
    self
      .0
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .remove(server_id);
  }
}

fn refused_fixes() -> &'static RefusedFixes {
  static REFUSED: OnceLock<RefusedFixes> = OnceLock::new();
  REFUSED.get_or_init(Default::default)
}

/// What [fix_server] reads and writes: the database ([DatabaseFix]),
/// or a test's.
trait FixStore {
  /// The keys of the Server `server_id` as stored now. None when no
  /// such Server exists.
  fn stored_keys(
    &self,
    server_id: &str,
  ) -> impl Future<Output = anyhow::Result<Option<ServerInfo>>> + Send;
  /// The id of a Server other than `except` which has `public_key`
  /// ([crate::resource::server_with_key]).
  fn key_holder(
    &self,
    public_key: &str,
    except: &str,
  ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;
  /// Gives the Server `server_id` the Periphery `public_key` (its
  /// string form, [PeripheryKey]: with the post-quantum key pinned
  /// with it, or none).
  fn write_key(
    &self,
    server_id: &str,
    public_key: &str,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Applies the `config` changes of the fix (UpdateServer as System).
  fn update_config(
    &self,
    server_id: &str,
    config: PartialServerConfig,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
  /// Stores the fix's Update.
  fn record(
    &self,
    update: Update,
  ) -> impl Future<Output = anyhow::Result<()>> + Send;
}

/// [FixStore] over Core's database.
struct DatabaseFix;

impl FixStore for DatabaseFix {
  async fn stored_keys(
    &self,
    server_id: &str,
  ) -> anyhow::Result<Option<ServerInfo>> {
    ServerKeys.stored(server_id).await
  }

  async fn key_holder(
    &self,
    public_key: &str,
    except: &str,
  ) -> anyhow::Result<Option<String>> {
    Ok(
      server_with_key(public_key, Some(except))
        .await?
        .map(|holder| holder.id),
    )
  }

  async fn write_key(
    &self,
    server_id: &str,
    public_key: &str,
  ) -> anyhow::Result<()> {
    update_server_public_key(server_id, public_key).await
  }

  async fn update_config(
    &self,
    server_id: &str,
    config: PartialServerConfig,
  ) -> anyhow::Result<()> {
    UpdateServer {
      id: server_id.to_string(),
      config,
    }
    .resolve(&WriteArgs {
      user: system_user().to_owned(),
      authenticated_at: None,
    })
    .await
    .map_err(|e| {
      e.error
        .context("Server onboarding flow failed at updating Server.")
    })?;
    Ok(())
  }

  async fn record(&self, update: Update) -> anyhow::Result<()> {
    add_update(update).await?;
    Ok(())
  }
}

async fn onboard_new_server_handler(
  server_query: String,
  identifiers: HeaderConnectionIdentifiers,
  ip: IpAddr,
  ws: WebSocketUpgrade,
) -> mogh_error::Result<Response> {
  Ok(ws.on_upgrade(move |socket| async move {
    let query =
      format!("server={}", urlencoding::encode(&server_query));
    let mut socket = SessionWebsocket::new(AxumWebsocket(socket));

    if let Err(e) = socket
      .send_message(LoginMessage::OnboardingFlow(true))
      .await
      .context("Failed to send Login OnboardingFlow true message")
      .context("Server onboarding error")
    {
      warn!("{e:#}");
      return;
    };

    let login = limited_login(
      login_limiter(),
      &ip,
      ServerLoginFlow::login(LoginFlowArgs {
        socket: &mut socket,
        identifiers: identifiers.build(query.as_bytes()),
        private_key: core_keys().load().private.as_str(),
        public_key_validator: OnboardingKeyValidator {
          privileged_required: false,
        },
        should_close: true,
      }),
    )
    .await;
    let onboarding_key = match login {
      Ok(onboarding_key) => onboarding_key,
      Err(e) => {
        log_failed_login(&ip, &server_query, &identifiers, &e.error);
        return;
      }
    };
    warn_onboarding_without_session(&socket, &ip, &server_query);

    // Post onboarding login 1: Receive public key
    let Some(public_key) =
      recv_server_public_key(&mut socket, &server_query).await
    else {
      return;
    };

    let server_id =
      match create_server_maybe_builder(
        server_query,
        public_key,
        onboarding_key.copy_server,
        onboarding_key.tags,
        onboarding_key.create_builder,
      )
      .await
      {
        Ok(server_id) => server_id,
        Err(e) => {
          warn!("{e:#}");
          if let Err(e) = socket.send_login_error(&e).await.context(
            "Failed to send Server creation failed to client",
          ) {
            // Log additional error
            warn!("{e:#}");
          }
          return;
        }
      };

    if let Err(e) = socket
      .send_message(LoginMessage::Success)
      .await
      .context("Failed to send Login Onboarding Successful message")
    {
      // Log additional error
      warn!("{e:#}");
    }

    // Server created, close and trigger reconnect
    // and handling using existing server handler.
    let _ = socket.close().await;

    // Add the server to onboarding key "Onboarded"
    let res = db_client()
      .onboarding_keys
      .update_one(
        doc! { "public_key": &onboarding_key.public_key },
        doc! { "$push": { "onboarded": server_id } },
      )
      .await;
    if let Err(e) = res {
      warn!("Failed to update onboarding key 'onboarded' | {e:?}");
    }
  }))
}

async fn create_server_maybe_builder(
  server_query: String,
  public_key: String,
  copy_server: String,
  tags: Vec<String>,
  create_builder: bool,
) -> anyhow::Result<String> {
  let config = if copy_server.is_empty() {
    PartialServerConfig {
      enabled: Some(true),
      ..Default::default()
    }
  } else {
    let config = match db_client()
      .servers
      .find_one(id_or_name_filter(&copy_server))
      .await
    {
      Ok(Some(mut server)) => {
        // Copied decrypted, create encrypts them for the new Server.
        // One which fails to decrypt is redacted, so not copied.
        resource::secrets::open_or_redact_config::<Server>(
          &server.id,
          &mut server.config,
          true,
        );
        server.config
      }
      Ok(None) => {
        warn!(
          "Server onboarding: Failed to find Server {}",
          copy_server
        );
        Default::default()
      }
      Err(e) => {
        warn!(
          "Failed to query database for onboarding key 'copy_server' | {e:?}"
        );
        Default::default()
      }
    };
    PartialServerConfig {
      enabled: Some(true),
      address: None,
      ..config.into()
    }
  };

  let args = WriteArgs {
    user: system_user().to_owned(),
    authenticated_at: None,
  };

  let server = CreateServer {
    name: server_query.clone(),
    config,
    public_key: Some(public_key),
  }
  .resolve(&args)
  .await
  .map_err(|e| e.error)
  .context("Server onboarding flow failed at Server creation")?;

  // Don't need to fail, only warn on this
  if let Err(e) = (UpdateResourceMeta {
    target: (&server).into(),
    tags: Some(tags),
    description: None,
    template: None,
  })
  .resolve(&args)
  .await
  .map_err(|e| e.error)
  .context("Server onboarding flow failed at Server creation")
  {
    warn!("{e:#}");
  };

  if create_builder {
    // Don't need to fail, only warn on this
    if let Err(e) = (CreateBuilder {
      name: server_query,
      config: PartialBuilderConfig::Server(
        PartialServerBuilderConfig {
          server_ids: Some(vec![server.id.clone()]),
        },
      ),
    })
    .resolve(&args)
    .await
    .map_err(|e| e.error)
    .context("Server onboarding flow failed at Builder creation")
    {
      warn!("{e:#}");
    };
  }

  Ok(server.id)
}

struct OnboardingKeyValidator {
  privileged_required: bool,
}

impl PublicKeyValidator for OnboardingKeyValidator {
  type ValidationResult = OnboardingKey;

  /// Never called: Core is the server of every onboarding login.
  async fn validate_classical(
    &self,
    _: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> anyhow::Result<Self::ValidationResult> {
    let onboarding_key = db_client()
      .onboarding_keys
      .find_one(doc! { "public_key": public_key.public_key.as_str() })
      .await
      .context("Failed to query database for Server onboarding keys")?
      .context("Matching Server onboarding key not found")?;
    check_onboarding_key(
      onboarding_key,
      &public_key,
      self.privileged_required,
      komodo_timestamp(),
    )
  }
}

/// Whether the Periphery which proved to hold `proved` may onboard
/// with `onboarding_key` (the one with that public key) at `now`:
/// the key is enabled and not expired, privileged where the login
/// fixes an existing Server, and the Periphery proved the
/// post-quantum key the onboarding key was created with, if any.
///
/// That one is known from the start (it comes with the private key
/// the admin copies to the Periphery), so there is nothing to pin at
/// the first use: a key created with one requires it, and a key
/// without one (a private key of 32 characters, or made by a Core
/// before v2.4) is its public key alone, as before. Such a key
/// replaces no post-quantum key pinned on a Server ([fix_server]).
fn check_onboarding_key(
  onboarding_key: OnboardingKey,
  proved: &HybridPublicKey,
  privileged_required: bool,
  now: i64,
) -> anyhow::Result<OnboardingKey> {
  // Check enabled and not expired.
  if !onboarding_key.enabled
    || (onboarding_key.expires != 0 && onboarding_key.expires <= now)
  {
    return Err(anyhow!("Onboarding key is invalid"));
  }
  if privileged_required && !onboarding_key.privileged {
    return Err(anyhow!(
      "Onboarding key not able to fix existing servers"
    ));
  }
  let pinned = match onboarding_key.post_quantum.as_str() {
    "" => None,
    // One which doesn't read as a fingerprint (the database edited
    // by hand) is one nothing proves: it stays required.
    fingerprint => Some(
      PqFingerprint::parse(fingerprint)
        .unwrap_or_else(|_| super::unprovable_fingerprint()),
    ),
  };
  let pin = HybridPublicKey {
    public_key: SpkiPublicKey::from(
      onboarding_key.public_key.clone(),
    ),
    post_quantum: pinned,
  };
  match pin.check(proved) {
    PinVerdict::Match | PinVerdict::MatchUnpinned => {
      Ok(onboarding_key)
    }
    PinVerdict::PostQuantumRequired => {
      Err(match &proved.post_quantum {
        None => anyhow!(
          "This onboarding key comes with a post-quantum key, which the Periphery didn't prove to hold: it takes Periphery v2.4 or later, with the onboarding key as Komodo showed it. For an older Periphery, create an onboarding key from a private key of your own (32 characters)"
        ),
        Some(_) => anyhow!(
          "The Periphery proved another post-quantum key than the one this onboarding key was created with: give it the onboarding key as Komodo showed it"
        ),
      })
    }
    // Not reached: the key was looked up by the one proved.
    PinVerdict::OtherKey => {
      Err(anyhow!("Matching Server onboarding key not found"))
    }
  }
}

#[cfg(test)]
mod tests {
  use bytes::Bytes;
  use encoding::{CastBytes as _, Decode as _};
  use periphery_client::transport::{
    EncodedTransportMessage, TransportMessage,
  };
  use tokio_util::sync::CancellationToken;
  use transport::{
    timeout::MaybeWithTimeout,
    websocket::{
      WebsocketMessage, WebsocketReceiver, WebsocketSender,
    },
  };

  use super::*;

  /// A socket recording what is sent on it (as it is: no login
  /// ran on it, so it has no session).
  #[derive(Default)]
  struct Recorder {
    sent: Vec<Bytes>,
  }

  struct Unused;

  impl WebsocketSender for Unused {
    async fn ping(&mut self) -> anyhow::Result<()> {
      unreachable!()
    }
    async fn send(&mut self, _: Bytes) -> anyhow::Result<()> {
      unreachable!()
    }
    async fn close(&mut self) -> anyhow::Result<()> {
      unreachable!()
    }
  }

  impl WebsocketReceiver for Unused {
    type CloseFrame = ();
    fn set_cancel(&mut self, _: CancellationToken) {}
    async fn recv(&mut self) -> anyhow::Result<WebsocketMessage> {
      unreachable!()
    }
  }

  impl Websocket for Recorder {
    fn split(self) -> (impl WebsocketSender, impl WebsocketReceiver) {
      (Unused, Unused)
    }

    async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
      self.sent.push(bytes);
      Ok(())
    }

    async fn close(&mut self) -> anyhow::Result<()> {
      Ok(())
    }

    fn recv_inner(
      &mut self,
    ) -> MaybeWithTimeout<
      impl Future<Output = anyhow::Result<WebsocketMessage>> + Send,
    > {
      MaybeWithTimeout::new(std::future::pending())
    }
  }

  /// The login message sent, as Periphery reads it.
  fn login_answer(sent: &[Bytes]) -> anyhow::Result<LoginMessage> {
    let [message] = sent else {
      panic!("expected one message, got {}", sent.len());
    };
    let TransportMessage::Login(message) =
      EncodedTransportMessage::from_vec(message.to_vec())
        .decode()
        .unwrap()
    else {
      panic!("expected a login message");
    };
    message.decode()
  }

  /// K4-8: the budget stays far above honest traffic (a Periphery
  /// refused at every retry while its new key awaits confirmation,
  /// many Peripheries behind one NAT address).
  #[test]
  fn the_login_budget_is_far_above_honest_retries() {
    assert_eq!(MAX_LOGIN_FAILURES, 300);
    assert_eq!(LOGIN_FAILURE_WINDOW, Duration::from_secs(60));
  }

  /// K4-8: only refused logins count. The checks before the upgrade
  /// and the logins which go through never do; once refused logins
  /// use up the budget, the client is refused (`429`) before the
  /// upgrade and no login of it runs, while other clients go on.
  #[tokio::test]
  async fn only_refused_logins_count_against_the_budget() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let limiter = RateLimiter::new(false, 3, LOGIN_FAILURE_WINDOW);
    let ip: IpAddr = "192.0.2.20".parse().unwrap();
    let other: IpAddr = "192.0.2.21".parse().unwrap();
    for _ in 0..10 {
      check_login_budget(&limiter, &ip).await.unwrap();
      limited_login(&limiter, &ip, async { anyhow::Ok(()) })
        .await
        .unwrap();
    }
    for _ in 0..3 {
      check_login_budget(&limiter, &ip).await.unwrap();
      let e = limited_login(&limiter, &ip, async {
        Err::<(), _>(anyhow!("Periphery public key is invalid"))
      })
      .await
      .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
      assert!(format!("{:#}", e.error).contains("is invalid"));
    }
    let e = check_login_budget(&limiter, &ip).await.unwrap_err();
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    let ran = AtomicBool::new(false);
    let e = limited_login(&limiter, &ip, async {
      ran.store(true, Ordering::SeqCst);
      anyhow::Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(!ran.load(Ordering::SeqCst));
    check_login_budget(&limiter, &other).await.unwrap();
    limited_login(&limiter, &other, async { anyhow::Ok(()) })
      .await
      .unwrap();
  }

  /// D-K13: the host a Periphery login binds is taken from
  /// X-Forwarded-Host only when the socket peer is one of Core's
  /// `trusted_proxies`, as X-Forwarded-For is; from any other peer,
  /// from the Host header. (X-Forwarded-Proto tells only the default
  /// port, from any peer: lib/transport's tests.)
  #[tokio::test]
  async fn only_trusted_proxies_set_the_host_a_login_binds() {
    let bound_host =
      async |peer: &str, trusted_proxies: Option<TrustedProxies>| {
        let mut request = axum::http::Request::builder()
          .uri("/ws/periphery?server=web-1")
          .header("host", "komodo.example.com")
          .header("x-forwarded-host", "relay.example.net")
          .header("x-forwarded-proto", "https")
          .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
          .body(())
          .unwrap();
        request.extensions_mut().insert(ConnectInfo(
          SocketAddr::new(peer.parse().unwrap(), 50_000),
        ));
        if let Some(trusted_proxies) = trusted_proxies {
          request.extensions_mut().insert(trusted_proxies);
        }
        let (mut parts, ()) = request.into_parts();
        let ForwardedHostTrusted(trusted) =
          ForwardedHostTrusted::from_request_parts(&mut parts, &())
            .await
            .unwrap();
        HeaderConnectionIdentifiers::extract(
          &mut parts.headers,
          false,
          trusted,
        )
        .unwrap()
        .host
      };
    let listed =
      || Some(TrustedProxies::from_config(["10.0.0.5"]).unwrap());
    // An untrusted peer: the Host header, the forwarded ones ignored.
    for (peer, policy) in [
      ("203.0.113.7", None),
      ("10.0.0.6", listed()),
      ("10.0.0.5", Some(TrustedProxies::None)),
      ("203.0.113.7", Some(TrustedProxies::private())),
    ] {
      assert_eq!(
        bound_host(peer, policy.clone()).await,
        "komodo.example.com",
        "{peer} {policy:?}"
      );
    }
    // A trusted proxy (the default trusts private peers): the
    // forwarded host, its scheme telling the default port.
    for (peer, policy) in [
      ("10.0.0.5", listed()),
      ("::ffff:10.0.0.5", listed()),
      ("172.18.0.2", None),
      ("203.0.113.7", Some(TrustedProxies::All)),
    ] {
      assert_eq!(
        bound_host(peer, policy.clone()).await,
        "relay.example.net",
        "{peer} {policy:?}"
      );
    }
    // No socket peer known: never trusted (unless every peer is).
    assert!(!peer_trusted(None, &TrustedProxies::private()));
    assert!(peer_trusted(None, &TrustedProxies::All));
  }

  /// D-K11: the fix flow of a privileged onboarding key re-keys the
  /// Server and clears its address, and never enables it: a Server an
  /// admin disabled stays disabled. The Update log says what changed.
  #[test]
  fn a_fix_never_enables_the_server() {
    let mut server = Server {
      name: String::from("web-3"),
      ..Default::default()
    };
    server.config.enabled = false;
    server.config.address = String::from("https://10.0.0.3:8120");
    server.info.public_key = String::from("old-key");

    let fix = ServerFix::of(&server, "new-key");
    assert_eq!(fix.public_key.as_deref(), Some("new-key"));
    assert_eq!(fix.config.address.as_deref(), Some(""));
    assert_eq!(
      fix.config.external_address.as_deref(),
      Some("https://10.0.0.3:8120")
    );
    assert_eq!(fix.config.enabled, None);
    let log = fix.log(&server);
    assert!(log.contains("old-key -> "), "{log}");
    assert!(log.contains("new-key"), "{log}");
    assert!(log.contains("10.0.0.3:8120"), "{log}");
    assert!(log.contains("stays disabled"), "{log}");

    // The same key, an external address of its own: the address only.
    server.config.external_address = String::from("web-3.lan");
    let fix = ServerFix::of(&server, "old-key");
    assert_eq!(fix.public_key, None);
    assert_eq!(fix.config.address.as_deref(), Some(""));
    assert_eq!(fix.config.external_address, None);
    assert_eq!(fix.config.enabled, None);

    // Inbound, the same key: nothing to fix, enabled or not.
    server.config.address = String::new();
    assert!(ServerFix::of(&server, "old-key").is_none());
    server.config.enabled = true;
    assert!(ServerFix::of(&server, "old-key").is_none());
  }

  /// D-K11: a disabled Server with nothing to fix is refused with an
  /// error saying so (Periphery logs it), not answered Success and
  /// left to log in again into the same flow; an enabled one with
  /// nothing to fix goes through. Neither writes anything. The
  /// refusal is logged once per Server ([RefusedFixes]), not at each
  /// retry of Periphery (every few seconds; it was, by answer_fix),
  /// until the Server needed nothing (enabled).
  #[tokio::test]
  async fn nothing_to_fix_on_a_disabled_server_says_so() {
    let mut server = Server {
      id: String::from("web-3-disabled"),
      name: String::from("web-3"),
      ..Default::default()
    };
    server.info.public_key = String::from("key");
    server.config.enabled = false;
    let store = FakeFix::default();
    for _ in 0..2 {
      let Err(FixFailed::Refused(e)) = fix_server(
        &store,
        server.clone(),
        String::from("key"),
        &generated_key(),
      )
      .await
      else {
        panic!("a disabled Server with nothing to fix was fixed");
      };
      assert_eq!(
        e.to_string(),
        "Server 'web-3' is disabled in Komodo: an admin enables it for this Periphery to connect"
      );
    }
    // Logged at the first refusal: not again yet.
    assert!(!refused_fixes().should_log(
      "web-3-disabled",
      "disabled",
      Instant::now()
    ));
    server.config.enabled = true;
    fix_server(&store, server, String::from("key"), &generated_key())
      .await
      .unwrap();
    assert!(store.calls().is_empty(), "{:?}", store.calls());
    assert!(store.recorded().is_empty());
    // Enabled: forgotten, a later refusal is logged again.
    assert!(refused_fixes().should_log(
      "web-3-disabled",
      "disabled",
      Instant::now()
    ));
  }

  /// K4-7: the fix flow answers a failed fix with its error, never
  /// with Success, whichever failure it is.
  #[tokio::test]
  async fn a_failed_fix_is_answered_with_the_error() {
    for failed in [
      FixFailed::Other(anyhow!("Failed to update Server public key")),
      FixFailed::Refused(anyhow!(
        "Failed to update Server public key"
      )),
    ] {
      let mut socket = SessionWebsocket::new(Recorder::default());
      let fixed = answer_fix(&mut socket, "web-1", Err(failed)).await;
      assert!(!fixed);
      let Err(e) = login_answer(&socket.socket().sent) else {
        panic!("a failed fix was answered with a login message");
      };
      assert!(
        format!("{e:#}")
          .contains("Failed to update Server public key"),
        "{e:#}"
      );
    }

    let mut socket = SessionWebsocket::new(Recorder::default());
    assert!(answer_fix(&mut socket, "web-1", Ok(())).await);
    assert!(matches!(
      login_answer(&socket.socket().sent).unwrap(),
      LoginMessage::Success
    ));
  }

  /// A [FixStore] in memory: the Servers which hold a key, the
  /// failures to answer, what was called and the Updates recorded.
  #[derive(Default)]
  struct FakeFix {
    /// The keys of the Server as stored now.
    stored: std::sync::Mutex<Option<ServerInfo>>,
    fail_stored: std::sync::atomic::AtomicBool,
    /// `(key, holder id)`.
    holders: std::sync::Mutex<Vec<(String, String)>>,
    fail_lookup: std::sync::atomic::AtomicBool,
    fail_key_write: std::sync::atomic::AtomicBool,
    fail_config: std::sync::atomic::AtomicBool,
    calls: std::sync::Mutex<Vec<String>>,
    recorded: std::sync::Mutex<Vec<Update>>,
  }

  impl FakeFix {
    fn calls(&self) -> Vec<String> {
      self.calls.lock().unwrap().clone()
    }

    fn recorded(&self) -> Vec<Update> {
      self.recorded.lock().unwrap().clone()
    }

    fn call(&self, call: String) {
      self.calls.lock().unwrap().push(call);
    }

    /// A store in which the Server has the keys `info`.
    fn storing(info: &ServerInfo) -> FakeFix {
      let store = FakeFix::default();
      *store.stored.lock().unwrap() = Some(info.clone());
      store
    }
  }

  impl FixStore for FakeFix {
    async fn stored_keys(
      &self,
      server_id: &str,
    ) -> anyhow::Result<Option<ServerInfo>> {
      self.call(format!("stored_keys {server_id}"));
      if self.fail_stored.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(anyhow!(
          "Failed to query the database for the Server"
        ));
      }
      Ok(self.stored.lock().unwrap().clone())
    }

    async fn key_holder(
      &self,
      public_key: &str,
      except: &str,
    ) -> anyhow::Result<Option<String>> {
      self.call(format!("key_holder {public_key}"));
      if self.fail_lookup.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(anyhow!(
          "Failed to query the database for a Server with the key"
        ));
      }
      Ok(
        self
          .holders
          .lock()
          .unwrap()
          .iter()
          .find(|(key, holder)| key == public_key && holder != except)
          .map(|(_, holder)| holder.clone()),
      )
    }

    async fn write_key(
      &self,
      server_id: &str,
      public_key: &str,
    ) -> anyhow::Result<()> {
      self.call(format!("write_key {server_id} {public_key}"));
      if self
        .fail_key_write
        .load(std::sync::atomic::Ordering::SeqCst)
      {
        return Err(anyhow!(
          "Failed to update Server public key on database"
        ));
      }
      Ok(())
    }

    async fn update_config(
      &self,
      server_id: &str,
      _: PartialServerConfig,
    ) -> anyhow::Result<()> {
      self.call(format!("update_config {server_id}"));
      if self.fail_config.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(anyhow!(
          "Server onboarding flow failed at updating Server."
        ));
      }
      Ok(())
    }

    async fn record(&self, update: Update) -> anyhow::Result<()> {
      self.recorded.lock().unwrap().push(update);
      Ok(())
    }
  }

  /// A privileged onboarding key as Komodo generates it: with a
  /// post-quantum key.
  fn generated_key() -> OnboardingKey {
    OnboardingKey {
      public_key: String::from("onboarding"),
      post_quantum: fp(9),
      enabled: true,
      privileged: true,
      ..Default::default()
    }
  }

  /// A privileged onboarding key without a post-quantum key: from a
  /// private key of 32 characters, or made by a Core before v2.4.
  fn key_without_post_quantum() -> OnboardingKey {
    OnboardingKey {
      post_quantum: String::new(),
      ..generated_key()
    }
  }

  /// An outbound Server whose Periphery logs in with a privileged
  /// onboarding key and `new-key` (the fix re-keys it and clears its
  /// address).
  fn server_to_fix(id: &str) -> Server {
    let mut server = Server {
      id: id.to_string(),
      name: format!("{id}-name"),
      ..Default::default()
    };
    server.config.enabled = true;
    server.config.address = String::from("https://10.0.0.3:8120");
    server.info.public_key = String::from("old-key");
    server
  }

  /// K-C-5: a fix refused by the key rule (another Server has the
  /// Periphery's key) is a `409` to Periphery, and writes nothing: no
  /// key, no config, no Update. Periphery tries it again every few
  /// seconds, and each try recorded a failed "Fix Server" Update.
  #[tokio::test]
  async fn a_fix_refused_by_the_key_rule_records_nothing() {
    let store = FakeFix::default();
    store
      .holders
      .lock()
      .unwrap()
      .push((String::from("new-key"), String::from("web-1")));
    for _ in 0..3 {
      let Err(FixFailed::Refused(e)) = fix_server(
        &store,
        server_to_fix("web-key-taken"),
        String::from("new-key"),
        &generated_key(),
      )
      .await
      else {
        panic!("a taken key was not refused as taken");
      };
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        StatusCode::CONFLICT
      );
    }
    assert!(store.recorded().is_empty(), "{:?}", store.recorded());
    assert_eq!(
      store.calls(),
      vec![String::from("key_holder new-key"); 3]
    );
    // Logged at the first refusal only.
    assert!(!refused_fixes().should_log(
      "web-key-taken",
      "key taken: new-key",
      Instant::now()
    ));
  }

  /// K-C-5: a fix which fails for any other reason is recorded as
  /// before: its "Fix Server" log, with the error, on an Update of
  /// the Server. One which goes through, without the error.
  #[tokio::test]
  async fn a_fix_failing_otherwise_is_recorded_as_before() {
    use std::sync::atomic::Ordering;
    let failing = |set: fn(&FakeFix)| {
      let store = FakeFix::default();
      set(&store);
      store
    };
    for (store, error, calls) in [
      (
        failing(|store| {
          store.fail_lookup.store(true, Ordering::SeqCst)
        }),
        "Failed to query the database for a Server with the key",
        vec!["key_holder new-key"],
      ),
      (
        failing(|store| {
          store.fail_key_write.store(true, Ordering::SeqCst)
        }),
        "Failed to update Server public key on database",
        vec!["key_holder new-key", "write_key web-2 new-key"],
      ),
      (
        failing(|store| {
          store.fail_config.store(true, Ordering::SeqCst)
        }),
        "Server onboarding flow failed at updating Server.",
        vec![
          "key_holder new-key",
          "write_key web-2 new-key",
          "update_config web-2",
        ],
      ),
    ] {
      let Err(FixFailed::Other(e)) = fix_server(
        &store,
        server_to_fix("web-2"),
        String::from("new-key"),
        &generated_key(),
      )
      .await
      else {
        panic!("{error}: not refused as another failure");
      };
      assert!(format!("{e:#}").contains(error), "{e:#}");
      assert_eq!(store.calls(), calls, "{error}");
      let [update] = store.recorded().try_into().unwrap();
      assert_eq!(update.operation, Operation::UpdateServer);
      assert!(!update.success, "{error}");
      let stages = update
        .logs
        .iter()
        .map(|log| log.stage.as_str())
        .collect::<Vec<_>>();
      assert_eq!(stages, ["Fix Server", "Fix Server"], "{error}");
      assert!(update.logs[0].stdout.contains("new-key"), "{error}");
      assert!(update.logs[1].stderr.contains(error), "{error}");
    }

    let store = FakeFix::default();
    fix_server(
      &store,
      server_to_fix("web-2"),
      String::from("new-key"),
      &generated_key(),
    )
    .await
    .unwrap();
    let [update] = store.recorded().try_into().unwrap();
    assert!(update.success);
    assert_eq!(update.logs.len(), 1);
  }

  /// K-C-5: a refused fix is logged once per Server and reason (a key
  /// taken, the Server disabled), and again only an hour later, for
  /// another reason, or once the Server was fixed, needed nothing or
  /// its Periphery logged in.
  #[test]
  fn refused_fixes_are_logged_once_per_server_and_reason() {
    let refused = RefusedFixes::default();
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    assert!(refused.should_log("web-2", "key-a", at(0)));
    assert!(!refused.should_log("web-2", "key-a", at(5)));
    assert!(!refused.should_log("web-2", "key-a", at(3_599)));
    assert!(refused.should_log("web-3", "key-a", at(5)));
    assert!(refused.should_log("web-2", "key-b", at(10)));
    assert!(!refused.should_log("web-2", "key-b", at(15)));
    assert!(refused.should_log("web-2", "key-b", at(3_610)));
    refused.forget("web-2");
    assert!(refused.should_log("web-2", "key-b", at(3_615)));
    // The Server disabled, then its key taken: each logged once.
    assert!(refused.should_log("web-4", "disabled", at(0)));
    assert!(!refused.should_log("web-4", "disabled", at(60)));
    assert!(refused.should_log("web-4", "key taken: k", at(65)));
    assert!(!refused.should_log("web-4", "key taken: k", at(70)));
  }

  /// The fingerprint of a post-quantum key (of no real one: 32
  /// times `byte`).
  fn fp(byte: u8) -> String {
    data_encoding::BASE64.encode(&[byte; 32])
  }

  /// The fix flow of a privileged onboarding key gives the Server
  /// the key the Periphery sent with the post-quantum key it named:
  /// another one than the pinned one is fixed too (also none, for a
  /// Periphery which has none anymore), without the key rule's
  /// lookup when the key itself stays.
  #[tokio::test]
  async fn a_fix_pins_the_post_quantum_key_the_periphery_names() {
    let (old_fp, new_fp) = (fp(1), fp(2));
    // Another key, named with its post-quantum key: both stored,
    // the key rule checked by the key alone.
    let store = FakeFix::default();
    let hybrid = format!("new-key.{new_fp}");
    fix_server(
      &store,
      server_to_fix("web-pq-1"),
      hybrid.clone(),
      &generated_key(),
    )
    .await
    .unwrap();
    assert_eq!(
      store.calls(),
      [
        String::from("key_holder new-key"),
        format!("write_key web-pq-1 {hybrid}"),
        String::from("update_config web-pq-1"),
      ]
    );
    let [update] = store.recorded().try_into().unwrap();
    assert!(update.logs[0].stdout.contains("old-key -> "));
    assert!(update.logs[0].stdout.contains(&hybrid));

    // The key the Server has, its post-quantum key another one (the
    // login was refused for it), a new one, or gone.
    let pinned = |post_quantum: &str| {
      let mut server = server_to_fix("web-pq-2");
      server.config.address = String::new();
      server.info.public_key = String::from("key");
      server.info.public_key_post_quantum = post_quantum.to_string();
      server
    };
    for (stored, sent) in [
      (old_fp.as_str(), format!("key.{new_fp}")),
      ("", format!("key.{new_fp}")),
      (old_fp.as_str(), String::from("key")),
    ] {
      let store = FakeFix::default();
      // Another Server sharing the key (from before the key rule)
      // doesn't stand in the way: the key itself doesn't change.
      store
        .holders
        .lock()
        .unwrap()
        .push((String::from("key"), String::from("web-1")));
      let server = pinned(stored);
      let fix = ServerFix::of(&server, &sent);
      assert_eq!(fix.public_key.as_deref(), Some(sent.as_str()));
      let previous = if stored.is_empty() {
        String::from("key")
      } else {
        format!("key.{stored}")
      };
      let log = fix.log(&server);
      assert!(log.contains(&format!("{previous} -> ")), "{log}");
      fix_server(&store, server, sent.clone(), &generated_key())
        .await
        .unwrap();
      assert_eq!(
        store.calls(),
        [format!("write_key web-pq-2 {sent}")],
        "{stored} -> {sent}"
      );
    }
    // The same pair: nothing to fix.
    for (stored, sent) in [
      (old_fp.as_str(), format!("key.{old_fp}")),
      ("", String::from("key")),
    ] {
      assert!(ServerFix::of(&pinned(stored), &sent).is_none());
    }

    // A key another Server has is refused by the key alone.
    let store = FakeFix::default();
    store
      .holders
      .lock()
      .unwrap()
      .push((String::from("new-key"), String::from("web-1")));
    let Err(FixFailed::Refused(_)) = fix_server(
      &store,
      server_to_fix("web-pq-3"),
      hybrid,
      &generated_key(),
    )
    .await
    else {
      panic!("a taken key was not refused as taken");
    };
    assert_eq!(store.calls(), [String::from("key_holder new-key")]);
    assert!(!refused_fixes().should_log(
      "web-pq-3",
      "key taken: new-key",
      Instant::now()
    ));
  }

  /// An onboarding key without a post-quantum key changes no key of
  /// a Server which has a post-quantum key pinned, with its key or
  /// with the next one of its rotation: the fix is refused, nothing
  /// is written or recorded, and it is logged once. Judged by what
  /// the Server pins when the fix is written. Such a key still fixes
  /// what is no key (the address) and the Servers which have none
  /// pinned, and an onboarding key with a post-quantum key fixes
  /// them all.
  #[tokio::test]
  async fn an_onboarding_key_without_a_post_quantum_key_replaces_no_pinned_one()
   {
    use std::sync::atomic::Ordering;
    let (pinned_fp, other_fp) = (fp(1), fp(2));
    let without = key_without_post_quantum();
    let reason = "onboarding key without post-quantum key";
    // An inbound Server with `key`, and what it pins with it.
    let server = |id: &str, post_quantum: &str| {
      let mut server = server_to_fix(id);
      server.config.address = String::new();
      server.info.public_key = String::from("key");
      server.info.public_key_post_quantum = post_quantum.to_string();
      server
    };
    let refused = async |store: &FakeFix,
                         server: Server,
                         sent: &str| {
      let name = server.name.clone();
      let Err(FixFailed::Refused(e)) =
        fix_server(store, server, sent.to_string(), &without).await
      else {
        panic!("{sent}: the fix was not refused");
      };
      assert_eq!(
        e.to_string(),
        format!(
          "This onboarding key has no post-quantum key, and Server '{name}' has one pinned, which only an onboarding key with one replaces: create a privileged onboarding key which Komodo generates (v2.4 or later: it comes with a post-quantum key), or set this Periphery's public key on the Server's page in Komodo"
        )
      );
    };

    // Pinned with the Server's key: another key, another
    // post-quantum key for the same one, or none.
    let pinned = server("web-pq-4", &pinned_fp);
    for sent in [
      String::from("new-key"),
      format!("new-key.{other_fp}"),
      format!("key.{other_fp}"),
      String::from("key"),
    ] {
      let store = FakeFix::storing(&pinned.info);
      refused(&store, pinned.clone(), &sent).await;
      assert_eq!(store.calls(), ["stored_keys web-pq-4"], "{sent}");
      assert!(store.recorded().is_empty(), "{sent}");
    }
    // Logged at the first refusal only.
    assert!(!refused_fixes().should_log(
      "web-pq-4",
      reason,
      Instant::now()
    ));

    // Pinned with the next key of the Server's rotation.
    let mut rotating = server("web-pq-5", "");
    rotating.info.pending_public_key = String::from("next");
    rotating.info.pending_public_key_post_quantum = pinned_fp.clone();
    let store = FakeFix::storing(&rotating.info);
    refused(&store, rotating, &format!("new-key.{other_fp}")).await;
    assert_eq!(store.calls(), ["stored_keys web-pq-5"]);
    assert!(store.recorded().is_empty());

    // Pinned since the Periphery connected (its own Periphery logged
    // in meanwhile): what is stored now counts.
    let store = FakeFix::storing(&pinned.info);
    refused(&store, server("web-pq-6", ""), "new-key").await;
    assert_eq!(store.calls(), ["stored_keys web-pq-6"]);
    assert!(store.recorded().is_empty());

    // The pinned pair itself: no key changes, the address is fixed.
    let mut outbound = server("web-pq-7", &pinned_fp);
    outbound.config.address = String::from("https://10.0.0.3:8120");
    let store = FakeFix::storing(&outbound.info);
    fix_server(
      &store,
      outbound,
      format!("key.{pinned_fp}"),
      &without,
    )
    .await
    .unwrap();
    assert_eq!(store.calls(), ["update_config web-pq-7"]);

    // Nothing pinned: fixed as before, also to a key with a
    // post-quantum key.
    for (sent, calls) in [
      (
        String::from("new-key"),
        vec![
          String::from("stored_keys web-pq-8"),
          String::from("key_holder new-key"),
          String::from("write_key web-pq-8 new-key"),
        ],
      ),
      (
        format!("key.{other_fp}"),
        vec![
          String::from("stored_keys web-pq-8"),
          format!("write_key web-pq-8 key.{other_fp}"),
        ],
      ),
    ] {
      let unpinned = server("web-pq-8", "");
      let store = FakeFix::storing(&unpinned.info);
      fix_server(&store, unpinned, sent, &without).await.unwrap();
      assert_eq!(store.calls(), calls);
      let [update] = store.recorded().try_into().unwrap();
      assert!(update.success);
    }

    // An onboarding key with a post-quantum key replaces a pinned
    // one, as before.
    let store = FakeFix::storing(&pinned.info);
    fix_server(
      &store,
      pinned.clone(),
      format!("new-key.{other_fp}"),
      &generated_key(),
    )
    .await
    .unwrap();
    assert_eq!(
      store.calls(),
      [
        String::from("key_holder new-key"),
        format!("write_key web-pq-4 new-key.{other_fp}"),
      ]
    );

    // What the Server pins can't be read: nothing is written, and
    // the failure is recorded as any other.
    let store = FakeFix::storing(&pinned.info);
    store.fail_stored.store(true, Ordering::SeqCst);
    let Err(FixFailed::Other(e)) = fix_server(
      &store,
      server("web-pq-9", &pinned_fp),
      String::from("new-key"),
      &without,
    )
    .await
    else {
      panic!("a failed read of the Server's keys was no failure");
    };
    assert!(
      format!("{e:#}").contains("Failed to query the database"),
      "{e:#}"
    );
    assert_eq!(store.calls(), ["stored_keys web-pq-9"]);
    let [update] = store.recorded().try_into().unwrap();
    assert!(!update.success);
  }

  /// The public key a Periphery sends after its onboarding login is
  /// stored only when it is one: an X25519 public key, alone or with
  /// the fingerprint of its post-quantum key.
  #[test]
  fn the_public_key_a_periphery_onboards_with_is_checked() {
    let mutual = PkiKind::Mutual;
    let pair = mogh_pki::EncodedKeyPair::generate(mutual).unwrap();
    let hybrid = pair.hybrid_public_key(mutual).unwrap();
    assert!(hybrid.is_post_quantum());
    // As a Periphery from v2.4 on sends it, and one before.
    assert_eq!(
      server_public_key(&hybrid.to_string()).unwrap(),
      hybrid.to_string()
    );
    assert_eq!(
      server_public_key(pair.public()).unwrap(),
      pair.public()
    );
    let signature_key =
      mogh_pki::EncodedKeyPair::generate(PkiKind::Signature).unwrap();
    for no_key in [
      String::new(),
      String::from("new-key"),
      format!("{}.short", pair.public()),
      format!("{}.{}", pair.public(), fp(0).replace('A', "*")),
      signature_key.public().to_string(),
    ] {
      let e = server_public_key(&no_key).unwrap_err();
      assert!(
        format!("{e:#}").contains("which is no X25519 public key"),
        "{no_key}: {e:#}"
      );
    }
  }

  /// An onboarding key created with a post-quantum key (one Komodo
  /// generates, a chosen key which carries one) is held to it: the
  /// Periphery has to prove both. One without is its X25519 key
  /// alone. The checks from before come first.
  #[test]
  fn an_onboarding_key_is_held_to_its_post_quantum_key() {
    let (key_fp, other_fp) = (fp(1), fp(2));
    let now = 1_000_000;
    let onboarding_key = |post_quantum: &str| OnboardingKey {
      public_key: String::from("onboarding"),
      post_quantum: post_quantum.to_string(),
      enabled: true,
      ..Default::default()
    };
    let proved = |post_quantum: Option<&str>| HybridPublicKey {
      public_key: SpkiPublicKey::from(String::from("onboarding")),
      post_quantum: post_quantum
        .map(|fp| PqFingerprint::parse(fp).unwrap()),
    };
    let check = |key: OnboardingKey, post_quantum: Option<&str>| {
      check_onboarding_key(key, &proved(post_quantum), false, now)
        .map(|key| key.public_key)
        .map_err(|e| format!("{e:#}"))
    };
    let ok = Ok(String::from("onboarding"));
    // Created with one.
    assert_eq!(check(onboarding_key(&key_fp), Some(&key_fp)), ok);
    let none = check(onboarding_key(&key_fp), None).unwrap_err();
    assert!(none.contains("Periphery v2.4 or later"), "{none}");
    assert!(none.contains("32 characters"), "{none}");
    let another =
      check(onboarding_key(&key_fp), Some(&other_fp)).unwrap_err();
    assert!(
      another.contains("another post-quantum key"),
      "{another}"
    );
    // Created without one: the X25519 key alone, whatever else the
    // Periphery proves.
    assert_eq!(check(onboarding_key(""), None), ok);
    assert_eq!(check(onboarding_key(""), Some(&key_fp)), ok);
    // What reads as no fingerprint is one nothing proves.
    for post_quantum in [None, Some(key_fp.as_str())] {
      assert!(
        check(onboarding_key("garbage"), post_quantum).is_err()
      );
    }

    // Disabled, expired, not privileged: refused as before, also
    // with both keys proved.
    let both = proved(Some(&key_fp));
    let refused = |key: OnboardingKey, privileged_required: bool| {
      check_onboarding_key(key, &both, privileged_required, now)
        .unwrap_err()
        .to_string()
    };
    let disabled = OnboardingKey {
      enabled: false,
      ..onboarding_key(&key_fp)
    };
    assert_eq!(refused(disabled, false), "Onboarding key is invalid");
    let expired = OnboardingKey {
      expires: now,
      ..onboarding_key(&key_fp)
    };
    assert_eq!(refused(expired, false), "Onboarding key is invalid");
    let later = OnboardingKey {
      expires: now + 1,
      ..onboarding_key(&key_fp)
    };
    assert!(check_onboarding_key(later, &both, false, now).is_ok());
    assert_eq!(
      refused(onboarding_key(&key_fp), true),
      "Onboarding key not able to fix existing servers"
    );
    let privileged = OnboardingKey {
      privileged: true,
      ..onboarding_key(&key_fp)
    };
    assert!(
      check_onboarding_key(privileged, &both, true, now).is_ok()
    );
  }
}
