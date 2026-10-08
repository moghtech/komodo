use std::{
  path::{Path, PathBuf},
  sync::OnceLock,
};

use clap::Parser;
use colored::Colorize;
use komodo_client::{
  deserializers::ForgivingVec,
  entities::{
    config::{
      ShadowedEnvAlias, drop_shadowed_env_aliases,
      files::find_unloadable_config_file,
      periphery::{CliArgs, Env, PeripheryConfig},
    },
    logger::{LogConfig, LogLevel},
  },
};
use mogh_config::ConfigLoader;
use mogh_secret_file::{
  maybe_read_item_from_file, maybe_read_list_from_file,
};

pub fn periphery_args() -> &'static CliArgs {
  static PERIPHERY_ARGS: OnceLock<CliArgs> = OnceLock::new();
  PERIPHERY_ARGS.get_or_init(CliArgs::parse)
}

pub fn periphery_config() -> &'static PeripheryConfig {
  static PERIPHERY_CONFIG: OnceLock<PeripheryConfig> =
    OnceLock::new();
  PERIPHERY_CONFIG.get_or_init(|| {
    let (vars, dropped) =
      drop_shadowed_env_aliases(std::env::vars(), Env::ALIASES);
    for ShadowedEnvAlias { current, old } in dropped {
      println!(
        "{}: {old} is ignored, as {current} is set too. Remove {old}, the old name of {current}.",
        "WARN".yellow(),
      );
    }
    let env: Env = envy::from_iter(vars).unwrap_or_else(|e| {
      panic!("Failed to parse Periphery environment | {e}")
    });
    let args = periphery_args();

    let config_paths = args
      .config_path
      .as_ref()
      .unwrap_or(&env.periphery_config_paths);

    let config = if config_paths.is_empty() {
      println!(
        "{}: No config paths found, using default config",
        "INFO".green(),
      );
      PeripheryConfig::default()
    } else {
      let paths = config_paths
        .iter()
        .map(PathBuf::as_path)
        .collect::<Vec<_>>();
      let keywords = args
        .config_keyword
        .as_ref()
        .unwrap_or(&env.periphery_config_keywords)
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
      // The loader skips a file which doesn't parse with a warning,
      // and without its settings this would be a Periphery with an
      // inbound server for any client.
      if let Some(file) = find_unloadable_config_file(
        &paths,
        &keywords,
        INCLUDE_FILE_NAME,
        config_file_parses,
      ) {
        panic!("{file}");
      }
      (ConfigLoader {
        paths: &paths,
        match_wildcards: &keywords,
        include_file_name: INCLUDE_FILE_NAME,
        merge_nested: args
          .merge_nested_config
          .unwrap_or(env.periphery_merge_nested_config),
        extend_array: args
          .extend_config_arrays
          .unwrap_or(env.periphery_extend_config_arrays),
        debug_print: args
          .log_level
          .map(|level| {
            level == tracing::Level::DEBUG
              || level == tracing::Level::TRACE
          })
          .unwrap_or_default(),
      })
      .load()
      .unwrap_or_else(|e| {
        panic!("Failed at parsing config from paths | {e}")
      })
    };

    PeripheryConfig {
      private_key: maybe_read_item_from_file(
        env.periphery_private_key_file,
        env.periphery_private_key,
      )
      .or(config.private_key),
      onboarding_key: maybe_read_item_from_file(
        env.periphery_onboarding_key_file,
        env.periphery_onboarding_key,
      )
      .or(config.onboarding_key),
      core_public_keys: env
        .periphery_core_public_keys
        .or(config.core_public_keys),
      passkeys: maybe_read_list_from_file(
        env.periphery_passkeys_file,
        env.periphery_passkeys,
      )
      .or(config.passkeys),
      core_addresses: env
        .periphery_core_addresses
        .unwrap_or(config.core_addresses),
      core_tls_insecure_skip_verify: env
        .periphery_core_tls_insecure_skip_verify
        .unwrap_or(config.core_tls_insecure_skip_verify),
      connect_as: env
        .periphery_connect_as
        .unwrap_or(config.connect_as),
      server_enabled: env
        .periphery_server_enabled
        .or(config.server_enabled),
      port: env.periphery_port.unwrap_or(config.port),
      bind_ip: env.periphery_bind_ip.unwrap_or(config.bind_ip),
      root_directory: env
        .periphery_root_directory
        .unwrap_or(config.root_directory),
      repo_dir: env.periphery_repo_dir.or(config.repo_dir),
      stack_dir: env.periphery_stack_dir.or(config.stack_dir),
      build_dir: env.periphery_build_dir.or(config.build_dir),
      default_terminal_command: env
        .periphery_default_terminal_command
        .unwrap_or(config.default_terminal_command),
      disable_terminals: env
        .periphery_disable_terminals
        .unwrap_or(config.disable_terminals),
      disable_container_terminals: env
        .periphery_disable_container_terminals
        .unwrap_or(config.disable_container_terminals),
      stats_polling_rate: env
        .periphery_stats_polling_rate
        .unwrap_or(config.stats_polling_rate),
      container_stats_polling_rate: env
        .periphery_container_stats_polling_rate
        .unwrap_or(config.container_stats_polling_rate),
      legacy_compose_cli: env
        .periphery_legacy_compose_cli
        .unwrap_or(config.legacy_compose_cli),
      // Empty path (eg. `PERIPHERY_HEALTH_FILE=`) disables the file.
      health_file: env
        .periphery_health_file
        .or(config.health_file)
        .filter(|path| !path.as_os_str().is_empty()),
      logging: LogConfig {
        level: args
          .log_level
          .map(LogLevel::from)
          .or(env.periphery_logging_level)
          .unwrap_or(config.logging.level),
        stdio: env
          .periphery_logging_stdio
          .unwrap_or(config.logging.stdio),
        pretty: env
          .periphery_logging_pretty
          .unwrap_or(config.logging.pretty),
        location: env
          .periphery_logging_location
          .unwrap_or(config.logging.location),
        ansi: env
          .periphery_logging_ansi
          .unwrap_or(config.logging.ansi),
        timestamps: env
          .periphery_logging_timestamps
          .unwrap_or(config.logging.timestamps),
        otlp_endpoint: env
          .periphery_logging_otlp_endpoint
          .unwrap_or(config.logging.otlp_endpoint),
        opentelemetry_service_name: env
          .periphery_logging_opentelemetry_service_name
          .unwrap_or(config.logging.opentelemetry_service_name),
        opentelemetry_scope_name: env
          .periphery_logging_opentelemetry_scope_name
          .unwrap_or(config.logging.opentelemetry_scope_name),
      },
      pretty_startup_config: env
        .periphery_pretty_startup_config
        .unwrap_or(config.pretty_startup_config),
      allowed_ips: env
        .periphery_allowed_ips
        .unwrap_or(config.allowed_ips),
      include_disk_mounts: env
        .periphery_include_disk_mounts
        .map(ForgivingVec)
        .unwrap_or(config.include_disk_mounts),
      exclude_disk_mounts: env
        .periphery_exclude_disk_mounts
        .map(ForgivingVec)
        .unwrap_or(config.exclude_disk_mounts),
      ssl_enabled: env
        .periphery_ssl_enabled
        .unwrap_or(config.ssl_enabled),
      http_header_read_timeout_seconds: env
        .periphery_http_header_read_timeout_seconds
        .unwrap_or(config.http_header_read_timeout_seconds),
      ssl_key_file: env
        .periphery_ssl_key_file
        .or(config.ssl_key_file),
      ssl_cert_file: env
        .periphery_ssl_cert_file
        .or(config.ssl_cert_file),
      secrets: config.secrets,
      git_providers: config.git_providers,
      image_registries: config.image_registries,
    }
  })
}

