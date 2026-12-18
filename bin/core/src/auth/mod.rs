use std::{
  net::IpAddr,
  str::FromStr,
  sync::{Arc, LazyLock},
  time::Duration,
};

use anyhow::{Context as _, anyhow};
use async_timing_util::{Timelength, get_timelength_in_ms};
use database::{
  bson::{doc, oid::ObjectId},
  mungos::by_id::update_one_by_id,
};
use komodo_client::entities::{
  komodo_timestamp,
  user::{NewUserParams, User, UserConfig, admin_service_user},
};
use mogh_auth_client::config::{
  ExternalLoginProvider, PostQuantumSignatures, TrustedIssuer,
};
use mogh_auth_server::{
  AcceptedSignature, AuthImpl, CredentialChange, DynFuture, Login,
  RequestAuthentication,
  api_key::{StoredApiKey, StoredSigningKey},
  login_start::LoginStartLimiter,
  middleware::get_key_user_id,
  passkey::Passkey,
  provider::{
    external::ExternalLoginInfo,
    jwt::JwtProvider,
    passkey::PasskeyProvider,
    workload::{WorkloadAccess, WorkloadIdentity},
  },
  rand::random_string,
  replay::SeenSignatures,
  user::BoxAuthUser,
};
use mogh_error::{AddStatusCode, AddStatusCodeError, StatusCode};
use mogh_rate_limit::RateLimiter;

use crate::{
  config::core_config,
  encryption::{
    self, USER_PASSKEY, USER_TOTP_RECOVERY_CODES, USER_TOTP_SECRET,
  },
  helpers::{
    query::{find_user, get_user},
    status::is_duplicate_key_error,
    user::username_taken,
    validations::validate_password,
  },
  state::db_client,
};

pub mod api_key;
mod external;
mod login_provider;
mod trusted_issuer;
mod user;
mod workload;

pub mod action_key;
pub mod audit;
pub mod middleware;
pub mod session;
pub mod signing_key;
pub mod workload_access;

pub use action_key::ApiListener;
pub use login_provider::check_static_provider_urls;
pub use user::AuthUser;

/// The example `jwt_secret` of the `compose.env` bundled before v2.4.
const EXAMPLE_JWT_SECRET: &str = "a_random_jwt_secret";

/// The provider of the app tokens, built from `jwt_secret` with
/// `JwtProvider::try_new`: a configured secret under 32 bytes is
/// refused, and Core doesn't start ([check_jwt_provider]). Anyone who
/// knows the secret, or guesses it offline from any token they got,
/// can issue tokens for any user.
static JWT_PROVIDER: LazyLock<anyhow::Result<JwtProvider>> =
  LazyLock::new(|| {
    let config = core_config();
    let ttl_ms = get_timelength_in_ms(
      config.jwt_ttl.to_string().parse().unwrap_or_else(|e| {
        warn!(
          "Failed to parse 'jwt_ttl' | Using default of 1-day | {e:?}"
        );
        Timelength::OneDay
      }),
    );
    jwt_provider(&config.jwt_secret, ttl_ms)
  });

/// The refusal of a configured `jwt_secret` under 32 bytes, which
/// stops Core at startup like other bad config: called before anything
/// issues or checks a token.
pub fn check_jwt_provider() -> anyhow::Result<()> {
  match JWT_PROVIDER.as_ref() {
    Ok(_) => Ok(()),
    // The error names the minimum and the length, never the secret.
    Err(e) => Err(anyhow!("{e:#}")),
  }
}

fn jwt_provider(
  configured: &str,
  ttl_ms: u128,
) -> anyhow::Result<JwtProvider> {
  let secret = if configured.is_empty() {
    // Logins don't survive a restart, as documented.
    random_string(40)
  } else if configured == EXAMPLE_JWT_SECRET {
    error!(
      "'jwt_secret' (KOMODO_JWT_SECRET) is the example value \
      from the example compose.env, which anyone can issue tokens with. It \
      is not used: Core uses a random secret instead, so logins \
      don't survive a restart. Set it \
      to a random secret of at least 32 bytes, eg. \
      'openssl rand -hex 32'."
    );
    random_string(40)
  } else {
    configured.to_string()
  };
  // Fixed app-specific iss / aud claims. Note this is a
  // one-time forced re-login when upgrading from JWTs
  // issued without these claims.
  Ok(
    JwtProvider::try_new(secret.as_bytes(), ttl_ms)?
      .with_iss("Komodo")
      .with_aud("Komodo"),
  )
}

/// The startup check of the settings the general and the local login
/// limiters are built from ([GENERAL_RATE_LIMITER],
/// [LOCAL_LOGIN_RATE_LIMITER]). With `auth_rate_limit_disabled` the
/// limiters are off, and the other two settings count for nothing.
/// Else:
///
/// - Zero `auth_rate_limit_max_attempts` refuses every authentication
///   attempt, locking the instance out: an `Err`, which stops Core (in
///   2.3 the same setting refused every login, so no working install
///   has it).
/// - A zero `auth_rate_limit_window_seconds` forgets every failure at
///   once: the limiters are off in effect, while the config says they
///   are on. The warning, logged once at startup. Core still starts,
///   as it did with it before.
pub fn check_auth_rate_limit(
  disabled: bool,
  max_attempts: u16,
  window_seconds: u64,
) -> anyhow::Result<Option<&'static str>> {
  if disabled {
    return Ok(None);
  }
  if max_attempts < 1 {
    return Err(anyhow!(
      "must be at least 1 (use 'auth_rate_limit_disabled' to turn \
      the limiter off)"
    ));
  }
  if window_seconds < 1 {
    return Ok(Some(
      "The auth rate limiter is off in effect: \
      'auth_rate_limit_window_seconds' \
      (KOMODO_AUTH_RATE_LIMIT_WINDOW_SECONDS) is 0, which forgets \
      every failed attempt at once, so passwords, 2fa codes and api \
      key secrets can be guessed without a limit. Set a window of at \
      least 1 second to limit them, or 'auth_rate_limit_disabled' \
      (KOMODO_AUTH_RATE_LIMIT_DISABLED) to turn the limiter off on \
      purpose.",
    ));
  }
  Ok(None)
}

pub static GENERAL_RATE_LIMITER: LazyLock<Arc<RateLimiter>> =
  LazyLock::new(|| {
    let config = core_config();
    RateLimiter::new(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts as usize,
      Duration::from_secs(config.auth_rate_limit_window_seconds),
    )
  });

/// The external login starts per client ip, and the login sessions
/// per user, see `auth_login_start_limit`: off with
/// `auth_rate_limit_disabled`, or a limit or window of `0`.
static LOGIN_START_LIMITER: LazyLock<LoginStartLimiter> =
  LazyLock::new(|| {
    let config = core_config();
    login_start_limiter(
      config.auth_rate_limit_disabled,
      config.auth_login_start_limit,
      config.auth_login_start_window_seconds,
    )
  });

fn login_start_limiter(
  rate_limit_disabled: bool,
  limit: u32,
  window_seconds: u64,
) -> LoginStartLimiter {
  let client_limit = if rate_limit_disabled { 0 } else { limit };
  // The per user limit goes with the client limit.
  let user_limit = if client_limit == 0 {
    0
  } else {
    LoginStartLimiter::DEFAULT_USER_LIMIT
  };
  LoginStartLimiter::new(
    client_limit,
    user_limit,
    Duration::from_secs(window_seconds),
  )
}

static LOCAL_LOGIN_RATE_LIMITER: LazyLock<Arc<RateLimiter>> =
  LazyLock::new(|| {
    let config = core_config();
    RateLimiter::new(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts as usize,
      Duration::from_secs(config.auth_rate_limit_window_seconds),
    )
  });

/// Who request credentials authenticate as, and with what
/// ([resolve_credential]). A connection which outlives its login (the
/// websockets) checks it again while open ([check_credential]).
#[derive(Debug, Clone, PartialEq)]
pub enum Credential {
  /// The user on the database with this `id`, by a login token: its
  /// login `session` ([session::check]).
  Session {
    id: String,
    session: session::Session,
  },
  /// The user on the database with this `id`, by an api key (its
  /// public `key`), from the client `ip` the key's whitelist accepted:
  /// a connection opened with it checks the whitelist against it again
  /// ([check_credential]).
  ApiKey { id: String, key: String, ip: IpAddr },
  /// The user on the database with this `id`, by a request signed
  /// with a signing key (its `public_key`, see [signing_key]), from
  /// the client `ip`, as for an api key. `post_quantum` is the
  /// fingerprint of the post-quantum key the request was signed with
  /// too (`None` for the Ed25519 key alone): a connection opened with
  /// it checks it against the key's enrollment again.
  SigningKey {
    id: String,
    public_key: String,
    post_quantum: Option<String>,
    ip: IpAddr,
  },
  /// A running Action ([action_key]) by its `key`, which
  /// authenticates as the built in Action user, never loaded from the
  /// database. Only accepted on the Action listener
  /// ([ApiListener::Action]).
  Action { key: String },
}

impl Credential {
  /// The id of the database user, `None` for the Action user.
  pub fn user_id(&self) -> Option<&str> {
    match self {
      Credential::Session { id, .. }
      | Credential::ApiKey { id, .. }
      | Credential::SigningKey { id, .. } => Some(id),
      Credential::Action { .. } => None,
    }
  }
}

