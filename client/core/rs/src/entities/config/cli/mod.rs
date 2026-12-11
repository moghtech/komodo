use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
  deserializers::string_list_deserializer,
  entities::{
    config::{DatabaseConfig, empty_or_redacted},
    logger::{self, LogConfig, LogLevel, StdioLogMode},
  },
};

pub mod args;

/// # Komodo CLI Environment Variables
///
///
#[derive(Debug, Clone, Deserialize)]
pub struct Env {
  // ============
  // Cli specific
  // ============
  /// Specify the config paths (files or folders) used to build up the
  /// final [CliConfig].
  /// If not provided, will use "." (the current working directory).
  ///
  /// Note. This is overridden if the equivalent arg is passed in [CliArgs].
  #[serde(
    default = "default_config_paths",
    alias = "komodo_cli_config_path",
    deserialize_with = "super::env_list"
  )]
  pub komodo_cli_config_paths: Vec<PathBuf>,
  /// If specifying folders, use this to narrow down which
  /// files will be matched to parse into the final [CliConfig].
  /// Only files inside the folders which have names containing all keywords
  /// provided to `config_keywords` will be included.
  ///
  /// Note. This is overridden if the equivalent arg is passed in [CliArgs].
  #[serde(
    default = "default_config_keywords",
    alias = "komodo_cli_config_keyword",
    deserialize_with = "super::env_list"
  )]
  pub komodo_cli_config_keywords: Vec<String>,
  /// Will merge nested config object (eg. database) across multiple
  /// config files. Default: `true`
  ///
  /// Note. This is overridden if the equivalent arg is passed in [CliArgs].
  #[serde(default = "super::default_merge_nested_config")]
  pub komodo_cli_merge_nested_config: bool,
  /// Will extend config arrays (eg profiles) across multiple config files.
  /// Default: `true`
  ///
  /// Note. This is overridden if the equivalent arg is passed in [CliArgs].
  #[serde(default = "super::default_extend_config_arrays")]
  pub komodo_cli_extend_config_arrays: bool,
  /// Extra logs during cli config load.
  #[serde(default)]
  pub komodo_cli_debug_startup: bool,
  /// Override `default_profile`: the profile used when `-p` isn't
  /// given.
  pub komodo_cli_default_profile: Option<String>,
  /// Override `host` and `KOMODO_HOST`.
  pub komodo_cli_host: Option<String>,
  /// Override `cli_key`
  pub komodo_cli_key: Option<String>,
  /// Override `cli_secret`
  pub komodo_cli_secret: Option<String>,
  /// Override `cli_secret` from file
  pub komodo_cli_secret_file: Option<PathBuf>,
  /// Override `cli_signing_key`
  pub komodo_cli_signing_key: Option<String>,
  /// Override `cli_signing_key` from file
  pub komodo_cli_signing_key_file: Option<PathBuf>,
  /// Override `table_borders`
  pub komodo_cli_table_borders: Option<CliTableBorders>,
  /// Override `backups_folder`
  pub komodo_cli_backups_folder: Option<PathBuf>,
  /// Override `max_backups`
  pub komodo_cli_max_backups: Option<u16>,

  /// Override `database_target_uri`
  #[serde(alias = "komodo_cli_database_copy_uri")]
  pub komodo_cli_database_target_uri: Option<String>,
  /// Override `database_target_uri` from file
  pub komodo_cli_database_target_uri_file: Option<PathBuf>,
  /// Override `database_target_address`
  #[serde(alias = "komodo_cli_database_copy_address")]
  pub komodo_cli_database_target_address: Option<String>,
  /// Override `database_target_username`
  #[serde(alias = "komodo_cli_database_copy_username")]
  pub komodo_cli_database_target_username: Option<String>,
  /// Override `database_target_password`
  #[serde(alias = "komodo_cli_database_copy_password")]
  pub komodo_cli_database_target_password: Option<String>,
  /// Override `database_target_password` from file
  pub komodo_cli_database_target_password_file: Option<PathBuf>,
  /// Override `database_target_db_name`
  #[serde(alias = "komodo_cli_database_copy_db_name")]
  pub komodo_cli_database_target_db_name: Option<String>,

  // LOGGING
  /// Override `logging.level`
  pub komodo_cli_logging_level: Option<LogLevel>,
  /// Override `logging.stdio`
  pub komodo_cli_logging_stdio: Option<StdioLogMode>,
  /// Override `logging.pretty`
  pub komodo_cli_logging_pretty: Option<bool>,
  /// Override `logging.ansi`
  pub komodo_cli_logging_ansi: Option<bool>,
  /// Override `logging.timestamps`
  pub komodo_cli_logging_timestamps: Option<bool>,
  /// Override `logging.otlp_endpoint`
  pub komodo_cli_logging_otlp_endpoint: Option<String>,
  /// Override `logging.opentelemetry_service_name`
  pub komodo_cli_logging_opentelemetry_service_name: Option<String>,
  /// Override `logging.opentelemetry_scope_name`
  pub komodo_cli_logging_opentelemetry_scope_name: Option<String>,

  // ================
  // Same as Core env
  // ================
  /// Override `host`
  pub komodo_host: Option<String>,

  // DATABASE
  /// Override `database.uri`
  #[serde(alias = "komodo_mongo_uri")]
  pub komodo_database_uri: Option<String>,
  /// Override `database.uri` from file
  #[serde(alias = "komodo_mongo_uri_file")]
  pub komodo_database_uri_file: Option<PathBuf>,
  /// Override `database.address`
  #[serde(alias = "komodo_mongo_address")]
  pub komodo_database_address: Option<String>,
  /// Override `database.username`
  #[serde(alias = "komodo_mongo_username")]
  pub komodo_database_username: Option<String>,
  /// Override `database.username` with file
  #[serde(alias = "komodo_mongo_username_file")]
  pub komodo_database_username_file: Option<PathBuf>,
  /// Override `database.password`
  #[serde(alias = "komodo_mongo_password")]
  pub komodo_database_password: Option<String>,
  /// Override `database.password` with file
  #[serde(alias = "komodo_mongo_password_file")]
  pub komodo_database_password_file: Option<PathBuf>,
  /// Override `database.db_name`
  #[serde(alias = "komodo_mongo_db_name")]
  pub komodo_database_db_name: Option<String>,
}

