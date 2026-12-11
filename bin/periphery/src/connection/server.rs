use std::{
  collections::HashMap,
  net::{IpAddr, SocketAddr},
  sync::{Arc, Mutex, OnceLock},
  time::{Duration, Instant},
};

use anyhow::{Context, anyhow};
use axum::{
  Router,
  body::Body,
  extract::{
    ConnectInfo, Query, State, WebSocketUpgrade, ws::WebSocket,
  },
  http::{HeaderMap, Request, StatusCode},
  middleware::{self, Next},
  response::Response,
  routing::get,
};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_pki::RotatableKeyPair;
use mogh_rate_limit::{RateLimiter, WithFailureRateLimit as _};
use periphery_client::{
  api::CoreConnectionQuery,
  transport::{EncodedTransportMessage, LoginMessage},
};
use tokio::sync::OwnedMutexGuard;
use tracing::Instrument as _;
use transport::{
  auth::{
    ConnectionIdentifiers, HeaderConnectionIdentifiers,
    LoginFlowArgs, ServerLoginFlow, is_binding_failure,
  },
  channel::BufferedReceiver,
  websocket::{
    axum::{AxumWebsocket, limit_message_size},
    session::SessionWebsocket,
  },
};

use crate::{
  config::periphery_config,
  keys::{CorePublicKeys, core_public_keys, periphery_keys},
  state::{CoreConnection, core_connections},
};

#[instrument("RunCoreConnectionServer")]
pub async fn run()
-> anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>> {
  let config = periphery_config();

  if config.ssl_enabled {
    crate::helpers::ensure_ssl_certs().await;
  }

  let app = router(LoginKeys {
    periphery: periphery_keys(),
    core: core_public_keys(),
  });

  let handle = tokio::spawn(async move {
    mogh_server::serve_app(app, config, None).await
  });

  Ok(handle)
}

/// The keys of a Core login: this Periphery's private key, and the
/// Core keys it accepts. Those of the config ([periphery_keys],
/// [core_public_keys]), and others in tests, which must not touch
/// the keys of the config's root directory.
#[derive(Clone, Copy)]
struct LoginKeys {
  periphery: &'static RotatableKeyPair,
  core: &'static CorePublicKeys,
}

