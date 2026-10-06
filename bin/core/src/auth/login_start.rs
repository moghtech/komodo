//! Limits how many external logins (and links) each client can start.
//!
//! Starting an external login (`/auth/{oidc|github|google}/login`,
//! `/auth/external/{slug}/login`) needs no credentials, and creates a
//! login session holding its state until the provider's callback.
//! Sessions are held in memory, bounded by `max_sessions`: once full,
//! the ones closest to expiry are dropped, which is where a flood of
//! login starts would push out the logins of real users. So each
//! client ip (IPv6 per `/64`) can start `auth_login_start_limit`
//! logins at once, then one more every `window / limit`: a token
//! bucket, refilled evenly over `auth_login_start_window_seconds`.
//! The `/64`s of an IPv6 `/48` also share a bucket of
//! [IPV6_SITE_MULTIPLIER] times that, as one client may hold a whole
//! `/48` (or a `/56`), which would otherwise be 65,536 clients.
//!
//! The link routes (`.../link`) count too, though they create no
//! session: they continue the one `BeginExternalLoginLink` created.
//!
//! These routes are plain GETs, which any web page can make a browser
//! send (eg. as an image), from the browser's ip. Such a request can't
//! start a login anyways, only a navigation to the route can, so a
//! browser request which isn't one ([embedded_request]) is refused
//! (`403`) before it counts or starts anything: other sites can't use
//! up the allowance of the ip their visitors share.
//!
//! Browsers navigate to these routes, so a browser (`Accept:
//! text/html`) is sent back to the login page with the error, as the
//! auth server does for the errors of these routes (`login_error`,
//! or `link_error` on the profile page for a link). Other clients get
//! `429 Too Many Requests` with `Retry-After`.
//!
//! The auth management requests which create a login session
//! ([SESSION_STARTS]: beginning a link, or a passkey / TOTP
//! enrollment) are for logged in users only, so they are limited per
//! user instead: [USER_SESSION_START_LIMIT] at once, refilled over the
//! same window, answered with `429` (the UI calls them, a browser
//! doesn't navigate to them).

use std::{
  collections::HashMap,
  net::{IpAddr, Ipv6Addr},
  sync::{LazyLock, Mutex, MutexGuard, PoisonError},
  time::{Duration, Instant},
};

use axum::{
  body::{Body, Bytes},
  extract::{FromRequest as _, FromRequestParts as _, Request},
  http::{HeaderMap, HeaderValue, Method, StatusCode, header},
  middleware::Next,
  response::{IntoResponse as _, Redirect, Response},
};
use mogh_auth_server::{
  AuthImpl as _,
  middleware::{extract_request_jwt, get_jwt_user_id},
  request_ip::RequestIp,
};
use mogh_error::Serror;

use crate::{
  auth::{KomodoAuthImpl, is_credential_user_id},
  config::core_config,
};

/// At most this many clients are tracked, see [StartLimiter::make_room].
const MAX_CLIENTS: usize = 100_000;

/// The IPv6 prefix a client is counted by: a single client
/// usually controls a whole `/64`.
const IPV6_PREFIX_LEN: u32 = 64;

/// The IPv6 prefix whose clients also share a bucket: a site (or
/// a server) is commonly delegated a `/48` or a `/56`.
const IPV6_SITE_PREFIX_LEN: u32 = 48;

/// How many times `auth_login_start_limit` an IPv6 `/48` can start.
/// With the defaults, at most about 2,000 of the `max_sessions`
/// (10,000) at a time: sessions last 3 minutes, in which a `/48` can
/// start 480 at once plus 8 per second.
const IPV6_SITE_MULTIPLIER: u32 = 16;

/// The auth management requests which create a login session, held
/// until the flow completes (or expires) like a login start's. See
/// `mogh_auth_server::api::manage`.
const SESSION_STARTS: [&str; 3] = [
  "BeginExternalLoginLink",
  "BeginPasskeyEnrollment",
  "BeginTotpEnrollment",
];

/// How many of [SESSION_STARTS] a user can make at once. The
/// allowance refills evenly over `auth_login_start_window_seconds`
/// (by default one more every 6 seconds), plenty for retrying an
/// enrollment.
const USER_SESSION_START_LIMIT: u32 = 10;