impl Env {
  /// The old names of variables, kept working for older installs,
  /// as `(current, old)`. Core and km share the database ones: Core
  /// runs `km database backup` with its own environment. See
  /// [super::drop_shadowed_env_aliases].
  pub const ALIASES: &[(&str, &str)] = &[
    ("komodo_cli_config_paths", "komodo_cli_config_path"),
    ("komodo_cli_config_keywords", "komodo_cli_config_keyword"),
    (
      "komodo_cli_database_target_uri",
      "komodo_cli_database_copy_uri",
    ),
    (
      "komodo_cli_database_target_address",
      "komodo_cli_database_copy_address",
    ),
    (
      "komodo_cli_database_target_username",
      "komodo_cli_database_copy_username",
    ),
    (
      "komodo_cli_database_target_password",
      "komodo_cli_database_copy_password",
    ),
    (
      "komodo_cli_database_target_db_name",
      "komodo_cli_database_copy_db_name",
    ),
    ("komodo_database_uri", "komodo_mongo_uri"),
    ("komodo_database_uri_file", "komodo_mongo_uri_file"),
    ("komodo_database_address", "komodo_mongo_address"),
    ("komodo_database_username", "komodo_mongo_username"),
    (
      "komodo_database_username_file",
      "komodo_mongo_username_file",
    ),
    ("komodo_database_password", "komodo_mongo_password"),
    (
      "komodo_database_password_file",
      "komodo_mongo_password_file",
    ),
    ("komodo_database_db_name", "komodo_mongo_db_name"),
  ];
}

fn default_config_paths() -> Vec<PathBuf> {
  if let Ok(home) = std::env::var("HOME") {
    vec![
      PathBuf::from(&home).join(".config/komodo"),
      PathBuf::from("."),
    ]
  } else {
    vec![PathBuf::from(".")]
  }
}