/// The routes of the server Core connects to, logging in with
/// `keys`.
fn router(keys: LoginKeys) -> Router {
  Router::new()
    .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
    .route("/", get(handler))
    .layer(middleware::from_fn(guard_request_by_ip))
    .with_state(keys)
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
/// (mogh_rate_limit 3), which the login's own errors would be. The
/// refusal of a Core which is connected already ([AlreadyConnected])
/// is the one failure which doesn't count: that Core proved its key,
/// and tries again every few seconds until Periphery sees the other
/// connection end.
async fn limited_login<T>(
  peer: &IpAddr,
  login: impl Future<Output = anyhow::Result<T>>,
) -> mogh_error::Result<T> {
  async {
    login.await.map_err(|e| {
      let connected = e.is::<AlreadyConnected>();
      let e = e.status_code(StatusCode::UNAUTHORIZED);
      if connected { e.uncounted() } else { e }
    })
  }
  .with_strict_failure_rate_limit_using_ip(login_limiter(), peer)
  .await
}

async fn handler(
  Query(CoreConnectionQuery { core }): Query<CoreConnectionQuery>,
  ConnectInfo(peer): ConnectInfo<SocketAddr>,
  State(keys): State<LoginKeys>,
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

  // Whether a connection with the Core is active is checked in its
  // login, once it proved its key ([take_connection]), and not here:
  // whoever reaches Periphery could tell it for any name.
  Ok(ws.on_upgrade(move |socket| {
    serve_core(socket, core, peer, identifiers, keys)
  }))
}

/// The connection with `core` over `socket`, once its login went
/// through.
async fn serve_core(
  socket: WebSocket,
  core: String,
  peer: IpAddr,
  identifiers: HeaderConnectionIdentifiers,
  keys: LoginKeys,
) {
  let mut socket = SessionWebsocket::new(AxumWebsocket(socket));

  let query = format!("core={}", urlencoding::encode(&core));

  debug!(
    host = identifiers.host(),
    query,
    sec_websocket_accept = identifiers.accept,
    "[CORE AUTH] Zero trust identifiers"
  );

  // Every failure but the refusal of a connected Core counts against
  // the peer's budget ([limited_login]), and is logged with the
  // peer: bounded by the limiter, so it can't flood.
  let login = limited_login(
    &peer,
    handle_login(
      &mut socket,
      identifiers.build(query.as_bytes()),
      keys,
      &core,
      &peer,
    ),
  );
  let (channel, mut receiver) = match login.await {
    Ok(connection) => connection,
    // The refusal of a Core which is connected already, the one
    // failure the limiter doesn't count: logged as such, at most
    // once an hour as a warning ([take_connection]).
    Err(e) if e.is_uncounted() => return,
    Err(e) => {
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
  };

  super::handle_socket(socket, &core, &channel.sender, &mut receiver)
    .await
}

/// The connection with a Core, as a login of it takes it: the
/// channel, and its receiver, which the connection holds for as long
/// as it is active.
type Connection = (
  Arc<CoreConnection>,
  OwnedMutexGuard<BufferedReceiver<EncodedTransportMessage>>,
);

/// Takes the connection with `core` for a login of it which went
/// through (from `peer`). The channel is looked up (made the first
/// time) and its receiver taken in one step: of two logins of the
/// Core at the same time, one gets it, and the other is refused
/// ([AlreadyConnected]), like any login while a connection with the
/// Core is active. The refusal is logged ([log_already_active]).
///
/// Not before the login went through: whoever reaches Periphery can
/// name any Core, and would keep that Core out for as long as its
/// own login takes to fail (K-A-5), or learn which Cores are
/// connected from the refusals (O-K-13).
async fn take_connection(
  core: &String,
  peer: &IpAddr,
) -> anyhow::Result<Connection> {
  let channel = core_connections().get_or_insert_default(core).await;
  let Ok(receiver) = channel.receiver_owned() else {
    let e = anyhow::Error::new(AlreadyConnected(core.clone()));
    log_already_active(core, peer, &e);
    return Err(e);
  };
  // A refusal while this connection is active is a warning again:
  // Core may lose it without Periphery seeing it go, and then tries
  // again every few seconds.
  already_active_refusals().forget(core);
  Ok((channel, receiver))
}

/// The refusal of a login of a Core (by its name) which went through
/// while a connection with the Core is active, sent to Core as the
/// login error: only who proved the Core's key gets it
/// ([take_connection]).
#[derive(Debug)]
struct AlreadyConnected(String);

impl std::fmt::Display for AlreadyConnected {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "Connection for {} is already active: Periphery accepts a login of this Core again once that connection ends. If this lasts, another Core with the same host (KOMODO_HOST) and an accepted key may be connected, or this Periphery connects to the Core itself (core_addresses)",
      self.0
    )
  }
}

impl std::error::Error for AlreadyConnected {}

/// How long the refusals of a Core with an active connection are
/// logged at debug level after one was logged as a warning.
const ALREADY_ACTIVE_LOG_INTERVAL: Duration =
  Duration::from_secs(60 * 60);

/// Logs the refusal of a login of `core` from `peer` (`e`), as a
/// connection with the Core is active: as a warning the first time,
/// then at debug level for [ALREADY_ACTIVE_LOG_INTERVAL], or until
/// the Core connects again. Core tries again every few seconds while
/// Periphery still holds a connection which is gone (or another Core
/// with its host and key is connected): each refusal was a warning,
/// without a limit.
fn log_already_active(core: &str, peer: &IpAddr, e: &anyhow::Error) {
  if already_active_refusals().should_log(core, Instant::now()) {
    warn!(
      "{e:#} | Refused a login of this Core from {peer}, with an accepted key | The next refusals for this Core are logged at debug level, until an hour has passed or it connects again"
    );
  } else {
    debug!(
      "{e:#} | Refused a login of this Core from {peer}, with an accepted key"
    );
  }
}

/// When a refusal for each Core with an active connection was last
/// logged as a warning ([log_already_active]), by the Core's name.
/// Only a Core which logged in, or which Periphery connects to, has a
/// connection: this holds no more names than there are such Cores.
#[derive(Default)]
struct AlreadyActiveRefusals(Mutex<HashMap<String, Instant>>);

impl AlreadyActiveRefusals {
  /// Whether a refusal for `core` at `now` is logged as a warning:
  /// the first one, and the first one [ALREADY_ACTIVE_LOG_INTERVAL]
  /// after the last warning.
  fn should_log(&self, core: &str, now: Instant) -> bool {
    let mut logged = self.0.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = logged.get(core)
      && now.duration_since(*last) < ALREADY_ACTIVE_LOG_INTERVAL
    {
      return false;
    }
    logged.insert(core.to_string(), now);
    true
  }

  /// A connection with `core` started: its next refusal is a warning
  /// again.
  fn forget(&self, core: &str) {
    self
      .0
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .remove(core);
  }
}