/// For a connection which outlives its login (a websocket): whether
/// the credential which opened it still authenticates, besides the
/// user it names ([session::check], the user checks). Refused once a
/// login token expired (its `exp`), an api key or signing key was
/// disabled, deleted or expired, or its cidr whitelist no longer
/// accepts the ip the connection came from ([api_key::usable]), a
/// signing key's enrollment no longer takes the signature the
/// connection was opened with ([signing_key::usable]), or an
/// Action's run ended (its credential dropped): an attacker holding a
/// leaked one keeps no open shell or update stream after the owner
/// disables or deletes the key, or narrows its whitelist to hold it
/// to other source ips. A deleted key costs one indexed query.
pub async fn check_credential(
  credential: &Credential,
) -> anyhow::Result<()> {
  match credential {
    Credential::Session { session, .. } => {
      if session.expires <= unix_seconds() {
        return Err(anyhow!("The login has expired. Log in again."));
      }
    }
    Credential::ApiKey { key, ip, .. } => {
      let api_key = api_key::find_api_key(key).await?;
      if !api_key.is_some_and(|key| api_key::usable(&key, *ip)) {
        return Err(anyhow!(
          "The api key was disabled or deleted, has expired, \
          or no longer accepts this connection's ip"
        ));
      }
    }
    Credential::SigningKey {
      public_key,
      post_quantum,
      ip,
      ..
    } => {
      let signing_key =
        signing_key::find_signing_key(public_key).await?;
      let policy =
        KomodoAuthImpl.signing_key_post_quantum_signatures();
      if !signing_key.is_some_and(|key| {
        signing_key::usable(
          &key,
          *ip,
          post_quantum.as_deref(),
          policy,
        )
      }) {
        return Err(anyhow!(
          "The signing key was disabled or deleted, has expired, \
          no longer accepts this connection's ip, or was enrolled \
          with its post-quantum key since (sign with both keys)"
        ));
      }
    }
    Credential::Action { key } => {
      if !action_key::is_running(key) {
        return Err(anyhow!("The Action run has ended"));
      }
    }
  }
  Ok(())
}

fn unix_seconds() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|since| since.as_secs())
    .unwrap_or_default()
}

