//! # Configuring the Komodo Core API
//!
//! Komodo Core is configured by parsing base configuration file ([CoreConfig]), and overriding
//! any fields given in the file with ones provided on the environment: `KOMODO_` and the
//! field's path in uppercase (`KOMODO_DATABASE_ADDRESS` for `database.address`), each also
//! as `<NAME>_FILE` holding the value in a file. The
//! [example file](https://github.com/moghtech/komodo/blob/main/config/core.config.toml)
//! names the variable of each field. A blank variable counts as unset.
//!
//! The recommended method for running Komodo Core is via the docker image. This image has a default
//! configuration file provided in the image, meaning any custom configuration can be provided
//! on the environment alone. However, if a custom configuration file is prefered, it can be mounted
//! into the image at `/config/config.toml`.
//!

use std::{collections::HashMap, path::PathBuf};

use mogh_auth_client::config::{
  NamedOauthConfig, OidcConfig, PostQuantumSignatures,
  TokenExchangeConfig,
};
use mogh_logger::redact_url_credentials;
use serde::{Deserialize, Serialize};

use crate::{
  deserializers::option_string_list_deserializer,
  entities::{
    Timelength,
    config::DatabaseConfig,
    logger::{self, LogConfig},
  },
};

use super::{GitProvider, ImageRegistry, empty_or_redacted};