fn already_active_refusals() -> &'static AlreadyActiveRefusals {
  static REFUSALS: OnceLock<AlreadyActiveRefusals> = OnceLock::new();
  REFUSALS.get_or_init(Default::default)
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

/// The Core -> Periphery side only login wrapper: the login of
/// `core` (from `peer`) with `keys`, which takes the connection with
/// the Core once its key is accepted ([take_connection]).
///
/// Core waits for the `V1PasskeyFlow` message before the key login.
/// It used to pick the legacy passkey login, removed in v2.4: it is
/// always `false`, and still sent so a Core of any v2 version can
/// log in.
#[instrument(
  "CoreLogin",
  skip_all,
  fields(direction = "CoreToPeriphery")
)]
async fn handle_login(
  socket: &mut SessionWebsocket<AxumWebsocket>,
  identifiers: ConnectionIdentifiers<'_>,
  keys: LoginKeys,
  core: &String,
  peer: &IpAddr,
) -> anyhow::Result<Connection> {
  socket
    .send_message(LoginMessage::V1PasskeyFlow(false))
    .await
    .context("Failed to send Login V1PasskeyFlow message")?;
  let ((), connection) = ServerLoginFlow::login_admitting(
    LoginFlowArgs {
      socket,
      identifiers,
      private_key: keys.periphery.load().private.as_str(),
      public_key_validator: keys.core,
      should_close: true,
    },
    |()| take_connection(core, peer),
  )
  .instrument(info_span!(
    "StandardCoreLoginFlow",
    should_close = true
  ))
  .await?;
  Ok(connection)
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

  use komodo_client::entities::config::periphery::PeripheryConfig;
  use mogh_pki::{
    EncodedKeyPair, PkiKind, SpkiPublicKey, pq::HybridPublicKey,
  };
  use tokio::net::TcpListener;
  use tracing::{
    Level,
    field::{Field, Visit},
    span,
  };
  use transport::{
    auth::{
      AddressConnectionIdentifiers, ClientLoginFlow, LoginFlow as _,
      PublicKeyValidator,
    },
    websocket::tungstenite::{Connected, TungsteniteWebsocket},
  };

  use super::*;
  use crate::test_dir::{TestDir, test_dir};

  fn generate() -> EncodedKeyPair {
    EncodedKeyPair::generate(PkiKind::Mutual).unwrap()
  }

  /// The keys of a Periphery which accepts the key of `core` alone:
  /// generated, and pinned in `root`. Never those of the config: its
  /// root directory is /etc/komodo by default, where the keys of the
  /// host's own Periphery can be.
  fn login_keys(core: &EncodedKeyPair, root: &TestDir) -> LoginKeys {
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(PeripheryConfig {
        root_directory: root.to_path_buf(),
        core_public_keys: Some(vec![core.public.to_string()]),
        ..Default::default()
      }));
    let periphery = RotatableKeyPair::from_private_key_spec(
      PkiKind::Mutual,
      generate().private.as_str(),
    )
    .unwrap();
    LoginKeys {
      periphery: Box::leak(Box::new(periphery)),
      core: Box::leak(Box::new(
        CorePublicKeys::try_new(config).ok().unwrap(),
      )),
    }
  }

  /// Serves Core logins with `keys`, as [run] does, on a port of its
  /// own: the address Core connects to.
  async fn serve(keys: LoginKeys) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
      axum::serve(
        listener,
        router(keys)
          .into_make_service_with_connect_info::<SocketAddr>(),
      )
      .await
    });
    address
  }

  /// Core's side of these logins accepts any Periphery key.
  struct AnyPeriphery;

  impl PublicKeyValidator for AnyPeriphery {
    type ValidationResult = ();

    async fn validate_classical(
      &self,
      _: &SpkiPublicKey,
    ) -> anyhow::Result<()> {
      Ok(())
    }

    async fn validate(
      &self,
      _: HybridPublicKey,
    ) -> anyhow::Result<()> {
      Ok(())
    }
  }

  /// The login of the Core named `core`, holding `keys`, to the
  /// Periphery at `address`, as Core does it: the socket of the
  /// connection. Every test logs in from 127.0.0.1, and the limiter
  /// is process wide: their refused logins together (apart from
  /// those of a connected Core) stay below [MAX_LOGIN_FAILURES].
  async fn core_login(
    address: &str,
    core: &str,
    keys: &EncodedKeyPair,
  ) -> anyhow::Result<Connected> {
    let query = format!("core={}", urlencoding::encode(core));
    let (mut socket, accept) =
      TungsteniteWebsocket::connect(&format!("{address}/?{query}"))
        .await
        .map_err(|e| e.error)?;
    socket.recv_login_v1_passkey_flow().await?;
    let identifiers = AddressConnectionIdentifiers::extract(address)?;
    ClientLoginFlow::login(LoginFlowArgs {
      identifiers: identifiers
        .build(accept.as_bytes(), query.as_bytes()),
      private_key: keys.private.as_str(),
      public_key_validator: AnyPeriphery,
      should_close: true,
      socket: &mut socket,
    })
    .await?;
    Ok(socket)
  }

  /// The error of the login of `core` with `keys`, as text.
  async fn refused(
    address: &str,
    core: &str,
    keys: &EncodedKeyPair,
  ) -> String {
    match core_login(address, core, keys).await {
      Ok(_) => panic!("{core} logged in"),
      Err(e) => format!("{e:#}"),
    }
  }

  /// Waits until Periphery has no active connection with `core`.
  async fn disconnected(core: &str) {
    let core = core.to_string();
    tokio::time::timeout(Duration::from_secs(10), async {
      while let Some(channel) = core_connections().get(&core).await
        && channel.receiver().is_err()
      {
        tokio::time::sleep(Duration::from_millis(10)).await;
      }
    })
    .await
    .expect("Periphery never saw the connection end");
  }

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
        Err::<(), _>(anyhow!("Invalid public key"))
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

  /// K-A-5: a login in progress doesn't keep the Core it names out.
  /// It held the connection of that Core until it failed, so whoever
  /// reached Periphery could keep a Core disconnected without a key.
  /// A refused login leaves nothing of the Core it named.
  #[tokio::test]
  async fn only_a_login_which_went_through_takes_the_connection() {
    let root = test_dir("server_login_in_progress");
    let core_keys = generate();
    let address = serve(login_keys(&core_keys, &root)).await;
    let core = "a-login-in-progress.example.com";

    // A login which never sends its first handshake message.
    let (stuck, _) = TungsteniteWebsocket::connect(&format!(
      "{address}/?core={core}"
    ))
    .await
    .unwrap();
    assert!(
      core_connections().get(&core.to_string()).await.is_none()
    );
    // The Core gets in meanwhile.
    let connection =
      core_login(&address, core, &core_keys).await.unwrap();
    drop((stuck, connection));

    let other = "a-refused-login.example.com";
    refused(&address, other, &generate()).await;
    assert!(
      core_connections().get(&other.to_string()).await.is_none()
    );
  }

  /// O-K-13: Periphery refused a login of a Core with an active
  /// connection before the upgrade (HTTP 500), so whoever reached it
  /// could tell a connected Core from any other name, and the Core
  /// showed "HTTP 500". It runs the login first now: the Core gets
  /// the refusal as its login error, and whoever proves no accepted
  /// key the refusal of its key, for a connected Core as for any
  /// name. The Core tries again until the connection ends: those
  /// refusals use none of the budget of failed logins.
  #[tokio::test]
  async fn a_connected_core_is_told_so_after_its_login() {
    let root = test_dir("server_connected_core");
    let core_keys = generate();
    let address = serve(login_keys(&core_keys, &root)).await;
    let core = "a-core-told-it-is-connected.example.com";
    let connection =
      core_login(&address, core, &core_keys).await.unwrap();

    // The Core logs in again, eg. after it restarted while Periphery
    // holds the connection it lost: more often than the budget of
    // failed logins of its address allows.
    for _ in 0..=MAX_LOGIN_FAILURES {
      let e = refused(&address, core, &core_keys).await;
      assert!(
        e.contains(&format!(
          "Connection for {core} is already active"
        )),
        "{e}"
      );
    }

    // Without the Core's key, the refusal of the key, whether the
    // Core named is connected or not.
    let other = generate();
    let e = refused(&address, core, &other).await;
    assert!(
      e.contains("Periphery failed to validate Core public key"),
      "{e}"
    );
    assert!(!e.contains("already active"), "{e}");
    assert_eq!(
      e,
      refused(&address, "a-core-not-connected.example.com", &other)
        .await
    );

    // The connection ends: the Core gets in.
    drop(connection);
    disconnected(core).await;
    core_login(&address, core, &core_keys).await.unwrap();
  }

  /// O-K-13: two logins of a Core at the same time (eg. two Cores
  /// with the same host and key) connect it once. Whether a
  /// connection is active is checked, and the connection taken, in
  /// one step after the key check: the other login is refused, and
  /// its Core told why. Both went through, and one connection was
  /// closed after its login succeeded.
  #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
  async fn two_logins_of_a_core_at_once_connect_it_once() {
    let root = test_dir("server_two_logins");
    let core_keys = generate();
    let address = serve(login_keys(&core_keys, &root)).await;
    let core = "a-core-logging-in-twice.example.com";
    for _ in 0..5 {
      let (first, second) = tokio::join!(
        core_login(&address, core, &core_keys),
        core_login(&address, core, &core_keys)
      );
      let (connection, e) = match (first, second) {
        (Ok(connection), Err(e)) | (Err(e), Ok(connection)) => {
          (connection, e)
        }
        (first, second) => panic!(
          "Not one login refused: {:?} | {:?}",
          first.map(|_| "logged in"),
          second.map(|_| "logged in")
        ),
      };
      assert!(
        format!("{e:#}").contains(&format!(
          "Connection for {core} is already active"
        )),
        "{e:#}"
      );
      drop(connection);
      disconnected(core).await;
    }
  }

  /// O-K-6: Core tries again every few seconds while Periphery holds
  /// a connection with it which is gone, and each refusal was a
  /// warning. Each login is still refused, but only the first
  /// refusal is a warning: the others are logged at debug level,
  /// until the Core connects again.
  #[tokio::test]
  async fn refusals_for_a_connected_core_are_one_warning() {
    let core = String::from("a-connected-core.example.com");
    let peer: IpAddr = "192.0.2.13".parse().unwrap();
    let connection = take_connection(&core, &peer).await.unwrap();

    let logs = Logs::default();
    let _logs = tracing::subscriber::set_default(logs.clone());
    for _ in 0..20 {
      let e = take_connection(&core, &peer).await.unwrap_err();
      assert!(e.is::<AlreadyConnected>(), "{e:#}");
    }
    let warnings = logs.naming(&core, Level::WARN);
    assert_eq!(warnings.len(), 1, "{warnings:#?}");
    assert!(
      warnings[0].contains(
        "Refused a login of this Core from 192.0.2.13, with an accepted key"
      ),
      "{warnings:#?}"
    );
    assert_eq!(logs.naming(&core, Level::DEBUG).len(), 19);

    // The Core connects again: its next refusal is a warning again.
    drop(connection);
    let connection = take_connection(&core, &peer).await.unwrap();
    take_connection(&core, &peer).await.unwrap_err();
    assert_eq!(logs.naming(&core, Level::WARN).len(), 2);
    drop(connection);
  }

  /// O-K-6: a refusal for a Core with an active connection is a
  /// warning once an hour per Core, and at once again after a new
  /// connection with the Core started.
  #[test]
  fn refusals_for_an_active_core_are_a_warning_once_an_hour() {
    let refusals = AlreadyActiveRefusals::default();
    let start = Instant::now();
    let at = |secs| start + Duration::from_secs(secs);
    assert!(refusals.should_log("core-a", at(0)));
    assert!(!refusals.should_log("core-a", at(5)));
    assert!(!refusals.should_log("core-a", at(3_599)));
    assert!(refusals.should_log("core-b", at(10)));
    assert!(refusals.should_log("core-a", at(3_600)));
    assert!(!refusals.should_log("core-a", at(3_605)));
    refusals.forget("core-a");
    assert!(refusals.should_log("core-a", at(3_610)));
    assert!(!refusals.should_log("core-b", at(3_609)));
  }

  /// The events logged on the thread which has it as its default
  /// subscriber: the level and the message of each.
  #[derive(Clone, Default)]
  struct Logs(Arc<Mutex<Vec<(Level, String)>>>);

  impl Logs {
    /// The messages logged at `level` which name `core`.
    fn naming(&self, core: &str, level: Level) -> Vec<String> {
      self
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|(at, message)| {
          *at == level && message.contains(core)
        })
        .map(|(_, message)| message.clone())
        .collect()
    }
  }

  impl tracing::Subscriber for Logs {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
      true
    }

    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
      span::Id::from_u64(1)
    }

    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
      struct Message(String);
      impl Visit for Message {
        fn record_debug(
          &mut self,
          field: &Field,
          value: &dyn std::fmt::Debug,
        ) {
          if field.name() == "message" {
            self.0 = format!("{value:?}");
          }
        }
      }
      let mut message = Message(String::new());
      event.record(&mut message);
      self
        .0
        .lock()
        .unwrap()
        .push((*event.metadata().level(), message.0));
    }

    fn enter(&self, _: &span::Id) {}

    fn exit(&self, _: &span::Id) {}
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
