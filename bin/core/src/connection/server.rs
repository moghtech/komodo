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
    server::{PartialServerConfig, Server},
    update::Update,
    user::system_user,
  },
};
use mogh_auth_server::request_ip::{RequestIp, TrustedProxies};
use mogh_error::{AddStatusCode, AddStatusCodeError};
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
    Websocket, WebsocketExt as _,
    axum::{AxumWebsocket, limit_message_size},
    login::LoginWebsocketExt,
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
    self, KomodoResource, key_pin_lock, key_taken, server_with_key,
    update_server_public_key,
  },
  state::{db_client, periphery_connections},
};

use super::PeripheryConnectionArgs;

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
    let mut socket = AxumWebsocket(socket);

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
      // First need to receive login error msg from Periphery
      // so onboarding flow works correctly.
      let _ = socket.recv_login_message().await;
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
        Ok(_) => Ok(Some(login_error)),
        Err(e) => {
          debug!("Server {server_query} has invalid public key and failed to onboard | {e:#}");
          connection.set_error(login_error).await;
          Err(e)
        }
      }
    })
    .await;

    let login_error = match login {
      // Logged in with the Server's key: a refusal of a fix of it
      // later on is something new, logged again.
      Ok(None) => {
        refused_fixes().forget(&server.id);
        None
      }
      // Logged in with a privileged onboarding key.
      Ok(Some(login_error)) => Some(login_error),
      Err(e) => {
        debug!(
          "Refused Periphery login from {ip} as Server {server_query} | {:#}",
          e.error
        );
        return;
      }
    };

    if let Some(login_error) = login_error {
      // Post onboarding login 1: Receive public key
      let public_key = match socket
        .recv_login_public_key()
        .await
      {
        Ok(public_key) => public_key,
        Err(e) => {
          warn!("Server {server_query} failed to onboard | failed to receive Server public key | {e:#}");
          connection.set_error(login_error).await;
          return;
        }
      };

      let fixed =
        fix_server(&DatabaseFix, server, public_key.into_inner()).await;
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
    let mut socket = AxumWebsocket(socket);

    if let Err(e) = socket.send_message(LoginMessage::OnboardingFlow(true)).await.context(
      "Failed to send Login OnboardingFlow true message",
    ).context("Server onboarding error") {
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
    if let Err(e) = login {
      log_failed_login(&ip, &server_query, &identifiers, &e.error);
      return;
    };

    // Post onboarding login 1: Receive public key
    let public_key = match socket
      .recv_login_public_key()
      .await
    {
      Ok(public_key) => public_key,
      Err(e) => {
        warn!("Server {server_query} failed to onboard | failed to receive Server public key | {e:#}");
        return;
      }
    };

    let fixed =
        fix_server(&DatabaseFix, server, public_key.into_inner()).await;
    if !answer_fix(&mut socket, &server_query, fixed).await {
      return;
    }

    // Server fixed, close and trigger reconnect.
    // The next time the server connects it should work.
    let _ = socket.close().await;
  }))
}