/// # Core Configuration File
///
/// The Core API initializes it's configuration by reading the environment,
/// parsing the [CoreConfig] schema from the config files found at
/// `KOMODO_CONFIG_PATHS` (files or directories, merged in order),
/// and then applying any config field overrides specified in the environment.
///
/// *Note.* The Komodo Core docker image includes the default core configuration found at
/// [https://github.com/moghtech/komodo/blob/main/config/core.config.toml](https://github.com/moghtech/komodo/blob/main/config/core.config.toml).
/// To configure the core api, you can either mount your own custom configuration file to
/// `/config/config.toml` inside the container,
/// or simply override whichever fields you need using the environment.
///
/// Refer to the [example file](https://github.com/moghtech/komodo/blob/main/config/core.config.toml) for a full example.
///
/// ⚠️ `Serialize` is for Core's environment table alone, derived
/// from `CoreConfig::default()` (mogh_config's `fields_of`). Never
/// serialize a loaded config: it holds secrets (the jwt secret,
/// passwords, client secrets, the `secrets` map). Log the
/// [sanitized](Self::sanitized) copy through `Debug` instead.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreConfig {
  // ===========
  // = General =
  // ===========
  /// The title of this Komodo Core deployment. Will be used in the browser page title.
  /// Default: 'Komodo'
  #[serde(default = "default_title")]
  pub title: String,

  /// The url users open Komodo at, scheme included,
  /// eg `https://komodo.domain.com` or `http://192.168.1.10:9120`.
  ///
  /// Used for the oauth / OIDC redirect urls, the passkey relying
  /// party, and the login session cookie: with an `https://` host
  /// the cookie is `Secure` (and named `__Host-id`), which browsers
  /// only keep over https. So when users open Komodo over plain
  /// http, this must be the `http://` url, or the login steps using
  /// the session (2fa, passkeys, OIDC / GitHub / Google) fail.
  #[serde(default = "default_host")]
  pub host: String,

  /// More addresses Core is reached at, in the form of `host`
  /// (eg. `http://komodo-core:9120`, an address inside the network).
  ///
  /// A request signed with a signing key is signed for the host of
  /// the address the client sends it to (its lowercase `host[:port]`,
  /// see [SigningKey][crate::entities::signing_key::SigningKey]), and
  /// Core only accepts it when that is the host of `host` or of one of
  /// these. So every address clients sign requests for has to be
  /// listed. List addresses which are this Core's alone: a request
  /// signed for another server's address would be accepted here too.
  /// Default: `[]`
  #[serde(default)]
  pub extra_hosts: Vec<String>,

  /// Port the core web server runs on.
  /// Default: 9120.
  #[serde(default = "default_core_port")]
  pub port: u16,

  /// IP address the core server binds to.
  /// Default: [::].
  #[serde(default = "default_core_bind_ip")]
  pub bind_ip: String,

  /// Which connecting peers are trusted to set the real client ip
  /// through the `X-Forwarded-For` / `X-Real-IP` headers, ie
  /// the reverse proxies in front of Core. The client ip is used
  /// for auth rate limiting and api key CIDR whitelists. A trusted
  /// proxy's `X-Forwarded-Host` / `X-Forwarded-Proto` also name the
  /// host a Periphery login (Periphery -> Core) binds its handshake
  /// to; from any other peer Core binds the `Host` header, so a
  /// proxy which isn't trusted must pass `Host` through unchanged.
  ///
  /// Every trusted proxy must append to (or overwrite)
  /// `X-Forwarded-For`, not only set `X-Real-IP`: the header is
  /// walked from the right, skipping trusted proxies, and the first
  /// untrusted ip is the client. `X-Real-IP` is only read without
  /// `X-Forwarded-For`, so behind a proxy which only sets it, a
  /// client sending `X-Forwarded-For` would choose its ip.
  ///
  /// - Empty (default): trust loopback and private ranges
  ///   (RFC 1918 / ULA), which covers a reverse proxy on the same
  ///   host, container, or private network. Note this also trusts
  ///   other peers on those ranges, like the docker userland proxy
  ///   (published ports), rootless networking, or VPN peers. Use
  ///   `["none"]` without a proxy, or list the proxy ips, if those
  ///   can reach Core directly.
  /// - `["all"]`: trust the headers from any peer. Only safe when
  ///   Core is unreachable except through the proxy.
  /// - `["none"]`: never trust the headers, always use the socket peer ip.
  /// - Otherwise a list of CIDR ranges / ips, where the keyword
  ///   `private` expands to the private ranges,
  ///   eg `["private", "203.0.113.10"]`.
  #[serde(default)]
  pub trusted_proxies: Vec<String>,

  /// Interface to use as default route in multi-NIC environments.
  #[serde(default)]
  pub internet_interface: String,

  /// Private key to use with Noise handshake to authenticate with Periphery agents.
  ///
  /// Supports openssl generated pem file, `openssl genpkey -algorithm X25519 -out private.key`.
  /// To load from file, use `private_key = "file:/path/to/private.key"`.
  ///
  /// A key given inline must be PKCS#8 (pem, or base64 der as
  /// `km key gen` prints it) or exactly 32 raw bytes: a shorter value
  /// would make a guessable key, and stops Core at startup.
  ///
  /// If a file is specified and does not exist, will try to generate one at the path
  /// and use it going forward. `KOMODO_PRIVATE_KEY_FILE=/path` names the
  /// key file (the same as `KOMODO_PRIVATE_KEY=file:/path`), it doesn't
  /// hold the key. A key file holds pem, base64 der, or exactly 32 raw
  /// bytes (one trailing line break allowed); one named by
  /// `KOMODO_PRIVATE_KEY_FILE` holding a shorter raw value (the value
  /// was trimmed and zero padded before 2.4) stops Core at startup.
  ///
  /// Note. The private key used can be overridden for individual Servers / Builders.
  ///
  /// Default: file:/config/keys/core.key
  #[serde(default = "default_private_key")]
  pub private_key: String,

  /// The key used to encrypt secrets stored on the database:
  /// secret Variables, git provider / image registry tokens,
  /// 2fa credentials, login provider client secrets,
  /// webhook secrets, and alerter endpoints.
  ///
  /// A 32 byte key, base64 encoded. Generate one with
  /// `km encryption-key generate`, or `openssl rand -base64 32`.
  /// To load from file, use `encryption_key = "file:/path/to/encryption.key"`.
  ///
  /// If a file is specified and does not exist, will generate one at the path
  /// and use it going forward. This is refused if the database already
  /// holds values encrypted with another key.
  ///
  /// ⚠️ Without this key, the encrypted values can't be recovered.
  /// Back it up separately from the database backups.
  ///
  /// Default: file:/config/keys/encryption.key
  #[serde(default = "default_encryption_key")]
  pub encryption_key: String,

  /// To rotate the encryption key, set the previous key here
  /// and the new key as `encryption_key`. On startup, all values
  /// still encrypted with this key are re-encrypted with `encryption_key`.
  /// After that, it is no longer used and can be removed.
  ///
  /// Supports `file:/path/to/encryption.old.key`.
  #[serde(default)]
  pub last_encryption_key: Option<String>,

  /// Default accepted public keys to allow Periphery to connect.
  /// Core gains knowledge of the Periphery public key through the noise handshake.
  /// If not provided, Periphery -> Core connected Servers must
  /// configure accepted public key individually.
  ///
  /// Supports multiple public keys seperated by commas or newlines.
  ///
  /// Supports openssl generated pem file, `openssl pkey -in private.key -pubout -out public.key`.
  /// To load from file, include `file:/path/to/public.key` in the list.
  ///
  /// A key given as Periphery logs it at startup, with the fingerprint
  /// of its post-quantum key behind it (`<public key>.<fingerprint>`),
  /// requires the Periphery to prove both.
  ///
  /// Note: If used, the accepted public key can still be overridden on individual Servers / Builders
  #[serde(
    default,
    alias = "periphery_public_key",
    deserialize_with = "option_string_list_deserializer"
  )]
  pub periphery_public_keys: Option<Vec<String>>,

  /// A TZ Identifier. If not provided, will use Core local timezone.
  /// https://en.wikipedia.org/wiki/List_of_tz_database_time_zones.
  /// Env: `KOMODO_TIMEZONE`, else `TZ`: with both set,
  /// `KOMODO_TIMEZONE` is used.
  #[serde(default)]
  pub timezone: String,

  /// Set the default pagination limit for the API and UI to use.
  /// Default: 50
  #[serde(default = "default_default_pagination_limit")]
  pub default_pagination_limit: u64,

  /// Disable user ability to use the UI to update resource configuration.
  #[serde(default)]
  pub ui_write_disabled: bool,

  /// Disable the popup confirm dialogs. All buttons will just be double click.
  #[serde(default)]
  pub disable_confirm_dialog: bool,

  /// Disable the UI websocket from automatically reconnecting.
  #[serde(default)]
  pub disable_websocket_reconnect: bool,

  /// Disable init system resource creation on fresh Komodo launch.
  /// These include the Backup Core Database and Global Auto Update procedures.
  #[serde(default)]
  pub disable_init_resources: bool,

  /// Enable the fancy TOML syntax highlighting
  #[serde(default)]
  pub enable_fancy_toml: bool,

  /// If defined, ensure an enabled first server exists with the name.
  /// If None and "first_server_address" is defined, will default to "Local".
  /// Set this and not 'first_server_address' for Periphery -> Core Server.
  /// Default: None
  pub first_server_name: Option<String>,

  /// If defined, ensure an enabled first server exists at this address.
  /// Example: `wss://periphery:8120`.
  /// In v1, was just 'first_server', maintains backward compatibility via alias.
  #[serde(alias = "first_server")]
  pub first_server_address: Option<String>,

  /// Configure database connection
  #[serde(default, alias = "mongo")]
  pub database: DatabaseConfig,

  // ================
  // = Auth / Login =
  // ================
  /// Enable login with local auth
  #[serde(default)]
  pub local_auth: bool,

  /// Configure a minimum password length, for new passwords
  /// (existing ones still log in).
  /// Default: 8
  #[serde(default = "default_min_password_length")]
  pub min_password_length: u16,

  /// Upon fresh launch, initalize an Admin user with this username.
  /// If this is not provided, no initial user will be created.
  pub init_admin_username: Option<String>,

  /// Upon fresh launch, initalize an Admin user with this password.
  /// Core logs a warning at startup for as long as that user
  /// still logs in with the default.
  /// Default: `changeme`
  #[serde(default = "default_init_admin_password")]
  pub init_admin_password: String,

  /// The public key of a signing key to create for the init admin
  /// with the user (an Ed25519 key, PEM or base64 SPKI), so an
  /// automation holds a credential before anyone logs in. Given as
  /// `<public key>.<fingerprint>` (with the fingerprint of its
  /// post-quantum key), the key is enrolled from the start, see
  /// `signed_request_post_quantum_signatures`. The
  /// private key stays with the automation, which signs its requests
  /// with it (eg. `km` with `KOMODO_CLI_SIGNING_KEY`). The key is
  /// created with the user, with `init_admin_signing_key_name`,
  /// `init_admin_signing_key_expires` and
  /// `init_admin_signing_key_cidr_whitelist`: a key setting Core
  /// refuses creates neither, with the reason in the log. Takes
  /// `init_admin_username`, and an empty key is no key.
  /// Default: none (no signing key is created)
  #[serde(default)]
  pub init_admin_signing_key: Option<String>,

  /// The name of the init admin's signing key.
  /// Default: `init-admin`
  #[serde(default = "default_init_admin_signing_key_name")]
  pub init_admin_signing_key_name: String,

  /// When the init admin's signing key expires, counted from its
  /// creation: `0` never, or a count with a unit, `s` seconds, `m`
  /// minutes, `h` hours, `d` days, `w` weeks, `y` years of 365 days
  /// (`90d`, `12h`). See [parse_expiry].
  /// Default: `0`
  #[serde(default = "default_init_admin_signing_key_expires")]
  pub init_admin_signing_key_expires: String,

  /// The source ips requests signed with the init admin's signing
  /// key are accepted from: CIDR ranges (`10.0.0.0/8`) or bare ips.
  /// Empty allows every ip.
  /// Default: `[]`
  #[serde(default)]
  pub init_admin_signing_key_cidr_whitelist: Vec<String>,

  /// Enable transparent mode, which gives all (enabled) users read access to all resources.
  /// The Updates and Alerts of `System` (eg. maintenance, variable and user admin changes) stay admin only.
  #[serde(default)]
  pub transparent_mode: bool,

  /// New users will be automatically enabled.
  /// Combined with transparent mode, this is suitable for a demo instance.
  #[serde(default)]
  pub enable_new_users: bool,

  /// Normally new users will be registered, but not enabled until an Admin enables them.
  /// With `disable_user_registration = true`, only the first user to log in will registered as a user.
  #[serde(default)]
  pub disable_user_registration: bool,

  /// Disable local (username/password) user registration only.
  /// When set, the "Sign Up" button is hidden and local signups are blocked,
  /// but OIDC and other external provider signups are still allowed.
  /// If not set, falls back to `disable_user_registration`.
  #[serde(default)]
  pub disable_local_user_registration: Option<bool>,

  /// Disable OIDC user registration only.
  /// When set, new users cannot register via OIDC,
  /// but local and other provider signups are still allowed.
  /// If not set, falls back to `disable_user_registration`.
  #[serde(default)]
  pub disable_oidc_user_registration: Option<bool>,

  /// List of usernames for which the update username / password
  /// APIs are disabled. Used by demo to lock the 'demo' : 'demo' login.
  /// Such a user can't create api keys / signing keys of their own
  /// either (admins still create them for Service Users), nor end the
  /// account's sessions (an admin can), which would log everyone
  /// sharing it out.
  ///
  /// To lock the api for all users, use `lock_login_credentials_for = ["__ALL__"]`
  #[serde(default)]
  pub lock_login_credentials_for: Vec<String>,

  /// Normally all users can create resources.
  /// If `disable_non_admin_create = true`, only admins will be able to create resources.
  #[serde(default)]
  pub disable_non_admin_create: bool,

  /// Optionally provide a specific jwt secret.
  /// Passing nothing or an empty string will cause one to be generated.
  /// Use a random secret of at least 32 bytes (eg. `openssl rand -hex 32`),
  /// anyone who knows it can issue tokens for any user. Core refuses to
  /// start with a shorter one.
  /// Default: "" (empty string)
  #[serde(default)]
  pub jwt_secret: String,

  /// Control how long distributed JWT remain valid for.
  /// Default: `1-day`.
  #[serde(default = "default_jwt_ttl")]
  pub jwt_ttl: Timelength,

  /// Requests which change how a user can log in (password, username,
  /// 2fa, linked logins, api keys, login providers, trusted issuers)
  /// require a login at most this many seconds ago.
  /// Older sessions are asked to log in again.
  ///
  /// For a token from token exchange (`/auth/token`,
  /// `ExchangeExternalForJwt`), the login is when the provider
  /// authenticated the user (the provider token's `auth_time`, else
  /// its `iat`), not the exchange. Providers with single sign-on can
  /// issue fresh tokens for an old login: have them authenticate the
  /// user again (eg. OIDC `prompt=login` or `max_age=0`).
  ///
  /// `0` disables the check. Api keys never pass it.
  ///
  /// The admin writes which mint lasting credentials
  /// (`CreateServiceUser`, `CreateApiKeyForServiceUser`,
  /// `CreateLocalUser`, `CreateOnboardingKey`) need the same recent
  /// login when made with a login token, and so do the writes which
  /// widen lasting access: `UpdateApiKey` / `UpdateSigningKey`
  /// enabling a key again or widening its `cidr_whitelist`,
  /// `UpdateUserAdmin` making a user an admin, and
  /// `UpdateUserBasePermissions` enabling a disabled user. Api keys
  /// and Actions, which have no login, make them as before.
  /// Default: 900 (15 minutes)
  #[serde(default = "default_reauthentication_window_seconds")]
  pub reauthentication_window_seconds: u64,

  /// How far the `X-API-TIMESTAMP` of a request signed with a
  /// signing key may be from Core's clock, in milliseconds: the clock
  /// difference clients may have, plus the time the request headers
  /// take to arrive. Core accepts each signed request once, and none
  /// signed before it started, so a captured request isn't accepted
  /// again within it. Raise it for clients without synchronized
  /// clocks or on slow networks, up to a minute.
  /// Default: 10000 (10 seconds)
  #[serde(default = "default_signed_request_timestamp_tolerance_ms")]
  pub signed_request_timestamp_tolerance_ms: u64,

  /// Which requests signed with a signing key Core takes without the
  /// post-quantum (ML-DSA-65) signature. A key is enrolled once Core
  /// stores the fingerprint of its post-quantum key: registered as
  /// `<public key>.<fingerprint>`, or by its first request signed
  /// with both keys (`km` and the clients sign with both).
  /// - `optional`: the Ed25519 signature alone is taken from every
  ///   key, also an enrolled one.
  /// - `enrolled`: an enrolled key has to sign with both keys.
  /// - `required`: only enrolled keys, signing with both: a new key
  ///   is registered with its fingerprint (one Core generates is
  ///   stored with it), and a key which is not enrolled is refused.
  ///
  /// Whatever this says, a request signed with another post-quantum
  /// key than the enrolled one is refused.
  /// Default: `enrolled`
  #[serde(default)]
  pub signed_request_post_quantum_signatures: PostQuantumSignatures,

  /// Number of days to keep login records, or 0 to disable pruning.
  /// Default: 90
  #[serde(default = "default_keep_login_records_for_days")]
  pub keep_login_records_for_days: u64,

  // ========
  // = OIDC =
  // ========
  /// The OIDC login provider of the config, read only over the api
  /// (super admins add more in Settings / Login). Its fields are the
  /// config file's flat keys with the `oidc_` prefix
  /// (`oidc_enabled`, `oidc_provider`, ...; the `[oidc]` table
  /// spelling loads the same) and the `KOMODO_OIDC_*` variables.
  /// See [OidcConfig] for the fields.
  #[serde(default)]
  pub oidc: OidcConfig,

  /// Accept the OIDC providers id tokens at the token exchange
  /// (`POST /auth/token`, RFC 8693) to get a Komodo token.
  #[serde(default)]
  pub oidc_token_exchange: TokenExchangeConfig,

  // =========
  // = Oauth =
  // =========
  /// Configure google oauth
  #[serde(default)]
  pub google_oauth: NamedOauthConfig,

  /// Accept Google id tokens at the token exchange
  /// (`POST /auth/token`, RFC 8693) to get a Komodo token.
  #[serde(default)]
  pub google_oauth_token_exchange: TokenExchangeConfig,

  /// Configure github oauth
  #[serde(default)]
  pub github_oauth: NamedOauthConfig,

  // =================
  // = Rate Limiting =
  // =================
  /// Disable the auth rate limiter.
  #[serde(default)]
  pub auth_rate_limit_disabled: bool,

  /// Set the max allowed failed attempts per client ip (IPv6 clients
  /// per /64) within the window. Password, 2fa and webhook secret
  /// attempts are counted strictly: a burst of concurrent attempts
  /// can't go past the limit either. Failed webhooks count apart, per
  /// client ip and resource.
  /// Default: 5
  #[serde(default = "default_auth_rate_limit_max_attempts")]
  pub auth_rate_limit_max_attempts: u16,

  /// The window failed attempts are counted in.
  /// `0` forgets every failure at once, turning the limiter off in
  /// effect (Core warns at startup): `auth_rate_limit_disabled` is
  /// the setting for that.
  /// Default: 15
  #[serde(default = "default_auth_rate_limit_window_seconds")]
  pub auth_rate_limit_window_seconds: u64,

  /// How many external logins (OIDC / GitHub / Google, and links of
  /// them) each client ip (IPv6 clients per /64) can start at once.
  /// The allowance refills evenly over `auth_login_start_window_seconds`.
  /// Starting a login needs no credentials, and holds a login session
  /// until the provider's callback, so this keeps a flood of login
  /// starts from pushing the logins of other users out of the
  /// session store (see `max_sessions`).
  ///
  /// The requests of logged in users which create a login session
  /// (beginning a link, or a passkey / TOTP enrollment) are limited
  /// per user instead, 10 at once, refilling over the same window.
  ///
  /// A refused login start is sent back to the login page with the
  /// error, a refused session start answered `429`. A start a browser
  /// makes from another site's page (eg. an image) is refused before
  /// it counts. The limits are mogh_auth_server's `LoginStartLimiter`.
  ///
  /// `0` disables both limits, as does `auth_rate_limit_disabled`.
  /// Default: 30
  #[serde(default = "default_auth_login_start_limit")]
  pub auth_login_start_limit: u32,

  /// The window `auth_login_start_limit` refills over, in seconds.
  /// `0` disables the limit.
  /// Default: 60
  #[serde(default = "default_auth_login_start_window_seconds")]
  pub auth_login_start_window_seconds: u64,

  // =======
  // = CORS =
  // =======
  /// List of CORS allowed origins, for a UI or client served from
  /// another origin than Core.
  /// If empty, no other origin is allowed (the UI Core serves itself
  /// needs none). `["*"]` allows any origin; never combine it with
  /// `cors_allow_credentials`.
  /// Example: `["https://komodo.example.com", "https://app.example.com"]`.
  #[serde(default)]
  pub cors_allowed_origins: Vec<String>,

  /// Tell CORS to allow credentials in requests.
  /// Used if needed for authentication proxy.
  #[serde(default)]
  pub cors_allow_credentials: bool,

  /// Use SameSite=None (actually allows samesite) instead of SameSite=Lax.
  /// The third option, SameSite=Strict, won't work with external login,
  /// as the session cookie will be lost on redirect with auth provider.
  ///
  /// Browsers only accept SameSite=None cookies with `Secure`, so this
  /// only works when `host` is https, or localhost / a loopback ip.
  /// Not needed for different ports of the same host (eg. the UI dev
  /// server on `localhost:5173`), which are the same site.
  #[serde(default)]
  pub session_allow_cross_site: bool,

  /// The most login sessions Core holds in memory. The login steps
  /// which take more than one request (2FA, passkeys, external
  /// logins) keep their state in a session for a few minutes. When
  /// full, the sessions closest to expiry are dropped, and their
  /// logins have to start over. Keep it well above the number of
  /// logins in progress at once. Must be at least 1.
  /// Default: 10000
  #[serde(default = "default_max_sessions")]
  pub max_sessions: usize,

  /// How long a client has to send the headers of a request, in
  /// seconds, counted from the connection being accepted (after the
  /// TLS handshake) or, on a kept alive HTTP/1 connection, from the
  /// previous response. Clients which don't are disconnected, so
  /// connections can't be held open by sending nothing, or headers
  /// slowly (slowloris), and idle keep-alive connections are closed
  /// after this long. `0` waits without a limit.
  /// Default: 30
  #[serde(default = "default_http_header_read_timeout_seconds")]
  pub http_header_read_timeout_seconds: u64,

  // ====================
  // = Security Headers =
  // ====================
  /// `X-Content-Type-Options` header value.
  /// Default is `nosniff`. Set as empty string
  /// to omit the header.
  #[serde(default = "default_x_content_type_options")]
  pub x_content_type_options: String,
  /// `X-Frame-Options` header value. Set an empty string to
  /// omit the header entirely and allow iframe on any origin. Use `"SAMEORIGIN"` to allow
  /// same-origin embedding only. Defaults to `"DENY"`.
  #[serde(default = "default_x_frame_options")]
  pub x_frame_options: String,
  /// `X-XSS-PROTECTION` header value. Set an empty string to
  /// omit the header entirely. Default: `0`, the XSS auditor of the
  /// old browsers which have one turned off (current browsers have
  /// none). `1; mode=block`, the default before 2.4, let a page of
  /// another site probe Komodo's pages by what got blocked; the
  /// `content_security_policy` is the protection against XSS.
  #[serde(default = "default_x_xss_protection")]
  pub x_xss_protection: String,
  /// Apply Referrer Policy directives.
  /// If empty string, no header is applied.
  /// Default: `strict-origin-when-cross-origin`
  #[serde(default = "default_referrer_policy")]
  pub referrer_policy: String,
  /// Apply Content Security Policy directives.
  /// If empty string, no header is applied.
  /// Default: empty string (no header)
  ///
  /// A policy the UI works under (mogh_ui's README explains each
  /// source): `default-src 'self'; style-src 'self' 'unsafe-inline';
  /// img-src 'self' data: https:; worker-src 'self' blob:; object-src
  /// 'none'; base-uri 'self'; frame-ancestors 'self'; form-action
  /// 'self'`. With `default-src 'self'` alone (the example given
  /// before), the UI renders unstyled.
  ///
  /// The API docs page (`/docs`) is answered with this policy plus
  /// the sources it loads (mogh_server's
  /// `docs_content_security_policy`: `script-src 'self'
  /// https://cdn.jsdelivr.net/npm/@scalar/; font-src 'self'
  /// https://fonts.scalar.com`), the other pages with the policy as
  /// it is. A policy setting `script-src` / `font-src` itself keeps
  /// them on that page too, so it names those sources there for
  /// `/docs` to work.
  #[serde(default)]
  pub content_security_policy: String,

  // ============
  // = Webhooks =
  // ============
  /// Used to verify validity from webhooks.
  /// Should be some secure hash maybe 20-40 chars.
  /// It is given to git provider when configuring the webhook.
  ///
  /// The example values of the bundled config files
  /// (`a_random_secret`, `a_random_webhook_secret`) are public:
  /// Core doesn't use them, and logs an error. Without a webhook
  /// secret, webhooks are refused unless the resource sets its own.
  #[serde(default)]
  pub webhook_secret: String,

  /// Override the webhook listener base url, if None will use the address defined as 'host'.
  /// Example: `https://webhooks.komo.do`
  ///
  /// This can be used if Komodo Core sits on an internal network which is
  /// unreachable directly from the open internet.
  /// A reverse proxy in a public network can forward webhooks to Komodo.
  #[serde(default)]
  pub webhook_base_url: String,

  // ===========
  // = Logging =
  // ===========
  /// Configure logging
  #[serde(default)]
  pub logging: LogConfig,

  /// Pretty-log (multi-line) the startup config
  /// for easier human readability.
  #[serde(default)]
  pub pretty_startup_config: bool,

  /// Unsafe: logs unsanitized config on startup,
  /// in order to verify everything is being
  /// passed correctly.
  #[serde(default)]
  pub unsafe_unsanitized_startup_config: bool,

  // ===========
  // = Pruning =
  // ===========
  /// Number of days to keep stats, or 0 to disable pruning.
  /// Stats older than this number of days are deleted on a daily cycle
  /// Default: 14
  #[serde(default = "default_prune_days")]
  pub keep_stats_for_days: u64,

  /// Number of days to keep alerts, or 0 to disable pruning.
  /// Alerts older than this number of days are deleted on a daily cycle
  /// Default: 14
  #[serde(default = "default_prune_days")]
  pub keep_alerts_for_days: u64,

  /// Number of days to keep Updates (and their logs), or 0 to disable
  /// pruning. Finished Updates older than this number of days are
  /// deleted on a daily cycle and when Core starts, except the latest
  /// ones which resource states and last run times are derived from
  /// (eg. a Build's last run, which failed).
  /// Default: 0
  #[serde(default)]
  pub keep_updates_for_days: u64,

  // ==================
  // = Poll Intervals =
  // ==================
  /// Interval at which to poll resources for any updates / automated actions.
  /// Options: https://docs.rs/komodo_client/latest/komodo_client/entities/enum.Timelength.html
  /// Default: `1-hr`.
  #[serde(default = "default_poll_interval")]
  pub resource_poll_interval: Timelength,

  /// Interval at which to collect server stats and send any alerts.
  /// Default: `15-sec`
  #[serde(default = "default_monitoring_interval")]
  pub monitoring_interval: Timelength,

  /// How long a container must be continuously unhealthy (failing its Docker healthcheck)
  /// before a `ContainerUnhealthy` / `StackUnhealthy` alert is opened.
  /// Dampens alerts from healthchecks which flap between healthy and unhealthy.
  /// Default: `1-min`
  #[serde(default = "default_unhealthy_alert_dwell")]
  pub unhealthy_alert_dwell: Timelength,

  /// How long the latest image digest fetched from a registry is reused
  /// by automated update checks (Global Auto Update, batch checks)
  /// before querying the registry again. Manual single resource
  /// update checks always query the registry.
  /// Default: `10-min`
  #[serde(default = "default_image_digest_cache_ttl")]
  pub image_digest_cache_ttl: Timelength,

  // ===================
  // = Cloud Providers =
  // ===================
  /// Configure AWS credentials to use with AWS builds / server launches.
  #[serde(default)]
  pub aws: AwsCredentials,

  // =================
  // = Git Providers =
  // =================
  /// Configure git credentials used to clone private repos.
  /// Supports any git provider.
  #[serde(default, alias = "git_provider")]
  pub git_providers: Vec<GitProvider>,

  // ======================
  // = Registry Providers =
  // ======================
  /// Configure image registry credentials used to push / pull images.
  ///
  /// Pre v2.3.0, called `docker_registries`
  #[serde(
    default,
    alias = "image_registry",
    alias = "docker_registry",
    alias = "docker_registries"
  )]
  pub image_registries: Vec<ImageRegistry>,

  // ===========
  // = Secrets =
  // ===========
  /// Configure core-based secrets. These will be preferentially interpolated into
  /// values if they contain a matching secret. Otherwise, the periphery will have to have the
  /// secret configured.
  #[serde(default)]
  pub secrets: HashMap<String, String>,

  // =======
  // = SSL =
  // =======
  /// Whether to enable ssl.
  #[serde(default)]
  pub ssl_enabled: bool,

  /// Path to the ssl key.
  /// Default: `/config/ssl/key.pem`.
  #[serde(default = "default_ssl_key_file")]
  pub ssl_key_file: String,

  /// Path to the ssl cert.
  /// Default: `/config/ssl/cert.pem`.
  ///
  /// A renewed key / cert written to `ssl_key_file` / `ssl_cert_file`
  /// is served within a minute, without a restart.
  #[serde(default = "default_ssl_cert_file")]
  pub ssl_cert_file: String,

  // =========
  // = Other =
  // =========
  /// Configure directory to store sync files.
  /// Default: `/syncs`
  #[serde(default = "default_sync_directory")]
  pub sync_directory: PathBuf,

  /// Specify the directory used to clone stack / repo / build repos, for latest hash / contents.
  /// The default is fine when using a container.
  /// Default: `/repo-cache`
  #[serde(default = "default_repo_directory")]
  pub repo_directory: PathBuf,

  /// Specify the directory used to temporarily write typescript files used with actions.
  /// Default: `/action-cache`
  #[serde(default = "default_action_directory")]
  pub action_directory: PathBuf,

  /// The address of Core's Action listener: a second listener, on a
  /// loopback address only, which serves the Komodo API to the
  /// scripts of Action runs. The credential Core hands each run is
  /// only accepted there, never on the public `port`, so a reverse
  /// proxy in front of Core can't pass it on, and one which leaks is
  /// of no use from another host. Port `0` picks a free port each
  /// time Core starts. Core refuses to start with an address which
  /// isn't a loopback one.
  /// Default: `127.0.0.1:0`
  #[serde(default = "default_action_listen_address")]
  pub action_listen_address: String,

  /// The path to the built ui folder.
  /// Default: `/app/ui`
  #[serde(default = "default_ui_path")]
  pub ui_path: String,

  /// The `index.html` is always served with
  /// `Cache-Control: no-cache`, so browsers revalidate it, with its
  /// content hash (computed on startup) as ETag. This serves it
  /// without the ETag, eg. when `index.html` changes without a
  /// Core restart.
  #[serde(default)]
  pub ui_index_force_no_cache: bool,
}