static LIMITER: LazyLock<StartLimiter> = LazyLock::new(|| {
  let config = core_config();
  let limit = if config.auth_rate_limit_disabled {
    0
  } else {
    config.auth_login_start_limit
  };
  StartLimiter::new(
    limit,
    Duration::from_secs(config.auth_login_start_window_seconds),
    MAX_CLIENTS,
  )
});

/// [USER_SESSION_START_LIMIT] per user, disabled with the login start
/// limit.
static USER_LIMITER: LazyLock<StartLimiter<String>> =
  LazyLock::new(|| {
    let config = core_config();
    let limit = if config.auth_rate_limit_disabled
      || config.auth_login_start_limit == 0
    {
      0
    } else {
      USER_SESSION_START_LIMIT
    };
    StartLimiter::new(
      limit,
      Duration::from_secs(config.auth_login_start_window_seconds),
      MAX_CLIENTS,
    )
  });

/// The flows a login start route begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
  Login,
  Link,
}

/// The flow `path` (within `/auth`) starts, if it is a login
/// start route. See `mogh_auth_server::api::external::router`.
fn login_start(path: &str) -> Option<Flow> {
  let flow = |action: &str| match action {
    "login" => Some(Flow::Login),
    "link" => Some(Flow::Link),
    _ => None,
  };
  let segments =
    path.strip_prefix('/')?.split('/').collect::<Vec<_>>();
  match segments.as_slice() {
    ["external", slug, action] if !slug.is_empty() => flow(action),
    ["oidc" | "github" | "google", action] => flow(action),
    _ => None,
  }
}

/// An auth management route (`POST`, see
/// `mogh_auth_server::api::manage::router`).
#[derive(Debug, PartialEq, Eq)]
enum ManageRoute {
  /// `/manage`, the request type is in the body.
  Body,
  /// `/manage/{variant}`, decoded like the route's `Path` does.
  Variant(String),
}

/// The auth management route `path` (within `/auth`) is, if any.
fn manage_route(path: &str) -> Option<ManageRoute> {
  let rest = path.strip_prefix("/manage")?;
  if rest.is_empty() || rest == "/" {
    return Some(ManageRoute::Body);
  }
  let variant = rest.strip_prefix('/')?;
  if variant.contains('/') {
    return None;
  }
  // Else `BeginTotp%45nrollment` would pass as another request.
  let variant = urlencoding::decode(variant).ok()?;
  Some(ManageRoute::Variant(variant.into_owned()))
}

fn starts_session(request_type: &str) -> bool {
  SESSION_STARTS.contains(&request_type)
}

