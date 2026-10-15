//! Core's environment, read as the last config source by
//! mogh_config's [EnvSource]: each variable of [core_env_source]
//! overrides one config field, whatever the config files hold. See
//! [EnvSource] for the rules every variable follows: names in any
//! case, `<NAME>_FILE` holding the value in a file (eg. a docker
//! secret), blank meaning unset, the older names still read (with a
//! warning when the current name is set too), errors naming the
//! variable and never its value.

use std::path::PathBuf;

use mogh_config::EnvSource;
use serde::Deserialize;

/// The settings of the config loading itself, read from the
/// environment before the config files (they say which files).
#[derive(Debug, Deserialize)]
pub(super) struct LoaderEnv {
  /// `KOMODO_CONFIG_PATHS` (or `KOMODO_CONFIG_PATH`): the config
  /// files or directories, merged in order (later ones override
  /// earlier ones). Default: `/config`, which in the image holds the
  /// bundled default config (`/config/.default.config.toml`). Blank
  /// loads no file: the defaults, with the environment.
  #[serde(default = "default_config_paths")]
  pub config_paths: Vec<PathBuf>,
  /// `KOMODO_CONFIG_KEYWORDS` (or `KOMODO_CONFIG_KEYWORD`): the
  /// files of the config directories which are loaded, those whose
  /// whole name matches one of these wildcard patterns (`*` matches
  /// any sequence, `?` one character). Default: `*config.*`, which
  /// matches eg. `config.toml` and `core.config.yaml`, but not
  /// `config_a.toml`.
  #[serde(default = "default_config_keywords")]
  pub config_keywords: Vec<String>,
  /// `KOMODO_MERGE_NESTED_CONFIG`: merge nested config objects (eg.
  /// secrets, providers) across the config files. Default: `true`.
  #[serde(default = "default_true")]
  pub merge_nested_config: bool,
  /// `KOMODO_EXTEND_CONFIG_ARRAYS`: extend config arrays across the
  /// config files. Default: `true`.
  #[serde(default = "default_true")]
  pub extend_config_arrays: bool,
  /// `KOMODO_CONFIG_DEBUG`: print which files and variables the
  /// config is loaded from.
  #[serde(default)]
  pub config_debug: bool,
}

fn default_config_paths() -> Vec<PathBuf> {
  vec![PathBuf::from("/config")]
}

fn default_config_keywords() -> Vec<String> {
  vec![String::from("*config.*")]
}

fn default_true() -> bool {
  true
}

/// The variables of [LoaderEnv].
pub(super) fn loader_env_source() -> EnvSource {
  EnvSource::new("KOMODO_")
    .fields([
      "config_paths",
      "config_keywords",
      "merge_nested_config",
      "extend_config_arrays",
      "config_debug",
    ])
    .alias("KOMODO_CONFIG_PATH", "KOMODO_CONFIG_PATHS")
    .alias("KOMODO_CONFIG_KEYWORD", "KOMODO_CONFIG_KEYWORDS")
    // Blank: no config file at all, rather than the default path.
    .allow_empty(["KOMODO_CONFIG_PATHS"])
}

/// The config fields with a variable named after them:
/// `KOMODO_` and the path, uppercased (`database.address` is
/// `KOMODO_DATABASE_ADDRESS`). Listed rather than derived from the
/// config type, which doesn't serialize. `secrets`, `git_providers`,
/// `image_registries` and `trusted_issuers` (lists of tables) are
/// only read from config files.
const FIELDS: [&str; 106] = [
  "title",
  "host",
  "port",
  "bind_ip",
  "trusted_proxies",
  "internet_interface",
  "private_key",
  "encryption_key",
  "last_encryption_key",
  "periphery_public_keys",
  "passkey",
  "timezone",
  "default_pagination_limit",
  "ui_write_disabled",
  "disable_confirm_dialog",
  "disable_websocket_reconnect",
  "disable_init_resources",
  "enable_fancy_toml",
  "first_server_name",
  "first_server_address",
  "database.uri",
  "database.address",
  "database.username",
  "database.password",
  "database.app_name",
  "database.db_name",
  "local_auth",
  "min_password_length",
  "init_admin_username",
  "init_admin_password",
  "transparent_mode",
  "enable_new_users",
  "disable_user_registration",
  "disable_local_user_registration",
  "disable_oidc_user_registration",
  "lock_login_credentials_for",
  "disable_non_admin_create",
  "jwt_secret",
  "jwt_ttl",
  "reauthentication_window_seconds",
  "keep_login_records_for_days",
  "oidc.enabled",
  "oidc.provider",
  "oidc.redirect_host",
  "oidc.client_id",
  "oidc.client_secret",
  "oidc.use_full_email",
  "oidc.additional_audiences",
  "oidc.auto_redirect",
  "oidc.additional_scopes",
  "oidc.groups_claim",
  "oidc.allowed_groups",
  "oidc.admin_groups",
  "oidc_token_exchange.enabled",
  "oidc_token_exchange.audiences",
  "oidc_token_exchange.max_token_age_secs",
  "google_oauth.enabled",
  "google_oauth_token_exchange.enabled",
  "google_oauth_token_exchange.audiences",
  "google_oauth_token_exchange.max_token_age_secs",
  "github_oauth.enabled",
  "auth_rate_limit_disabled",
  "auth_rate_limit_max_attempts",
  "auth_rate_limit_window_seconds",
  "auth_login_start_limit",
  "auth_login_start_window_seconds",
  "cors_allowed_origins",
  "cors_allow_credentials",
  "session_allow_cross_site",
  "max_sessions",
  "http_header_read_timeout_seconds",
  "x_content_type_options",
  "x_frame_options",
  "x_xss_protection",
  "referrer_policy",
  "content_security_policy",
  "webhook_secret",
  "webhook_base_url",
  "logging.level",
  "logging.stdio",
  "logging.pretty",
  "logging.location",
  "logging.ansi",
  "logging.timestamps",
  "logging.otlp_endpoint",
  "logging.opentelemetry_service_name",
  "logging.opentelemetry_scope_name",
  "pretty_startup_config",
  "unsafe_unsanitized_startup_config",
  "keep_stats_for_days",
  "keep_alerts_for_days",
  "keep_updates_for_days",
  "resource_poll_interval",
  "monitoring_interval",
  "unhealthy_alert_dwell",
  "aws.access_key_id",
  "aws.secret_access_key",
  "ssl_enabled",
  "ssl_key_file",
  "ssl_cert_file",
  "sync_directory",
  "repo_directory",
  "action_directory",
  "action_listen_address",
  "ui_path",
  "ui_index_force_no_cache",
];

