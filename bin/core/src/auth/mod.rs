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
use mogh_auth_client::{
  config::{ExternalLoginProvider, TrustedIssuer},
  passkey::Passkey,
};
use mogh_auth_server::{
  AuthImpl, Login, RequestAuthentication,
  api_key::{AuthApiKey, BoxAuthApiKey},
  middleware::{
    check_api_key_cidr_whitelist, verify_api_key_secret_async,
  },
  provider::{
    external::ExternalLoginInfo,
    jwt::JwtProvider,
    passkey::PasskeyProvider,
    workload::{WorkloadAccess, WorkloadIdentity},
  },
  rand::random_string,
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
    validations::{
      validate_api_key_name, validate_password, validate_username,
    },
  },
  state::db_client,
};

use self::workload_access::OutOfSync;

mod api_key;
mod external;
mod load_cache;
mod login_provider;
mod trusted_issuer;
mod user;
mod workload;

pub mod action_key;
pub mod audit;
pub mod login_start;
pub mod middleware;
pub mod session;
pub mod workload_access;

pub use user::{AuthUser, CidrUser};

/// The example `jwt_secret` of the bundled `compose.env`.
const EXAMPLE_JWT_SECRET: &str = "a_random_jwt_secret";

pub static JWT_PROVIDER: LazyLock<JwtProvider> =
  LazyLock::new(|| {
    let config = core_config();
    // Anyone who knows the secret can issue tokens for any user.
    // A short one is warned about by the jwt provider itself.
    let secret = if config.jwt_secret.is_empty() {
      random_string(40)
    } else if config.jwt_secret == EXAMPLE_JWT_SECRET {
      error!(
        "'jwt_secret' (KOMODO_JWT_SECRET) is the example value \
        from compose.env, which anyone can issue tokens with. It \
        is not used: Core uses a random secret instead, so logins \
        don't survive a restart (or work across replicas). Set it \
        to a random secret of at least 32 bytes, eg. \
        'openssl rand -hex 32'."
      );
      random_string(40)
    } else {
      config.jwt_secret.clone()
    };
    let ttl_ms = get_timelength_in_ms(
      config.jwt_ttl.to_string().parse().unwrap_or_else(|e| {
        warn!(
          "Failed to parse 'jwt_ttl' | Using default of 1-day | {e:?}"
        );
        Timelength::OneDay
      }),
    );
    // Fixed app-specific iss / aud claims. Note this is a
    // one-time forced re-login when upgrading from JWTs
    // issued without these claims.
    JwtProvider::new(secret.as_bytes(), ttl_ms)
      .with_iss("Komodo")
      .with_aud("Komodo")
  });

pub static GENERAL_RATE_LIMITER: LazyLock<Arc<RateLimiter>> =
  LazyLock::new(|| {
    let config = core_config();
    RateLimiter::new(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts as usize,
      Duration::from_secs(config.auth_rate_limit_window_seconds),
    )
  });

static LOCAL_LOGIN_RATE_LIMITER: LazyLock<Arc<RateLimiter>> =
  LazyLock::new(|| {
    let config = core_config();
    RateLimiter::new(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts as usize,
      Duration::from_secs(config.auth_rate_limit_window_seconds),
    )
  });

/// Who request credentials authenticate as ([resolve_credential]).
#[derive(Debug, PartialEq)]
pub enum Credential {
  /// The user on the database with this `id`. A login token is a
  /// login `session` ([session::check]), an api key isn't.
  User {
    id: String,
    session: Option<session::Session>,
  },
  /// A running Action ([action_key]), which authenticates as the
  /// built in Action user, never loaded from the database. Only
  /// accepted straight from Core's own host
  /// ([action_key::check_origin]).
  Action,
}

/// Authenticates the request credentials, without loading the user.
///
/// - Jwt: validated (signature, expiry, iss / aud).
/// - Api key: a running Action's ([action_key]), or one on the
///   database: expiry checked, secret bcrypt verified, and the
///   api key cidr whitelist enforced against `ip`.
/// - Public key (a request signed with a signing key): not supported
///   for Komodo users. Without [AuthImpl::signing_keys_enabled], the
///   auth server already refuses signed requests before this.
///
/// A jwt or database api key must name the id of a user on the
/// database ([is_credential_user_id]), never a built in admin user.
pub async fn resolve_credential(
  auth: RequestAuthentication,
  ip: IpAddr,
) -> mogh_error::Result<Credential> {
  let (user_id, session) = match auth {
    RequestAuthentication::Jwt(jwt) => {
      let claims = KomodoAuthImpl
        .jwt_provider()
        .decode_claims(&jwt)
        .status_code(StatusCode::UNAUTHORIZED)?;
      let session = session::Session::new(&jwt, claims.iat);
      (claims.sub, Some(session))
    }
    RequestAuthentication::ApiKey { key, secret } => {
      if let Some(res) = action_key::authenticate(&key, &secret) {
        return res.map(|_| Credential::Action);
      }
      let api_key = KomodoAuthImpl.get_api_key(key, secret).await?;
      check_api_key_cidr_whitelist(api_key.as_ref(), ip)?;
      (api_key.user_id().to_string(), None)
    }
    RequestAuthentication::PublicKey(_) => {
      return Err(
        signing_keys_unsupported()
          .status_code(StatusCode::UNAUTHORIZED),
      );
    }
  };
  // Whichever credential named it, the user id must be one of a
  // user on the database, never a built in admin.
  check_credential_user_id(&user_id)?;
  Ok(Credential::User {
    id: user_id,
    session,
  })
}

