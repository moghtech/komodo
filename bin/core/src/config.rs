use std::{
  path::{Path, PathBuf},
  sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
  },
};

use anyhow::Context;
use colored::Colorize;
use komodo_client::entities::{
  config::{
    DatabaseConfig, ShadowedEnvAlias,
    core::{AwsCredentials, CoreConfig, Env},
    drop_shadowed_env_aliases,
    files::find_unloadable_config_file,
  },
  logger::LogConfig,
};
use mogh_auth_client::config::{
  NamedOauthConfig, TokenExchangeConfig,
};
use mogh_config::ConfigLoader;
use mogh_pki::{PkiKind, RotatableKeyPair, SpkiPublicKey};
use mogh_secret_file::{
  maybe_read_item_from_file, maybe_read_list_from_file,
};

/// Should call in startup to ensure Core errors without valid private key.
pub fn core_keys() -> &'static RotatableKeyPair {
  static CORE_KEYS: OnceLock<RotatableKeyPair> = OnceLock::new();
  CORE_KEYS.get_or_init(|| {
    RotatableKeyPair::from_private_key_spec(
      PkiKind::Mutual,
      &core_config().private_key,
    )
    .unwrap()
  })
}

/// The query Core connects to Periphery with, naming the host of
/// the config field 'host'. An error when that is no url with a host:
/// only Core -> Periphery connections need it, so they fail with it
/// rather than Core as a whole.
pub fn core_connection_query() -> anyhow::Result<&'static str> {
  static CORE_HOSTNAME: OnceLock<Option<String>> = OnceLock::new();
  CORE_HOSTNAME
    .get_or_init(|| {
      let host = url::Url::parse(&core_config().host)
        .ok()?
        .host()?
        .to_string();
      Some(format!("core={}", urlencoding::encode(&host)))
    })
    .as_deref()
    .context(
      "Failed to parse config field 'host' as URL with a host, eg. 'https://komodo.example.com'",
    )
}

pub fn periphery_public_keys() -> Option<&'static [SpkiPublicKey]> {
  static PERIPHERY_PUBLIC_KEYS: OnceLock<Option<Vec<SpkiPublicKey>>> =
    OnceLock::new();
  PERIPHERY_PUBLIC_KEYS
    .get_or_init(|| {
      core_config().periphery_public_keys.as_ref().map(
        |public_keys| {
          public_keys
            .iter()
            .flat_map(|public_key| {
              let (path, maybe_pem) = if let Some(path) =
                public_key.strip_prefix("file:")
              {
                match std::fs::read_to_string(path).with_context(
                  || format!("Failed to read periphery public key at {path:?}"),
                ) {
                  Ok(public_key) => (Some(path), public_key),
                  Err(e) => {
                    warn!("{e:#}");
                    return None;
                  }
                }
              } else {
                (None, public_key.clone())
              };
              match SpkiPublicKey::from_maybe_pem(
                PkiKind::Mutual,
                &maybe_pem,
              ) {
                Ok(public_key) => Some(public_key),
                Err(e) => {
                  warn!(
                    "Failed to read periphery public key{} | {e:#}",
                    if let Some(path) = path {
                      format!("at {path:?}")
                    } else {
                      String::new()
                    }
                  );
                  None
                }
              }
            })
            .collect()
        },
      )
    })
    .as_deref()
}

pub fn monitoring_interval() -> async_timing_util::Timelength {
  static MONITORING_INTERVAL: OnceLock<
    async_timing_util::Timelength,
  > = OnceLock::new();
  *MONITORING_INTERVAL.get_or_init(|| {
    core_config().monitoring_interval.try_into().unwrap_or_else(
      |_| {
        error!("Invalid 'monitoring_interval', using default 15-sec");
        async_timing_util::Timelength::FifteenSeconds
      },
    )
  })
}

