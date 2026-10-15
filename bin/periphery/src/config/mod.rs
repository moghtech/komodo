use std::{
  ffi::OsString,
  path::{Path, PathBuf},
  sync::OnceLock,
};

use clap::Parser;
use colored::Colorize;
use komodo_client::entities::{
  config::periphery::{CliArgs, PeripheryConfig},
  logger::LogLevel,
};
use mogh_config::{ConfigLoader, EnvSource};

mod env;

pub fn periphery_args() -> &'static CliArgs {
  static PERIPHERY_ARGS: OnceLock<CliArgs> = OnceLock::new();
  PERIPHERY_ARGS.get_or_init(|| {
    // The test binary's own arguments (test filters) aren't
    // Periphery's: tests run with the default config.
    if cfg!(test) {
      CliArgs::parse_from(["periphery"])
    } else {
      CliArgs::parse()
    }
  })
}

pub fn periphery_config() -> &'static PeripheryConfig {
  static PERIPHERY_CONFIG: OnceLock<PeripheryConfig> =
    OnceLock::new();
  PERIPHERY_CONFIG.get_or_init(|| {
    load_periphery_config(
      periphery_args(),
      std::env::vars_os().collect(),
    )
    .unwrap_or_else(|e| {
      panic!("Failed to load the Periphery config | {e:#}")
    })
  })
}

/// Periphery's config: the config files of `--config-path` (else
/// PERIPHERY_CONFIG_PATHS), with the variables of `vars` (the process
/// environment) over them, see [env::periphery_env_source], and
/// `--log-level` over both.
fn load_periphery_config(
  args: &CliArgs,
  vars: Vec<(OsString, OsString)>,
) -> anyhow::Result<PeripheryConfig> {
  env::refuse_blank_core_public_keys(&vars)?;
  let loader = loader_env(vars.clone())?;

  let config_paths =
    args.config_path.as_ref().unwrap_or(&loader.config_paths);
  if config_paths.is_empty() {
    println!(
      "{}: No config paths found, using the default config with the environment",
      "INFO".green(),
    );
  }
  let paths = config_paths
    .iter()
    .map(PathBuf::as_path)
    .collect::<Vec<_>>();
  let keywords = args
    .config_keyword
    .as_ref()
    .unwrap_or(&loader.config_keywords)
    .iter()
    .map(String::as_str)
    .collect::<Vec<_>>();
  let mut config = load_config_files(
    &paths,
    &keywords,
    args,
    &loader,
    &env::periphery_env_source().with_vars(vars),
  )?;

  // The environment's blank PERIPHERY_CORE_PUBLIC_KEYS is refused
  // above: one set here without a key is the config file's.
  if config
    .core_public_keys
    .as_deref()
    .is_some_and(|keys| keys.iter().all(|key| key.trim().is_empty()))
  {
    return Err(anyhow::anyhow!(
      "'core_public_keys' is set in the config file, but holds no key. {}",
      env::NO_CORE_KEY_FIX
    ));
  }
  // `--log-level` wins over PERIPHERY_LOGGING_LEVEL, which wins over
  // the config file's `logging.level`.
  if let Some(level) = args.log_level {
    config.logging.level = LogLevel::from(level);
  }
  // An empty path (eg. `PERIPHERY_HEALTH_FILE=`) disables the file.
  config.health_file = config
    .health_file
    .filter(|path| !path.as_os_str().is_empty());
  Ok(config)
}

/// The settings of the config loading, from `vars` (the environment).
fn loader_env(
  vars: Vec<(OsString, OsString)>,
) -> mogh_config::Result<env::LoaderEnv> {
  ConfigLoader {
    paths: &[],
    match_wildcards: &[],
    include_file_name: "",
    merge_nested: true,
    extend_array: false,
    debug_print: false,
  }
  .load_with_env(&env::loader_env_source().with_vars(vars))
}

const INCLUDE_FILE_NAME: &str = ".peripheryinclude";

/// Loads the config files (the files listed, and in the directories
/// listed the files the keywords match), with the environment's
/// variables over them. A file which exists but doesn't load
/// (doesn't parse, can't be read) is an error naming it, and a
/// variable which doesn't is an error naming it, never a value in
/// them (mogh_config): without its settings this would be a
/// Periphery with an inbound server for any client.
fn load_config_files(
  paths: &[&Path],
  keywords: &[&str],
  args: &CliArgs,
  loader: &env::LoaderEnv,
  env: &EnvSource,
) -> mogh_config::Result<PeripheryConfig> {
  ConfigLoader {
    paths,
    match_wildcards: keywords,
    include_file_name: INCLUDE_FILE_NAME,
    merge_nested: args
      .merge_nested_config
      .unwrap_or(loader.merge_nested_config),
    extend_array: args
      .extend_config_arrays
      .unwrap_or(loader.extend_config_arrays),
    debug_print: args
      .log_level
      .map(|level| {
        level == tracing::Level::DEBUG
          || level == tracing::Level::TRACE
      })
      .unwrap_or_default(),
  }
  .load_with_env(env)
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
    assert_eq!(config.allowed_ips.networks().len(), 2);
  }

  /// A config file which doesn't load keeps Periphery from starting
  /// (a duplicated key after uncommenting the example), rather than
  /// Periphery starting without its settings. The error names the
  /// file, never a value in it.
  #[test]
  fn a_periphery_config_file_which_does_not_parse_fails_the_load() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_config_test_{}",
      std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("periphery.config.toml");
    let args = CliArgs::parse_from(["periphery"]);
    let loader = loader_env(Vec::new()).unwrap();
    let env = env::periphery_env_source()
      .with_vars(Vec::<(&str, &str)>::new());
    std::fs::write(
      &file,
      "core_address = \"wss://komodo.example.com\"\nallowed_ips = [\"10.0.0.1\"]",
    )
    .unwrap();
    let config =
      load_config_files(&[&file], &[], &args, &loader, &env).unwrap();
    assert_eq!(config.allowed_ips.networks().len(), 1);
    for keyword in [[].as_slice(), ["*config.*"].as_slice()] {
      let paths = if keyword.is_empty() {
        [file.as_path()]
      } else {
        [dir.as_path()]
      };
      std::fs::write(
        &file,
        "core_address = \"wss://hunter2\"\ncore_address = \"wss://other\"",
      )
      .unwrap();
      let e =
        load_config_files(&paths, keyword, &args, &loader, &env)
          .unwrap_err()
          .to_string();
      assert!(e.contains(&file.display().to_string()), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
    }
    let _ = std::fs::remove_dir_all(&dir);
  }
}
