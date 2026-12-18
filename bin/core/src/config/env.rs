//! Core's environment, read as the last config source by
//! mogh_config's [EnvSource]: each variable of [core_env_source]
//! overrides one config field, whatever the config files hold. See
//! [EnvSource] for the rules every variable follows: names in any
//! case, `<NAME>_FILE` holding the value in a file (eg. a docker
//! secret), blank meaning unset, the older names still read (with a
//! warning when the current name is set too), errors naming the
//! variable and never its value.

use std::ffi::OsString;

use anyhow::anyhow;
use komodo_client::entities::config::core::CoreConfig;
use mogh_config::EnvSource;
use zeroize::Zeroizing;

/// The older names of variables, still read: `(older, current)`.
/// With both set, the current one is used and the older one ignored
/// with a warning.
///
/// The OAuth client credentials were named when their fields were
/// `id` / `secret` (`KOMODO_GITHUB_OAUTH_ID`). They are read under
/// the names of their fields too (`KOMODO_GITHUB_OAUTH_CLIENT_ID`),
/// the form of `KOMODO_OIDC_CLIENT_ID` and of Cicada's variables, as
/// the current ones.
pub(super) const ALIASES: [(&str, &str); 12] = [
  ("KOMODO_GITHUB_OAUTH_ID", "KOMODO_GITHUB_OAUTH_CLIENT_ID"),
  (
    "KOMODO_GITHUB_OAUTH_SECRET",
    "KOMODO_GITHUB_OAUTH_CLIENT_SECRET",
  ),
  ("KOMODO_GOOGLE_OAUTH_ID", "KOMODO_GOOGLE_OAUTH_CLIENT_ID"),
  (
    "KOMODO_GOOGLE_OAUTH_SECRET",
    "KOMODO_GOOGLE_OAUTH_CLIENT_SECRET",
  ),
  (
    "KOMODO_PERIPHERY_PUBLIC_KEY",
    "KOMODO_PERIPHERY_PUBLIC_KEYS",
  ),
  ("KOMODO_FIRST_SERVER", "KOMODO_FIRST_SERVER_ADDRESS"),
  ("KOMODO_MONGO_URI", "KOMODO_DATABASE_URI"),
  ("KOMODO_MONGO_ADDRESS", "KOMODO_DATABASE_ADDRESS"),
  ("KOMODO_MONGO_USERNAME", "KOMODO_DATABASE_USERNAME"),
  ("KOMODO_MONGO_PASSWORD", "KOMODO_DATABASE_PASSWORD"),
  ("KOMODO_MONGO_APP_NAME", "KOMODO_DATABASE_APP_NAME"),
  ("KOMODO_MONGO_DB_NAME", "KOMODO_DATABASE_DB_NAME"),
];

/// The config fields the config type also takes under another key
/// (`#[serde(alias)]`), which a config file may use: `(field, key)`.
/// The file's value moves to the field's own key before the
/// variables are set, so they set one field of it.
const KEY_ALIASES: [(&str, &str); 7] = [
  ("database", "mongo"),
  ("first_server_address", "first_server"),
  ("periphery_public_keys", "periphery_public_key"),
  ("google_oauth.client_id", "id"),
  ("google_oauth.client_secret", "secret"),
  ("github_oauth.client_id", "id"),
  ("github_oauth.client_secret", "secret"),
];

/// The login provider tables a config file may also spell flat, as
/// top-level keys with a prefix (`oidc_enabled` for `oidc.enabled`,
/// the spelling of every config since 2.3.3): `(table, prefix)`.
/// The table spelling loads too (`[google_oauth]`, as 2.3.3 wrote
/// it), and the variables are the same either way.
const FLAT_PREFIXES: [(&str, &str); 5] = [
  ("oidc", "oidc_"),
  ("oidc_token_exchange", "oidc_token_exchange_"),
  ("github_oauth", "github_oauth_"),
  ("google_oauth", "google_oauth_"),
  (
    "google_oauth_token_exchange",
    "google_oauth_token_exchange_",
  ),
];

/// Core's environment variables, see the module docs. The table is
/// derived from the config type: every leaf of `CoreConfig::default()`
/// (as it serializes, so a field added to the config gets its
/// variable with it), named `KOMODO_` and its path uppercased, but
/// for the lists of tables and the map read from config files only
/// (`git_providers`, `image_registries`, `secrets`). The older names,
/// the keys a field is also read under and the tables spelled flat
/// are listed here, as the type doesn't carry them.
pub(super) fn core_env_source() -> EnvSource {
  let env = EnvSource::new("KOMODO_")
    .fields_of(&CoreConfig::default())
    .without(["git_providers", "image_registries", "secrets"])
    // Empty in the default, which `DatabaseConfig` leaves out as
    // it serializes (it serializes elsewhere too, the skips stay).
    .fields([
      "database.uri",
      "database.username",
      "database.password",
    ]);
  let env = ALIASES
    .into_iter()
    .fold(env, |env, (older, current)| env.alias(older, current));
  let env = KEY_ALIASES
    .into_iter()
    .fold(env, |env, (path, key)| env.key_alias(path, key));
  FLAT_PREFIXES
    .into_iter()
    .fold(env, |env, (path, prefix)| env.flat_prefix(path, prefix))
    // Compose files and container platforms set `TZ`, also for the
    // other programs of the container: read when KOMODO_TIMEZONE
    // isn't set, without a warning when both are.
    .fallback("TZ", "KOMODO_TIMEZONE")
    // The key files Core reads itself, and creates when there is
    // none (or rotates the key in): the field gets `file:<path>`, as
    // mogh_pki's / the encryption key's `file:` spec.
    .file_spec([
      "KOMODO_ENCRYPTION_KEY",
      "KOMODO_LAST_ENCRYPTION_KEY",
      "KOMODO_PRIVATE_KEY",
    ])
    // A security header is left out when empty, which these
    // variables must be able to say.
    .allow_empty([
      "KOMODO_X_CONTENT_TYPE_OPTIONS",
      "KOMODO_X_FRAME_OPTIONS",
      "KOMODO_X_XSS_PROTECTION",
      "KOMODO_REFERRER_POLICY",
      "KOMODO_CONTENT_SECURITY_POLICY",
    ])
}