fn default_title() -> String {
  String::from("Komodo")
}

fn default_host() -> String {
  String::from("https://komodo.example.com")
}

fn default_core_port() -> u16 {
  9120
}

fn default_core_bind_ip() -> String {
  "[::]".to_string()
}

fn default_private_key() -> String {
  String::from("file:/config/keys/core.key")
}

fn default_encryption_key() -> String {
  String::from("file:/config/keys/encryption.key")
}

fn default_reauthentication_window_seconds() -> u64 {
  15 * 60
}

fn default_keep_login_records_for_days() -> u64 {
  90
}

fn default_default_pagination_limit() -> u64 {
  50
}

fn default_ui_path() -> String {
  "/app/ui".to_string()
}

fn default_jwt_ttl() -> Timelength {
  Timelength::OneDay
}

fn default_min_password_length() -> u16 {
  8
}

fn default_init_admin_password() -> String {
  String::from("changeme")
}

fn default_init_admin_signing_key_name() -> String {
  String::from("init-admin")
}

fn default_init_admin_signing_key_expires() -> String {
  String::from("0")
}

fn default_signed_request_timestamp_tolerance_ms() -> u64 {
  10_000
}

/// How long a credential the config creates lasts
/// (`init_admin_signing_key_expires`), counted from its creation:
/// `None` for no expiry, given as `0` (or `never`), else the length
/// as a count with a unit: `s` seconds, `m` minutes, `h` hours, `d`
/// days, `w` weeks, `y` years of 365 days (`90d`, `12h`, `2w`). The
/// unit may be spelled out (`90 days`, `12 hours`). A count of zero
/// is no expiry too. Anything else is an error naming what was
/// expected, never a silent "never".
pub fn parse_expiry(
  value: &str,
) -> anyhow::Result<Option<std::time::Duration>> {
  use anyhow::{anyhow, bail};

  let value = value.trim();
  if value == "0" || value.eq_ignore_ascii_case("never") {
    return Ok(None);
  }
  let digits = value
    .find(|c: char| !c.is_ascii_digit())
    .unwrap_or(value.len());
  let (count, unit) = value.split_at(digits);
  let unit = unit.trim();
  let count: u64 = count.parse().map_err(|_| {
    anyhow!(
      "Invalid expiry '{value}': expected `0` for no expiry, or a \
      count with a unit, eg. `90d` (`s`, `m`, `h`, `d`, `w`, `y`)"
    )
  })?;
  let seconds_per_unit = match unit.to_ascii_lowercase().as_str() {
    "s" | "sec" | "secs" | "second" | "seconds" => 1,
    "m" | "min" | "mins" | "minute" | "minutes" => 60,
    "h" | "hr" | "hrs" | "hour" | "hours" => 60 * 60,
    "d" | "day" | "days" => 24 * 60 * 60,
    "w" | "wk" | "wks" | "week" | "weeks" => 7 * 24 * 60 * 60,
    "y" | "yr" | "yrs" | "year" | "years" => 365 * 24 * 60 * 60,
    "" => bail!(
      "Invalid expiry '{value}': a count needs a unit, eg. `90d` \
      (`s`, `m`, `h`, `d`, `w`, `y`), or `0` for no expiry"
    ),
    _ => bail!(
      "Invalid expiry '{value}': unknown unit '{unit}', expected \
      `s`, `m`, `h`, `d`, `w` or `y`, eg. `90d`"
    ),
  };
  if count == 0 {
    return Ok(None);
  }
  let seconds =
    count.checked_mul(seconds_per_unit).ok_or_else(|| {
      anyhow!("Invalid expiry '{value}': too far in the future")
    })?;
  Ok(Some(std::time::Duration::from_secs(seconds)))
}