fn default_config_keywords() -> Vec<String> {
  vec![String::from("*komodo.cli*.*")]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliConfig {
  /// Optional. Only relevant for top level CLI config.
  /// Set a default profile to be used when none is provided.
  /// This allows for quick switching between profiles while
  /// not having to explicitly pass `-p profile`.
  #[serde(
    alias = "default",
    skip_serializing_if = "Option::is_none"
  )]
  pub default_profile: Option<String>,
  /// Optional. The profile name. (alias: `name`)
  /// Configure profiles with name in the komodo.cli.toml,
  /// and select them using `km -p profile-name ...`.
  #[serde(
    default,
    alias = "name",
    skip_serializing_if = "String::is_empty"
  )]
  pub config_profile: String,
  /// Optional. The profile aliases. (aliases: `aliases`, `alias`)
  /// Configure profiles with alias in the komodo.cli.toml,
  /// and select them using `km -p alias ...`.
  #[serde(
    default,
    alias = "aliases",
    alias = "alias",
    deserialize_with = "string_list_deserializer",
    skip_serializing_if = "Vec::is_empty"
  )]
  pub config_aliases: Vec<String>,
  // Same as Core
  /// The host Komodo url.
  /// Eg. "https://demo.komo.do"
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub host: String,
  /// The api key for the CLI to use
  #[serde(alias = "key", skip_serializing_if = "Option::is_none")]
  pub cli_key: Option<String>,
  /// The api secret for the CLI to use
  #[serde(alias = "secret", skip_serializing_if = "Option::is_none")]
  pub cli_secret: Option<String>,
  /// The private key of a signing key for the CLI to use instead of
  /// an api key (the `private_key` of `km create signing-key` or the
  /// profile page, pkcs8 pem or base64 der), or `file:/path/to/key`.
  /// Every request is signed with it and the post-quantum (ML-DSA-65)
  /// key derived from it, which enrolls the key at Core with its
  /// first request (see Core's
  /// `signed_request_post_quantum_signatures`); the key is never
  /// sent. When set, it is used over `cli_key` / `cli_secret`, unless
  /// `km x --key` names an api key. (alias: `signing_key`)
  #[serde(
    alias = "signing_key",
    skip_serializing_if = "Option::is_none"
  )]
  pub cli_signing_key: Option<String>,
  /// The format for the tables.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub table_borders: Option<CliTableBorders>,
  /// The root backups folder.
  ///
  /// Default: `/backups`.
  ///
  /// Backups will be created in timestamped folders eg
  /// `/backups/2025-08-04_05_05_53`
  #[serde(default = "default_backups_folder")]
  pub backups_folder: PathBuf,

  /// Specify the maximum number of backups to keep,
  /// or 0 to disable backup pruning.
  /// Default: `14`
  ///
  /// After every backup, a failed one too, the CLI prunes the
  /// backups folder: it keeps the newest `max_backups` complete
  /// backups, and the newest `max_backups` failed ones (which never
  /// push a complete one out). A backup made before v2.4 (neither
  /// `STARTED` nor `COMPLETE` in its folder) goes only once
  /// `max_backups` complete backups are newer.
  #[serde(default = "default_max_backups")]
  pub max_backups: u16,
  // Same as Core
  /// Configure database connection
  #[serde(
    default = "default_database_config",
    alias = "mongo",
    skip_serializing_if = "database_config_is_default"
  )]
  pub database: DatabaseConfig,
  /// Configure restore / copy database connection
  #[serde(
    default = "default_database_config",
    alias = "database_copy",
    skip_serializing_if = "database_config_is_default"
  )]
  pub database_target: DatabaseConfig,
  /// Logging configuration
  #[serde(
    default = "default_log_config",
    skip_serializing_if = "log_config_is_default"
  )]
  pub cli_logging: LogConfig,
  /// Configure additional profiles.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub profile: Vec<CliConfig>,
}

fn default_backups_folder() -> PathBuf {
  PathBuf::from("/backups")
}

fn default_max_backups() -> u16 {
  14
}

fn default_database_config() -> DatabaseConfig {
  DatabaseConfig {
    app_name: String::from("komodo_cli"),
    ..Default::default()
  }
}

fn database_config_is_default(db_config: &DatabaseConfig) -> bool {
  db_config == &default_database_config()
}

fn default_log_config() -> LogConfig {
  LogConfig {
    location: false,
    ..Default::default()
  }
}

fn log_config_is_default(log_config: &LogConfig) -> bool {
  log_config == &default_log_config()
}