/// How long a container must be continuously unhealthy before
/// a ContainerUnhealthy / StackUnhealthy alert is opened, in ms.
pub fn unhealthy_alert_dwell_ms() -> i64 {
  static DWELL_MS: OnceLock<i64> = OnceLock::new();
  *DWELL_MS.get_or_init(|| {
    let dwell: async_timing_util::Timelength = core_config()
      .unhealthy_alert_dwell
      .try_into()
      .unwrap_or_else(|_| {
        error!(
          "Invalid 'unhealthy_alert_dwell', using default 1-min"
        );
        async_timing_util::Timelength::OneMinute
      });
    async_timing_util::get_timelength_in_ms(dwell) as i64
  })
}

/// The example `webhook_secret` values of the bundled config files.
/// Anyone can sign webhooks with them.
const EXAMPLE_WEBHOOK_SECRETS: [&str; 2] =
  ["a_random_secret", "a_random_webhook_secret"];

/// Whether [core_config] dropped an example `webhook_secret`, which
/// is logged once logging is set up.
pub fn example_webhook_secret_dropped() -> bool {
  EXAMPLE_WEBHOOK_SECRET_DROPPED.load(Ordering::Relaxed)
}

static EXAMPLE_WEBHOOK_SECRET_DROPPED: AtomicBool =
  AtomicBool::new(false);

/// The `webhook_secret` to use: none in place of an example one.
/// Webhooks of resources without their own secret are refused then,
/// rather than accepted from anyone who read the example.
fn webhook_secret(configured: String) -> String {
  if EXAMPLE_WEBHOOK_SECRETS.contains(&configured.as_str()) {
    EXAMPLE_WEBHOOK_SECRET_DROPPED.store(true, Ordering::Relaxed);
    String::new()
  } else {
    configured
  }
}

const INCLUDE_FILE_NAME: &str = ".kcoreinclude";

/// Whether the config loader parses the file into a non empty config,
/// see [find_unloadable_config_file].
fn config_file_parses(file: &Path) -> bool {
  ConfigLoader {
    paths: &[file],
    match_wildcards: &[],
    include_file_name: INCLUDE_FILE_NAME,
    merge_nested: true,
    extend_array: true,
    debug_print: false,
  }
  .load::<serde_json::Map<String, serde_json::Value>>()
  .is_ok_and(|config| !config.is_empty())
}