fn default_auth_rate_limit_max_attempts() -> u16 {
  5
}

fn default_auth_rate_limit_window_seconds() -> u64 {
  15
}

fn default_auth_login_start_limit() -> u32 {
  30
}

fn default_auth_login_start_window_seconds() -> u64 {
  60
}

fn default_max_sessions() -> usize {
  mogh_server::session::DEFAULT_MAX_SESSIONS
}

fn default_http_header_read_timeout_seconds() -> u64 {
  30
}

fn default_x_content_type_options() -> String {
  String::from("nosniff")
}

fn default_x_frame_options() -> String {
  String::from("DENY")
}

/// mogh_server's default (since 4.0), see [CoreConfig::x_xss_protection].
fn default_x_xss_protection() -> String {
  String::from("0")
}

fn default_referrer_policy() -> String {
  String::from("strict-origin-when-cross-origin")
}

fn default_sync_directory() -> PathBuf {
  PathBuf::from("/syncs")
}

fn default_repo_directory() -> PathBuf {
  PathBuf::from("/repo-cache")
}

fn default_action_directory() -> PathBuf {
  PathBuf::from("/action-cache")
}

fn default_action_listen_address() -> String {
  String::from("127.0.0.1:0")
}

fn default_prune_days() -> u64 {
  14
}