impl Default for CliConfig {
  fn default() -> Self {
    Self {
      default_profile: Default::default(),
      config_profile: Default::default(),
      config_aliases: Default::default(),
      cli_key: Default::default(),
      cli_secret: Default::default(),
      cli_signing_key: Default::default(),
      cli_logging: default_log_config(),
      table_borders: Default::default(),
      backups_folder: default_backups_folder(),
      max_backups: default_max_backups(),
      database: default_database_config(),
      database_target: default_database_config(),
      host: Default::default(),
      profile: Default::default(),
    }
  }
}

impl CliConfig {
  pub fn sanitized(&self) -> CliConfig {
    CliConfig {
      default_profile: self.default_profile.clone(),
      config_profile: self.config_profile.clone(),
      config_aliases: self.config_aliases.clone(),
      cli_key: self
        .cli_key
        .as_ref()
        .map(|cli_key| empty_or_redacted(cli_key)),
      cli_secret: self
        .cli_secret
        .as_ref()
        .map(|cli_secret| empty_or_redacted(cli_secret)),
      // A key file is named, the key itself never shown.
      cli_signing_key: self.cli_signing_key.as_ref().map(|key| {
        if key.trim().starts_with("file:") {
          key.clone()
        } else {
          empty_or_redacted(key)
        }
      }),
      cli_logging: logger::sanitized(&self.cli_logging),
      table_borders: self.table_borders,
      backups_folder: self.backups_folder.clone(),
      max_backups: self.max_backups,
      database_target: self.database_target.sanitized(),
      host: self.host.clone(),
      database: self.database.sanitized(),
      profile: self
        .profile
        .iter()
        .map(CliConfig::sanitized)
        .collect(),
    }
  }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub enum CliTableBorders {
  /// Only horizontal borders. Default.
  #[default]
  Horizontal,
  /// Only vertical borders.
  Vertical,
  /// Only borders around the outside of the table.
  Outside,
  /// Only borders horizontally / vertically between the rows / columns.
  Inside,
  /// All borders
  All,
}

#[cfg(test)]
mod tests {
  use super::*;

  fn env(vars: &[(&str, &str)]) -> Result<Env, envy::Error> {
    envy::from_iter(
      vars
        .iter()
        .map(|(var, value)| (var.to_string(), value.to_string())),
    )
  }

  /// Each listed alias is one of the field (both set fail as a
  /// duplicate field), and the current name wins.
  #[test]
  fn env_aliases_give_way_to_the_current_name() {
    for (current, old) in Env::ALIASES {
      let vars = [
        (current.to_uppercase(), String::from("current")),
        (old.to_uppercase(), String::from("old")),
      ];
      let e = envy::from_iter::<_, Env>(vars.clone()).unwrap_err();
      assert!(
        e.to_string().contains("duplicate field"),
        "{current} | {old} | {e}"
      );
      let (vars, dropped) =
        super::super::drop_shadowed_env_aliases(vars, Env::ALIASES);
      assert_eq!(
        dropped,
        [super::super::ShadowedEnvAlias {
          current: current.to_uppercase(),
          old: old.to_uppercase()
        }]
      );
      envy::from_iter::<_, Env>(vars).unwrap();
    }
    // The old name alone still works.
    let old = env(&[("KOMODO_MONGO_PASSWORD", "pw")]).unwrap();
    assert_eq!(old.komodo_database_password.as_deref(), Some("pw"));
  }

  #[test]
  fn sanitized_config_redacts_the_otlp_credentials() {
    let config = CliConfig {
      cli_logging: LogConfig {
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
        .cli_logging
        .otlp_endpoint
        .ends_with("@otlp-gateway.grafana.net/otlp")
    );
  }

  #[test]
  fn env_lists_are_trimmed() {
    let env = env(&[
      ("KOMODO_CLI_CONFIG_PATHS", "/a, /b ,"),
      ("KOMODO_CLI_CONFIG_KEYWORDS", " *komodo.cli*.* , other"),
    ])
    .unwrap();
    assert_eq!(
      env.komodo_cli_config_paths,
      [PathBuf::from("/a"), PathBuf::from("/b")]
    );
    assert_eq!(
      env.komodo_cli_config_keywords,
      ["*komodo.cli*.*", "other"]
    );
  }
}