pub fn core_config() -> &'static CoreConfig {
  static CORE_CONFIG: OnceLock<CoreConfig> = OnceLock::new();
  CORE_CONFIG.get_or_init(|| {
    let (vars, dropped) =
      drop_shadowed_env_aliases(std::env::vars(), Env::ALIASES);
    for ShadowedEnvAlias { current, old } in dropped {
      println!(
        "{}: {old} is ignored, as {current} is set too. Remove {old}, the old name of {current}.",
        "WARN".yellow(),
      );
    }
    let env: Env = match envy::from_iter(vars)
      .context("Failed to parse Komodo Core environment")
    {
      Ok(env) => env,
      Err(e) => {
        panic!("{e:#}");
      }
    };
    let config = if env.komodo_config_paths.is_empty() {
      println!(
        "{}: No config paths found, using default config",
        "INFO".green(),
      );
      CoreConfig::default()
    } else {
      let config_keywords = env
        .komodo_config_keywords
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
      println!(
        "{}: {}: {config_keywords:?}",
        "INFO".green(),
        "Config File Keywords".dimmed(),
      );
      let paths = env
        .komodo_config_paths
        .iter()
        .map(PathBuf::as_path)
        .collect::<Vec<_>>();
      // The loader skips a file which doesn't parse with a warning,
      // and Core would run without the settings in it, eg. a
      // 'disable_user_registration' or 'trusted_proxies'.
      if let Some(file) = find_unloadable_config_file(
        &paths,
        &config_keywords,
        INCLUDE_FILE_NAME,
        config_file_parses,
      ) {
        panic!("{file}");
      }
      (ConfigLoader {
        paths: &paths,
        match_wildcards: &config_keywords,
        include_file_name: INCLUDE_FILE_NAME,
        merge_nested: env.komodo_merge_nested_config,
        extend_array: env.komodo_extend_config_arrays,
        debug_print: env.komodo_config_debug,
      })
      .load::<CoreConfig>()
      .unwrap_or_else(|e| {
        panic!("Failed at parsing config from paths | {e}")
      })
    };

    // recreating CoreConfig here makes sure apply all env overrides applied.
    CoreConfig {
      // Secret things overridden with file
      private_key: maybe_read_item_from_file(
        env.komodo_private_key_file,
        env.komodo_private_key,
      )
      .unwrap_or(config.private_key),
      // Not read here: the key file may not exist yet
      // (it is generated), and a stale last key path must
      // not stop Core from starting.
      encryption_key: env
        .komodo_encryption_key_file
        .map(|path| format!("file:{}", path.display()))
        .or(env.komodo_encryption_key)
        .unwrap_or(config.encryption_key),
      last_encryption_key: env
        .komodo_last_encryption_key_file
        .map(|path| format!("file:{}", path.display()))
        .or(env.komodo_last_encryption_key)
        .or(config.last_encryption_key),
      passkey: maybe_read_item_from_file(
        env.komodo_passkey_file,
        env.komodo_passkey,
      )
      .or(config.passkey),
      jwt_secret: maybe_read_item_from_file(
        env.komodo_jwt_secret_file,
        env.komodo_jwt_secret,
      )
      .unwrap_or(config.jwt_secret),
      webhook_secret: webhook_secret(
        maybe_read_item_from_file(
          env.komodo_webhook_secret_file,
          env.komodo_webhook_secret,
        )
        .unwrap_or(config.webhook_secret),
      ),
      database: DatabaseConfig {
        uri: maybe_read_item_from_file(
          env.komodo_database_uri_file,
          env.komodo_database_uri,
        )
        .unwrap_or(config.database.uri),
        address: env
          .komodo_database_address
          .unwrap_or(config.database.address),
        username: maybe_read_item_from_file(
          env.komodo_database_username_file,
          env.komodo_database_username,
        )
        .unwrap_or(config.database.username),
        password: maybe_read_item_from_file(
          env.komodo_database_password_file,
          env.komodo_database_password,
        )
        .unwrap_or(config.database.password),
        app_name: env
          .komodo_database_app_name
          .unwrap_or(config.database.app_name),
        db_name: env
          .komodo_database_db_name
          .unwrap_or(config.database.db_name),
      },
      init_admin_username: maybe_read_item_from_file(
        env.komodo_init_admin_username_file,
        env.komodo_init_admin_username,
      )
      .or(config.init_admin_username),
      init_admin_password: maybe_read_item_from_file(
        env.komodo_init_admin_password_file,
        env.komodo_init_admin_password,
      )
      .unwrap_or(config.init_admin_password),
      oidc_enabled: env
        .komodo_oidc_enabled
        .unwrap_or(config.oidc_enabled),
      oidc_provider: env
        .komodo_oidc_provider
        .unwrap_or(config.oidc_provider),
      oidc_redirect_host: env
        .komodo_oidc_redirect_host
        .unwrap_or(config.oidc_redirect_host),
      oidc_client_id: maybe_read_item_from_file(
        env.komodo_oidc_client_id_file,
        env.komodo_oidc_client_id,
      )
      .unwrap_or(config.oidc_client_id),
      oidc_client_secret: maybe_read_item_from_file(
        env.komodo_oidc_client_secret_file,
        env.komodo_oidc_client_secret,
      )
      .unwrap_or(config.oidc_client_secret),
      oidc_use_full_email: env
        .komodo_oidc_use_full_email
        .unwrap_or(config.oidc_use_full_email),
      oidc_additional_audiences: maybe_read_list_from_file(
        env.komodo_oidc_additional_audiences_file,
        env.komodo_oidc_additional_audiences,
      )
      .unwrap_or(config.oidc_additional_audiences),
      oidc_auto_redirect: env
        .komodo_oidc_auto_redirect
        .unwrap_or(config.oidc_auto_redirect),
      oidc_additional_scopes: env
        .komodo_oidc_additional_scopes
        .unwrap_or(config.oidc_additional_scopes),
      oidc_groups_claim: env
        .komodo_oidc_groups_claim
        .unwrap_or(config.oidc_groups_claim),
      oidc_allowed_groups: env
        .komodo_oidc_allowed_groups
        .unwrap_or(config.oidc_allowed_groups),
      oidc_admin_groups: env
        .komodo_oidc_admin_groups
        .unwrap_or(config.oidc_admin_groups),
      oidc_token_exchange: TokenExchangeConfig {
        enabled: env
          .komodo_oidc_token_exchange_enabled
          .unwrap_or(config.oidc_token_exchange.enabled),
        audiences: env
          .komodo_oidc_token_exchange_audiences
          .unwrap_or(config.oidc_token_exchange.audiences),
        max_token_age_secs: env
          .komodo_oidc_token_exchange_max_token_age_secs
          .unwrap_or(config.oidc_token_exchange.max_token_age_secs),
      },
      google_oauth_token_exchange: TokenExchangeConfig {
        enabled: env
          .komodo_google_oauth_token_exchange_enabled
          .unwrap_or(config.google_oauth_token_exchange.enabled),
        audiences: env
          .komodo_google_oauth_token_exchange_audiences
          .unwrap_or(config.google_oauth_token_exchange.audiences),
        max_token_age_secs: env
          .komodo_google_oauth_token_exchange_max_token_age_secs
          .unwrap_or(
            config.google_oauth_token_exchange.max_token_age_secs,
          ),
      },
      trusted_issuers: config.trusted_issuers,
      google_oauth: NamedOauthConfig {
        enabled: env
          .komodo_google_oauth_enabled
          .unwrap_or(config.google_oauth.enabled),
        client_id: maybe_read_item_from_file(
          env.komodo_google_oauth_id_file,
          env.komodo_google_oauth_id,
        )
        .unwrap_or(config.google_oauth.client_id),
        client_secret: maybe_read_item_from_file(
          env.komodo_google_oauth_secret_file,
          env.komodo_google_oauth_secret,
        )
        .unwrap_or(config.google_oauth.client_secret),
      },
      github_oauth: NamedOauthConfig {
        enabled: env
          .komodo_github_oauth_enabled
          .unwrap_or(config.github_oauth.enabled),
        client_id: maybe_read_item_from_file(
          env.komodo_github_oauth_id_file,
          env.komodo_github_oauth_id,
        )
        .unwrap_or(config.github_oauth.client_id),
        client_secret: maybe_read_item_from_file(
          env.komodo_github_oauth_secret_file,
          env.komodo_github_oauth_secret,
        )
        .unwrap_or(config.github_oauth.client_secret),
      },
      aws: AwsCredentials {
        access_key_id: maybe_read_item_from_file(
          env.komodo_aws_access_key_id_file,
          env.komodo_aws_access_key_id,
        )
        .unwrap_or(config.aws.access_key_id),
        secret_access_key: maybe_read_item_from_file(
          env.komodo_aws_secret_access_key_file,
          env.komodo_aws_secret_access_key,
        )
        .unwrap_or(config.aws.secret_access_key),
      },

      // Non secrets
      title: env.komodo_title.unwrap_or(config.title),
      host: env.komodo_host.unwrap_or(config.host),
      port: env.komodo_port.unwrap_or(config.port),
      bind_ip: env.komodo_bind_ip.unwrap_or(config.bind_ip),
      trusted_proxies: env
        .komodo_trusted_proxies
        .unwrap_or(config.trusted_proxies),
      timezone: env
        .komodo_timezone
        .or(env.tz)
        .unwrap_or(config.timezone),
      periphery_public_keys: env
        .komodo_periphery_public_keys
        .or(config.periphery_public_keys),
      first_server_address: env
        .komodo_first_server_address
        .or(config.first_server_address),
      first_server_name: env
        .komodo_first_server_name
        .or(config.first_server_name),
      jwt_ttl: env.komodo_jwt_ttl.unwrap_or(config.jwt_ttl),
      reauthentication_window_seconds: env
        .komodo_reauthentication_window_seconds
        .unwrap_or(config.reauthentication_window_seconds),
      keep_login_records_for_days: env
        .komodo_keep_login_records_for_days
        .unwrap_or(config.keep_login_records_for_days),
      auth_rate_limit_disabled: env
        .komodo_auth_rate_limit_disabled
        .unwrap_or(config.auth_rate_limit_disabled),
      auth_rate_limit_max_attempts: env
        .komodo_auth_rate_limit_max_attempts
        .unwrap_or(config.auth_rate_limit_max_attempts),
      auth_rate_limit_window_seconds: env
        .komodo_auth_rate_limit_window_seconds
        .unwrap_or(config.auth_rate_limit_window_seconds),
      auth_login_start_limit: env
        .komodo_auth_login_start_limit
        .unwrap_or(config.auth_login_start_limit),
      auth_login_start_window_seconds: env
        .komodo_auth_login_start_window_seconds
        .unwrap_or(config.auth_login_start_window_seconds),
      cors_allowed_origins: env
        .komodo_cors_allowed_origins
        .unwrap_or(config.cors_allowed_origins),
      cors_allow_credentials: env
        .komodo_cors_allow_credentials
        .unwrap_or(config.cors_allow_credentials),
      session_allow_cross_site: env
        .komodo_session_allow_cross_site
        .unwrap_or(config.session_allow_cross_site),
      max_sessions: env
        .komodo_max_sessions
        .unwrap_or(config.max_sessions),
      http_header_read_timeout_seconds: env
        .komodo_http_header_read_timeout_seconds
        .unwrap_or(config.http_header_read_timeout_seconds),
      x_content_type_options: env
        .komodo_x_content_type_options
        .unwrap_or(config.x_content_type_options),
      x_frame_options: env
        .komodo_x_frame_options
        .unwrap_or(config.x_frame_options),
      x_xss_protection: env
        .komodo_x_xss_protection
        .unwrap_or(config.x_xss_protection),
      referrer_policy: env
        .komodo_referrer_policy
        .unwrap_or(config.referrer_policy),
      content_security_policy: env
        .komodo_content_security_policy
        .unwrap_or(config.content_security_policy),
      resource_poll_interval: env
        .komodo_resource_poll_interval
        .unwrap_or(config.resource_poll_interval),
      monitoring_interval: env
        .komodo_monitoring_interval
        .unwrap_or(config.monitoring_interval),
      unhealthy_alert_dwell: env
        .komodo_unhealthy_alert_dwell
        .unwrap_or(config.unhealthy_alert_dwell),
      keep_stats_for_days: env
        .komodo_keep_stats_for_days
        .unwrap_or(config.keep_stats_for_days),
      keep_alerts_for_days: env
        .komodo_keep_alerts_for_days
        .unwrap_or(config.keep_alerts_for_days),
      keep_updates_for_days: env
        .komodo_keep_updates_for_days
        .unwrap_or(config.keep_updates_for_days),
      webhook_base_url: env
        .komodo_webhook_base_url
        .unwrap_or(config.webhook_base_url),
      transparent_mode: env
        .komodo_transparent_mode
        .unwrap_or(config.transparent_mode),
      default_pagination_limit: env
        .komodo_default_pagination_limit
        .unwrap_or(config.default_pagination_limit),
      ui_write_disabled: env
        .komodo_ui_write_disabled
        .unwrap_or(config.ui_write_disabled),
      disable_confirm_dialog: env
        .komodo_disable_confirm_dialog
        .unwrap_or(config.disable_confirm_dialog),
      disable_websocket_reconnect: env
        .komodo_disable_websocket_reconnect
        .unwrap_or(config.disable_websocket_reconnect),
      enable_new_users: env
        .komodo_enable_new_users
        .unwrap_or(config.enable_new_users),
      disable_user_registration: env
        .komodo_disable_user_registration
        .unwrap_or(config.disable_user_registration),
      disable_local_user_registration: env
        .komodo_disable_local_user_registration
        .or(config.disable_local_user_registration),
      disable_oidc_user_registration: env
        .komodo_disable_oidc_user_registration
        .or(config.disable_oidc_user_registration),
      disable_non_admin_create: env
        .komodo_disable_non_admin_create
        .unwrap_or(config.disable_non_admin_create),
      disable_init_resources: env
        .komodo_disable_init_resources
        .unwrap_or(config.disable_init_resources),
      enable_fancy_toml: env
        .komodo_enable_fancy_toml
        .unwrap_or(config.enable_fancy_toml),
      lock_login_credentials_for: env
        .komodo_lock_login_credentials_for
        .unwrap_or(config.lock_login_credentials_for),
      local_auth: env.komodo_local_auth.unwrap_or(config.local_auth),
      min_password_length: env
        .komodo_min_password_length
        .unwrap_or(config.min_password_length),
      logging: LogConfig {
        level: env
          .komodo_logging_level
          .unwrap_or(config.logging.level),
        stdio: env
          .komodo_logging_stdio
          .unwrap_or(config.logging.stdio),
        pretty: env
          .komodo_logging_pretty
          .unwrap_or(config.logging.pretty),
        location: env
          .komodo_logging_location
          .unwrap_or(config.logging.location),
        ansi: env.komodo_logging_ansi.unwrap_or(config.logging.ansi),
        timestamps: env
          .komodo_logging_timestamps
          .unwrap_or(config.logging.timestamps),
        otlp_endpoint: env
          .komodo_logging_otlp_endpoint
          .unwrap_or(config.logging.otlp_endpoint),
        opentelemetry_service_name: env
          .komodo_logging_opentelemetry_service_name
          .unwrap_or(config.logging.opentelemetry_service_name),
        opentelemetry_scope_name: env
          .komodo_logging_opentelemetry_scope_name
          .unwrap_or(config.logging.opentelemetry_scope_name),
      },
      pretty_startup_config: env
        .komodo_pretty_startup_config
        .unwrap_or(config.pretty_startup_config),
      unsafe_unsanitized_startup_config: env
        .komodo_unsafe_unsanitized_startup_config
        .unwrap_or(config.unsafe_unsanitized_startup_config),
      internet_interface: env
        .komodo_internet_interface
        .unwrap_or(config.internet_interface),
      ssl_enabled: env
        .komodo_ssl_enabled
        .unwrap_or(config.ssl_enabled),
      ssl_key_file: env
        .komodo_ssl_key_file
        .unwrap_or(config.ssl_key_file),
      ssl_cert_file: env
        .komodo_ssl_cert_file
        .unwrap_or(config.ssl_cert_file),
      ui_path: env.komodo_ui_path.unwrap_or(config.ui_path),
      ui_index_force_no_cache: env
        .komodo_ui_index_force_no_cache
        .unwrap_or(config.ui_index_force_no_cache),
      sync_directory: env
        .komodo_sync_directory
        .unwrap_or(config.sync_directory),
      repo_directory: env
        .komodo_repo_directory
        .unwrap_or(config.repo_directory),
      action_directory: env
        .komodo_action_directory
        .unwrap_or(config.action_directory),

      // These can't be overridden on env
      secrets: config.secrets,
      git_providers: config.git_providers,
      image_registries: config.image_registries,
    }
  })
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::config::files::matches_config_keyword;

  use super::*;

  struct TestDir(PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let path = std::env::temp_dir().join(format!(
        "komodo_core_config_test_{}_{name}",
        std::process::id()
      ));
      let _ = std::fs::remove_dir_all(&path);
      std::fs::create_dir_all(&path).unwrap();
      TestDir(path)
    }

    fn write(&self, file: &str, contents: &str) -> PathBuf {
      let path = self.0.join(file);
      std::fs::write(&path, contents).unwrap();
      path
    }
  }

  impl Drop for TestDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  /// The keywords match the files the loader matches with them.
  #[test]
  fn config_keywords_match_like_the_loader() {
    let keywords = [
      "*config.*",
      "*config*.*",
      "*periphery*",
      "config.?oml",
      "*",
      "",
      "a*b?c",
      r"config\*.toml",
      r"\a*",
      "config.*\\",
    ];
    let names = [
      "config.toml",
      ".default.config.toml",
      "core.config.yaml",
      "config_a.toml",
      "config",
      "periphery.config.toml",
      "config*.toml",
      "configX.toml",
      "aXbYc",
      "abc",
      "a.toml",
      "",
    ];
    for keyword in keywords {
      for name in names {
        let loader = wildcard::Wildcard::new(keyword.as_bytes())
          .is_ok_and(|wildcard| wildcard.is_match(name.as_bytes()));
        assert_eq!(
          matches_config_keyword(keyword, name),
          loader,
          "{keyword} | {name}"
        );
      }
    }
  }

  #[test]
  fn config_files_parse_with_the_loader() {
    let dir = TestDir::new("parses");
    for (file, contents, parses) in [
      ("config.toml", "host = \"https://komodo.example.com\"", true),
      ("table.toml", "[database]", true),
      ("config.yaml", "host: https://komodo.example.com", true),
      ("config.json", r#"{ "port": 9120 }"#, true),
      ("config.env", "KOMODO_HOST=https://komodo.example.com", true),
      ("broken.toml", "host = \"https://komodo.example.com", false),
      ("duplicate.toml", "port = 9120\nport = 9121", false),
      ("broken.yaml", "host: [", false),
      ("list.yaml", "- a", false),
      ("broken.json", "{ \"port\": }", false),
    ] {
      let path = dir.write(file, contents);
      assert_eq!(config_file_parses(&path), parses, "{file}");
    }
  }

  /// A config file which doesn't parse keeps Core from starting,
  /// rather than Core starting without its settings.
  #[test]
  fn finds_config_files_which_do_not_parse() {
    let dir = TestDir::new("unloadable");
    dir.write(".default.config.toml", "title = \"Komodo\"");
    dir.write("config.toml", "# nothing set yet\n");
    let paths = [dir.0.as_path()];
    assert_eq!(
      find_unloadable_config_file(
        &paths,
        &["*config.*"],
        INCLUDE_FILE_NAME,
        config_file_parses
      ),
      None
    );
    let config = dir.write(
      "config.toml",
      "disable_user_registration = true\ntrusted_proxies = [\"none\"",
    );
    let unloadable = find_unloadable_config_file(
      &paths,
      &["*config.*"],
      INCLUDE_FILE_NAME,
      config_file_parses,
    )
    .unwrap();
    assert_eq!(unloadable.path.file_name(), config.file_name());
  }

  #[test]
  fn example_webhook_secrets_are_not_used() {
    assert_eq!(webhook_secret(String::from("a_random_secret")), "");
    assert_eq!(
      webhook_secret(String::from("a_random_webhook_secret")),
      ""
    );
    assert!(example_webhook_secret_dropped());
    assert_eq!(webhook_secret(String::new()), "");
    assert_eq!(
      webhook_secret(String::from("4f6c0e1e2b9d")),
      "4f6c0e1e2b9d"
    );
  }
}