fn default_poll_interval() -> Timelength {
  Timelength::OneHour
}

fn default_monitoring_interval() -> Timelength {
  Timelength::FifteenSeconds
}

fn default_unhealthy_alert_dwell() -> Timelength {
  Timelength::OneMinute
}

fn default_image_digest_cache_ttl() -> Timelength {
  Timelength::TenMinutes
}

fn default_ssl_key_file() -> String {
  "/config/ssl/key.pem".to_string()
}

fn default_ssl_cert_file() -> String {
  "/config/ssl/cert.pem".to_string()
}

impl Default for CoreConfig {
  fn default() -> Self {
    Self {
      title: default_title(),
      host: default_host(),
      extra_hosts: Default::default(),
      port: default_core_port(),
      bind_ip: default_core_bind_ip(),
      trusted_proxies: Default::default(),
      internet_interface: Default::default(),
      private_key: default_private_key(),
      encryption_key: default_encryption_key(),
      last_encryption_key: Default::default(),
      periphery_public_keys: Default::default(),
      timezone: Default::default(),
      default_pagination_limit: default_default_pagination_limit(),
      ui_write_disabled: Default::default(),
      disable_confirm_dialog: Default::default(),
      disable_websocket_reconnect: Default::default(),
      disable_init_resources: Default::default(),
      enable_fancy_toml: Default::default(),
      first_server_address: Default::default(),
      first_server_name: Default::default(),
      database: Default::default(),
      local_auth: Default::default(),
      min_password_length: default_min_password_length(),
      init_admin_username: Default::default(),
      init_admin_password: default_init_admin_password(),
      init_admin_signing_key: Default::default(),
      init_admin_signing_key_name:
        default_init_admin_signing_key_name(),
      init_admin_signing_key_expires:
        default_init_admin_signing_key_expires(),
      init_admin_signing_key_cidr_whitelist: Default::default(),
      transparent_mode: Default::default(),
      enable_new_users: Default::default(),
      disable_user_registration: Default::default(),
      disable_local_user_registration: Default::default(),
      disable_oidc_user_registration: Default::default(),
      lock_login_credentials_for: Default::default(),
      disable_non_admin_create: Default::default(),
      jwt_secret: Default::default(),
      jwt_ttl: default_jwt_ttl(),
      reauthentication_window_seconds:
        default_reauthentication_window_seconds(),
      signed_request_timestamp_tolerance_ms:
        default_signed_request_timestamp_tolerance_ms(),
      signed_request_post_quantum_signatures: Default::default(),
      keep_login_records_for_days:
        default_keep_login_records_for_days(),
      oidc: Default::default(),
      oidc_token_exchange: Default::default(),
      google_oauth: Default::default(),
      google_oauth_token_exchange: Default::default(),
      github_oauth: Default::default(),
      auth_rate_limit_disabled: Default::default(),
      auth_rate_limit_max_attempts:
        default_auth_rate_limit_max_attempts(),
      auth_rate_limit_window_seconds:
        default_auth_rate_limit_window_seconds(),
      auth_login_start_limit: default_auth_login_start_limit(),
      auth_login_start_window_seconds:
        default_auth_login_start_window_seconds(),
      cors_allowed_origins: Default::default(),
      cors_allow_credentials: Default::default(),
      session_allow_cross_site: Default::default(),
      max_sessions: default_max_sessions(),
      http_header_read_timeout_seconds:
        default_http_header_read_timeout_seconds(),
      x_content_type_options: default_x_content_type_options(),
      x_frame_options: default_x_frame_options(),
      x_xss_protection: default_x_xss_protection(),
      referrer_policy: default_referrer_policy(),
      content_security_policy: Default::default(),
      webhook_secret: Default::default(),
      webhook_base_url: Default::default(),
      logging: Default::default(),
      pretty_startup_config: Default::default(),
      unsafe_unsanitized_startup_config: Default::default(),
      keep_stats_for_days: default_prune_days(),
      keep_alerts_for_days: default_prune_days(),
      keep_updates_for_days: Default::default(),
      resource_poll_interval: default_poll_interval(),
      monitoring_interval: default_monitoring_interval(),
      unhealthy_alert_dwell: default_unhealthy_alert_dwell(),
      image_digest_cache_ttl: default_image_digest_cache_ttl(),
      aws: Default::default(),
      git_providers: Default::default(),
      image_registries: Default::default(),
      secrets: Default::default(),
      ssl_enabled: Default::default(),
      ssl_key_file: default_ssl_key_file(),
      ssl_cert_file: default_ssl_cert_file(),
      ui_path: default_ui_path(),
      ui_index_force_no_cache: Default::default(),
      sync_directory: default_sync_directory(),
      repo_directory: default_repo_directory(),
      action_directory: default_action_directory(),
      action_listen_address: default_action_listen_address(),
    }
  }
}