const INCLUDE_FILE_NAME: &str = ".peripheryinclude";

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

#[cfg(test)]
mod tests {
  use super::*;

  /// The loader redacts values from parse errors, as they may be
  /// secrets: the 'allowed_ips' entry which isn't one stays named.
  #[test]
  fn invalid_allowed_ips_entries_are_named() {
    let e = mogh_config::deserialize_final::<PeripheryConfig>(
      &serde_json::json!({ "allowed_ips": ["10.0.0.1", "192.168.1.*"] }),
    )
    .err()
    .unwrap();
    assert!(e.to_string().contains("'192.168.1.*'"), "{e}");
    // From an env file source: a comma separated string.
    let e = mogh_config::deserialize_final::<PeripheryConfig>(
      &serde_json::json!({ "allowed_ips": "10.0.0.1, localhost" }),
    )
    .err()
    .unwrap();
    assert!(e.to_string().contains("'localhost'"), "{e}");
    let config = mogh_config::deserialize_final::<PeripheryConfig>(
      &serde_json::json!({ "allowed_ips": "10.0.0.1, 10.0.0.0/8" }),
    )
    .unwrap();
    assert_eq!(config.allowed_ips.len(), 2);
  }

  #[test]
  fn a_periphery_config_file_which_does_not_parse_is_found() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_config_test_{}",
      std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("periphery.config.toml");
    std::fs::write(
      &file,
      "core_address = \"wss://komodo.example.com\"\nallowed_ips = [\"10.0.0.1\"]",
    )
    .unwrap();
    assert!(config_file_parses(&file));
    assert_eq!(
      find_unloadable_config_file(
        &[&file],
        &[],
        INCLUDE_FILE_NAME,
        config_file_parses
      ),
      None
    );
    // A duplicated key after uncommenting the example.
    std::fs::write(
      &file,
      "core_address = \"wss://komodo.example.com\"\ncore_address = \"wss://other\"",
    )
    .unwrap();
    assert!(!config_file_parses(&file));
    let unloadable = find_unloadable_config_file(
      &[&file],
      &[],
      INCLUDE_FILE_NAME,
      config_file_parses,
    )
    .unwrap();
    assert_eq!(unloadable.path, file);
    let _ = std::fs::remove_dir_all(&dir);
  }
}