/// Answers Periphery's onboarding login with the outcome of
/// [fix_server]: `Success`, or the error, which Periphery logs as a
/// failed onboarding (and tries again). A failed fix must never
/// reach it as `Success`. Whether the fix succeeded. A refused fix
/// ([FixFailed::Refused]) was logged by [fix_server] (once, not at
/// every retry).
async fn answer_fix<W: Websocket>(
  socket: &mut W,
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
  /// identity of one Server, `409`, D-K7), or the Server is disabled
  /// with nothing to fix (D-K11). Periphery tries the fix again every
  /// few seconds, so [fix_server] logs it once per Server and reason
  /// ([RefusedFixes]), not at each try.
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
#[derive(Debug, Default)]
struct ServerFix {
  public_key: Option<String>,
  config: PartialServerConfig,
}

impl ServerFix {
  fn of(server: &Server, public_key: &str) -> ServerFix {
    let address = &server.config.address;
    ServerFix {
      public_key: (server.info.public_key != public_key)
        .then(|| public_key.to_string()),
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
        "none"
      } else {
        server.info.public_key.as_str()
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
/// That, and a key another Server has, are refused before anything is
/// written or recorded ([FixFailed::Refused]), and logged once per
/// Server and reason ([refused_fixes]): Periphery tries the fix again
/// every few seconds, and an Update (or a warning) at each try would
/// fill the Updates and the log for as long as it does.
async fn fix_server(
  store: &impl FixStore,
  server: Server,
  public_key: String,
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
      let _pin = key_pin_lock().lock().await;
      match store.key_holder(&new_key, &server.id).await {
        Ok(Some(_)) => {
          log_refused_fix(
            &server,
            &format!("key taken: {new_key}"),
            format_args!(
              "Its Periphery logged in with a privileged onboarding key and the public key {new_key}, which another Server has already: a Periphery is the identity of one Server, so it isn't given this one. Give that Periphery a key of its own (move its key file away and restart it), or remove the onboarding key from its config"
            ),
          );
          // Named for no one: the error goes to the Periphery.
          return Err(FixFailed::Refused(key_taken(&new_key, None)));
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
  /// The id of a Server other than `except` which has `public_key`
  /// ([crate::resource::server_with_key]).
  fn key_holder(
    &self,
    public_key: &str,
    except: &str,
  ) -> impl Future<Output = anyhow::Result<Option<String>>> + Send;
  /// Gives the Server `server_id` the Periphery `public_key`.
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
    let mut socket = AxumWebsocket(socket);

    if let Err(e) = socket.send_message(LoginMessage::OnboardingFlow(true)).await.context(
      "Failed to send Login OnboardingFlow true message",
    ).context("Server onboarding error") {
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

    // Post onboarding login 1: Receive public key
    let public_key = match socket
      .recv_login_public_key()
      .await
    {
      Ok(public_key) => public_key,
      Err(e) => {
        warn!("Server {server_query} failed to onboard | failed to receive Server public key | {e:#}");
        return;
      }
    };

    let server_id = match create_server_maybe_builder(
      server_query,
      public_key.into_inner(),
      onboarding_key.copy_server,
      onboarding_key.tags,
      onboarding_key.create_builder
    ).await {
      Ok(server_id) => server_id,
      Err(e) => {
        warn!("{e:#}");
        if let Err(e) = socket
          .send_login_error(&e)
          .await
          .context("Failed to send Server creation failed to client")
        {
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
      ).await;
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
  async fn validate(
    &self,
    public_key: String,
  ) -> anyhow::Result<Self::ValidationResult> {
    let onboarding_key = db_client()
      .onboarding_keys
      .find_one(doc! { "public_key": &public_key })
      .await
      .context("Failed to query database for Server onboarding keys")?
      .context("Matching Server onboarding key not found")?;
    // Check enabled and not expired.
    if !onboarding_key.enabled
      || (onboarding_key.expires != 0
        && onboarding_key.expires <= komodo_timestamp())
    {
      return Err(anyhow!("Onboarding key is invalid"));
    }
    if self.privileged_required && !onboarding_key.privileged {
      return Err(anyhow!(
        "Onboarding key not able to fix existing servers"
      ));
    }
    Ok(onboarding_key)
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

  /// A socket recording what is sent on it.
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
      let Err(FixFailed::Refused(e)) =
        fix_server(&store, server.clone(), String::from("key")).await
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
    fix_server(&store, server, String::from("key"))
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
      let mut socket = Recorder::default();
      let fixed = answer_fix(&mut socket, "web-1", Err(failed)).await;
      assert!(!fixed);
      let Err(e) = login_answer(&socket.sent) else {
        panic!("a failed fix was answered with a login message");
      };
      assert!(
        format!("{e:#}")
          .contains("Failed to update Server public key"),
        "{e:#}"
      );
    }

    let mut socket = Recorder::default();
    assert!(answer_fix(&mut socket, "web-1", Ok(())).await);
    assert!(matches!(
      login_answer(&socket.sent).unwrap(),
      LoginMessage::Success
    ));
  }

  /// A [FixStore] in memory: the Servers which hold a key, the
  /// failures to answer, what was called and the Updates recorded.
  #[derive(Default)]
  struct FakeFix {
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
  }

  impl FixStore for FakeFix {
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
}