impl CoreConfig {
  /// The config for the startup log: secrets redacted, and every url
  /// / address shown without the credentials it may carry in its
  /// userinfo (`https://user:password@host`) or its query
  /// (`mogh_logger::redact_url_credentials`). None should carry any,
  /// but one which does (eg. an address behind an authenticating
  /// proxy) must not end up in the log and its OTLP export.
  pub fn sanitized(&self) -> CoreConfig {
    let config = self.clone();
    CoreConfig {
      title: config.title,
      host: redact_url_credentials(&config.host),
      extra_hosts: config
        .extra_hosts
        .iter()
        .map(|host| redact_url_credentials(host))
        .collect(),
      port: config.port,
      bind_ip: config.bind_ip,
      trusted_proxies: config.trusted_proxies,
      private_key: if self.private_key.starts_with("file:") {
        self.private_key.clone()
      } else {
        empty_or_redacted(&self.private_key)
      },
      encryption_key: if self.encryption_key.starts_with("file:") {
        self.encryption_key.clone()
      } else {
        empty_or_redacted(&self.encryption_key)
      },
      last_encryption_key: self.last_encryption_key.as_ref().map(
        |key| {
          if key.starts_with("file:") {
            key.clone()
          } else {
            empty_or_redacted(key)
          }
        },
      ),
      periphery_public_keys: config.periphery_public_keys,
      timezone: config.timezone,
      default_pagination_limit: config.default_pagination_limit,
      first_server_address: config
        .first_server_address
        .as_deref()
        .map(redact_url_credentials),
      first_server_name: config.first_server_name,
      jwt_secret: empty_or_redacted(&config.jwt_secret),
      jwt_ttl: config.jwt_ttl,
      reauthentication_window_seconds: config
        .reauthentication_window_seconds,
      signed_request_timestamp_tolerance_ms: config
        .signed_request_timestamp_tolerance_ms,
      signed_request_post_quantum_signatures: config
        .signed_request_post_quantum_signatures,
      keep_login_records_for_days: config.keep_login_records_for_days,
      internet_interface: config.internet_interface,
      resource_poll_interval: config.resource_poll_interval,
      monitoring_interval: config.monitoring_interval,
      unhealthy_alert_dwell: config.unhealthy_alert_dwell,
      image_digest_cache_ttl: config.image_digest_cache_ttl,
      keep_stats_for_days: config.keep_stats_for_days,
      keep_alerts_for_days: config.keep_alerts_for_days,
      keep_updates_for_days: config.keep_updates_for_days,
      logging: logger::sanitized(&config.logging),
      pretty_startup_config: config.pretty_startup_config,
      unsafe_unsanitized_startup_config: config
        .unsafe_unsanitized_startup_config,
      transparent_mode: config.transparent_mode,
      ui_write_disabled: config.ui_write_disabled,
      disable_confirm_dialog: config.disable_confirm_dialog,
      disable_websocket_reconnect: config.disable_websocket_reconnect,
      disable_init_resources: config.disable_init_resources,
      enable_fancy_toml: config.enable_fancy_toml,
      enable_new_users: config.enable_new_users,
      disable_user_registration: config.disable_user_registration,
      disable_local_user_registration: config
        .disable_local_user_registration,
      disable_oidc_user_registration: config
        .disable_oidc_user_registration,
      disable_non_admin_create: config.disable_non_admin_create,
      lock_login_credentials_for: config.lock_login_credentials_for,
      local_auth: config.local_auth,
      min_password_length: config.min_password_length,
      init_admin_username: config
        .init_admin_username
        .map(|u| empty_or_redacted(&u)),
      init_admin_password: empty_or_redacted(
        &config.init_admin_password,
      ),
      // A public key, shown as it is: whoever holds the private key
      // signs with it, the public key verifies only.
      init_admin_signing_key: config.init_admin_signing_key,
      init_admin_signing_key_name: config.init_admin_signing_key_name,
      init_admin_signing_key_expires: config
        .init_admin_signing_key_expires,
      init_admin_signing_key_cidr_whitelist: config
        .init_admin_signing_key_cidr_whitelist,
      oidc: {
        let mut oidc = config.oidc;
        oidc.sanitize();
        // Credentials in their userinfo stop Core before this
        // (`auth::check_static_provider_urls`), a query doesn't.
        oidc.provider = redact_url_credentials(&oidc.provider);
        oidc.redirect_host =
          redact_url_credentials(&oidc.redirect_host);
        // The other apps' client ids.
        oidc.additional_audiences = oidc
          .additional_audiences
          .iter()
          .map(|aud| empty_or_redacted(aud))
          .collect();
        oidc
      },
      oidc_token_exchange: config.oidc_token_exchange,
      google_oauth_token_exchange: config.google_oauth_token_exchange,
      google_oauth: NamedOauthConfig {
        enabled: config.google_oauth.enabled,
        client_id: empty_or_redacted(&config.google_oauth.client_id),
        client_secret: empty_or_redacted(
          &config.google_oauth.client_secret,
        ),
      },
      github_oauth: NamedOauthConfig {
        enabled: config.github_oauth.enabled,
        client_id: empty_or_redacted(&config.github_oauth.client_id),
        client_secret: empty_or_redacted(
          &config.github_oauth.client_secret,
        ),
      },
      auth_rate_limit_disabled: config.auth_rate_limit_disabled,
      auth_rate_limit_max_attempts: config
        .auth_rate_limit_max_attempts,
      auth_rate_limit_window_seconds: config
        .auth_rate_limit_window_seconds,
      auth_login_start_limit: config.auth_login_start_limit,
      auth_login_start_window_seconds: config
        .auth_login_start_window_seconds,
      cors_allowed_origins: config
        .cors_allowed_origins
        .iter()
        .map(|origin| redact_url_credentials(origin))
        .collect(),
      cors_allow_credentials: config.cors_allow_credentials,
      session_allow_cross_site: config.session_allow_cross_site,
      max_sessions: config.max_sessions,
      http_header_read_timeout_seconds: config
        .http_header_read_timeout_seconds,
      x_content_type_options: config.x_content_type_options,
      x_frame_options: config.x_frame_options,
      x_xss_protection: config.x_xss_protection,
      referrer_policy: config.referrer_policy,
      content_security_policy: config.content_security_policy,
      webhook_secret: empty_or_redacted(&config.webhook_secret),
      webhook_base_url: redact_url_credentials(
        &config.webhook_base_url,
      ),
      database: config.database.sanitized(),
      aws: AwsCredentials {
        access_key_id: empty_or_redacted(&config.aws.access_key_id),
        secret_access_key: empty_or_redacted(
          &config.aws.secret_access_key,
        ),
      },
      secrets: config
        .secrets
        .into_iter()
        .map(|(id, secret)| (id, empty_or_redacted(&secret)))
        .collect(),
      git_providers: config
        .git_providers
        .into_iter()
        .map(|mut provider| {
          provider.accounts.iter_mut().for_each(|account| {
            account.token = empty_or_redacted(&account.token);
          });
          provider
        })
        .collect(),
      image_registries: config
        .image_registries
        .into_iter()
        .map(|mut provider| {
          provider.accounts.iter_mut().for_each(|account| {
            account.token = empty_or_redacted(&account.token);
          });
          provider
        })
        .collect(),
      ssl_enabled: config.ssl_enabled,
      ssl_key_file: config.ssl_key_file,
      ssl_cert_file: config.ssl_cert_file,
      ui_path: config.ui_path,
      ui_index_force_no_cache: config.ui_index_force_no_cache,
      repo_directory: config.repo_directory,
      action_directory: config.action_directory,
      action_listen_address: config.action_listen_address,
      sync_directory: config.sync_directory,
    }
  }
}