/// The variables named otherwise than after their field: the OAuth
/// client credentials, whose fields were `id` / `secret` when the
/// variables were named.
const VARS: [(&str, &str); 4] = [
  ("KOMODO_GOOGLE_OAUTH_ID", "google_oauth.client_id"),
  ("KOMODO_GOOGLE_OAUTH_SECRET", "google_oauth.client_secret"),
  ("KOMODO_GITHUB_OAUTH_ID", "github_oauth.client_id"),
  ("KOMODO_GITHUB_OAUTH_SECRET", "github_oauth.client_secret"),
];

/// The older names of variables, still read: `(older, current)`.
/// With both set, the current one is used and the older one ignored
/// with a warning.
pub(super) const ALIASES: [(&str, &str); 8] = [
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
  ("google_oauth_token_exchange", "google_oauth_token_exchange_"),
];

/// Core's environment variables, see the module docs.
pub(super) fn core_env_source() -> EnvSource {
  let env = VARS.into_iter().fold(
    EnvSource::new("KOMODO_").fields(FIELDS),
    |env, (name, path)| env.var(name, path),
  );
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
    // The key file Core reads itself, and creates when there is none
    // (or rotates the key in): the field gets `file:<path>`.
    .file_spec([
      "KOMODO_ENCRYPTION_KEY",
      "KOMODO_LAST_ENCRYPTION_KEY",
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

#[cfg(test)]
mod tests {
  use std::{ffi::OsString, path::Path};

  use komodo_client::entities::{
    Timelength,
    config::core::CoreConfig,
    logger::{LogLevel, StdioLogMode},
  };

  use super::{
    super::load_core_config, ALIASES, core_env_source,
    loader_env_source,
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
    load_core_config(env)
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
  /// lines): each keeps working under that name.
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
    "KOMODO_PASSKEY" = "env-passkey" => |c| c.passkey.as_deref() == Some("env-passkey");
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
    "KOMODO_GOOGLE_OAUTH_ID" = "env-google-id" => |c| c.google_oauth.client_id == "env-google-id";
    "KOMODO_GOOGLE_OAUTH_SECRET" = "env-google-secret" => |c| c.google_oauth.client_secret == "env-google-secret";
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_ENABLED" = "true" => |c| c.google_oauth_token_exchange.enabled;
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_AUDIENCES" = "a, b" => |c| c.google_oauth_token_exchange.audiences == ["a", "b"];
    "KOMODO_GOOGLE_OAUTH_TOKEN_EXCHANGE_MAX_TOKEN_AGE_SECS" = "120" => |c| c.google_oauth_token_exchange.max_token_age_secs == 120;
    "KOMODO_GITHUB_OAUTH_ENABLED" = "true" => |c| c.github_oauth.enabled;
    "KOMODO_GITHUB_OAUTH_ID" = "env-github-id" => |c| c.github_oauth.client_id == "env-github-id";
    "KOMODO_GITHUB_OAUTH_SECRET" = "env-github-secret" => |c| c.github_oauth.client_secret == "env-github-secret";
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
    "KOMODO_X_XSS_PROTECTION" = "0" => |c| c.x_xss_protection == "0";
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
    "TZ" = "Europe/Berlin" => |c| c.timezone == "Europe/Berlin";
  };

  /// The variables whose `_FILE` names a file Core reads itself (a
  /// key file it may create): `file:<path>`, the file unread.
  const FILE_SPECS: [&str; 2] =
    ["KOMODO_ENCRYPTION_KEY", "KOMODO_LAST_ENCRYPTION_KEY"];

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
    let compose = include_str!("../../../../compose/compose.env");
    let mut names = core_env_source().names().unwrap();
    names.extend(loader_env_source().names().unwrap());
    names.extend(ALIASES.iter().map(|(older, _)| older.to_string()));
    names.extend(
      ["KOMODO_CONFIG_PATH", "KOMODO_CONFIG_KEYWORD"]
        .map(String::from),
    );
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
    for var in documented {
      assert!(is_read(var), "{var} is documented, but not read");
    }
  }
}
