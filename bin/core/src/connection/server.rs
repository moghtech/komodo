use std::{
  net::{IpAddr, SocketAddr},
  str::FromStr,
  sync::{Arc, OnceLock},
  time::Duration,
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
    user::{User, system_user},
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
    self, KomodoResource, check_key_free, key_pin_lock,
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
      // Logged in with the Server's key.
      Ok(None) => None,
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

      let fixed = fix_server(server, public_key.into_inner()).await;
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

    let fixed = fix_server(server, public_key.into_inner()).await;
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
/// reach it as `Success`. Whether the fix succeeded.
async fn answer_fix<W: Websocket>(
  socket: &mut W,
  server_query: &str,
  fixed: anyhow::Result<()>,
) -> bool {
  match fixed {
    Ok(()) => {
      if let Err(e) = socket.send_message(LoginMessage::Success).await
      {
        warn!(
          "Server {server_query} onboarding notice | Failed to send onboarding successful | {e:#}"
        )
      }
      true
    }
    Err(e) => {
      warn!(
        "Server {server_query} failed to onboard | Failed to fix Server config on database | {e:#}"
      );
      if let Err(e) = socket.send_login_error(&e).await {
        warn!(
          "Server {server_query} onboarding notice | Failed to send onboarding error to Periphery | {e:#}"
        )
      }
      false
    }
  }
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
/// an Update (operator System). Nothing to fix on a disabled Server is
/// an error which says so: Periphery logs it, rather than a success
/// followed by a login which never gets in.
async fn fix_server(
  server: Server,
  public_key: String,
) -> anyhow::Result<()> {
  let fix = ServerFix::of(&server, &public_key);
  if fix.is_none() {
    if !server.config.enabled {
      return Err(anyhow!(
        "Server '{}' is disabled in Komodo: an admin enables it for this Periphery to connect",
        server.name
      ));
    }
    return Ok(());
  }

  let user = system_user();
  let mut update =
    make_update(&server, Operation::UpdateServer, user);
  update.push_simple_log("Fix Server", fix.log(&server));
  let applied = apply_server_fix(&server, fix, user).await;
  if let Err(e) = &applied {
    update.push_error_log("Fix Server", format_serror(&e.into()));
  }
  update.finalize();
  if let Err(e) = add_update(update).await {
    warn!(
      "Failed to record the fix of Server {} on an Update | {e:#}",
      server.name
    );
  }
  applied
}

async fn apply_server_fix(
  server: &Server,
  ServerFix { public_key, config }: ServerFix,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(public_key) = public_key {
    // As UpdateServerPublicKey: a key another Server has is refused.
    let _pin = key_pin_lock().lock().await;
    check_key_free(&public_key, Some(&server.id), user).await?;
    update_server_public_key(&server.id, &public_key).await?;
  }
  if !config.is_none() {
    UpdateServer {
      id: server.id.clone(),
      config,
    }
    .resolve(&WriteArgs {
      user: user.to_owned(),
      authenticated_at: None,
    })
    .await
    .map_err(|e| {
      e.error
        .context("Server onboarding flow failed at updating Server.")
    })?;
  }
  Ok(())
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
  /// X-Forwarded-Host (and the scheme from X-Forwarded-Proto) only
  /// when the socket peer is one of Core's `trusted_proxies`, as
  /// X-Forwarded-For is; from any other peer, from the Host header.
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
  /// nothing to fix goes through. Neither writes anything.
  #[tokio::test]
  async fn nothing_to_fix_on_a_disabled_server_says_so() {
    let mut server = Server {
      name: String::from("web-3"),
      ..Default::default()
    };
    server.info.public_key = String::from("key");
    server.config.enabled = false;
    let e = fix_server(server.clone(), String::from("key"))
      .await
      .unwrap_err();
    assert_eq!(
      e.to_string(),
      "Server 'web-3' is disabled in Komodo: an admin enables it for this Periphery to connect"
    );
    server.config.enabled = true;
    fix_server(server, String::from("key")).await.unwrap();
  }

  /// K4-7: the fix flow answers a failed fix with its error, never
  /// with Success.
  #[tokio::test]
  async fn a_failed_fix_is_answered_with_the_error() {
    let mut socket = Recorder::default();
    let fixed = answer_fix(
      &mut socket,
      "web-1",
      Err(anyhow!("Failed to update Server public key")),
    )
    .await;
    assert!(!fixed);
    let Err(e) = login_answer(&socket.sent) else {
      panic!("a failed fix was answered with a login message");
    };
    assert!(
      format!("{e:#}").contains("Failed to update Server public key"),
      "{e:#}"
    );

    let mut socket = Recorder::default();
    assert!(answer_fix(&mut socket, "web-1", Ok(())).await);
    assert!(matches!(
      login_answer(&socket.sent).unwrap(),
      LoginMessage::Success
    ));
  }
}