/// The `type` of an auth management request body, if it has one.
fn request_type(body: &[u8]) -> Option<String> {
  #[derive(serde::Deserialize)]
  struct Typed {
    r#type: String,
  }
  serde_json::from_slice::<Typed>(body).ok().map(|t| t.r#type)
}

/// The user a request's jwt was issued to, when it verifies. Doesn't
/// count a failure: the auth server authenticates the request again,
/// and refuses (and counts) it.
fn jwt_user_id(headers: &HeaderMap) -> Option<String> {
  let jwt = extract_request_jwt(headers).ok()??;
  let user_id = get_jwt_user_id(&KomodoAuthImpl, &jwt).ok()?;
  is_credential_user_id(&user_id).then_some(user_id)
}

/// Middleware for the `/auth` router: limits the login start
/// routes per client, and the auth management requests which create
/// a login session per user, passing everything else through.
pub async fn limit_login_starts(
  req: Request,
  next: Next,
) -> Response {
  if req.method() == Method::POST
    && let Some(route) = manage_route(req.uri().path())
  {
    return limit_session_starts(route, req, next).await;
  }
  let Some(flow) = login_start(req.uri().path()) else {
    return next.run(req).await;
  };
  if embedded_request(req.headers()) {
    return embedded_refused();
  }
  let (mut parts, body) = req.into_parts();
  // The client ip as the routes see it (trusted proxies applied).
  // Unknown, the route fails to extract it the same way.
  let ip = RequestIp::from_request_parts(&mut parts, &()).await;
  let req = Request::from_parts(parts, body);
  let Ok(RequestIp(ip)) = ip else {
    return next.run(req).await;
  };
  match LIMITER.take(ip) {
    Ok(()) => next.run(req).await,
    Err(retry_in) => {
      let page =
        accepts_html(req.headers()).then(|| error_page(flow));
      too_many_starts(retry_in, page)
    }
  }
}

/// Limits [SESSION_STARTS] per user. Only a login (a jwt) can make
/// them: the auth server refuses credentials without one (api keys)
/// the account requests. So the user is the one the jwt names, and a
/// request without a jwt which verifies is left to the auth server,
/// which refuses it.
async fn limit_session_starts(
  route: ManageRoute,
  req: Request,
  next: Next,
) -> Response {
  if !USER_LIMITER.enabled() {
    return next.run(req).await;
  }
  if let ManageRoute::Variant(variant) = &route
    && !starts_session(variant)
  {
    return next.run(req).await;
  }
  let Some(user_id) = jwt_user_id(req.headers()) else {
    return next.run(req).await;
  };
  let req = match route {
    ManageRoute::Variant(_) => req,
    ManageRoute::Body => {
      // Read (within the default body limit, as the route's `Json`
      // does) to see the type, then passed on.
      let (parts, body) = req.into_parts();
      let body =
        match Bytes::from_request(Request::new(body), &()).await {
          Ok(body) => body,
          Err(rejection) => return rejection.into_response(),
        };
      let starts = request_type(&body)
        .is_some_and(|request_type| starts_session(&request_type));
      let req = Request::from_parts(parts, Body::from(body));
      if !starts {
        return next.run(req).await;
      }
      req
    }
  };
  match USER_LIMITER.take_key(user_id) {
    Ok(()) => next.run(req).await,
    Err(retry_in) => too_many(
      "Too many links or 2FA enrollments started.",
      retry_in,
      None,
    ),
  }
}

/// Whether a browser sent the request for anything but navigating to
/// it (`Sec-Fetch-Mode` other than `navigate`, eg. an image or
/// `fetch`), or navigating a frame of another page (`Sec-Fetch-Dest`
/// other than `document`), unless the request comes from the app's
/// own origin (`Sec-Fetch-Site`). Only a navigation can complete a
/// login, so such a request is another site (or an ad) sending it
/// from the browser of its visitor.
///
/// Browsers send these headers to https origins (and localhost). Over
/// plain http, or from other clients, requests are never refused here.
fn embedded_request(headers: &axum::http::HeaderMap) -> bool {
  let get = |name: &str| {
    headers.get(name).and_then(|value| value.to_str().ok())
  };
  match get("sec-fetch-site") {
    // Not a browser, or one which doesn't tell.
    None => return false,
    // The app itself, or the user (typed url, bookmark).
    Some("same-origin" | "none") => return false,
    // `same-site` too: another app on a sibling subdomain.
    Some(_) => {}
  }
  get("sec-fetch-mode").is_some_and(|mode| mode != "navigate")
    || get("sec-fetch-dest").is_some_and(|dest| dest != "document")
}

/// The refusal of an [embedded_request], starting nothing.
fn embedded_refused() -> Response {
  (
    StatusCode::FORBIDDEN,
    axum::Json(Serror {
      error: String::from(
        "A login can only be started by opening this page, \
        not from within another site",
      ),
      trace: Vec::new(),
    }),
  )
    .into_response()
}

/// Where the auth server sends a browser whose login / link failed,
/// and the query parameter carrying the error.
fn error_page(flow: Flow) -> (&'static str, &'static str) {
  let auth: &'static KomodoAuthImpl = &KomodoAuthImpl;
  match flow {
    Flow::Login => (
      auth.external_login_error_redirect().unwrap_or_default(),
      "login_error",
    ),
    Flow::Link => (auth.post_link_redirect(), "link_error"),
  }
}

fn accepts_html(headers: &axum::http::HeaderMap) -> bool {
  headers
    .get_all(header::ACCEPT)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .any(|value| value.contains("text/html"))
}

/// The whole seconds to wait, rounded up, at least one.
fn retry_secs(retry_in: Duration) -> u64 {
  (retry_in.as_secs() + u64::from(retry_in.subsec_nanos() > 0)).max(1)
}

/// The refusal of a login start: a redirect to the error `page`
/// (url, query parameter) for a browser, else `429` with
/// `Retry-After`.
fn too_many_starts(
  retry_in: Duration,
  page: Option<(&str, &str)>,
) -> Response {
  too_many(
    "Too many logins started from this address.",
    retry_in,
    page,
  )
}

/// A refusal saying `what`, see [too_many_starts].
fn too_many(
  what: &str,
  retry_in: Duration,
  page: Option<(&str, &str)>,
) -> Response {
  let secs = retry_secs(retry_in);
  let message = format!("{what} Try again in {secs} seconds.");
  if let Some((target, param)) = page
    && !target.is_empty()
  {
    let splitter = if target.contains('?') { '&' } else { '?' };
    return Redirect::to(&format!(
      "{target}{splitter}{param}={}",
      urlencoding::encode(&message)
    ))
    .into_response();
  }
  let mut res = (
    StatusCode::TOO_MANY_REQUESTS,
    axum::Json(Serror {
      error: message,
      trace: Vec::new(),
    }),
  )
    .into_response();
  res
    .headers_mut()
    .insert(header::RETRY_AFTER, HeaderValue::from(secs));
  res
}

/// A bucket: the network address and prefix length of a client (an
/// IPv4 address, or an IPv6 `/64`), or of the IPv6 `/48` of clients.
type BucketKey = (IpAddr, u32);

/// A token bucket per client (`K`): `limit` starts at once, refilled
/// evenly over `window`. For ips ([BucketKey]), also one per IPv6
/// `/48` of [IPV6_SITE_MULTIPLIER] times that. A start takes from
/// each bucket of the client. Holds at most `max_clients` buckets.
struct StartLimiter<K = BucketKey> {
  /// `0` disables the limiter.
  limit: u32,
  window: Duration,
  max_clients: usize,
  /// When each bucket is full again. Buckets
  /// which are full are the same as absent.
  clients: Mutex<HashMap<K, Instant>>,
}

impl StartLimiter {
  /// Takes one start for the client at `ip`, or returns how long
  /// until it can start the next one.
  fn take(&self, ip: IpAddr) -> Result<(), Duration> {
    self.take_at(ip, Instant::now())
  }

  fn take_at(
    &self,
    ip: IpAddr,
    now: Instant,
  ) -> Result<(), Duration> {
    self.take_buckets_at(buckets(ip, self.limit), now)
  }
}

impl StartLimiter<String> {
  /// Takes one start for the client `key` (a user id), or returns
  /// how long until it can start the next one.
  fn take_key(&self, key: String) -> Result<(), Duration> {
    self.take_key_at(key, Instant::now())
  }

  fn take_key_at(
    &self,
    key: String,
    now: Instant,
  ) -> Result<(), Duration> {
    self.take_buckets_at([(key, self.limit)], now)
  }
}

impl<K: Clone + Eq + std::hash::Hash> StartLimiter<K> {
  fn new(limit: u32, window: Duration, max_clients: usize) -> Self {
    StartLimiter {
      limit,
      window,
      max_clients: max_clients.max(1),
      clients: Default::default(),
    }
  }

  fn enabled(&self) -> bool {
    self.limit != 0 && !self.window.is_zero()
  }

  fn clients(&self) -> MutexGuard<'_, HashMap<K, Instant>> {
    self.clients.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// Takes one start from each of the client's `buckets` (key, and
  /// its limit), or returns how long until it can start the next one.
  fn take_buckets_at(
    &self,
    buckets: impl IntoIterator<Item = (K, u32)>,
    now: Instant,
  ) -> Result<(), Duration> {
    if !self.enabled() {
      return Ok(());
    }
    let mut clients = self.clients();
    // Each bucket must have room, before any is taken from: a start
    // one bucket refuses uses up nothing.
    let mut takes = Vec::with_capacity(2);
    let mut wait = Duration::ZERO;
    for (key, limit) in buckets {
      // How much of the bucket one start uses.
      let cost = self.window / limit;
      let full_at = clients
        .get(&key)
        .copied()
        .filter(|full_at| *full_at > now)
        .unwrap_or(now);
      // The bucket holds `window`: a start which would need
      // more than that is refused until enough refilled.
      let next = full_at + cost;
      let needed = next.duration_since(now);
      if needed > self.window {
        wait = wait.max(needed - self.window);
      }
      takes.push((key, next));
    }
    if !wait.is_zero() {
      return Err(wait);
    }
    for (key, next) in takes {
      if !clients.contains_key(&key)
        && clients.len() >= self.max_clients
      {
        self.make_room(&mut clients, now);
      }
      clients.insert(key, next);
    }
    Ok(())
  }

  /// Makes room for a new client on the full map: drops the clients
  /// whose bucket is full again, then those closest to it (the least
  /// limited) down to 90% of the maximum. A batch at a time keeps
  /// the cost per new client low. Those evicted start over with a
  /// full bucket, which only happens once more clients started
  /// logins recently than the map holds: memory stays bounded however
  /// many addresses a flood comes from, and the session store is
  /// bounded on its own.
  fn make_room(
    &self,
    clients: &mut HashMap<K, Instant>,
    now: Instant,
  ) {
    clients.retain(|_, full_at| *full_at > now);
    let target = self.max_clients - (self.max_clients / 10).max(1);
    let excess = clients.len().saturating_sub(target);
    if excess == 0 {
      return;
    }
    let mut by_full_at = clients
      .iter()
      .map(|(key, full_at)| (*full_at, key.clone()))
      .collect::<Vec<_>>();
    if excess < by_full_at.len() {
      by_full_at
        .select_nth_unstable_by_key(excess - 1, |(full_at, _)| {
          *full_at
        });
    }
    for (_, key) in &by_full_at[..excess] {
      clients.remove(key);
    }
  }
}

/// IPv4 addresses (IPv4-mapped IPv6 ones included) count as they
/// are, IPv6 addresses by their `/64`.
fn client_key(ip: IpAddr) -> IpAddr {
  match ip.to_canonical() {
    IpAddr::V4(ip) => IpAddr::V4(ip),
    IpAddr::V6(ip) => IpAddr::V6(ipv6_prefix(ip, IPV6_PREFIX_LEN)),
  }
}

fn ipv6_prefix(ip: Ipv6Addr, len: u32) -> Ipv6Addr {
  let mask = u128::MAX << (128 - len);
  Ipv6Addr::from_bits(ip.to_bits() & mask)
}

/// The buckets a start from `ip` takes from, with their limit: the
/// client's, and for IPv6 its `/48`'s.
fn buckets(ip: IpAddr, limit: u32) -> Vec<(BucketKey, u32)> {
  match client_key(ip) {
    IpAddr::V4(ip) => vec![((IpAddr::V4(ip), 32), limit)],
    IpAddr::V6(ip) => vec![
      ((IpAddr::V6(ip), IPV6_PREFIX_LEN), limit),
      (
        (
          IpAddr::V6(ipv6_prefix(ip, IPV6_SITE_PREFIX_LEN)),
          IPV6_SITE_PREFIX_LEN,
        ),
        limit.saturating_mul(IPV6_SITE_MULTIPLIER),
      ),
    ],
  }
}

#[cfg(test)]
mod tests {
  use std::net::Ipv4Addr;

  use super::*;

  const SECS_60: Duration = Duration::from_secs(60);
  const A: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));
  const B: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2));

  fn v6(ip: &str) -> IpAddr {
    ip.parse().unwrap()
  }

  #[test]
  fn login_start_routes() {
    for (path, flow) in [
      ("/oidc/login", Some(Flow::Login)),
      ("/github/login", Some(Flow::Login)),
      ("/google/link", Some(Flow::Link)),
      ("/external/my-provider/login", Some(Flow::Login)),
      ("/external/my-provider/link", Some(Flow::Link)),
      // The callbacks redeem a started login, they start none.
      ("/oidc/callback", None),
      ("/external/my-provider/callback", None),
      ("/external//login", None),
      ("/external/login", None),
      ("/other/login", None),
      ("/login/LoginLocalUser", None),
      ("/manage/BeginExternalLoginLink", None),
      ("/token", None),
      ("oidc/login", None),
      ("/oidc/login/extra", None),
    ] {
      assert_eq!(login_start(path), flow, "{path}");
    }
  }

  #[test]
  fn manage_routes() {
    use ManageRoute::*;
    for (path, route) in [
      ("/manage", Some(Body)),
      ("/manage/", Some(Body)),
      (
        "/manage/BeginTotpEnrollment",
        Some(Variant(String::from("BeginTotpEnrollment"))),
      ),
      // Decoded as the route's `Path` does.
      (
        "/manage/BeginTotp%45nrollment",
        Some(Variant(String::from("BeginTotpEnrollment"))),
      ),
      ("/manage/Begin/TotpEnrollment", None),
      ("/managed", None),
      ("/login/LoginLocalUser", None),
      ("/oidc/login", None),
    ] {
      assert_eq!(manage_route(path), route, "{path}");
    }
  }

  #[test]
  fn session_starts_by_request_type() {
    for request_type in SESSION_STARTS {
      assert!(starts_session(request_type));
    }
    for request_type in [
      "GetUserId",
      "ConfirmTotpEnrollment",
      "begintotpenrollment",
      "",
    ] {
      assert!(!starts_session(request_type), "{request_type}");
    }
    assert_eq!(
      request_type(
        br#"{"type":"BeginPasskeyEnrollment","params":{}}"#
      )
      .as_deref(),
      Some("BeginPasskeyEnrollment")
    );
    assert_eq!(
      request_type(br#"{"params":{},"type":"GetUserId"}"#).as_deref(),
      Some("GetUserId")
    );
    // Rejected as the auth server's parsing does, so nothing
    // passes here as another request than the auth server sees.
    for body in [
      &br#"{"type":"GetUserId","type":"BeginTotpEnrollment"}"#[..],
      br#"{"type":1}"#,
      br#"not json"#,
      br#""#,
    ] {
      assert_eq!(request_type(body), None);
    }
  }

  /// Each user has their own bucket of [USER_SESSION_START_LIMIT].
  #[test]
  fn session_starts_are_limited_per_user() {
    let limiter = StartLimiter::<String>::new(
      USER_SESSION_START_LIMIT,
      SECS_60,
      100,
    );
    let now = Instant::now();
    let user = |id: &str| String::from(id);
    for _ in 0..USER_SESSION_START_LIMIT {
      limiter.take_key_at(user("a"), now).unwrap();
    }
    assert_eq!(
      limiter.take_key_at(user("a"), now),
      Err(Duration::from_secs(6))
    );
    limiter.take_key_at(user("b"), now).unwrap();
    limiter
      .take_key_at(user("a"), now + Duration::from_secs(6))
      .unwrap();
    let disabled = StartLimiter::<String>::new(0, SECS_60, 100);
    assert!(!disabled.enabled());
    for _ in 0..100 {
      disabled.take_key_at(user("a"), now).unwrap();
    }
  }

  #[test]
  fn clients_are_keyed_by_ipv4_or_ipv6_64() {
    assert_eq!(client_key(A), A);
    // IPv4-mapped IPv6 is the IPv4 client.
    assert_eq!(client_key(v6("::ffff:203.0.113.1")), A);
    assert_eq!(
      client_key(v6("2001:db8:1:2:aaaa:bbbb:cccc:dddd")),
      v6("2001:db8:1:2::")
    );
    assert_eq!(
      client_key(v6("2001:db8:1:2::1")),
      client_key(v6("2001:db8:1:2:ffff::"))
    );
    assert_ne!(
      client_key(v6("2001:db8:1:2::1")),
      client_key(v6("2001:db8:1:3::1"))
    );
  }

  #[test]
  fn a_burst_of_limit_starts_then_one_per_refill() {
    let limiter = StartLimiter::new(30, SECS_60, 100);
    let now = Instant::now();
    for _ in 0..30 {
      limiter.take_at(A, now).unwrap();
    }
    // The 31st waits for one start to refill (60s / 30).
    assert_eq!(limiter.take_at(A, now), Err(Duration::from_secs(2)));
    assert_eq!(
      limiter.take_at(A, now + Duration::from_secs(1)),
      Err(Duration::from_secs(1))
    );
    // Refused starts use up nothing.
    limiter.take_at(A, now + Duration::from_secs(2)).unwrap();
    assert!(
      limiter.take_at(A, now + Duration::from_secs(2)).is_err()
    );
    // Other clients have their own bucket.
    limiter.take_at(B, now).unwrap();
    // After a whole window the bucket is full again.
    let later = now + Duration::from_secs(62);
    for _ in 0..30 {
      limiter.take_at(A, later).unwrap();
    }
    assert!(limiter.take_at(A, later).is_err());
  }

  /// The addresses of one IPv6 `/64` share a bucket.
  #[test]
  fn ipv6_clients_share_their_64() {
    let limiter = StartLimiter::new(2, SECS_60, 100);
    let now = Instant::now();
    limiter.take_at(v6("2001:db8::1"), now).unwrap();
    limiter.take_at(v6("2001:db8::2"), now).unwrap();
    assert!(limiter.take_at(v6("2001:db8::ffff:3"), now).is_err());
    limiter.take_at(v6("2001:db8:0:1::1"), now).unwrap();
  }

  /// The `/64`s of a `/48` share a bucket of 16 times the limit,
  /// on top of their own.
  #[test]
  fn ipv6_48s_share_a_larger_bucket() {
    let limiter = StartLimiter::new(2, SECS_60, 1000);
    let now = Instant::now();
    let in_48 = |i: u16| v6(&format!("2001:db8:1:{i:x}::1"));
    for i in 0..16 {
      limiter.take_at(in_48(i), now).unwrap();
      limiter.take_at(in_48(i), now).unwrap();
      // Each /64 has its own limit.
      assert!(limiter.take_at(in_48(i), now).is_err());
    }
    // The /48 used its 32: another /64 in it waits for a refill
    // (60s / 32), others don't.
    assert_eq!(limiter.take_at(in_48(16), now), Err(SECS_60 / 32));
    limiter.take_at(v6("2001:db8:2::1"), now).unwrap();
    // IPv4 clients only have their own.
    for i in 0..100u32 {
      let ip = IpAddr::V4(Ipv4Addr::from_bits(0x0a00_0000 + i));
      limiter.take_at(ip, now).unwrap();
    }
  }

  /// A start the `/48` refuses uses up nothing of the `/64`'s
  /// bucket, and the other way around.
  #[test]
  fn refused_starts_take_from_no_bucket() {
    let limiter = StartLimiter::new(1, SECS_60, 1000);
    let now = Instant::now();
    limiter.take_at(v6("2001:db8::1"), now).unwrap();
    // The /64 refuses: its /48 keeps 15 of 16.
    for _ in 0..10 {
      assert!(limiter.take_at(v6("2001:db8::1"), now).is_err());
    }
    for i in 1..16u16 {
      limiter
        .take_at(v6(&format!("2001:db8:0:{i:x}::1")), now)
        .unwrap();
    }
    assert!(limiter.take_at(v6("2001:db8:0:ff::1"), now).is_err());
  }

  #[test]
  fn zero_disables() {
    let now = Instant::now();
    for limiter in [
      StartLimiter::new(0, SECS_60, 100),
      StartLimiter::new(30, Duration::ZERO, 100),
    ] {
      for _ in 0..1000 {
        limiter.take_at(A, now).unwrap();
      }
      assert!(limiter.clients().is_empty());
    }
  }

  /// The map never holds more than `max_clients`: clients whose
  /// bucket is full again go first, then those closest to it.
  #[test]
  fn clients_are_bounded_evicting_the_least_limited() {
    let limiter = StartLimiter::new(3, SECS_60, 10);
    let now = Instant::now();
    // A client which used its whole bucket, at the start.
    for _ in 0..3 {
      limiter.take_at(A, now).unwrap();
    }
    let client = |i: u32| IpAddr::V4(Ipv4Addr::from_bits(i));
    for i in 1..=100u32 {
      let at = now + Duration::from_millis(u64::from(i));
      limiter.take_at(client(i), at).unwrap();
      assert!(limiter.clients().len() <= 10, "{i}");
    }
    // The most limited client is still limited.
    assert!(
      limiter
        .take_at(A, now + Duration::from_millis(200))
        .is_err()
    );
    // The most recent clients are kept, the earliest were evicted.
    let clients = limiter.clients();
    assert!(clients.contains_key(&(client(100), 32)));
    assert!(!clients.contains_key(&(client(1), 32)));
    drop(clients);

    // Once their buckets are full again, they are dropped first.
    let later = now + SECS_60 * 2;
    for i in 1000..1009u32 {
      limiter.take_at(client(i), later).unwrap();
    }
    assert!(limiter.clients().len() <= 10);
    assert!(!limiter.clients().contains_key(&(A, 32)));
  }

  #[tokio::test]
  async fn refused_starts_answer_429_or_go_back_to_the_login_page() {
    let res = too_many_starts(Duration::from_millis(1500), None);
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.headers()[header::RETRY_AFTER], "2");
    let body =
      axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let error: Serror = serde_json::from_slice(&body).unwrap();
    assert_eq!(
      error.error,
      "Too many logins started from this address. Try again in 2 seconds."
    );

    let res = too_many_starts(
      Duration::from_secs(3),
      Some((
        "https://komodo.example.com/login?disableAutoLogin=true",
        "login_error",
      )),
    );
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(
      res.headers()[header::LOCATION],
      "https://komodo.example.com/login?disableAutoLogin=true&login_error=\
      Too%20many%20logins%20started%20from%20this%20address.%20Try%20again%20in%203%20seconds."
    );
    let res = too_many_starts(
      Duration::from_secs(3),
      Some(("https://komodo.example.com/profile", "link_error")),
    );
    assert!(
      res.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .starts_with(
          "https://komodo.example.com/profile?link_error=Too%20many"
        )
    );

    assert_eq!(retry_secs(Duration::from_secs(3)), 3);
    assert_eq!(retry_secs(Duration::ZERO), 1);
  }

  /// Browser requests which aren't a navigation to the route (eg.
  /// an image on another site) are refused, others go through.
  #[test]
  fn embedded_requests_are_recognized() {
    let request = |headers: &[(&'static str, &'static str)]| {
      let mut map = axum::http::HeaderMap::new();
      for (name, value) in headers {
        map.insert(*name, HeaderValue::from_static(value));
      }
      embedded_request(&map)
    };
    // Not a browser, or one not sending them (plain http).
    assert!(!request(&[]));
    // Clicking login in the app, or opening a bookmark.
    for site in ["same-origin", "none"] {
      assert!(!request(&[
        ("sec-fetch-site", site),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-dest", "document"),
      ]));
    }
    // The app navigating a frame it is shown in.
    assert!(!request(&[
      ("sec-fetch-site", "same-origin"),
      ("sec-fetch-mode", "navigate"),
      ("sec-fetch-dest", "iframe"),
    ]));
    // A link from another site, or the UI dev server.
    for site in ["cross-site", "same-site"] {
      assert!(!request(&[
        ("sec-fetch-site", site),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-dest", "document"),
      ]));
    }
    // Another site loading it as an image, with fetch, or in a frame.
    for (mode, dest) in [
      ("no-cors", "image"),
      ("cors", "empty"),
      ("no-cors", "script"),
      ("navigate", "iframe"),
    ] {
      for site in ["cross-site", "same-site"] {
        assert!(
          request(&[
            ("sec-fetch-site", site),
            ("sec-fetch-mode", mode),
            ("sec-fetch-dest", dest),
          ]),
          "{site} {mode} {dest}"
        );
      }
    }
    assert_eq!(embedded_refused().status(), StatusCode::FORBIDDEN);
  }

  #[test]
  fn browsers_are_recognized() {
    let mut headers = axum::http::HeaderMap::new();
    assert!(!accepts_html(&headers));
    headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    assert!(!accepts_html(&headers));
    headers.insert(
      header::ACCEPT,
      HeaderValue::from_static(
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
      ),
    );
    assert!(accepts_html(&headers));
  }
}