/// Whether a user id named by a credential (a jwt subject, the owner
/// of an api key) is the id of a user on the database. So a token
/// signed with a leaked or guessed secret, or an api key record
/// written to the database by other means, can't name a built in
/// admin user (eg. `System`, which [find_user] resolves), or a user
/// by username.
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
/// `authenticate_request` ([KomodoAuthImpl::handle_request_authentication]),
/// then answers the ones of workload users whose trusted issuer is out
/// of sync ([workload_access::answer_out_of_sync]) and of ended login
/// sessions ([session::answer_session_ended]), neither counted against
/// the auth rate limit. Every router of authenticated requests goes
/// through this.
pub fn authenticated<const REQUIRE_USER_ENABLED: bool>(
  router: axum::Router,
) -> axum::Router {
  router
    .layer(axum::middleware::from_fn(
      workload_access::answer_out_of_sync,
    ))
    .layer(axum::middleware::from_fn(session::answer_session_ended))
    .layer(axum::middleware::from_fn(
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
  /// old provider token again is not a fresh login. Api keys never
  /// pass it for the account requests.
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
      let origin = action_key::RequestOrigin::of(
        req.headers(),
        req.extensions(),
      );
      match middleware::authenticate_user(
        auth,
        ip,
        origin,
        require_user_enabled,
      )
      .await
      {
        Ok(mut user) => {
          // Sanitize the user for safety before
          // attaching to the request handlers.
          user.sanitize();
          req.extensions_mut().insert(user);
        }
        // Not a refused credential, so not counted against the auth
        // rate limit: answered `503` by the next middleware
        // ([authenticated]). Without the user extension, the
        // handlers can't run even without it.
        Err(e) if OutOfSync::is(&e) => {
          req.extensions_mut().insert(OutOfSync);
        }
        // Not a refused credential either, see [session::SessionEnded].
        Err(e) if session::SessionEnded::is(&e) => {
          req.extensions_mut().insert(session::SessionEnded);
        }
        Err(e) => return Err(e),
      }
      Ok(req)
    })
  }

  /// Used by the auth management api, which loads the user after
  /// this ([AuthImpl::get_user], 401 for a deleted user) and refuses
  /// disabled users itself ([AuthUser]'s `is_enabled`: 403 for
  /// everything but `GetUserId`). The user is recorded for the
  /// audit of the request.
  fn get_user_id_from_request_authentication(
    &self,
    auth: RequestAuthentication,
    ip: IpAddr,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async move {
      match resolve_credential(auth, ip).await? {
        Credential::User { id, session } => {
          if session.is_some() {
            // The auth server loads the user itself after this,
            // but not the session.
            let user = get_credential_user(&id).await?;
            session::check(&user, session.as_ref())?;
          }
          // Lets a password / 2FA change keep this session
          // ([session::end_other_sessions]).
          session::set_manage_request(session.as_ref());
          audit::set_actor(&id);
          Ok(id)
        }
        // The auth api manages the callers own login and credentials,
        // which the Action user has none of.
        Credential::Action => Err(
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
          .await?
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

  fn validate_username(
    &self,
    username: &str,
  ) -> mogh_error::Result<()> {
    validate_username(username).status_code(StatusCode::BAD_REQUEST)
  }

  // =========
  // = STATE =
  // =========

  fn jwt_provider(&self) -> &JwtProvider {
    &JWT_PROVIDER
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

  fn record_login(
    &self,
    login: Login,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async move {
      audit::record_login(login).await;
      Ok(())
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
        .context("Failed to create user on database")?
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
      let Some(user) = db_client()
        .users
        .find_one(doc! { "username": &username })
        .await?
      else {
        return Ok(None);
      };
      load_auth_user(user).await.map(Some)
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
        .context("Failed to update user username on database.")?;

      Ok(())
    })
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
      db_client()
        .set_user_hashed_password(
          &user,
          hashed_password,
          session::end_other_sessions(),
        )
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

  fn static_trusted_issuers(&self) -> Vec<TrustedIssuer> {
    trusted_issuer::static_issuers()
  }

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

      // Enrolling / unenrolling ends the other sessions. The passkey
      // login also stores the passkey (its counter), which doesn't.
      let update = session::with_end_other_sessions(update);
      update_one_by_id(&db_client().users, &user_id, update, None)
        .await
        .context(
          "Failed to update user passkey options on database",
        )?;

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
        session::with_end_other_sessions(doc! {
          "$set": {
            "totp.secret": totp_secret,
            "totp.confirmed_at": komodo_timestamp(),
            "totp.recovery_codes": recovery_codes,
          }
        }),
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
        session::with_end_other_sessions(doc! {
          "$set": {
            "totp.secret": "",
            "totp.confirmed_at": 0,
            "totp.recovery_codes": [],
          }
        }),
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
  fn validate_api_key_name(
    &self,
    api_key_name: &str,
  ) -> mogh_error::Result<()> {
    validate_api_key_name(api_key_name)
      .status_code(StatusCode::BAD_REQUEST)
  }

  fn get_api_key(
    &self,
    key: String,
    secret: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<BoxAuthApiKey>>
  {
    Box::pin(async move {
      let api_key = api_key::find_api_key(&key)
        .await
        .map_err(authentication_failed)?
        // Treat expired keys the same as missing keys.
        .filter(|api_key| !api_key::api_key_expired(api_key));
      // Runs a dummy hash when the key is missing, so response
      // timing does not reveal whether the key exists.
      // bcrypt is CPU heavy, this runs it off the async runtime.
      let hashed_secret =
        api_key.as_ref().map(|api_key| api_key.secret.clone());
      verify_api_key_secret_async(
        &KomodoAuthImpl,
        secret,
        hashed_secret,
      )
      .await?;
      let api_key = api_key.context("Invalid client credentials")?;
      Ok(
        AuthApiKey {
          user_id: api_key.user_id,
          cidr_whitelist: api_key.cidr_whitelist,
        }
        .into(),
      )
    })
  }

  fn get_api_key_owner_id(
    &self,
    key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async move {
      let api_key = api_key::find_api_key(&key)
        .await?
        .context("No api key with key found")
        .status_code(StatusCode::NOT_FOUND)?;
      Ok(api_key.user_id)
    })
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
      api_key::delete_api_key(&key).await.map_err(Into::into)
    })
  }

  // ================
  // = SIGNING KEYS =
  // ================
  // Komodo has no signing keys: users authenticate with api keys.
  // `signing_keys_enabled` is left `false` (the default), so the
  // auth server refuses requests signed with a signing key up front
  // (401 "Signing keys are not enabled"), without reading their
  // body or verifying a signature. The overrides below make the
  // management requests fail with a clear 4xx rather than the
  // crate's "Must implement" 500s.

  fn create_signing_key(
    &self,
    _user_id: String,
    _body: mogh_auth_client::api::manage::CreateApiKey,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async {
      Err(
        signing_keys_unsupported()
          .status_code(StatusCode::BAD_REQUEST),
      )
    })
  }

  fn get_signing_key(
    &self,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<BoxAuthApiKey>>
  {
    Box::pin(async {
      Err(
        signing_keys_unsupported()
          .status_code(StatusCode::UNAUTHORIZED),
      )
    })
  }

  /// `DeleteSigningKey`: there are none to delete. The default
  /// would answer with [Self::get_signing_key]'s 401, which reads
  /// as an invalid session to clients.
  fn get_signing_key_owner_id(
    &self,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async {
      Err(
        anyhow!("No signing key found")
          .status_code(StatusCode::NOT_FOUND),
      )
    })
  }

  fn delete_signing_key(
    &self,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async {
      Err(
        signing_keys_unsupported()
          .status_code(StatusCode::BAD_REQUEST),
      )
    })
  }
}

fn signing_keys_unsupported() -> anyhow::Error {
  anyhow!(
    "Signing keys are not supported by Komodo, use an api key instead"
  )
}

#[cfg(test)]
mod tests {
  use super::*;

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
  /// Action user, without the database, straight from this host.
  #[tokio::test]
  async fn action_credential_authenticates_as_action_user() {
    let credential = action_key::ActionCredential::issue();
    assert_eq!(
      resolve_credential(api_key(&credential), LOCALHOST)
        .await
        .unwrap(),
      Credential::Action
    );
    let user = middleware::authenticate_user(
      api_key(&credential),
      LOCALHOST,
      action_key::RequestOrigin::ThisHost,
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

  /// Through a proxy, or from another host, it is refused.
  #[tokio::test]
  async fn action_credential_refused_from_other_origins() {
    let credential = action_key::ActionCredential::issue();
    let e = middleware::authenticate_user(
      api_key(&credential),
      LOCALHOST,
      action_key::RequestOrigin::Other,
      true,
    )
    .await
    .unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
  }

  /// The auth api, which manages the callers own credentials,
  /// refuses a running Action's api key.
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
    assert_eq!(e.status, StatusCode::FORBIDDEN);
  }
}