/// Provide AWS credentials for Komodo to use.
///
/// Each field is optional: a variable alone (eg.
/// `KOMODO_AWS_ACCESS_KEY_ID`) sets its field without an `[aws]`
/// section in the config file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AwsCredentials {
  /// The aws ACCESS_KEY_ID
  pub access_key_id: String,
  /// The aws SECRET_ACCESS_KEY
  pub secret_access_key: String,
}

impl mogh_server::ServerConfig for &CoreConfig {
  fn bind_ip(&self) -> &str {
    &self.bind_ip
  }
  fn port(&self) -> u16 {
    self.port
  }
  /// mogh_server fails the startup on an error (before binding),
  /// with "Invalid 'trusted_proxies' config" as its context, and
  /// logs the policy it took.
  fn trusted_proxies(
    &self,
  ) -> anyhow::Result<mogh_server::TrustedProxies> {
    mogh_server::TrustedProxies::from_config(&self.trusted_proxies)
  }
  fn ssl_enabled(&self) -> bool {
    self.ssl_enabled
  }
  fn ssl_key_file(&self) -> &str {
    &self.ssl_key_file
  }
  fn ssl_cert_file(&self) -> &str {
    &self.ssl_cert_file
  }
  fn x_content_type_options(&self) -> &str {
    &self.x_content_type_options
  }
  fn x_frame_options(&self) -> &str {
    &self.x_frame_options
  }
  fn x_xss_protection(&self) -> &str {
    &self.x_xss_protection
  }
  fn referrer_policy(&self) -> &str {
    &self.referrer_policy
  }
  fn content_security_policy(&self) -> &str {
    &self.content_security_policy
  }
  fn header_read_timeout(&self) -> Option<std::time::Duration> {
    header_read_timeout(self.http_header_read_timeout_seconds)
  }
}

/// `http_header_read_timeout_seconds` as the server takes it:
/// `0` waits without a limit.
pub fn header_read_timeout(
  seconds: u64,
) -> Option<std::time::Duration> {
  (seconds > 0).then(|| std::time::Duration::from_secs(seconds))
}

impl mogh_server::cors::CorsConfig for &CoreConfig {
  fn allowed_origins(&self) -> &[String] {
    &self.cors_allowed_origins
  }
  fn allow_credentials(&self) -> bool {
    self.cors_allow_credentials
  }
}

impl mogh_server::session::SessionConfig for &CoreConfig {
  fn host(&self) -> &str {
    &self.host
  }
  fn host_env_field(&self) -> &str {
    "KOMODO_HOST"
  }
  fn expiry_seconds(&self) -> i64 {
    60 * 3
  }
  fn allow_cross_site(&self) -> bool {
    self.session_allow_cross_site
  }
  fn max_sessions(&self) -> usize {
    self.max_sessions
  }
}

#[cfg(test)]
mod tests {
  use mogh_server::{ServerConfig as _, session::SessionConfig as _};

  use super::*;

  /// The startup log never shows the OTLP collector credentials.
  #[test]
  fn sanitized_config_redacts_the_otlp_credentials() {
    let config = CoreConfig {
      logging: LogConfig {
        otlp_endpoint: String::from(
          "https://123456:hunter2@otlp-gateway.grafana.net/otlp",
        ),
        ..Default::default()
      },
      ..Default::default()
    };
    let sanitized = config.sanitized();
    assert!(!format!("{sanitized:?}").contains("hunter2"));
    assert!(
      sanitized
        .logging
        .otlp_endpoint
        .ends_with("@otlp-gateway.grafana.net/otlp")
    );
  }