/// Refuses (stops Core at startup) `KOMODO_PRIVATE_KEY_FILE`
/// naming an existing key file which holds a raw private key shorter
/// than 32 bytes, once the one line break after it is removed
/// (D-X2). Before 2.4 the variable held the key: its value was
/// trimmed and zero padded into one. 2.4 refuses a key that short
/// given inline, and as a key file (what the variable names now)
/// mogh_pki would load it silently: as another key (a line break
/// left in is a key byte), or as the guessable key it was. PEM and
/// base64 DER files are longer, a file of exactly 32 raw bytes (with
/// or without one line break) is the key, a missing file is created
/// with a new key, a file which can't be read or holds nothing is
/// left to the key loading, which names it. The error names the
/// variable and the file, never the value.
pub(super) fn refuse_short_raw_key_file(
  vars: &[(OsString, OsString)],
) -> anyhow::Result<()> {
  for (name, value) in vars {
    let Some(name) = name.to_str() else {
      continue;
    };
    if !name.eq_ignore_ascii_case("KOMODO_PRIVATE_KEY_FILE") {
      continue;
    }
    let path = value.to_string_lossy();
    let path = path.trim();
    if path.is_empty() {
      continue;
    }
    let Ok(contents) = std::fs::read(path) else {
      continue;
    };
    let contents = Zeroizing::new(contents);
    let key = contents
      .strip_suffix(b"\r\n")
      .or_else(|| contents.strip_suffix(b"\n"))
      .unwrap_or(&contents);
    if !key.iter().all(u8::is_ascii_whitespace) && key.len() < 32 {
      return Err(anyhow!(
        "{name} names the key file {path:?}, which holds a raw private key shorter than 32 bytes. \
        A private key must be pkcs8 encoded (pem, or base64 der) or exactly 32 raw bytes: a shorter raw \
        value would be used as the key itself, which anybody can find from the public key. Before v2.4 the \
        variable held the key, trimmed and zero padded. Generate a key (`km key gen`) and write it to the file."
      ));
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use std::{ffi::OsString, path::Path};

  use komodo_client::entities::{
    Timelength,
    config::core::CoreConfig,
    logger::{LogLevel, StdioLogMode},
  };

  use super::{
    super::{load_core_config, loader_env},
    ALIASES, core_env_source,
  };

  /// A temporary directory, removed on drop.
  struct TestDir(std::path::PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let path = std::env::temp_dir().join(format!(
        "komodo_core_env_test_{}_{name}",
        std::process::id()
      ));
      let _ = std::fs::remove_dir_all(&path);
      std::fs::create_dir_all(&path).unwrap();
      TestDir(path)
    }

    fn write(&self, file: &str, contents: &str) -> String {
      let path = self.0.join(file);
      std::fs::write(&path, contents).unwrap();
      path.display().to_string()
    }
  }

  impl Drop for TestDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  /// Loads the config as Core does, with `vars` as its whole
  /// environment. Without KOMODO_CONFIG_PATHS of its own, no config
  /// file is read (not even a `/config` of the test host).
  fn load(vars: &[(&str, &str)]) -> anyhow::Result<CoreConfig> {
    let mut env = vars
      .iter()
      .map(|(name, value)| {
        (OsString::from(name), OsString::from(value))
      })
      .collect::<Vec<_>>();
    if !vars
      .iter()
      .any(|(name, _)| name.starts_with("KOMODO_CONFIG_PATH"))
    {
      env.push(("KOMODO_CONFIG_PATHS".into(), "".into()));
    }
    load_core_config(env).map(|(config, _)| config)
  }

  /// A variable, a value of it, and whether the config holds it.
  struct Row {
    var: &'static str,
    value: &'static str,
    check: fn(&CoreConfig) -> bool,
  }

  macro_rules! rows {
    ($($var:literal = $value:literal => $check:expr;)*) => {
      &[$(Row { var: $var, value: $value, check: $check },)*]
    };
  }

  /// Every variable Core reads, by the name it had before the
  /// environment became a mogh_config source (the fields of the
  /// `Env` struct it was read into, and the config template's `Env:`
  /// lines): each keeps working under that name. The OAuth client
  /// credentials are here under their current names, their earlier
  /// ones in [OLD_NAME_ROWS].
  const ROWS: &[Row] = rows! {
    "KOMODO_TITLE" = "Env Title" => |c| c.title == "Env Title";
    "KOMODO_HOST" = "https://komodo.env.example" => |c| c.host == "https://komodo.env.example";
    "KOMODO_PORT" = "9999" => |c| c.port == 9999;
    "KOMODO_BIND_IP" = "127.0.0.2" => |c| c.bind_ip == "127.0.0.2";
    "KOMODO_TRUSTED_PROXIES" = "10.0.0.1, private" => |c| c.trusted_proxies == ["10.0.0.1", "private"];
    "KOMODO_PRIVATE_KEY" = "file:/env/core.key" => |c| c.private_key == "file:/env/core.key";
    "KOMODO_ENCRYPTION_KEY" = "file:/env/encryption.key" => |c| c.encryption_key == "file:/env/encryption.key";
    "KOMODO_LAST_ENCRYPTION_KEY" = "file:/env/encryption.old.key" => |c| c.last_encryption_key.as_deref() == Some("file:/env/encryption.old.key");
    "KOMODO_PERIPHERY_PUBLIC_KEYS" = "file:/a.pub, file:/b.pub" => |c| c.periphery_public_keys.as_ref().is_some_and(|keys| keys == &["file:/a.pub", "file:/b.pub"]);
    "KOMODO_TIMEZONE" = "America/New_York" => |c| c.timezone == "America/New_York";
    "KOMODO_FIRST_SERVER_NAME" = "Env Server" => |c| c.first_server_name.as_deref() == Some("Env Server");
    "KOMODO_FIRST_SERVER_ADDRESS" = "wss://periphery:8120" => |c| c.first_server_address.as_deref() == Some("wss://periphery:8120");
    "KOMODO_JWT_SECRET" = "env-jwt-secret" => |c| c.jwt_secret == "env-jwt-secret";
    "KOMODO_JWT_TTL" = "3-day" => |c| c.jwt_ttl == Timelength::ThreeDays;
    "KOMODO_REAUTHENTICATION_WINDOW_SECONDS" = "60" => |c| c.reauthentication_window_seconds == 60;
    "KOMODO_KEEP_LOGIN_RECORDS_FOR_DAYS" = "7" => |c| c.keep_login_records_for_days == 7;
    "KOMODO_RESOURCE_POLL_INTERVAL" = "5-min" => |c| c.resource_poll_interval == Timelength::FiveMinutes;
    "KOMODO_MONITORING_INTERVAL" = "30-sec" => |c| c.monitoring_interval == Timelength::ThirtySeconds;
    "KOMODO_UNHEALTHY_ALERT_DWELL" = "2-min" => |c| c.unhealthy_alert_dwell == Timelength::TwoMinutes;
    "KOMODO_IMAGE_DIGEST_CACHE_TTL" = "5-min" => |c| c.image_digest_cache_ttl == Timelength::FiveMinutes;
    "KOMODO_KEEP_STATS_FOR_DAYS" = "3" => |c| c.keep_stats_for_days == 3;
    "KOMODO_KEEP_ALERTS_FOR_DAYS" = "4" => |c| c.keep_alerts_for_days == 4;
    "KOMODO_KEEP_UPDATES_FOR_DAYS" = "5" => |c| c.keep_updates_for_days == 5;
    "KOMODO_WEBHOOK_SECRET" = "env-webhook-secret" => |c| c.webhook_secret == "env-webhook-secret";
    "KOMODO_WEBHOOK_BASE_URL" = "https://webhooks.env.example" => |c| c.webhook_base_url == "https://webhooks.env.example";
    "KOMODO_TRANSPARENT_MODE" = "true" => |c| c.transparent_mode;
    "KOMODO_DEFAULT_PAGINATION_LIMIT" = "25" => |c| c.default_pagination_limit == 25;
    "KOMODO_UI_WRITE_DISABLED" = "true" => |c| c.ui_write_disabled;
    "KOMODO_ENABLE_NEW_USERS" = "true" => |c| c.enable_new_users;
    "KOMODO_DISABLE_USER_REGISTRATION" = "true" => |c| c.disable_user_registration;
    "KOMODO_DISABLE_LOCAL_USER_REGISTRATION" = "false" => |c| c.disable_local_user_registration == Some(false);
    "KOMODO_DISABLE_OIDC_USER_REGISTRATION" = "true" => |c| c.disable_oidc_user_registration == Some(true);
    "KOMODO_LOCK_LOGIN_CREDENTIALS_FOR" = "demo, admin" => |c| c.lock_login_credentials_for == ["demo", "admin"];
    "KOMODO_DISABLE_CONFIRM_DIALOG" = "true" => |c| c.disable_confirm_dialog;
    "KOMODO_DISABLE_NON_ADMIN_CREATE" = "true" => |c| c.disable_non_admin_create;
    "KOMODO_DISABLE_WEBSOCKET_RECONNECT" = "true" => |c| c.disable_websocket_reconnect;
    "KOMODO_DISABLE_INIT_RESOURCES" = "true" => |c| c.disable_init_resources;
    "KOMODO_ENABLE_FANCY_TOML" = "true" => |c| c.enable_fancy_toml;
    "KOMODO_LOCAL_AUTH" = "true" => |c| c.local_auth;
    "KOMODO_MIN_PASSWORD_LENGTH" = "12" => |c| c.min_password_length == 12;
    "KOMODO_INIT_ADMIN_USERNAME" = "env-admin" => |c| c.init_admin_username.as_deref() == Some("env-admin");
    "KOMODO_INIT_ADMIN_PASSWORD" = "env-admin-password" => |c| c.init_admin_password == "env-admin-password";
    "KOMODO_INIT_ADMIN_SIGNING_KEY" = "MCowBQYDK2VwAyEAenvpublickey" => |c| c.init_admin_signing_key.as_deref() == Some("MCowBQYDK2VwAyEAenvpublickey");
    "KOMODO_INIT_ADMIN_SIGNING_KEY_NAME" = "terraform" => |c| c.init_admin_signing_key_name == "terraform";
    "KOMODO_INIT_ADMIN_SIGNING_KEY_EXPIRES" = "90d" => |c| c.init_admin_signing_key_expires == "90d";
    "KOMODO_INIT_ADMIN_SIGNING_KEY_CIDR_WHITELIST" = "10.0.0.0/8, 192.168.1.1" => |c| c.init_admin_signing_key_cidr_whitelist == ["10.0.0.0/8", "192.168.1.1"];
    "KOMODO_EXTRA_HOSTS" = "http://komodo-core:9120, http://10.0.0.5:9120" => |c| c.extra_hosts == ["http://komodo-core:9120", "http://10.0.0.5:9120"];
    "KOMODO_SIGNED_REQUEST_TIMESTAMP_TOLERANCE_MS" = "5000" => |c| c.signed_request_timestamp_tolerance_ms == 5000;
    "KOMODO_SIGNED_REQUEST_POST_QUANTUM_SIGNATURES" = "required" => |c| c.signed_request_post_quantum_signatures == mogh_auth_client::config::PostQuantumSignatures::Required;
    "KOMODO_OIDC_ENABLED" = "true" => |c| c.oidc.enabled;
    "KOMODO_OIDC_PROVIDER" = "https://oidc.env.example" => |c| c.oidc.provider == "https://oidc.env.example";
    "KOMODO_OIDC_REDIRECT_HOST" = "https://oidc.public.example" => |c| c.oidc.redirect_host == "https://oidc.public.example";
    "KOMODO_OIDC_CLIENT_ID" = "env-oidc-client" => |c| c.oidc.client_id == "env-oidc-client";
    "KOMODO_OIDC_CLIENT_SECRET" = "env-oidc-secret" => |c| c.oidc.client_secret == "env-oidc-secret";
    "KOMODO_OIDC_USE_FULL_EMAIL" = "true" => |c| c.oidc.use_full_email;
    "KOMODO_OIDC_ADDITIONAL_AUDIENCES" = "cli, other" => |c| c.oidc.additional_audiences == ["cli", "other"];
    "KOMODO_OIDC_AUTO_REDIRECT" = "true" => |c| c.oidc.auto_redirect;
    "KOMODO_OIDC_ADDITIONAL_SCOPES" = "groups" => |c| c.oidc.additional_scopes == ["groups"];
    "KOMODO_OIDC_GROUPS_CLAIM" = "realm_access.roles" => |c| c.oidc.groups_claim == "realm_access.roles";
    "KOMODO_OIDC_ALLOWED_GROUPS" = " users ,ops," => |c| c.oidc.allowed_groups == ["users", "ops"];
    "KOMODO_OIDC_ADMIN_GROUPS" = "admins" => |c| c.oidc.admin_groups == ["admins"];
    "KOMODO_OIDC_TOKEN_EXCHANGE_ENABLED" = "true" => |c| c.oidc_token_exchange.enabled;
    "KOMODO_OIDC_TOKEN_EXCHANGE_AUDIENCES" = "cli" => |c| c.oidc_token_exchange.audiences == ["cli"];
    "KOMODO_OIDC_TOKEN_EXCHANGE_MAX_TOKEN_AGE_SECS" = "300" => |c| c.oidc_token_exchange.max_token_age_secs == 300;
    "KOMODO_GOOGLE_OAUTH_ENABLED" = "true" => |c| c.google_oauth.enabled;
    "KOMODO_GOOGLE_OAUTH_CLIENT_ID" = "env-google-id" => |c| c.google_oauth.client_id == "env-google-id";
    "KOMODO_GOOGLE_OAUTH_CLIENT_SECRET" = "env-google-secret" => |c| c.google_oauth.client_secret == "env-google-secret";
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_ENABLED" = "true" => |c| c.google_oauth_token_exchange.enabled;
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_AUDIENCES" = "a, b" => |c| c.google_oauth_token_exchange.audiences == ["a", "b"];
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_MAX_TOKEN_AGE_SECS" = "120" => |c| c.google_oauth_token_exchange.max_token_age_secs == 120;
    "KOMODO_GITHUB_OAUTH_ENABLED" = "true" => |c| c.github_oauth.enabled;
    "KOMODO_GITHUB_OAUTH_CLIENT_ID" = "env-github-id" => |c| c.github_oauth.client_id == "env-github-id";
    "KOMODO_GITHUB_OAUTH_CLIENT_SECRET" = "env-github-secret" => |c| c.github_oauth.client_secret == "env-github-secret";
    "KOMODO_AUTH_RATE_LIMIT_DISABLED" = "true" => |c| c.auth_rate_limit_disabled;
    "KOMODO_AUTH_RATE_LIMIT_MAX_ATTEMPTS" = "9" => |c| c.auth_rate_limit_max_attempts == 9;
    "KOMODO_AUTH_RATE_LIMIT_WINDOW_SECONDS" = "45" => |c| c.auth_rate_limit_window_seconds == 45;
    "KOMODO_AUTH_LOGIN_START_LIMIT" = "10" => |c| c.auth_login_start_limit == 10;
    "KOMODO_AUTH_LOGIN_START_WINDOW_SECONDS" = "30" => |c| c.auth_login_start_window_seconds == 30;
    "KOMODO_CORS_ALLOWED_ORIGINS" = "https://a.example, https://b.example" => |c| c.cors_allowed_origins == ["https://a.example", "https://b.example"];
    "KOMODO_CORS_ALLOW_CREDENTIALS" = "true" => |c| c.cors_allow_credentials;
    "KOMODO_SESSION_ALLOW_CROSS_SITE" = "true" => |c| c.session_allow_cross_site;
    "KOMODO_MAX_SESSIONS" = "2000" => |c| c.max_sessions == 2000;
    "KOMODO_HTTP_HEADER_READ_TIMEOUT_SECONDS" = "0" => |c| c.http_header_read_timeout_seconds == 0;
    "KOMODO_X_CONTENT_TYPE_OPTIONS" = "nosniff, other" => |c| c.x_content_type_options == "nosniff, other";
    "KOMODO_X_FRAME_OPTIONS" = "SAMEORIGIN" => |c| c.x_frame_options == "SAMEORIGIN";
    "KOMODO_X_XSS_PROTECTION" = "1; mode=block" => |c| c.x_xss_protection == "1; mode=block";
    "KOMODO_REFERRER_POLICY" = "no-referrer" => |c| c.referrer_policy == "no-referrer";
    "KOMODO_CONTENT_SECURITY_POLICY" = "default-src 'self'" => |c| c.content_security_policy == "default-src 'self'";
    "KOMODO_DATABASE_URI" = "mongodb://env:27017" => |c| c.database.uri == "mongodb://env:27017";
    "KOMODO_DATABASE_ADDRESS" = "mongo.env:27017" => |c| c.database.address == "mongo.env:27017";
    "KOMODO_DATABASE_USERNAME" = "env-user" => |c| c.database.username == "env-user";
    "KOMODO_DATABASE_PASSWORD" = "env-password" => |c| c.database.password == "env-password";
    "KOMODO_DATABASE_APP_NAME" = "env_app" => |c| c.database.app_name == "env_app";
    "KOMODO_DATABASE_DB_NAME" = "env_db" => |c| c.database.db_name == "env_db";
    "KOMODO_AWS_ACCESS_KEY_ID" = "AKIAENV" => |c| c.aws.access_key_id == "AKIAENV";
    "KOMODO_AWS_SECRET_ACCESS_KEY" = "env-aws-secret" => |c| c.aws.secret_access_key == "env-aws-secret";
    "KOMODO_LOGGING_LEVEL" = "debug" => |c| c.logging.level == LogLevel::Debug;
    "KOMODO_LOGGING_STDIO" = "json" => |c| c.logging.stdio == StdioLogMode::Json;
    "KOMODO_LOGGING_PRETTY" = "true" => |c| c.logging.pretty;
    "KOMODO_LOGGING_LOCATION" = "true" => |c| c.logging.location;
    "KOMODO_LOGGING_ANSI" = "false" => |c| !c.logging.ansi;
    "KOMODO_LOGGING_TIMESTAMPS" = "false" => |c| !c.logging.timestamps;
    "KOMODO_LOGGING_OTLP_ENDPOINT" = "http://otel:4318" => |c| c.logging.otlp_endpoint == "http://otel:4318";
    "KOMODO_LOGGING_OPENTELEMETRY_SERVICE_NAME" = "env-service" => |c| c.logging.opentelemetry_service_name == "env-service";
    "KOMODO_LOGGING_OPENTELEMETRY_SCOPE_NAME" = "env-scope" => |c| c.logging.opentelemetry_scope_name == "env-scope";
    "KOMODO_PRETTY_STARTUP_CONFIG" = "true" => |c| c.pretty_startup_config;
    "KOMODO_UNSAFE_UNSANITIZED_STARTUP_CONFIG" = "true" => |c| c.unsafe_unsanitized_startup_config;
    "KOMODO_INTERNET_INTERFACE" = "eth1" => |c| c.internet_interface == "eth1";
    "KOMODO_SSL_ENABLED" = "true" => |c| c.ssl_enabled;
    "KOMODO_SSL_KEY_FILE" = "/env/ssl/key.pem" => |c| c.ssl_key_file == "/env/ssl/key.pem";
    "KOMODO_SSL_CERT_FILE" = "/env/ssl/cert.pem" => |c| c.ssl_cert_file == "/env/ssl/cert.pem";
    "KOMODO_UI_PATH" = "/env/ui" => |c| c.ui_path == "/env/ui";
    "KOMODO_UI_INDEX_FORCE_NO_CACHE" = "true" => |c| c.ui_index_force_no_cache;
    "KOMODO_SYNC_DIRECTORY" = "/env/syncs" => |c| c.sync_directory == Path::new("/env/syncs");
    "KOMODO_REPO_DIRECTORY" = "/env/repos" => |c| c.repo_directory == Path::new("/env/repos");
    "KOMODO_ACTION_DIRECTORY" = "/env/actions" => |c| c.action_directory == Path::new("/env/actions");
    "KOMODO_ACTION_LISTEN_ADDRESS" = "127.0.0.1:9121" => |c| c.action_listen_address == "127.0.0.1:9121";
  };

  /// The older names, still read, and `TZ` (when KOMODO_TIMEZONE
  /// isn't set).
  const OLD_NAME_ROWS: &[Row] = rows! {
    "KOMODO_PERIPHERY_PUBLIC_KEY" = "file:/a.pub" => |c| c.periphery_public_keys.as_ref().is_some_and(|keys| keys == &["file:/a.pub"]);
    "KOMODO_FIRST_SERVER" = "wss://periphery:8120" => |c| c.first_server_address.as_deref() == Some("wss://periphery:8120");
    "KOMODO_MONGO_URI" = "mongodb://old:27017" => |c| c.database.uri == "mongodb://old:27017";
    "KOMODO_MONGO_ADDRESS" = "mongo.old:27017" => |c| c.database.address == "mongo.old:27017";
    "KOMODO_MONGO_USERNAME" = "old-user" => |c| c.database.username == "old-user";
    "KOMODO_MONGO_PASSWORD" = "old-password" => |c| c.database.password == "old-password";
    "KOMODO_MONGO_APP_NAME" = "old_app" => |c| c.database.app_name == "old_app";
    "KOMODO_MONGO_DB_NAME" = "old_db" => |c| c.database.db_name == "old_db";
    "KOMODO_GOOGLE_OAUTH_ID" = "old-google-id" => |c| c.google_oauth.client_id == "old-google-id";
    "KOMODO_GOOGLE_OAUTH_SECRET" = "old-google-secret" => |c| c.google_oauth.client_secret == "old-google-secret";
    "KOMODO_GITHUB_OAUTH_ID" = "old-github-id" => |c| c.github_oauth.client_id == "old-github-id";
    "KOMODO_GITHUB_OAUTH_SECRET" = "old-github-secret" => |c| c.github_oauth.client_secret == "old-github-secret";
    "TZ" = "Europe/Berlin" => |c| c.timezone == "Europe/Berlin";
  };

  /// The variables whose `_FILE` names a file Core reads itself (a
  /// key file it may create): `file:<path>`, the file unread.
  const FILE_SPECS: [&str; 3] = [
    "KOMODO_ENCRYPTION_KEY",
    "KOMODO_LAST_ENCRYPTION_KEY",
    "KOMODO_PRIVATE_KEY",
  ];

  fn check_rows(rows: &[Row], dir: &TestDir) {
    for (index, Row { var, value, check }) in rows.iter().enumerate()
    {
      let config = load(&[(var, value)])
        .unwrap_or_else(|e| panic!("{var} | {e:#}"));
      assert!(check(&config), "{var}={value}");
      // Every variable can be given as a file (a docker secret),
      // but TZ, which belongs to other programs.
      if *var == "TZ" || FILE_SPECS.contains(var) {
        continue;
      }
      let path = dir.write(&format!("{var}.{index}"), value);
      let file_var = format!("{var}_FILE");
      let config = load(&[(&file_var, &path)])
        .unwrap_or_else(|e| panic!("{file_var} | {e:#}"));
      assert!(check(&config), "{file_var} holding {value}");
    }
  }

  #[test]
  fn every_variable_sets_its_field_also_from_a_file() {
    check_rows(ROWS, &TestDir::new("rows"));
  }

  #[test]
  fn the_old_variable_names_still_set_their_field() {
    check_rows(OLD_NAME_ROWS, &TestDir::new("old_names"));
    // With both names set, the current one wins (and the old one is
    // ignored with a warning).
    let config = load(&[
      ("KOMODO_DATABASE_ADDRESS", "current:27017"),
      ("KOMODO_MONGO_ADDRESS", "old:27017"),
      ("KOMODO_TIMEZONE", "America/New_York"),
      ("TZ", "Etc/UTC"),
    ])
    .unwrap();
    assert_eq!(config.database.address, "current:27017");
    assert_eq!(config.timezone, "America/New_York");
    // The OAuth client credentials under the names of their fields
    // (KOMODO_GITHUB_OAUTH_CLIENT_ID, as KOMODO_OIDC_CLIENT_ID) are
    // the current names.
    let config = load(&[
      ("KOMODO_GITHUB_OAUTH_CLIENT_ID", "current-github-id"),
      ("KOMODO_GITHUB_OAUTH_ID", "old-github-id"),
      ("KOMODO_GITHUB_OAUTH_CLIENT_SECRET", "current-github-secret"),
      ("KOMODO_GITHUB_OAUTH_SECRET", "old-github-secret"),
      ("KOMODO_GOOGLE_OAUTH_CLIENT_ID", "current-google-id"),
      ("KOMODO_GOOGLE_OAUTH_ID", "old-google-id"),
      ("KOMODO_GOOGLE_OAUTH_CLIENT_SECRET", "current-google-secret"),
      ("KOMODO_GOOGLE_OAUTH_SECRET", "old-google-secret"),
    ])
    .unwrap();
    assert_eq!(config.github_oauth.client_id, "current-github-id");
    assert_eq!(
      config.github_oauth.client_secret,
      "current-github-secret"
    );
    assert_eq!(config.google_oauth.client_id, "current-google-id");
    assert_eq!(
      config.google_oauth.client_secret,
      "current-google-secret"
    );
  }

  /// A key file variable gives the field `file:<path>`, which Core
  /// reads itself: the key file is created when it doesn't exist.
  #[test]
  fn encryption_key_files_are_passed_as_key_file_specs() {
    let config = load(&[
      ("KOMODO_ENCRYPTION_KEY_FILE", "/secrets/encryption.key"),
      (
        "KOMODO_LAST_ENCRYPTION_KEY_FILE",
        "/secrets/encryption.old.key",
      ),
    ])
    .unwrap();
    assert_eq!(config.encryption_key, "file:/secrets/encryption.key");
    assert_eq!(
      config.last_encryption_key.as_deref(),
      Some("file:/secrets/encryption.old.key")
    );
  }

  /// D-X2: KOMODO_PRIVATE_KEY_FILE names Core's key file (a
  /// `file:` spec Core creates when missing and rotates), as
  /// KOMODO_ENCRYPTION_KEY_FILE does, rather than holding the key.
  /// A file holding what the inline key accepts still loads, as the
  /// same key (32 raw bytes and the line break `echo` writes too,
  /// mogh_pki 4.1); a raw value shorter than 32 bytes, which the old
  /// variable trimmed and zero padded into a key, stops Core naming
  /// the variable and the file, never the value (it would load as
  /// another, or a guessable, key). A read-only key file loads, and
  /// its rotation fails before anything changes.
  #[test]
  fn the_private_key_file_is_the_key_file() {
    use mogh_pki::{EncodedKeyPair, PkiKind, RotatableKeyPair};
    let config =
      load(&[("KOMODO_PRIVATE_KEY_FILE", "/secrets/core.key")])
        .unwrap();
    assert_eq!(config.private_key, "file:/secrets/core.key");
    // The file wins over the plain variable, as for every `_FILE`.
    let config = load(&[
      ("KOMODO_PRIVATE_KEY", "file:/config/keys/core.key"),
      ("KOMODO_PRIVATE_KEY_FILE", "/secrets/core.key"),
    ])
    .unwrap();
    assert_eq!(config.private_key, "file:/secrets/core.key");

    let dir = TestDir::new("private_key_file");
    let pair = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let raw = "0123456789abcdefghijklmnopqrstuv";
    let raw_public =
      RotatableKeyPair::from_private_key_spec(PkiKind::Mutual, raw)
        .unwrap()
        .load()
        .public
        .clone();
    let loaded = |contents: &str, name: &str| {
      let path = dir.write(name, contents);
      let config =
        load(&[("KOMODO_PRIVATE_KEY_FILE", &path)]).unwrap();
      RotatableKeyPair::from_private_key_spec(
        PkiKind::Mutual,
        &config.private_key,
      )
      .map(|keys| keys.load().public.clone())
    };
    // PKCS#8: pem (with its trailing newline) and base64 der.
    let pem = format!("{}\n", pair.private.as_pem());
    assert_eq!(loaded(&pem, "pem.key").unwrap(), pair.public);
    assert_eq!(
      loaded(&format!("{}\n", pair.private()), "der.key").unwrap(),
      pair.public
    );
    // Exactly 32 raw bytes, as written with `printf %s`, and with
    // the one line break `echo` (or an editor) writes: the same key.
    assert_eq!(loaded(raw, "raw.key").unwrap(), raw_public);
    assert_eq!(
      loaded(&format!("{raw}\n"), "raw-newline.key").unwrap(),
      raw_public
    );
    assert_eq!(
      loaded(&format!("{raw}\r\n"), "raw-crlf.key").unwrap(),
      raw_public
    );
    // A raw value shorter than 32 bytes stops Core, whatever the case
    // of the variable's name. A file holding nothing is the key
    // loading's error, a missing file is created (as before).
    for (contents, name) in [
      ("hunter2", "short.key"),
      ("hunter2\n", "short-newline.key"),
      ("  hunter2  \n", "short-spaces.key"),
      (&raw[..31], "31.key"),
    ] {
      let path = dir.write(name, contents);
      for variable in
        ["KOMODO_PRIVATE_KEY_FILE", "komodo_private_key_file"]
      {
        let e = load(&[(variable, &path)]).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains(variable), "{e}");
        assert!(e.contains(&path), "{e}");
        assert!(e.contains("shorter than 32 bytes"), "{e}");
        assert!(e.contains("km key gen"), "{e}");
        assert!(!e.contains("hunter2"), "{e}");
        assert!(!e.contains(&raw[..31]), "{e}");
      }
    }
    let blank = dir.write("blank.key", " \n");
    let config =
      load(&[("KOMODO_PRIVATE_KEY_FILE", &blank)]).unwrap();
    assert!(
      RotatableKeyPair::from_private_key_spec(
        PkiKind::Mutual,
        &config.private_key
      )
      .is_err()
    );
    let missing = dir.0.join("missing.key").display().to_string();
    let config =
      load(&[("KOMODO_PRIVATE_KEY_FILE", &missing)]).unwrap();
    assert_eq!(config.private_key, format!("file:{missing}"));

    // A read-only key file in a read-only directory (a mounted
    // secret) loads; its rotation fails, changing nothing.
    let secrets = dir.0.join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    let path = secrets.join("core.key");
    std::fs::write(&path, &pem).unwrap();
    let read_only = |path: &std::path::Path, mode| {
      use std::os::unix::fs::PermissionsExt as _;
      std::fs::set_permissions(
        path,
        std::fs::Permissions::from_mode(mode),
      )
      .unwrap();
    };
    read_only(&path, 0o400);
    read_only(&secrets, 0o500);
    let keys = RotatableKeyPair::from_private_key_spec(
      PkiKind::Mutual,
      &format!("file:{}", path.display()),
    )
    .unwrap();
    assert_eq!(keys.load().public, pair.public);
    // Root writes a read-only directory anyway: nothing to check.
    let writable = std::fs::write(secrets.join("probe"), "").is_ok();
    if !writable {
      let e = keys.begin_rotation().err().unwrap();
      let e = format!("{e:#}");
      assert!(e.contains("core.key.next"), "{e}");
      assert!(e.contains("Permission denied"), "{e}");
      assert_eq!(keys.load().public, pair.public);
    }
    read_only(&secrets, 0o700);
  }

  /// Compose files template optional variables as `${X:-}`, which
  /// sets them blank: a blank variable leaves the config file's value,
  /// and so does a list of nothing but commas. It used to set "" and
  /// clear the list, and stop Core for a number or boolean.
  #[test]
  fn blank_variables_leave_the_config_file_value() {
    let dir = TestDir::new("blank");
    dir.write(
      "config.toml",
      "title = \"File Title\"\njwt_ttl = \"2-day\"\noidc_allowed_groups = [\"file-group\"]\nwebhook_secret = \"file-secret\"\n",
    );
    let paths = dir.0.display().to_string();
    let config = load(&[
      ("KOMODO_CONFIG_PATHS", &paths),
      ("KOMODO_TITLE", ""),
      ("KOMODO_JWT_TTL", "  "),
      ("KOMODO_OIDC_ALLOWED_GROUPS", " , "),
      ("KOMODO_WEBHOOK_SECRET", ""),
      ("KOMODO_PORT", ""),
      ("KOMODO_LOCAL_AUTH", " "),
      ("KOMODO_JWT_SECRET_FILE", ""),
    ])
    .unwrap();
    assert_eq!(config.title, "File Title");
    assert_eq!(config.jwt_ttl, Timelength::TwoDays);
    assert_eq!(config.oidc.allowed_groups, ["file-group"]);
    assert_eq!(config.webhook_secret, "file-secret");
    assert_eq!(config.port, 9120);
    assert!(!config.local_auth);
  }

  /// The security headers are left out when empty, so their
  /// variables can empty them.
  #[test]
  fn security_header_variables_can_empty_the_header() {
    let config = load(&[
      ("KOMODO_X_CONTENT_TYPE_OPTIONS", ""),
      ("KOMODO_X_FRAME_OPTIONS", ""),
      ("KOMODO_X_XSS_PROTECTION", " "),
      ("KOMODO_REFERRER_POLICY", ""),
      ("KOMODO_CONTENT_SECURITY_POLICY", ""),
    ])
    .unwrap();
    assert_eq!(config.x_content_type_options, "");
    assert_eq!(config.x_frame_options, "");
    assert_eq!(config.x_xss_protection, "");
    assert_eq!(config.referrer_policy, "");
    assert_eq!(config.content_security_policy, "");
  }

  /// A value the field can't take stops Core with an error naming the
  /// variable, never the value (which may be a secret). Booleans and
  /// numbers are read trimmed, booleans in any case.
  #[test]
  fn errors_name_the_variable_never_the_value() {
    for (var, value) in [
      ("KOMODO_PORT", "hunter2"),
      ("KOMODO_JWT_TTL", "hunter2"),
      ("KOMODO_LOCAL_AUTH", "hunter2"),
      ("KOMODO_LOGGING_LEVEL", "hunter2"),
    ] {
      let e = format!("{:#}", load(&[(var, value)]).unwrap_err());
      assert!(e.contains(var), "{var} | {e}");
      assert!(!e.contains("hunter2"), "{var} | {e}");
    }
    let dir = TestDir::new("errors");
    let missing = dir.0.join("missing").display().to_string();
    let e = format!(
      "{:#}",
      load(&[("KOMODO_JWT_SECRET_FILE", &missing)]).unwrap_err()
    );
    assert!(e.contains("KOMODO_JWT_SECRET_FILE"), "{e}");
    assert!(e.contains(&missing), "{e}");
    let config = load(&[
      ("KOMODO_PORT", " 9121 "),
      ("KOMODO_LOCAL_AUTH", "TRUE"),
    ])
    .unwrap();
    assert_eq!(config.port, 9121);
    assert!(config.local_auth);
  }

  /// A variable of a section sets that field only: the file's other
  /// fields of the section stay, also under the section's older name
  /// (`[mongo]`), and a field's older name in the file (`id`).
  #[test]
  fn variables_set_one_field_of_a_config_file_section() {
    let dir = TestDir::new("sections");
    dir.write(
      "config.toml",
      "[mongo]\naddress = \"file:27017\"\nusername = \"file-user\"\n\n[github_oauth]\nenabled = true\nid = \"file-id\"\n",
    );
    let paths = dir.0.display().to_string();
    let config = load(&[
      ("KOMODO_CONFIG_PATHS", &paths),
      ("KOMODO_DATABASE_PASSWORD", "env-password"),
      ("KOMODO_GITHUB_OAUTH_SECRET", "env-github-secret"),
    ])
    .unwrap();
    assert_eq!(config.database.address, "file:27017");
    assert_eq!(config.database.username, "file-user");
    assert_eq!(config.database.password, "env-password");
    assert!(config.github_oauth.enabled);
    assert_eq!(config.github_oauth.client_id, "file-id");
    assert_eq!(
      config.github_oauth.client_secret,
      "env-github-secret"
    );
    // The environment's value of a field the file has under its older
    // name wins.
    let config = load(&[
      ("KOMODO_CONFIG_PATHS", &paths),
      ("KOMODO_DATABASE_ADDRESS", "env:27017"),
      ("KOMODO_GITHUB_OAUTH_ID", "env-id"),
    ])
    .unwrap();
    assert_eq!(config.database.address, "env:27017");
    assert_eq!(config.database.username, "file-user");
    assert_eq!(config.github_oauth.client_id, "env-id");
  }

  /// An `[aws]` section is optional: one of its variables alone
  /// configures it.
  #[test]
  fn aws_credentials_can_come_from_the_environment_alone() {
    let config =
      load(&[("KOMODO_AWS_ACCESS_KEY_ID", "AKIAENV")]).unwrap();
    assert_eq!(config.aws.access_key_id, "AKIAENV");
    assert_eq!(config.aws.secret_access_key, "");
  }

  /// `TZ` sets the timezone when KOMODO_TIMEZONE doesn't, also when
  /// KOMODO_TIMEZONE is blank.
  #[test]
  fn tz_is_the_timezone_unless_komodo_timezone_is_set() {
    let config =
      load(&[("TZ", "Etc/UTC"), ("KOMODO_TIMEZONE", "")]).unwrap();
    assert_eq!(config.timezone, "Etc/UTC");
    let config = load(&[("TZ", "")]).unwrap();
    assert_eq!(config.timezone, "");
  }

  /// Without config files, the config is the defaults.
  #[test]
  fn without_config_files_the_config_is_the_default() {
    assert_eq!(
      format!("{:?}", load(&[]).unwrap()),
      format!("{:?}", CoreConfig::default())
    );
  }

  /// KOMODO_CONFIG_PATH(S) and KOMODO_CONFIG_KEYWORD(S) choose the
  /// files.
  #[test]
  fn the_loader_variables_choose_the_config_files() {
    let dir = TestDir::new("loader");
    dir.write("core.config.toml", "title = \"Core\"\n");
    dir.write("other.toml", "title = \"Other\"\n");
    let path = dir.0.display().to_string();
    for (paths, keywords, title) in [
      ("KOMODO_CONFIG_PATHS", "KOMODO_CONFIG_KEYWORDS", "Core"),
      ("KOMODO_CONFIG_PATH", "KOMODO_CONFIG_KEYWORD", "Core"),
    ] {
      let config =
        load(&[(paths, &path), (keywords, "core.*")]).unwrap();
      assert_eq!(config.title, title);
      let config =
        load(&[(paths, &path), (keywords, "other.*")]).unwrap();
      assert_eq!(config.title, "Other");
    }
    // The default keywords.
    let config = load(&[("KOMODO_CONFIG_PATHS", &path)]).unwrap();
    assert_eq!(config.title, "Core");
  }

  /// The table is the variables of [ROWS]: each old name kept, and
  /// each variable tested.
  #[test]
  fn the_environment_keeps_its_variable_names() {
    let mut names = core_env_source().names().unwrap();
    names.sort();
    let mut rows = ROWS.iter().map(|row| row.var).collect::<Vec<_>>();
    rows.sort();
    assert_eq!(names, rows);
  }

  /// The words of `text` which are variable names: uppercase letters,
  /// digits and `_`, starting with `prefix` (or `TZ`).
  fn variables_in<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text
      .split(|c: char| {
        !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
      })
      .filter(|word| word.starts_with(prefix) || *word == "TZ")
      .collect()
  }

  /// A 2.3.3 config file loads as it did: the flat `oidc_*` keys,
  /// and the `[google_oauth]` / `[github_oauth]` tables with `id` /
  /// `secret`. So does the flat spelling of the oauth tables and the
  /// token exchange fields, the config template's since.
  #[test]
  fn config_files_of_2_3_3_still_load() {
    let dir = TestDir::new("compat-2-3-3");
    let file = dir.write(
      "core.config.toml",
      "oidc_enabled = true\n\
       oidc_provider = \"https://oidc.file.example\"\n\
       oidc_client_id = \"file-client\"\n\
       oidc_additional_audiences = [\"a\"]\n\n\
       [google_oauth]\nenabled = true\nid = \"file-google\"\n\
       secret = \"file-google-secret\"\n\n\
       [github_oauth]\nenabled = true\nid = \"file-github\"\n",
    );
    let config = load(&[
      ("KOMODO_CONFIG_PATHS", &file),
      ("KOMODO_OIDC_CLIENT_SECRET", "env-secret"),
    ])
    .unwrap();
    assert!(config.oidc.enabled);
    assert_eq!(config.oidc.provider, "https://oidc.file.example");
    assert_eq!(config.oidc.client_id, "file-client");
    assert_eq!(config.oidc.client_secret, "env-secret");
    assert_eq!(config.oidc.additional_audiences, ["a"]);
    assert!(config.google_oauth.enabled);
    assert_eq!(config.google_oauth.client_id, "file-google");
    assert_eq!(
      config.google_oauth.client_secret,
      "file-google-secret"
    );
    assert!(config.github_oauth.enabled);
    assert_eq!(config.github_oauth.client_id, "file-github");
    // The flat spelling of the oauth tables and the token exchange.
    let file = dir.write(
      "core.config.toml",
      "google_oauth_enabled = true\n\
       google_oauth_client_id = \"flat-google\"\n\
       google_oauth_token_exchange_enabled = true\n\
       oidc_token_exchange_audiences = [\"cli\"]\n",
    );
    let config = load(&[("KOMODO_CONFIG_PATHS", &file)]).unwrap();
    assert!(config.google_oauth.enabled);
    assert_eq!(config.google_oauth.client_id, "flat-google");
    assert!(config.google_oauth_token_exchange.enabled);
    assert_eq!(config.oidc_token_exchange.audiences, ["cli"]);
  }

  /// Every variable the config template (its `Env:` lines) and the
  /// compose env file name is one Core reads: a variable of the
  /// table or the loader, an older name, or a `_FILE` of either.
  #[test]
  fn the_documented_variables_are_read() {
    let template =
      include_str!("../../../../config/core.config.toml");
    let compose = include_str!("../../../../compose/core.env");
    let mut names = core_env_source().names().unwrap();
    names.extend(loader_env().names().unwrap());
    names.extend(ALIASES.iter().map(|(older, _)| older.to_string()));
    names.extend(loader_env().alias_names());
    let is_read = |var: &str| {
      var == "TZ"
        || names.iter().any(|name| {
          name == var
            || var.strip_suffix("_FILE") == Some(name.as_str())
        })
    };
    let documented = template
      .lines()
      .filter(|line| line.contains("Env:"))
      .flat_map(|line| variables_in(line, "KOMODO_"))
      .chain(variables_in(compose, "KOMODO_"))
      .collect::<Vec<_>>();
    assert!(documented.len() > 100, "{documented:?}");
    for var in &documented {
      assert!(is_read(var), "{var} is documented, but not read");
    }
    // And the other way round: the table is derived from the config
    // type, so a field added to it gets a variable, which has to be
    // documented (an `Env:` line in the config template), under its
    // own name or an older one.
    let undocumented = core_env_source()
      .names()
      .unwrap()
      .into_iter()
      .filter(|name| {
        !documented.contains(&name.as_str())
          && !ALIASES.iter().any(|(older, current)| {
            current == name && documented.contains(older)
          })
      })
      .collect::<Vec<_>>();
    assert!(
      undocumented.is_empty(),
      "read, but not documented in config/core.config.toml: {undocumented:?}"
    );
  }
}
