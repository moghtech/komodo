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
  user::{NewUserParams, User, UserConfig},
};
use mogh_auth_client::{
  config::{ExternalLoginProvider, TrustedIssuer},
  passkey::Passkey,
};
use mogh_auth_server::{
  AuthImpl, Login, RequestAuthentication,
  api_key::{AuthApiKey, BoxAuthApiKey},
  middleware::{
    check_api_key_cidr_whitelist, get_jwt_user_id,
    verify_api_key_secret,
  },
  provider::{
    external::ExternalLoginInfo, jwt::JwtProvider,
    passkey::PasskeyProvider, workload::WorkloadIdentity,
  },
  rand::random_string,
  user::BoxAuthUser,
};
use mogh_error::{AddStatusCode, AddStatusCodeError, StatusCode};
use mogh_pki::RotatableKeyPair;
use mogh_rate_limit::RateLimiter;

use crate::{
  config::{core_config, core_keys},
  encryption::{
    self, USER_PASSKEY, USER_TOTP_RECOVERY_CODES, USER_TOTP_SECRET,
  },
  helpers::{
    query::get_user,
    validations::{
      validate_api_key_name, validate_password, validate_username,
    },
  },
  state::db_client,
};

mod api_key;
mod external;
mod load_cache;
mod login_provider;
mod trusted_issuer;
mod user;
mod workload;

pub mod audit;
pub mod middleware;

pub use user::{AuthUser, CidrUser};

pub static JWT_PROVIDER: LazyLock<JwtProvider> =
  LazyLock::new(|| {
    let config = core_config();
    let secret = if config.jwt_secret.is_empty() {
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

/// Authenticates the request credentials to a user id,
/// without loading the user.
///
/// - Jwt: validated (signature, expiry, iss / aud).
/// - Api key: expiry checked, secret bcrypt verified,
///   and the api key cidr whitelist enforced against `ip`.
/// - Public key: not supported for Komodo users.
pub async fn resolve_user_id(
  auth: RequestAuthentication,
  ip: IpAddr,
) -> mogh_error::Result<String> {
  match auth {
    RequestAuthentication::Jwt(jwt) => {
      get_jwt_user_id(&KomodoAuthImpl, &jwt)
    }
    RequestAuthentication::ApiKey { key, secret } => {
      let api_key = KomodoAuthImpl.get_api_key(key, secret).await?;
      check_api_key_cidr_whitelist(api_key.as_ref(), ip)?;
      Ok(api_key.user_id().to_string())
    }
    RequestAuthentication::PublicKey(_) => Err(
      api_key_v2_unsupported().status_code(StatusCode::UNAUTHORIZED),
    ),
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

/// Runs the startup maintenance of the auth state:
/// the workload users of the trusted issuers, and the links
/// to login providers which no longer exist. Failures are logged.
pub async fn startup_checks() {
  trusted_issuer::sync_static_workload_users().await;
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

  fn reauthentication_window_secs(&self) -> u64 {
    core_config().reauthentication_window_seconds
  }

  fn get_user(
    &self,
    user_id: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<BoxAuthUser>>
  {
    Box::pin(async move {
      let user = get_user(&user_id)
        .await
        .status_code(StatusCode::NOT_FOUND)?;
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
      let mut user =
        middleware::authenticate_user(auth, ip, require_user_enabled)
          .await?;
      // Sanitize the user for safety before
      // attaching to the request handlers.
      user.sanitize();
      req.extensions_mut().insert(user);
      Ok(req)
    })
  }

  /// Used by the auth management api. Disabled users are refused,
  /// and the user is recorded for the audit of the request.
  fn get_user_id_from_request_authentication(
    &self,
    auth: RequestAuthentication,
    ip: IpAddr,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<String>> {
    Box::pin(async move {
      let user_id = resolve_user_id(auth, ip).await?;
      let user = get_user(&user_id)
        .await
        .status_code(StatusCode::UNAUTHORIZED)?;
      if !user.enabled {
        return Err(
          anyhow!("Invalid user credentials")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }
      audit::set_actor(&user_id);
      Ok(user_id)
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
        .set_user_hashed_password(&user, hashed_password)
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
      let user = get_user(&user_id).await?;
      let stored = user
        .totp
        .recovery_codes
        .iter()
        .find(|stored| {
          encryption::open(stored, USER_TOTP_RECOVERY_CODES, &user_id)
            .is_ok_and(|code| code.as_str() == hashed_code)
        })
        .context("Invalid recovery code")
        .status_code(StatusCode::UNAUTHORIZED)?;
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
      if res.modified_count != 1 {
        return Err(
          anyhow!("Recovery code already used")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }
      Ok(())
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
        .await?
        // Treat expired keys the same as missing keys.
        .filter(|api_key| !api_key::api_key_expired(api_key));
      // Runs a dummy hash when the key is missing, so response
      // timing does not reveal whether the key exists.
      // bcrypt is CPU heavy, keep it off the async runtime.
      let hashed_secret =
        api_key.as_ref().map(|api_key| api_key.secret.clone());
      tokio::task::spawn_blocking(move || {
        verify_api_key_secret(
          &KomodoAuthImpl,
          &secret,
          hashed_secret.as_deref(),
        )
      })
      .await
      .context("Failed to run api secret verification")??;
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

  fn server_private_key(&self) -> Option<&RotatableKeyPair> {
    Some(core_keys())
  }

  // Api key v2 (public key handshake) is not supported by Komodo.
  // Override the defaults so requests get a clear 4xx
  // rather than the crate's "Must implement" 500s.

  fn create_api_key_v2(
    &self,
    _user_id: String,
    _body: mogh_auth_client::api::manage::CreateApiKey,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async {
      Err(
        api_key_v2_unsupported().status_code(StatusCode::BAD_REQUEST),
      )
    })
  }

  fn get_api_key_v2(
    &self,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<BoxAuthApiKey>>
  {
    Box::pin(async {
      Err(
        api_key_v2_unsupported()
          .status_code(StatusCode::UNAUTHORIZED),
      )
    })
  }

  fn delete_api_key_v2(
    &self,
    _public_key: String,
  ) -> mogh_auth_server::DynFuture<mogh_error::Result<()>> {
    Box::pin(async {
      Err(
        api_key_v2_unsupported().status_code(StatusCode::BAD_REQUEST),
      )
    })
  }
}

fn api_key_v2_unsupported() -> anyhow::Error {
  anyhow!("Api key v2 (public key) authentication is not supported")
}