  /// The startup log never shows a credential written into a url or
  /// address (its userinfo or its query), and shows the ones without
  /// as they are.
  #[test]
  fn sanitized_config_redacts_url_credentials() {
    let config = CoreConfig {
      host: String::from("https://user:hunter1@komodo.example.com"),
      extra_hosts: vec![
        String::from("http://komodo-core:9120?token=hunter2"),
        String::from("http://komodo-core:9120"),
      ],
      first_server_address: Some(String::from(
        "wss://ci:hunter3@periphery:8120",
      )),
      webhook_base_url: String::from(
        "https://hook:hunter4@komodo.example.com",
      ),
      cors_allowed_origins: vec![String::from(
        "https://ui:hunter5@ui.example.com",
      )],
      oidc: OidcConfig {
        provider: String::from(
          "https://idp.example.com/app?key=hunter6",
        ),
        redirect_host: String::from(
          "https://svc:hunter7@idp.example.com",
        ),
        ..Default::default()
      },
      database: DatabaseConfig {
        address: String::from("admin:hunter8@mongo:27017"),
        ..Default::default()
      },
      ..Default::default()
    };
    let sanitized = config.sanitized();
    let logged = format!("{sanitized:?}");
    for secret in 1..=8 {
      assert!(
        !logged.contains(&format!("hunter{secret}")),
        "{logged}"
      );
    }
    assert_eq!(
      sanitized.host,
      "https://##############@komodo.example.com/"
    );
    assert_eq!(
      sanitized.extra_hosts,
      [
        "http://komodo-core:9120/?##############",
        "http://komodo-core:9120"
      ]
    );
    assert_eq!(
      sanitized.database.address,
      "##############@mongo:27017"
    );
    // Without credentials, as written.
    let config = CoreConfig {
      host: String::from("https://komodo.example.com"),
      first_server_address: Some(String::from(
        "https://periphery:8120",
      )),
      ..Default::default()
    };
    let sanitized = config.sanitized();
    assert_eq!(sanitized.host, "https://komodo.example.com");
    assert_eq!(
      sanitized.first_server_address.as_deref(),
      Some("https://periphery:8120")
    );
    assert_eq!(sanitized.database.address, "localhost:27017");
  }

  /// The init admin's signing key is a public key, shown as it is:
  /// it verifies signatures and makes none. The other signing key
  /// settings come with it, defaults included.
  #[test]
  fn sanitized_config_keeps_the_init_admin_public_key() {
    let config = CoreConfig {
      init_admin_username: Some(String::from("admin")),
      init_admin_password: String::from("hunter2"),
      init_admin_signing_key: Some(String::from(
        "MCowBQYDK2VwAyEApublic",
      )),
      extra_hosts: vec![String::from("http://komodo-core:9120")],
      ..Default::default()
    };
    let sanitized = config.sanitized();
    assert!(!format!("{sanitized:?}").contains("hunter2"));
    assert_eq!(
      sanitized.init_admin_signing_key.as_deref(),
      Some("MCowBQYDK2VwAyEApublic")
    );
    assert_eq!(sanitized.init_admin_signing_key_name, "init-admin");
    assert_eq!(sanitized.init_admin_signing_key_expires, "0");
    assert!(
      sanitized.init_admin_signing_key_cidr_whitelist.is_empty()
    );
    assert_eq!(sanitized.extra_hosts, ["http://komodo-core:9120"]);
    assert_eq!(
      sanitized.signed_request_timestamp_tolerance_ms,
      10_000
    );
    assert_eq!(
      sanitized.signed_request_post_quantum_signatures,
      PostQuantumSignatures::Enrolled
    );
    let required = CoreConfig {
      signed_request_post_quantum_signatures:
        PostQuantumSignatures::Required,
      ..Default::default()
    };
    assert_eq!(
      required.sanitized().signed_request_post_quantum_signatures,
      PostQuantumSignatures::Required
    );
    // A config file without them has the defaults too.
    let from_file: CoreConfig =
      serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(from_file.init_admin_signing_key, None);
    assert_eq!(from_file.init_admin_signing_key_name, "init-admin");
    assert_eq!(from_file.init_admin_signing_key_expires, "0");
    assert!(from_file.extra_hosts.is_empty());
    assert_eq!(
      from_file.signed_request_timestamp_tolerance_ms,
      10_000
    );
    assert_eq!(
      from_file.signed_request_post_quantum_signatures,
      PostQuantumSignatures::Enrolled
    );
    // The policy is spelled in snake case.
    for (spelled, policy) in [
      ("optional", PostQuantumSignatures::Optional),
      ("enrolled", PostQuantumSignatures::Enrolled),
      ("required", PostQuantumSignatures::Required),
    ] {
      let from_file: CoreConfig = serde_json::from_value(
        serde_json::json!({ "signed_request_post_quantum_signatures": spelled }),
      )
      .unwrap();
      assert_eq!(
        from_file.signed_request_post_quantum_signatures,
        policy
      );
    }
    assert!(
      serde_json::from_value::<CoreConfig>(
        serde_json::json!({ "signed_request_post_quantum_signatures": "always" }),
      )
      .is_err()
    );
  }

  /// `init_admin_signing_key_expires`: `0` or `never` is no expiry,
  /// else a count with a unit (spelled out or not), and anything
  /// else is an error naming what was expected.
  #[test]
  fn expiries_are_parsed() {
    use std::time::Duration;
    let parse = |value: &str| parse_expiry(value).unwrap();
    assert_eq!(parse("0"), None);
    assert_eq!(parse(" never "), None);
    assert_eq!(parse("NEVER"), None);
    assert_eq!(parse("0d"), None);
    assert_eq!(parse("30s"), Some(Duration::from_secs(30)));
    assert_eq!(parse("5m"), Some(Duration::from_secs(5 * 60)));
    assert_eq!(parse("12h"), Some(Duration::from_secs(12 * 3600)));
    assert_eq!(parse("90d"), Some(Duration::from_secs(90 * 86_400)));
    assert_eq!(
      parse("90 days"),
      Some(Duration::from_secs(90 * 86_400))
    );
    assert_eq!(parse("2w"), Some(Duration::from_secs(14 * 86_400)));
    assert_eq!(
      parse("1 year"),
      Some(Duration::from_secs(365 * 86_400))
    );
    for invalid in
      ["", "90", "soon", "d", "-1d", "1x", "1.5d", "1d2h"]
    {
      let e = parse_expiry(invalid).unwrap_err().to_string();
      assert!(e.starts_with("Invalid expiry"), "{invalid}: {e}");
    }
    let e = parse_expiry(&format!("{}y", u64::MAX)).unwrap_err();
    assert!(e.to_string().contains("too far"), "{e}");
  }

  #[test]
  fn server_limits_default_when_not_configured() {
    let config: CoreConfig =
      serde_json::from_value(serde_json::json!({})).unwrap();
    for config in [&config, &CoreConfig::default()] {
      assert_eq!(config.http_header_read_timeout_seconds, 30);
      assert_eq!(
        config.header_read_timeout(),
        Some(std::time::Duration::from_secs(30))
      );
      assert_eq!(
        mogh_server::session::SessionConfig::max_sessions(&config),
        mogh_server::session::DEFAULT_MAX_SESSIONS
      );
      assert_eq!(config.auth_login_start_limit, 30);
      assert_eq!(config.auth_login_start_window_seconds, 60);
    }
  }

  #[test]
  fn server_limits_are_passed_to_the_server() {
    let config: CoreConfig =
      serde_json::from_value(serde_json::json!({
        "http_header_read_timeout_seconds": 5,
        "max_sessions": 500,
        "auth_login_start_limit": 0,
      }))
      .unwrap();
    let config = &config;
    assert_eq!(
      config.header_read_timeout(),
      Some(std::time::Duration::from_secs(5))
    );
    assert_eq!(config.max_sessions(), 500);
    assert_eq!(config.auth_login_start_limit, 0);
    // Kept in the logged config.
    let sanitized = config.sanitized();
    assert_eq!(sanitized.http_header_read_timeout_seconds, 5);
    assert_eq!(sanitized.max_sessions, 500);
    // 0 disables the timeout.
    assert_eq!(header_read_timeout(0), None);
  }
}