/// Authenticates the request credentials, without loading the user.
///
/// On the public listener ([ApiListener::Public]):
///
/// - Jwt: validated (signature, expiry, iss / aud). An authentic
///   token which only expired is refused uncounted (the auth server's
///   jwt provider).
/// - Api key: one on the database ([KomodoAuthImpl::find_api_key]),
///   which the auth server authenticates (`get_key_user_id`, through
///   its default `get_api_key`): the key enabled and unexpired (a
///   disabled or expired key is refused before its secret is checked,
///   uncounted whatever the secret: it costs no bcrypt, and its owner
///   turned it off rather than someone guessing), then the secret
///   bcrypt verified, and the api key cidr whitelist enforced against
///   `ip`. A running Action's key is
///   refused up front, with the `401` of any key which doesn't
///   authenticate.
/// - Public key (a request signed with a signing key, whose
///   signature the auth server verified with it): a signing key on
///   the database ([KomodoAuthImpl::find_signing_key]), which the
///   auth server authenticates (`get_key_user_id`, through its
///   default `get_signing_key`): the key enabled and unexpired
///   (refused uncounted otherwise, as an api key), the post-quantum
///   key the request was signed with compared with the key's
///   enrollment (`check_post_quantum_pin`, by
///   [KomodoAuthImpl::signing_key_post_quantum_signatures]), and the
///   key's cidr whitelist enforced against `ip`. The request is
///   refused a second time ([mogh_auth_server::replay], through
///   [KomodoAuthImpl::accept_signed_request]), once the user
///   authenticated. Then, where it is the first one its key signed
///   with both keys, it enrolls the key
///   ([KomodoAuthImpl::pin_signing_key_post_quantum]): a request
///   which is refused enrolls nothing, nor does one of a disabled
///   user which a route answers all the same
///   ([middleware::authenticate_session]).
///
/// A jwt or database key must name the id of a user on the
/// database ([is_credential_user_id]), never a built in admin user.
///
/// On the Action listener ([ApiListener::Action]) only a running
/// Action's api key ([action_key]) authenticates, see
/// [resolve_action_credential].
pub async fn resolve_credential(
  auth: RequestAuthentication,
  ip: IpAddr,
  listener: ApiListener,
) -> mogh_error::Result<Credential> {
  if listener == ApiListener::Action {
    return resolve_action_credential(auth);
  }
  let credential = match auth {
    RequestAuthentication::Jwt(jwt) => {
      let claims = KomodoAuthImpl
        .jwt_provider()
        .decode_claims(&jwt)
        .status_code(StatusCode::UNAUTHORIZED)?;
      let session =
        session::Session::new(&jwt, claims.iat, claims.exp);
      Credential::Session {
        id: claims.sub,
        session,
      }
    }
    RequestAuthentication::ApiKey { key, secret } => {
      // Never accepted on this listener, so never looked up on the
      // database either.
      if action_key::is_running(&key) {
        return Err(
          anyhow!("Invalid user credentials")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }
      let auth = RequestAuthentication::ApiKey {
        key: key.clone(),
        secret,
      };
      let id = get_key_user_id(&KomodoAuthImpl, auth, ip).await?;
      Credential::ApiKey { id, key, ip }
    }
    RequestAuthentication::PublicKey(signed_by) => {
      let auth = RequestAuthentication::PublicKey(signed_by.clone());
      let id = get_key_user_id(&KomodoAuthImpl, auth, ip).await?;
      Credential::SigningKey {
        id,
        public_key: signed_by.public_key,
        post_quantum: signed_by.post_quantum,
        ip,
      }
    }
  };
  // Whichever credential named it, the user id must be one of a
  // user on the database, never a built in admin.
  if let Some(user_id) = credential.user_id() {
    check_credential_user_id(user_id)?;
  }
  Ok(credential)
}

/// The credential of a request on the Action listener, which the
/// scripts of Action runs are pointed at: a running Action's api key
/// (`401` for any other key, never looked up on the database).
/// Anything else is refused (`403`): no user's login, api key or
/// signing key is needed there, the listener exists for Action runs
/// only.
fn resolve_action_credential(
  auth: RequestAuthentication,
) -> mogh_error::Result<Credential> {
  match auth {
    RequestAuthentication::ApiKey { key, secret } => {
      action_key::authenticate(&key, &secret)?;
      Ok(Credential::Action { key })
    }
    RequestAuthentication::Jwt(_)
    | RequestAuthentication::PublicKey(_) => Err(
      anyhow!(
        "The Action listener only accepts the credentials \
        of running Actions"
      )
      .status_code(StatusCode::FORBIDDEN),
    ),
  }
}

/// Whether a user id named by a credential (a jwt subject, the owner
/// of an api key or signing key) is the id of a user on the
/// database. So a token signed with a leaked or guessed secret, or a
/// key record written to the database by other means, can't name a
/// built in admin user (eg. `System`, which [find_user] resolves),
/// or a user by username.
fn is_credential_user_id(user_id: &str) -> bool {
  ObjectId::from_str(user_id).is_ok()
    && admin_service_user(user_id).is_none()
}

/// Refuses (401) a credential naming a user id which isn't
/// [is_credential_user_id].
fn check_credential_user_id(user_id: &str) -> mogh_error::Result<()> {
  if is_credential_user_id(user_id) {
    Ok(())
  } else {
    Err(
      anyhow!("Invalid user credentials")
        .status_code(StatusCode::UNAUTHORIZED),
    )
  }
}

/// Authenticates the requests of `router` with the auth server's
/// `authenticate_request` ([KomodoAuthImpl::handle_request_authentication]).
/// Every router of authenticated requests goes through this.
///
/// Its failures count against the auth rate limit, except the
/// refusals which are no guesses, marked uncounted: an ended login
/// session ([session::SessionEnded]), a workload user whose trusted
/// issuer is out of sync ([workload_access::OutOfSync]) or whose rule
/// was disabled or removed ([workload_access::Revoked]), a disabled
/// user ([middleware::user_not_enabled]), and server errors.
pub fn authenticated<const REQUIRE_USER_ENABLED: bool>(
  router: axum::Router,
) -> axum::Router {
  router.layer(axum::middleware::from_fn(
    mogh_auth_server::middleware::authenticate_request::<
      KomodoAuthImpl,
      REQUIRE_USER_ENABLED,
    >,
  ))
}

/// A server error (eg. the database unreachable) while authenticating
/// a request, whose caller isn't known yet: logged, and answered
/// with a bare 500, without the details (which can name internal
/// hosts).
pub fn authentication_failed(e: anyhow::Error) -> mogh_error::Error {
  error!("Failed to authenticate request | {e:#}");
  anyhow!("Failed to authenticate request").into()
}

/// The hosts requests signed with a signing key are accepted for:
/// the host of `host` and of each `extra_hosts` entry, as a client
/// signs it (mogh_auth_client's `url_host`). An error names an
/// entry no host can be read from (it has no scheme, or is no
/// http(s) url): requests signed for it are refused (`401`), so
/// startup warns about it ([crate::main]).
pub fn check_signed_request_hosts() -> anyhow::Result<Vec<String>> {
  mogh_auth_server::middleware::check_signed_request_hosts(
    &KomodoAuthImpl,
  )
}

/// Whether a change of how the user logs in ends the user's other
/// login sessions ([KomodoAuthImpl]'s `credentials_changed`). Every
/// change does which a user makes to shut someone out: someone
/// changing the password or 2FA because a token leaked expects it to
/// stop working, removing a linked login is how a user takes back
/// access an attacker linked (K1-15), and turning off the 2FA skip of
/// external logins makes a provider login alone no longer enough, so
/// a session from such a login (a leaked provider account or ID
/// token) ends. Turning the skip on only makes logins weaker: no
/// session has to end for it.
fn ends_other_sessions(change: &CredentialChange) -> bool {
  // Exhaustive: a new kind of change is a decision to make here.
  match change {
    CredentialChange::Password
    | CredentialChange::TotpEnrolled
    | CredentialChange::TotpUnenrolled
    | CredentialChange::PasskeyEnrolled
    | CredentialChange::PasskeyUnenrolled
    | CredentialChange::LocalLoginUnlinked
    | CredentialChange::ExternalLoginUnlinked { .. } => true,
    CredentialChange::ExternalSkip2faChanged {
      external_skip_2fa,
    } => !external_skip_2fa,
  }
}

/// Loads the user a credential (or a login in progress) names.
/// A user deleted since no longer authenticates (401). Failing to
/// query it is [authentication_failed], not a refused credential.
///
/// A workload user must also still be granted access by its trusted
/// issuer rule, see [workload_access::check_workload_user].
pub async fn get_credential_user(
  user_id: &str,
) -> mogh_error::Result<User> {
  // Backstop for every caller: [find_user] resolves the reserved ids
  // of the built in admin users, which a credential never names.
  check_credential_user_id(user_id)?;
  let user = find_user(user_id)
    .await
    .map_err(authentication_failed)?
    .context("Invalid user credentials")
    .status_code(StatusCode::UNAUTHORIZED)?;
  workload_access::check_workload_user(&user).await?;
  Ok(user)
}

/// Serializes the sign ups made while no user exists: each would
/// make its user the first super admin.
static FIRST_USER_LOCK: tokio::sync::Mutex<()> =
  tokio::sync::Mutex::const_new(());

/// For a sign up the auth server let through as the first user (no
/// users existed when it checked): takes the first user lock, and
/// checks again under it, as a concurrent sign up may have created the
/// first user since. Returns the guard, to hold over the insert, and
/// whether this sign up still creates the first user. Within one Core
/// process, set `init_admin_username` to rule the race out entirely.
async fn first_user_sign_up(
  no_users_exist: bool,
) -> mogh_error::Result<(
  Option<tokio::sync::MutexGuard<'static, ()>>,
  bool,
)> {
  if !no_users_exist {
    return Ok((None, false));
  }
  let guard = FIRST_USER_LOCK.lock().await;
  let no_users_exist = KomodoAuthImpl.no_users_exist().await?;
  Ok((Some(guard), no_users_exist))
}

/// The refusal of a sign up which was only let through as the first
/// user, after another sign up became the first user.
fn registration_disabled() -> mogh_error::Error {
  anyhow!("User registration is disabled")
    .status_code(StatusCode::FORBIDDEN)
}

/// The error of writing a username: inserting a new user (a sign up)
/// or renaming one. The auth server checked the name was free, but
/// two sign ups (or renames) of the same name at the same time both
/// pass that check, and the unique index on the username refuses the
/// later write: that is answered `taken` (a `409`), not a `500`.
/// Any other error is a server error, with `context`.
fn username_write_error(
  e: impl Into<anyhow::Error>,
  context: &'static str,
  taken: impl FnOnce() -> mogh_error::Error,
) -> mogh_error::Error {
  let e = e.into();
  if is_duplicate_key_error(&e) {
    taken()
  } else {
    e.context(context).into()
  }
}

/// Loads the user with decrypted 2fa credentials for the auth server.
async fn load_auth_user(
  user: User,
) -> mogh_error::Result<BoxAuthUser> {
  let user_id = user.id.clone();
  let user = AuthUser::load(user)
    .inspect_err(|e| {
      error!("Failed to load credentials of user {user_id} | {e:#}")
    })
    .context(
      "Failed to load the users credentials. \
      An admin can reset the users 2fa if this persists.",
    )
    .status_code(StatusCode::INTERNAL_SERVER_ERROR)?;
  Ok(Box::new(user) as BoxAuthUser)
}

/// The user a local login names (`find_user_with_username`), as the
/// database `found` it, loaded for the auth server: `None` when there
/// is none. A failed query is answered "Failed to query database for
/// user" (what the `/auth` routes show of it, the driver's message
/// can name the database host), a user whose 2fa credentials can't
/// be decrypted with [load_auth_user]'s hint.
pub(crate) async fn login_user(
  found: database::mungos::mongodb::error::Result<Option<User>>,
) -> mogh_error::Result<Option<BoxAuthUser>> {
  let Some(user) =
    found.context("Failed to query database for user")?
  else {
    return Ok(None);
  };
  load_auth_user(user).await.map(Some)
}

/// Runs the startup maintenance of the auth state:
/// the workload users of the trusted issuers, and the links
/// to login providers which no longer exist. Failures are logged,
/// and the workload users which failed to sync are refused until
/// a background retry syncs them ([workload_access::sync_on_startup]).
pub async fn startup_checks() {
  workload_access::sync_on_startup().await;
  prune_orphan_links().await;
}

/// Removes users links to stored login providers which no longer
/// exist (eg. deleted directly on the database). The links to the
/// providers of the Core config (reserved ids) are always kept,
/// they are only missing while the provider is disabled.
async fn prune_orphan_links() {
  let stored = match login_provider::list_providers().await {
    Ok(stored) => stored,
    Err(e) => {
      warn!(
        "Failed to list login providers to prune user links | {:#}",
        e.error
      );
      return;
    }
  };
  let provider_ids = match db_client()
    .users
    .distinct("external_logins.provider_id", doc! {})
    .await
  {
    Ok(ids) => ids,
    Err(e) => {
      warn!("Failed to query user login providers | {e:#}");
      return;
    }
  };
  for provider_id in provider_ids {
    let Some(provider_id) = provider_id.as_str() else {
      continue;
    };
    if login_provider::is_reserved_id(provider_id)
      || stored.iter().any(|provider| provider.id == provider_id)
    {
      continue;
    }
    match login_provider::remove_provider_links(provider_id).await {
      Ok(count) => info!(
        "Removed {count} user link(s) to deleted login provider {provider_id}"
      ),
      Err(e) => warn!(
        "Failed to remove user links to deleted login provider {provider_id} | {e:#}"
      ),
    }
  }
}

pub struct KomodoAuthImpl;

/// The signed requests this Core process accepted
/// ([KomodoAuthImpl]'s `accept_signed_request`), started in `main`
/// before Core serves: a request signed before, which the previous
/// Core process may have accepted, is refused for its time (the
/// client signs anew). Tests never start it.
pub static SEEN_SIGNATURES: SeenSignatures = SeenSignatures::new();

impl AuthImpl for KomodoAuthImpl {
  fn new() -> Self {
    Self
  }

  fn app_name(&self) -> &'static str {
    "Komodo"
  }

  fn host(&self) -> &str {
    &core_config().host
  }

  /// The other addresses requests signed with a signing key are
  /// accepted for (`extra_hosts`), see [Self::signing_keys_enabled].
  fn extra_hosts(&self) -> &[String] {
    &core_config().extra_hosts
  }

  fn post_link_redirect(&self) -> &str {
    static POST_LINK_REDIRECT: LazyLock<String> =
      LazyLock::new(|| format!("{}/profile", core_config().host));
    &POST_LINK_REDIRECT
  }

  fn external_login_error_redirect(&self) -> Option<&str> {
    // 'disableAutoLogin' stops an auto redirect
    // to the provider from looping on the error.
    static LOGIN_ERROR_REDIRECT: LazyLock<String> =
      LazyLock::new(|| {
        format!("{}/login?disableAutoLogin=true", core_config().host)
      });
    Some(&LOGIN_ERROR_REDIRECT)
  }

  /// Measured from the login behind a session jwt: its `iat` for a
  /// password / 2fa / external login, and for a jwt from token
  /// exchange (`/auth/token`, `ExchangeExternalForJwt`) the provider's
  /// `auth_time` (else the provider token's `iat`), so exchanging an
  /// old provider token again is not a fresh login. Api keys and
  /// signing keys never pass it for the account requests.
  fn reauthentication_window_secs(&self) -> u64 {
    core_config().reauthentication_window_seconds
  }

  fn get_user(
    &self,
    user_id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<BoxAuthUser>>
  {
    Box::pin(async move {
      let user = get_credential_user(&user_id).await?;
      load_auth_user(user).await
    })
  }

  fn handle_request_authentication(
    &self,
    auth: RequestAuthentication,
    ip: IpAddr,
    require_user_enabled: bool,
    mut req: axum::extract::Request,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<axum::extract::Request>,
  > {
    Box::pin(async move {
      // Set by the Action listener's router only.
      let listener = ApiListener::of(req.extensions());
      let mut user = middleware::authenticate_user(
        auth,
        ip,
        listener,
        require_user_enabled,
      )
      .await?;
      // Sanitize the user for safety before
      // attaching to the request handlers.
      user.sanitize();
      req.extensions_mut().insert(user);
      Ok(req)
    })
  }

  /// Used by the auth management api, which loads the user after
  /// this ([AuthImpl::get_user], 401 for a deleted user) and refuses
  /// disabled users itself ([AuthUser]'s `is_enabled`: 403 for
  /// everything but `GetUserId`). The auth server keeps the user in
  /// the request's context, which the audit reads
  /// ([audit::record_update]).
  fn get_user_id_from_request_authentication(
    &self,
    auth: RequestAuthentication,
    ip: IpAddr,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async move {
      // The auth api is only served on the public listener.
      match resolve_credential(auth, ip, ApiListener::Public).await? {
        Credential::Session { id, session } => {
          // The auth server loads the user itself after this,
          // but not the session.
          let user = get_credential_user(&id).await?;
          session::check(&user, Some(&session))?;
          Ok(id)
        }
        Credential::ApiKey { id, .. }
        | Credential::SigningKey { id, .. } => Ok(id),
        // Never resolved on the public listener. The auth api manages
        // the callers own login and credentials, which the Action user
        // has none of.
        Credential::Action { .. } => Err(
          anyhow!("Action credentials can't use the auth api")
            .status_code(StatusCode::FORBIDDEN),
        ),
      }
    })
  }

  fn no_users_exist(
    &self,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<bool>> {
    Box::pin(async {
      // Workload users don't count, a token exchange
      // must never take the first users super admin.
      Ok(
        db_client()
          .users
          .find_one(doc! { "config.type": { "$ne": "Workload" } })
          .await
          .context("Failed to query database for users")?
          .is_none(),
      )
    })
  }

  fn locked_usernames(&self) -> &'static [String] {
    &core_config().lock_login_credentials_for
  }

  fn registration_disabled(&self) -> bool {
    core_config().disable_user_registration
  }

  fn local_registration_disabled(&self) -> bool {
    let config = core_config();
    config
      .disable_local_user_registration
      .unwrap_or(config.disable_user_registration)
  }

  fn external_registration_disabled(
    &self,
    provider: &ExternalLoginProvider,
  ) -> bool {
    let config = core_config();
    provider.registration_disabled
      || if provider.id == "oidc" && provider.slug.is_empty() {
        // The OIDC provider of the Core config.
        config
          .disable_oidc_user_registration
          .unwrap_or(config.disable_user_registration)
      } else {
        config.disable_user_registration
      }
  }

  // =========
  // = STATE =
  // =========

  /// Checked at startup ([check_jwt_provider]), before any request.
  fn jwt_provider(&self) -> &JwtProvider {
    JWT_PROVIDER
      .as_ref()
      .expect("The jwt provider is checked at startup")
  }

  fn passkey_provider(&self) -> Option<&PasskeyProvider> {
    static PASSKEY_PROVIDER: LazyLock<Option<PasskeyProvider>> =
      LazyLock::new(|| {
        PasskeyProvider::new(&core_config().host)
          .inspect_err(|e| {
            warn!("Invalid 'host' for passkey provider | {e:#}")
          })
          .ok()
      });
    PASSKEY_PROVIDER.as_ref()
  }

  fn general_rate_limiter(&self) -> &RateLimiter {
    &GENERAL_RATE_LIMITER
  }

  /// A refused external login start is sent back to the login page
  /// with the error (`external_login_error_redirect`), a refused
  /// session start of a logged in user answered `429`.
  fn login_start_limiter(&self) -> &LoginStartLimiter {
    &LOGIN_START_LIMITER
  }

  fn record_login(
    &self,
    login: Login,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      audit::record_login(login).await;
      Ok(())
    })
  }

  /// The changes of how the user logs in which end the user's other
  /// login sessions ([ends_other_sessions]), keeping the one which
  /// made it ([session]). Api keys and signing keys are separate
  /// credentials, untouched.
  fn credentials_changed(
    &self,
    user_id: String,
    change: CredentialChange,
    kept_jwt: Option<String>,
  ) -> DynFuture<mogh_error::Result<()>> {
    if !ends_other_sessions(&change) {
      return Box::pin(async { Ok(()) });
    }
    Box::pin(async move {
      session::end_other_sessions(&user_id, kept_jwt.as_deref())
        .await
        .map_err(Into::into)
    })
  }

  // ==============
  // = LOCAL AUTH =
  // ==============

  fn local_auth_enabled(&self) -> bool {
    core_config().local_auth
  }

  fn local_login_rate_limiter(&self) -> &RateLimiter {
    &LOCAL_LOGIN_RATE_LIMITER
  }

  fn sign_up_local_user(
    &self,
    username: String,
    hashed_password: String,
    no_users_exist: bool,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async move {
      let (_first_user, no_users_exist) =
        first_user_sign_up(no_users_exist).await?;
      if !no_users_exist
        && KomodoAuthImpl.local_registration_disabled()
      {
        return Err(registration_disabled());
      }
      let user = User::new(NewUserParams {
        username,
        enabled: no_users_exist || core_config().enable_new_users,
        admin: no_users_exist,
        super_admin: no_users_exist,
        config: UserConfig::Local {
          password: hashed_password,
        },
        updated_at: komodo_timestamp(),
      });
      let user_id = db_client()
        .users
        .insert_one(user)
        .await
        .map_err(|e| {
          username_write_error(
            e,
            "Failed to create user on database",
            username_taken,
          )
        })?
        .inserted_id
        .as_object_id()
        .context("The 'inserted_id' is not ObjectId")?
        .to_string();
      Ok(user_id)
    })
  }

  fn find_user_with_username(
    &self,
    username: String,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<Option<BoxAuthUser>>,
  > {
    Box::pin(async move {
      let found = db_client()
        .users
        .find_one(doc! { "username": &username })
        .await;
      login_user(found).await
    })
  }

  fn update_user_username(
    &self,
    user_id: String,
    username: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let update = doc! { "$set": { "username": username } };

      update_one_by_id(&db_client().users, &user_id, update, None)
        .await
        .map_err(|e| {
          username_write_error(
            e,
            "Failed to update user username on database.",
            username_taken,
          )
        })?;

      Ok(())
    })
  }

  /// A new username (a sign up, local or external, a rename, or a
  /// user an admin creates: [check_new_username]) can't be the name of
  /// a built in user (`System`, `Procedure`, `Action`, ...): every
  /// lookup by name finds the built in user instead, so the new user
  /// could only be reached by id (`400`). An external sign up moves
  /// on to another name. Not at login: a user who took such a name
  /// before keeps logging in.
  ///
  /// [check_new_username]: crate::helpers::user::check_new_username
  fn validate_new_username(
    &self,
    username: &str,
  ) -> mogh_error::Result<()> {
    if User::is_service_user(username) {
      return Err(
        anyhow!(
          "Username '{username}' is the name of a built in user"
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    }
    Ok(())
  }

  fn validate_password(
    &self,
    password: &str,
  ) -> mogh_error::Result<()> {
    validate_password(password).status_code(StatusCode::BAD_REQUEST)
  }

  fn update_user_password(
    &self,
    user_id: String,
    hashed_password: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let user = get_user(&user_id).await?;
      // The other sessions end with credentials_changed.
      db_client()
        .set_user_hashed_password(&user, hashed_password, None)
        .await?;
      Ok(())
    })
  }

  fn unlink_local_login(
    &self,
    user_id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(external::unlink_local_login(user_id))
  }

  // ==================
  // = EXTERNAL LOGIN =
  // ==================

  fn static_external_providers(&self) -> Vec<ExternalLoginProvider> {
    login_provider::static_providers()
  }

  fn list_external_providers(
    &self,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<Vec<ExternalLoginProvider>>,
  > {
    Box::pin(login_provider::list_providers())
  }

  fn get_external_provider(
    &self,
    id: String,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<Option<ExternalLoginProvider>>,
  > {
    Box::pin(login_provider::get_provider(id))
  }

  fn create_external_provider(
    &self,
    provider: ExternalLoginProvider,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(login_provider::create_provider(provider))
  }

  fn update_external_provider(
    &self,
    provider: ExternalLoginProvider,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(login_provider::update_provider(provider))
  }

  fn delete_external_provider(
    &self,
    id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(login_provider::delete_provider(id))
  }

  fn find_user_with_external_login(
    &self,
    provider_id: String,
    external_id: String,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<Option<BoxAuthUser>>,
  > {
    Box::pin(async move {
      let Some(user) = external::find_user_with_external_login(
        &provider_id,
        &external_id,
      )
      .await?
      else {
        return Ok(None);
      };
      load_auth_user(user).await.map(Some)
    })
  }

  fn sign_up_external_user(
    &self,
    username: String,
    info: ExternalLoginInfo,
    no_users_exist: bool,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(external::sign_up_external_user(
      username,
      info,
      no_users_exist,
    ))
  }

  fn sync_external_user(
    &self,
    user_id: String,
    info: ExternalLoginInfo,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(external::sync_external_user(user_id, info))
  }

  fn link_external_login(
    &self,
    user_id: String,
    info: ExternalLoginInfo,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(external::link_external_login(user_id, info))
  }

  fn unlink_external_login(
    &self,
    user_id: String,
    provider_id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(external::unlink_external_login(user_id, provider_id))
  }

  // =====================
  // = WORKLOAD IDENTITY =
  // =====================

  fn list_trusted_issuers(
    &self,
  ) -> mogh_auth_server::DynFuture<
    mogh_error::Result<Vec<TrustedIssuer>>,
  > {
    Box::pin(trusted_issuer::list_issuers())
  }

  fn create_trusted_issuer(
    &self,
    issuer: TrustedIssuer,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(trusted_issuer::create_issuer(issuer))
  }

  fn update_trusted_issuer(
    &self,
    issuer: TrustedIssuer,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(trusted_issuer::update_issuer(issuer))
  }

  /// Called by the auth server after [Self::update_trusted_issuer],
  /// holding the issuer's lock: the users of removed rules are
  /// deleted, the others get their rule's groups, admin status and
  /// `enabled`. See [workload::sync_workload_users]. On failure the
  /// issuer's users are refused until a background retry syncs them
  /// ([workload_access]).
  fn sync_workload_users(
    &self,
    issuer_id: String,
    rules: Vec<WorkloadAccess>,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let res =
        workload::sync_workload_users(&issuer_id, &rules).await;
      workload_access::record_sync(&issuer_id, res.is_ok());
      res.map_err(Into::into)
    })
  }

  fn delete_trusted_issuer(
    &self,
    id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(trusted_issuer::delete_issuer(id))
  }

  fn get_or_create_workload_user(
    &self,
    identity: WorkloadIdentity,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(workload::get_or_create_workload_user(identity))
  }

  // ===============
  // = PASSKEY 2FA =
  // ===============

  fn update_user_stored_passkey(
    &self,
    user_id: String,
    passkey: Option<Passkey>,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let update = if let Some(passkey) = passkey {
        let passkey = serde_json::to_string(&passkey)
          .context("Failed to serialize passkey")?;
        let passkey =
          encryption::seal(&passkey, USER_PASSKEY, &user_id)?;
        doc! {
          "$set": {
            "passkey.passkey": passkey,
            "passkey.created_at": komodo_timestamp()
          }
        }
      } else {
        doc! {
          "$set": {
            "passkey.passkey": null,
            "passkey.created_at": 0
          }
        }
      };

      // Enrolling / unenrolling ends the other sessions, through
      // credentials_changed.
      update_one_by_id(&db_client().users, &user_id, update, None)
        .await
        .context(
          "Failed to update user passkey options on database",
        )?;

      Ok(())
    })
  }

  /// After a passkey login: the same passkey with the counter the
  /// authenticator reported. Only the passkey changes, it was enrolled
  /// when it was (`created_at`), and no session ends.
  fn update_user_passkey_counter(
    &self,
    user_id: String,
    passkey: Passkey,
  ) -> DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let passkey = serde_json::to_string(&passkey)
        .context("Failed to serialize passkey")?;
      let passkey =
        encryption::seal(&passkey, USER_PASSKEY, &user_id)?;
      update_one_by_id(
        &db_client().users,
        &user_id,
        doc! { "$set": { "passkey.passkey": passkey } },
        None,
      )
      .await
      .context("Failed to update user passkey on database")?;
      Ok(())
    })
  }

  // ============
  // = TOTP 2FA =
  // ============

  fn update_user_stored_totp(
    &self,
    user_id: String,
    totp_secret: String,
    hashed_recovery_codes: Vec<String>,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let totp_secret =
        encryption::seal(&totp_secret, USER_TOTP_SECRET, &user_id)?;
      let recovery_codes = hashed_recovery_codes
        .iter()
        .map(|code| {
          encryption::seal(code, USER_TOTP_RECOVERY_CODES, &user_id)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
      update_one_by_id(
        &db_client().users,
        &user_id,
        doc! {
          "$set": {
            "totp.secret": totp_secret,
            "totp.confirmed_at": komodo_timestamp(),
            "totp.recovery_codes": recovery_codes,
          }
        },
        None,
      )
      .await
      .context("Failed to update user totp fields on database")?;
      Ok(())
    })
  }

  fn remove_user_stored_totp(
    &self,
    user_id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      update_one_by_id(
        &db_client().users,
        &user_id,
        doc! {
          "$set": {
            "totp.secret": "",
            "totp.confirmed_at": 0,
            "totp.recovery_codes": [],
          }
        },
        None,
      )
      .await
      .context("Failed to clear user totp fields on database")?;
      Ok(())
    })
  }

  fn consume_totp_step(
    &self,
    user_id: String,
    step: u64,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<bool>> {
    Box::pin(async move {
      // Persist the last accepted TOTP step on the user, so a code
      // cannot be replayed within its window across Core restarts.
      // The filter + update is a single atomic operation.
      let step = step as i64;
      let user_id = ObjectId::from_str(&user_id)
        .context("User id is not valid ObjectId")?;
      let res = db_client()
        .users
        .update_one(
          doc! {
            "_id": user_id,
            "$or": [
              { "totp.last_step": { "$exists": false } },
              { "totp.last_step": { "$lt": step } },
            ]
          },
          doc! { "$set": { "totp.last_step": step } },
        )
        .await
        .context(
          "Failed to update user totp last step on database",
        )?;
      Ok(res.matched_count == 1)
    })
  }

  fn remove_totp_recovery_code(
    &self,
    user_id: String,
    hashed_code: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      // The codes are stored encrypted (with random nonces),
      // so find the stored value of the used code first.
      let id = ObjectId::from_str(&user_id)
        .context("User id is not valid ObjectId")?;
      // A key rotation re-encrypts the stored codes, changing
      // their stored values under the pull: find the code again.
      for attempt in 0..3 {
        let user = get_user(&user_id).await?;
        let Some(stored) =
          user.totp.recovery_codes.iter().find(|stored| {
            encryption::open(
              stored,
              USER_TOTP_RECOVERY_CODES,
              &user_id,
            )
            .is_ok_and(|code| code.as_str() == hashed_code)
          })
        else {
          // Gone since the first attempt: another request used it.
          let error = if attempt == 0 {
            "Invalid recovery code"
          } else {
            "Recovery code already used"
          };
          return Err(
            anyhow!(error).status_code(StatusCode::UNAUTHORIZED),
          );
        };
        // Only the request which removes the code may use it.
        let res = db_client()
          .users
          .update_one(
            doc! { "_id": id, "totp.recovery_codes": stored },
            doc! { "$pull": { "totp.recovery_codes": stored } },
          )
          .await
          .context(
            "Failed to remove used totp recovery code on database",
          )?;
        if res.modified_count == 1 {
          return Ok(());
        }
      }
      Err(
        anyhow!("Recovery code already used")
          .status_code(StatusCode::UNAUTHORIZED),
      )
    })
  }

  // ============
  // = SKIP 2FA =
  // ============
  fn update_user_external_skip_2fa(
    &self,
    user_id: String,
    external_skip_2fa: bool,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let update = doc! {
        "$set": {
          "external_skip_2fa": external_skip_2fa
        }
      };

      update_one_by_id(&db_client().users, &user_id, update, None)
        .await
        .context(
          "Failed to set skip external login 2fa mode on database",
        )?;

      Ok(())
    })
  }

  // ============
  // = API KEYS =
  // ============
  /// The api keys on the database, expired and disabled ones
  /// included, with their enabled state
  /// ([stored_api_key](api_key::stored_api_key)). The auth server's
  /// default `get_api_key` authenticates a request's X-API-KEY and
  /// X-API-SECRET with this: a disabled (`UpdateApiKey` disables and
  /// enables keys) or expired key is refused first with a `401`
  /// uncounted by the rate limiter, whatever the secret (no bcrypt
  /// spent on it), then the secret checked against the stored hash on
  /// its bounded bcrypt pool; an unknown key or a wrong secret of a
  /// usable key is the same `401`, counted. Their owners
  /// delete them (the default `get_api_key_owner_id`, the ownership
  /// check of its `DeleteApiKey`, answers from this: 404 when there
  /// is none). Failing to query them is [authentication_failed].
  fn find_api_key(
    &self,
    key: String,
  ) -> DynFuture<mogh_error::Result<Option<StoredApiKey>>> {
    Box::pin(async move {
      let api_key = api_key::find_api_key(&key)
        .await
        .map_err(authentication_failed)?;
      Ok(api_key.map(api_key::stored_api_key))
    })
  }

  /// The keys of the api are made like the ones `km create api-key`
  /// writes to the database directly ([database::API_KEY_SECRET_LENGTH]).
  fn api_key_secret_length(&self) -> usize {
    database::API_KEY_SECRET_LENGTH
  }

  /// See [Self::api_key_secret_length].
  fn api_secret_bcrypt_cost(&self) -> u32 {
    database::API_KEY_BCRYPT_COST
  }

  fn create_api_key(
    &self,
    user_id: String,
    body: mogh_auth_client::api::manage::CreateApiKey,
    key: String,
    hashed_secret: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      api_key::create_api_key(user_id, body, key, hashed_secret)
        .await
        .map_err(Into::into)
    })
  }

  fn delete_api_key(
    &self,
    key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      // The auth server checked the caller owns the key.
      api_key::delete_api_key(&key, None)
        .await
        .map_err(Into::into)
    })
  }

  // ================
  // = SIGNING KEYS =
  // ================

  /// Users' signing keys sign their requests (mogh_auth's signed
  /// requests, see [signing_key]). Each is an Ed25519 signature, and
  /// by default an ML-DSA-65 one of the post-quantum key derived from
  /// the same private key, verified with the public keys alone: Core
  /// holds nothing which could sign for a user. A request is signed
  /// for the host of the address the client reaches Core at, and
  /// accepted for `host` and `extra_hosts`.
  fn signing_keys_enabled(&self) -> bool {
    true
  }

  /// `signed_request_timestamp_tolerance_ms` (default 10 seconds, at
  /// most a minute: [check_timestamp_tolerance] at startup).
  ///
  /// The body of a signed request may take the auth server's default
  /// `signed_request_body_timeout` (30 seconds) once its headers
  /// arrived, so a signature is remembered for this plus that
  /// ([accept_signed_request](Self::accept_signed_request)).
  ///
  /// [check_timestamp_tolerance]: mogh_auth_server::replay::check_timestamp_tolerance
  fn signing_key_timestamp_tolerance_ms(&self) -> u64 {
    core_config().signed_request_timestamp_tolerance_ms
  }

  /// `signed_request_post_quantum_signatures` (default `enrolled`):
  /// which signed requests are taken without the post-quantum
  /// signature. The auth server's default `get_signing_key` applies
  /// it, and so does an open websocket's check
  /// ([signing_key::usable]).
  fn signing_key_post_quantum_signatures(
    &self,
  ) -> PostQuantumSignatures {
    // The policy a test runs its requests under.
    #[cfg(test)]
    if let Ok(policy) = signing_key::tests::POLICY.try_with(|p| *p) {
      return policy;
    }
    core_config().signed_request_post_quantum_signatures
  }

  /// A signed request whose signer authenticated, right before it is
  /// handled: a second one of the same key, timestamp and nonce
  /// (its `replay_key`, never its signature: whoever broke one of
  /// the two algorithms of a hybrid signature makes that half anew)
  /// is a replay, refused (401), and one completed later than the
  /// timestamp tolerance plus the body timeout after its timestamp is
  /// refused for its time ([mogh_auth_server::replay], in the memory
  /// of this Core process: [SEEN_SIGNATURES]). So is one signed
  /// before this Core process started, which the previous one may
  /// have accepted: a request isn't accepted again after a restart
  /// either. The auth server calls this once for every signed
  /// request, on the request apis, the auth management api and the
  /// supporter api alike, and the websockets' signed upgrade does
  /// too.
  fn accept_signed_request(
    &self,
    accepted: AcceptedSignature,
  ) -> DynFuture<mogh_error::Result<()>> {
    let res = SEEN_SIGNATURES.accept_once(self, &accepted);
    Box::pin(async move { res })
  }

  /// A new signing key of the user (the auth server validated the
  /// name and whitelist, and normalized the public key, an Ed25519
  /// key, or generated the pair). Unique by public key (`409`).
  /// Enrolled with `post_quantum` when the public key was given with
  /// the fingerprint of its post-quantum key, and for a pair the auth
  /// server generated (under every policy). Workload users are
  /// refused (403) here as well as by the auth server: they only act
  /// through the short lived tokens of their exchanges
  /// ([check_can_make_credentials]).
  ///
  /// [check_can_make_credentials]: crate::helpers::user::check_can_make_credentials
  fn create_signing_key(
    &self,
    user_id: String,
    body: mogh_auth_client::api::manage::CreateApiKey,
    public_key: String,
    post_quantum: Option<String>,
  ) -> DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      let user = get_user(&user_id).await?;
      crate::helpers::user::check_can_make_credentials(&user)?;
      signing_key::create_signing_key(
        user_id,
        body,
        public_key,
        post_quantum,
      )
      .await
      .map(|_| ())
      .map_err(Into::into)
    })
  }

  /// The first request of a signing key signed with both of its
  /// keys which Core accepted (the user authenticated, no replay):
  /// the auth server enrolls the key with the post-quantum one,
  /// which its requests then have to be signed with too
  /// ([signing_key::pin_post_quantum]: set only where none is
  /// stored, in one update), and compares the fingerprint the key
  /// has after that with the request's: of two first requests
  /// arriving together with different post-quantum keys, one is
  /// refused. Failing to store it fails the request
  /// ([authentication_failed]).
  fn pin_signing_key_post_quantum(
    &self,
    public_key: String,
    fingerprint: String,
  ) -> DynFuture<mogh_error::Result<Option<String>>> {
    Box::pin(async move {
      signing_key::pin_post_quantum(&public_key, &fingerprint)
        .await
        .map_err(authentication_failed)
    })
  }

  /// The signing keys on the database, expired and disabled ones
  /// included, with their enabled state and enrollment
  /// ([stored_signing_key](signing_key::stored_signing_key)). The
  /// auth server's default `get_signing_key` authenticates the signer
  /// of a request whose signature verified with `public_key` with
  /// this: a disabled (`UpdateSigningKey` disables and enables keys)
  /// or expired key is refused with a `401` uncounted by the rate
  /// limiter (the signature verified: no guess), an unknown one with
  /// the same `401`, counted. Their owners delete them (the default
  /// `get_signing_key_owner_id` answers from this: `DeleteSigningKey`,
  /// the create's pre-check, 404 when there is none). Failing to
  /// query them is [authentication_failed].
  fn find_signing_key(
    &self,
    public_key: String,
  ) -> DynFuture<mogh_error::Result<Option<StoredSigningKey>>> {
    Box::pin(async move {
      let signing_key = signing_key::find_signing_key(&public_key)
        .await
        .map_err(authentication_failed)?;
      Ok(signing_key.map(signing_key::stored_signing_key))
    })
  }

  fn delete_signing_key(
    &self,
    public_key: String,
  ) -> DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      // The auth server checked the caller owns the key.
      signing_key::delete_signing_key(&public_key, None)
        .await
        .map_err(Into::into)
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Zero attempts with the limiter on stops Core (a lockout), a zero
  /// window is warned about once (the limiter off in effect) and
  /// starts, and `auth_rate_limit_disabled` makes both count for
  /// nothing.
  #[test]
  fn auth_rate_limit_settings_are_checked_at_startup() {
    // The defaults.
    assert_eq!(check_auth_rate_limit(false, 5, 15).unwrap(), None);
    let warning =
      check_auth_rate_limit(false, 5, 0).unwrap().unwrap();
    assert!(warning.contains("off in effect"), "{warning}");
    assert!(
      warning.contains("'auth_rate_limit_disabled'"),
      "{warning}"
    );
    let e = check_auth_rate_limit(false, 0, 15).unwrap_err();
    assert!(e.to_string().contains("at least 1"), "{e}");
    assert!(check_auth_rate_limit(false, 0, 0).is_err());
    for (max_attempts, window_seconds) in
      [(5, 15), (5, 0), (0, 15), (0, 0)]
    {
      assert_eq!(
        check_auth_rate_limit(true, max_attempts, window_seconds)
          .unwrap(),
        None
      );
    }
  }

  /// A signing key stored as Core stores one (the public key the
  /// auth server normalized) authenticates through the auth server's
  /// verification while it is enabled and hasn't expired, and the
  /// credential names its owner. The whitelist is the key's. A
  /// disabled or expired key is refused uncounted (its signature
  /// verified: no guess), an unknown one counted.
  #[test]
  fn signing_keys_authenticate_while_enabled_and_unexpired() {
    use komodo_client::entities::signing_key::SigningKey;
    use mogh_auth_server::middleware::verify_signing_key;
    let owner = ObjectId::new().to_hex();
    let stored = |enabled, expires| {
      signing_key::stored_signing_key(SigningKey {
        public_key: String::from("MCowBQYDK2VwAyEApublic"),
        user_id: owner.clone(),
        name: String::from("ci"),
        enabled,
        created_at: 1,
        updated_at: 1,
        expires,
        cidr_whitelist: vec![String::from("10.0.0.0/8")],
        post_quantum: None,
      })
    };
    let verified = verify_signing_key(Some(stored(true, 0))).unwrap();
    assert_eq!(verified.user_id, owner);
    assert_eq!(verified.cidr_whitelist, ["10.0.0.0/8"]);
    verify_signing_key(Some(stored(
      true,
      komodo_timestamp() + 60_000,
    )))
    .unwrap();
    for unusable in
      [stored(true, komodo_timestamp() - 1), stored(false, 0)]
    {
      let e = verify_signing_key(Some(unusable)).unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
      assert!(e.is_uncounted());
    }
    let e = verify_signing_key(None).unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    assert!(!e.is_uncounted());
    // The credential of a signed request names the key's owner.
    let credential = Credential::SigningKey {
      id: owner.clone(),
      public_key: String::from("MCowBQYDK2VwAyEApublic"),
      post_quantum: None,
      ip: LOCALHOST,
    };
    assert_eq!(credential.user_id(), Some(owner.as_str()));
  }

  /// Every change of how a user logs in ends the user's other
  /// sessions, except turning on the 2FA skip of external logins:
  /// turning it off does (a provider login alone no longer logs in).
  #[test]
  fn credential_changes_end_the_other_sessions() {
    for change in [
      CredentialChange::Password,
      CredentialChange::TotpEnrolled,
      CredentialChange::TotpUnenrolled,
      CredentialChange::PasskeyEnrolled,
      CredentialChange::PasskeyUnenrolled,
      CredentialChange::LocalLoginUnlinked,
      CredentialChange::ExternalLoginUnlinked {
        provider_id: String::from("github"),
      },
      CredentialChange::ExternalSkip2faChanged {
        external_skip_2fa: false,
      },
    ] {
      assert!(ends_other_sessions(&change), "{change:?}");
    }
    assert!(!ends_other_sessions(
      &CredentialChange::ExternalSkip2faChanged {
        external_skip_2fa: true,
      }
    ));
  }

  /// Signed requests are on: the auth server reads their body and
  /// verifies the signature, within the configured tolerance (which
  /// Core starts with), and Core refuses a request the second time
  /// it sees it (its key, timestamp and nonce), or once it completed
  /// later than the tolerance plus the 30 second body timeout after
  /// its timestamp. A copy of a hybrid request with another signature
  /// (one half made anew by whoever broke that algorithm, or the
  /// randomized ML-DSA-65 half signed again) is the same request.
  #[tokio::test]
  async fn signed_requests_are_accepted_once() {
    assert!(KomodoAuthImpl.signing_keys_enabled());
    mogh_auth_server::replay::check_timestamp_tolerance(
      &KomodoAuthImpl,
    )
    .unwrap();
    assert_eq!(
      KomodoAuthImpl.signed_request_body_timeout(),
      Duration::from_secs(30)
    );
    let window_ms =
      KomodoAuthImpl.signing_key_timestamp_tolerance_ms() as i64
        + 30_000;
    let signed_ago = |ago_ms: i64| {
      AcceptedSignature::new(
        "MCowBQYDK2VwAyEApublic",
        Some(String::from(
          "LGZTg0UHCkNViPgfYef7dxuKnwTCAN2hye+H65uG+LM=",
        )),
        "komodo.example.com",
        komodo_timestamp() - ago_ms,
        // What makes the request unique (the store is shared by the
        // tests of this process).
        uuid::Uuid::new_v4().simple().to_string(),
        "signature",
      )
    };
    // A slow body, within the window: accepted.
    KomodoAuthImpl
      .accept_signed_request(signed_ago(window_ms - 5_000))
      .await
      .unwrap();
    let e = KomodoAuthImpl
      .accept_signed_request(signed_ago(window_ms + 5_000))
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    assert!(
      e.error.to_string().starts_with(
        mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
      ),
      "{:#}",
      e.error
    );
    let accepted = signed_ago(0);
    KomodoAuthImpl
      .accept_signed_request(accepted.clone())
      .await
      .unwrap();
    let e = KomodoAuthImpl
      .accept_signed_request(accepted.clone())
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    assert_eq!(e.error.to_string(), "Invalid client credentials");
    // The same request with another signature, or the Ed25519 half
    // alone: still a replay.
    let mut resigned = accepted.clone();
    resigned.signature = String::from("another signature");
    let mut classical = accepted.clone();
    classical.post_quantum = None;
    classical.signature = String::from("the ed25519 half");
    for altered in [resigned, classical] {
      let e = KomodoAuthImpl
        .accept_signed_request(altered)
        .await
        .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    }
    // Another nonce is another request.
    let mut another = accepted;
    another.nonce = uuid::Uuid::new_v4().simple().to_string();
    KomodoAuthImpl.accept_signed_request(another).await.unwrap();
  }

  /// A jwt subject or api key owner must be a database user id:
  /// never a built in admin user by reserved id or name, nor a
  /// user by username.
  #[test]
  fn credential_user_id_must_be_a_database_user_id() {
    let id = ObjectId::new().to_hex();
    assert!(is_credential_user_id(&id));
    assert!(check_credential_user_id(&id).is_ok());
    for id in [
      "System",
      "000000000000000000000000",
      "000000000000000000000002",
      "Action",
      "admin",
      "",
    ] {
      assert!(!is_credential_user_id(id), "{id}");
      let e = check_credential_user_id(id).unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED, "{id}");
    }
  }

  const LOCALHOST: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

  fn api_key(
    credential: &action_key::ActionCredential,
  ) -> RequestAuthentication {
    RequestAuthentication::ApiKey {
      key: credential.key().to_string(),
      secret: credential.secret().to_string(),
    }
  }

  /// A running Action's api key authenticates as the built in
  /// Action user, without the database, on the Action listener.
  #[tokio::test]
  async fn action_credential_authenticates_as_action_user() {
    let credential = action_key::ActionCredential::issue();
    assert_eq!(
      resolve_credential(
        api_key(&credential),
        LOCALHOST,
        ApiListener::Action
      )
      .await
      .unwrap(),
      Credential::Action {
        key: credential.key().to_string()
      }
    );
    let user = middleware::authenticate_user(
      api_key(&credential),
      LOCALHOST,
      ApiListener::Action,
      true,
    )
    .await
    .unwrap();
    assert_eq!(
      user.id,
      komodo_client::entities::user::action_user().id
    );
    assert!(user.enabled && user.admin);
  }

  /// A request the Action listener's router marked authenticates the
  /// Action credential, the request then carries the Action user.
  #[tokio::test]
  async fn marked_requests_take_the_action_credential() {
    let credential = action_key::ActionCredential::issue();
    let mut req =
      axum::extract::Request::new(axum::body::Body::empty());
    req.extensions_mut().insert(ApiListener::Action);
    let req = KomodoAuthImpl
      .handle_request_authentication(
        api_key(&credential),
        LOCALHOST,
        true,
        req,
      )
      .await
      .unwrap();
    let user = req.extensions().get::<User>().unwrap();
    assert_eq!(
      user.id,
      komodo_client::entities::user::action_user().id
    );
  }

  /// The Action listener takes nothing but the credential of a run
  /// which hasn't ended: no login token, no other api key (never
  /// looked up on the database there), no wrong secret.
  #[tokio::test]
  async fn the_action_listener_takes_only_running_actions_credentials()
   {
    let resolve =
      |auth| resolve_credential(auth, LOCALHOST, ApiListener::Action);
    let e = resolve(RequestAuthentication::Jwt(String::from("jwt")))
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let e = resolve(RequestAuthentication::ApiKey {
      key: String::from("K_a_database_key_K"),
      secret: String::from("S_its_secret_S"),
    })
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    let credential = action_key::ActionCredential::issue();
    let e = resolve(RequestAuthentication::ApiKey {
      key: credential.key().to_string(),
      secret: String::from("S_wrong_S"),
    })
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    let ended = api_key(&credential);
    drop(credential);
    let e = resolve(ended).await.unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }

  /// A request reaching the public listener from a loopback peer
  /// without forwarding headers is no Action run's either: a proxy on
  /// Core's host which adds none (nginx `proxy_pass` without
  /// `proxy_set_header X-Forwarded-For`, a service mesh sidecar)
  /// forwards every client's request so. A running Action's credential
  /// is refused there (K1-10).
  #[tokio::test]
  async fn action_credentials_are_refused_through_a_header_less_proxy()
   {
    let credential = action_key::ActionCredential::issue();
    let mut req =
      axum::extract::Request::new(axum::body::Body::empty());
    req.extensions_mut().insert(axum::extract::ConnectInfo(
      std::net::SocketAddr::new(LOCALHOST, 50000),
    ));
    let e = KomodoAuthImpl
      .handle_request_authentication(
        api_key(&credential),
        LOCALHOST,
        true,
        req,
      )
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }

  /// On the public listener it is refused like any key which
  /// doesn't authenticate, from any peer, and without a database
  /// lookup.
  #[tokio::test]
  async fn action_credentials_are_refused_on_the_public_listener() {
    let credential = action_key::ActionCredential::issue();
    let e = middleware::authenticate_user(
      api_key(&credential),
      LOCALHOST,
      ApiListener::Public,
      true,
    )
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }

  /// The refusals which are no guesses (an ended login session, an
  /// out of sync workload user, a workload user whose rule was
  /// disabled or removed, a disabled user) never use up the client's
  /// auth rate limit budget, while a bad credential does. Counted, a
  /// log out everywhere, a disabled user's cron job or the CI jobs of
  /// a disabled rule would lock everyone behind the ip out.
  #[tokio::test]
  async fn refusals_which_are_no_guesses_are_not_counted() {
    use komodo_client::entities::user::UserSessions;
    use mogh_rate_limit::WithFailureRateLimit as _;
    let limiter = RateLimiter::new(false, 2, Duration::from_secs(60));
    let ended = User {
      sessions: UserSessions {
        valid_after: 100,
        kept: String::new(),
      },
      ..Default::default()
    };
    let old_session =
      session::Session::new("old-token", 50, u64::MAX);
    for _ in 0..5 {
      let e = async { session::check(&ended, Some(&old_session)) }
        .with_failure_rate_limit_using_ip(&limiter, &LOCALHOST)
        .await
        .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
      let e = async { Err::<(), _>(middleware::user_not_enabled()) }
        .with_failure_rate_limit_using_ip(&limiter, &LOCALHOST)
        .await
        .unwrap_err();
      assert_eq!(e.status, StatusCode::FORBIDDEN);
      assert_eq!(e.error.to_string(), "User is not enabled");
      let e =
        async { Err::<(), _>(workload_access::OutOfSync::error()) }
          .with_failure_rate_limit_using_ip(&limiter, &LOCALHOST)
          .await
          .unwrap_err();
      assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
      let e = async {
        Err::<(), _>(workload_access::Revoked::RuleDisabled.error())
      }
      .with_failure_rate_limit_using_ip(&limiter, &LOCALHOST)
      .await
      .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    }
    // A bad credential uses up the budget.
    let bad = || async {
      Err::<(), _>(
        anyhow!("Invalid user credentials")
          .status_code(StatusCode::UNAUTHORIZED),
      )
    };
    for status in [
      StatusCode::UNAUTHORIZED,
      StatusCode::UNAUTHORIZED,
      StatusCode::TOO_MANY_REQUESTS,
    ] {
      let e = bad()
        .with_failure_rate_limit_using_ip(&limiter, &LOCALHOST)
        .await
        .unwrap_err();
      assert_eq!(e.status, status);
    }
  }

  /// A socket opened with a login token closes once the token
  /// expired, one opened with an Action's key once the run ended (its
  /// credential dropped), and one opened with an api key or signing
  /// key once the key's whitelist no longer accepts the ip the socket
  /// came from (K1-1).
  #[tokio::test]
  async fn socket_credentials_end_with_their_login() {
    let session = |expires| Credential::Session {
      id: ObjectId::new().to_hex(),
      session: session::Session::new("token", 1, expires),
    };
    check_credential(&session(unix_seconds() + 60))
      .await
      .unwrap();
    let e = check_credential(&session(unix_seconds() - 1))
      .await
      .unwrap_err();
    assert!(e.to_string().contains("expired"), "{e:#}");

    let run = action_key::ActionCredential::issue();
    let action = Credential::Action {
      key: run.key().to_string(),
    };
    check_credential(&action).await.unwrap();
    drop(run);
    let e = check_credential(&action).await.unwrap_err();
    assert!(e.to_string().contains("run has ended"), "{e:#}");

    // A key's credential keeps the ip it authenticated from, which
    // the re-check runs the key's whitelist against, as found on the
    // database again: the owner narrowing it to 10.0.0.0/8 ends the
    // socket opened from 203.0.113.9, not one opened from 10.1.2.3.
    use komodo_client::entities::{
      api_key::ApiKey, signing_key::SigningKey,
    };
    let leaked_from = IpAddr::from([203, 0, 113, 9]);
    let inside = IpAddr::from([10, 1, 2, 3]);
    let mut key = ApiKey {
      key: String::from("K-abc"),
      enabled: true,
      ..Default::default()
    };
    assert!(api_key::usable(&key, leaked_from));
    key.cidr_whitelist = vec![String::from("10.0.0.0/8")];
    assert!(!api_key::usable(&key, leaked_from));
    assert!(api_key::usable(&key, inside));
    let mut key = SigningKey {
      public_key: String::from("MCowBQYDK2VwAyEApublic"),
      enabled: true,
      ..Default::default()
    };
    let usable = |key: &SigningKey, ip| {
      signing_key::usable(
        key,
        ip,
        None,
        PostQuantumSignatures::Enrolled,
      )
    };
    assert!(usable(&key, leaked_from));
    key.cidr_whitelist = vec![String::from("10.0.0.0/8")];
    assert!(!usable(&key, leaked_from));
    assert!(usable(&key, inside));
    // A whitelist which can't be parsed accepts no ip.
    key.cidr_whitelist = vec![String::from("not-a-cidr")];
    assert!(!usable(&key, inside));
  }

  /// Two sign ups (or renames) of one username at the same time both
  /// pass the auth server's check that it is free, and the unique
  /// index refuses the later write: answered `409` as a taken name,
  /// not a `500`, also through a context; other errors stay `500`.
  #[test]
  fn concurrent_usernames_are_conflicts() {
    use database::mungos::mongodb::error::{
      Error as DbError, ErrorKind, WriteError, WriteFailure,
    };
    let duplicate = || {
      let write_error: WriteError =
        serde_json::from_value(serde_json::json!({
          "code": 11000,
          "errmsg": "E11000 duplicate key error collection: komodo.User index: username_1",
        }))
        .unwrap();
      DbError::from(ErrorKind::Write(WriteFailure::WriteError(
        write_error,
      )))
    };
    let e = username_write_error(
      duplicate(),
      "Failed to create user on database",
      username_taken,
    );
    assert_eq!(e.status, StatusCode::CONFLICT);
    assert_eq!(
      e.error.to_string(),
      username_taken().error.to_string()
    );
    // As update_one_by_id returns it.
    let e = username_write_error(
      anyhow::Error::from(duplicate())
        .context("failed at mongo update_one"),
      "Failed to update user username on database.",
      username_taken,
    );
    assert_eq!(e.status, StatusCode::CONFLICT);
    let e = username_write_error(
      anyhow!("connection refused"),
      "Failed to create user on database",
      username_taken,
    );
    assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
      e.error.to_string(),
      "Failed to create user on database"
    );
  }

  /// New usernames can't be the name of a built in user (`System`,
  /// `Procedure`, `Action`): the auth server refuses them through this
  /// hook at a sign up (local, and each name an external one tries)
  /// and a rename, the admin handlers through `check_new_username`.
  /// A login only runs `validate_username`: a user who took such a
  /// name before keeps logging in.
  #[test]
  fn built_in_usernames_are_refused_for_new_names_only() {
    for name in ["System", "Procedure", "Action"] {
      let e = KomodoAuthImpl.validate_new_username(name).unwrap_err();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{name}");
      KomodoAuthImpl.validate_username(name).unwrap();
    }
    for name in ["system", "action-runner", "ci-bot"] {
      KomodoAuthImpl.validate_new_username(name).unwrap();
    }
  }

  /// An api key made with Core's parameters (the ones km mints with)
  /// and stored as Core stores one authenticates through the auth
  /// server's verification, another secret doesn't (counted).
  /// Disabled (`UpdateApiKey`), the key is refused whatever the
  /// secret, uncounted: mogh_auth_server 10 refuses it before the
  /// bcrypt (D-L2; a wrong secret of a disabled key was counted).
  #[tokio::test]
  async fn api_keys_made_with_cores_parameters_authenticate() {
    use komodo_client::entities::api_key::ApiKey;
    use mogh_auth_server::{
      api_key::{ApiKeyParts, generate_api_key_parts},
      middleware::verify_api_key,
    };
    assert_eq!(
      KomodoAuthImpl.api_key_secret_length(),
      database::API_KEY_SECRET_LENGTH
    );
    assert_eq!(
      KomodoAuthImpl.api_secret_bcrypt_cost(),
      database::API_KEY_BCRYPT_COST
    );
    let ApiKeyParts {
      secret,
      hashed_secret,
      ..
    } = generate_api_key_parts(
      KomodoAuthImpl.api_key_secret_length(),
      KomodoAuthImpl.api_secret_bcrypt_cost(),
    )
    .unwrap();
    let stored = |enabled| {
      api_key::stored_api_key(ApiKey {
        name: String::from("ci"),
        key: String::from("K-abc"),
        secret: hashed_secret.clone(),
        user_id: ObjectId::new().to_hex(),
        enabled,
        ..Default::default()
      })
    };
    verify_api_key(
      &KomodoAuthImpl,
      Some(stored(true)),
      secret.clone(),
    )
    .await
    .unwrap();
    let e =
      verify_api_key(&KomodoAuthImpl, Some(stored(false)), secret)
        .await
        .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
    assert!(e.is_uncounted());
    for enabled in [true, false] {
      let e = verify_api_key(
        &KomodoAuthImpl,
        Some(stored(enabled)),
        String::from("S_other_S"),
      )
      .await
      .unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
      // A wrong secret is a guess at a usable key only.
      assert_eq!(e.is_uncounted(), !enabled);
    }
  }

  /// A configured `jwt_secret` under 32 bytes stops Core, the error
  /// naming the length, never the secret. An empty one (or the
  /// compose example) gets a random secret.
  #[test]
  fn short_jwt_secrets_are_refused() {
    let e = jwt_provider("komodo2024", 1_000).err().unwrap();
    let e = format!("{e:#}");
    assert!(e.contains("at least 32"), "{e}");
    assert!(e.contains("10 bytes"), "{e}");
    assert!(!e.contains("komodo2024"), "{e}");
    jwt_provider(&"x".repeat(32), 1_000).unwrap();
    jwt_provider("", 1_000).unwrap();
    jwt_provider(EXAMPLE_JWT_SECRET, 1_000).unwrap();
  }

  /// `auth_login_start_limit` limits the starts per client ip, and
  /// the session starts per user with it (10 at once); both go off
  /// with `auth_rate_limit_disabled` or a limit of `0`.
  #[test]
  fn login_start_limits_follow_the_config() {
    let limiter = login_start_limiter(false, 30, 60);
    assert_eq!(limiter.client_limit(), 30);
    assert_eq!(limiter.user_limit(), 10);
    for limiter in [
      login_start_limiter(true, 30, 60),
      login_start_limiter(false, 0, 60),
    ] {
      assert_eq!(limiter.client_limit(), 0);
      assert_eq!(limiter.user_limit(), 0);
    }
  }

  /// The auth api, which manages the callers own credentials and is
  /// only served on the public listener, refuses a running Action's
  /// api key (`401`, as that listener does).
  #[tokio::test]
  async fn action_credential_refused_by_auth_api() {
    let credential = action_key::ActionCredential::issue();
    let e = KomodoAuthImpl
      .get_user_id_from_request_authentication(
        api_key(&credential),
        LOCALHOST,
      )
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }

  // ===================================
  // = PROVIDER TOKEN EXCHANGE (OAUTH) =
  // ===================================

  fn exchange_and_validate_oidc_token(
    &self,
    token: &str,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    let token = token.to_owned();
    // oidc_config() borrows self — clone before Box::pin to satisfy 'static bound
    let config = self.oidc_config().cloned();
    let host = self.host().to_owned();
    Box::pin(async move {
      use mogh_auth_server::provider::oidc::load_oidc_provider;

      let config = config.ok_or_else(|| {
        anyhow!("OIDC provider is not configured")
          .status_code(StatusCode::UNAUTHORIZED)
      })?;

      let provider =
        load_oidc_provider("komodo", &host, "/auth/oidc", &config)
          .await
          .ok_or_else(|| {
            anyhow!(
              "Failed to load OIDC provider — check OIDC configuration"
            )
            .status_code(StatusCode::UNAUTHORIZED)
          })?;

      let subject = provider
        .validate_id_token_and_extract_subject(&config, &token)
        .status_code(StatusCode::UNAUTHORIZED)?;

      find_oidc_user(&subject)
        .await
        .status_code(StatusCode::UNAUTHORIZED)?
        .map(|u| u.id)
        .ok_or_else(|| {
          anyhow!("No Komodo user found for this OIDC identity")
            .status_code(StatusCode::UNAUTHORIZED)
        })
    })
  }

  fn exchange_and_validate_github_token(
    &self,
    token: &str,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    let token = token.to_owned();
    Box::pin(async move {
      use mogh_auth_server::provider::named::github::github_provider;

      // core_config() is 'static — safe to call directly inside async block
      let config = core_config();
      let provider =
        github_provider(&config.host, "/auth/github", &config.github_oauth)
          .ok_or_else(|| {
            anyhow!("GitHub OAuth is not configured or disabled")
              .status_code(StatusCode::UNAUTHORIZED)
          })?;

      let github_user = provider
        .get_github_user(&token)
        .await
        .context("Failed to verify GitHub access token")
        .status_code(StatusCode::UNAUTHORIZED)?;

      find_github_user(&github_user.id.to_string())
        .await
        .status_code(StatusCode::UNAUTHORIZED)?
        .map(|u| u.id)
        .ok_or_else(|| {
          anyhow!("No Komodo user found for this GitHub identity")
            .status_code(StatusCode::UNAUTHORIZED)
        })
    })
  }

  fn exchange_and_validate_google_token(
    &self,
    token: &str,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    let token = token.to_owned();
    Box::pin(async move {
      #[derive(serde::Deserialize)]
      struct GoogleTokenClaims {
        sub: String,
        aud: String,
      }

      // core_config() is 'static — safe to call directly inside async block
      let google_config = &core_config().google_oauth;
      if !google_config.enabled || google_config.client_id.is_empty() {
        return Err(
          anyhow!("Google OAuth is not configured or disabled")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }

      // Validate via Google's tokeninfo endpoint — verifies signature and expiry
      let resp = reqwest::get(format!(
        "https://oauth2.googleapis.com/tokeninfo?id_token={token}"
      ))
      .await
      .context("Failed to reach Google tokeninfo endpoint")
      .status_code(StatusCode::UNAUTHORIZED)?;

      if !resp.status().is_success() {
        return Err(
          anyhow!("Google ID token is invalid or expired")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }

      let claims = resp
        .json::<GoogleTokenClaims>()
        .await
        .context("Failed to parse Google tokeninfo response")
        .status_code(StatusCode::UNAUTHORIZED)?;

      // Verify the token was issued for this application
      if claims.aud != google_config.client_id {
        return Err(
          anyhow!(
            "Google ID token audience does not match configured client_id"
          )
          .status_code(StatusCode::UNAUTHORIZED),
        );
      }

      find_google_user(&claims.sub)
        .await
        .status_code(StatusCode::UNAUTHORIZED)?
        .map(|u| u.id)
        .ok_or_else(|| {
          anyhow!("No Komodo user found for this Google identity")
            .status_code(StatusCode::UNAUTHORIZED)
        })
    })
  }
}
