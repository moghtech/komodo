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
use mogh_config::{
  ConfigLoader, EnvSource, Loaded, LoaderDebug, LoaderEnv,
  LoaderSettings, UnknownKey,
};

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
    let (config, unknown_keys) = load_periphery_config(
      periphery_args(),
      std::env::vars_os().collect(),
    )
    .unwrap_or_else(|e| {
      panic!("Failed to load the Periphery config | {e:#}")
    });
    let _ = UNKNOWN_CONFIG_KEYS.set(unknown_keys);
    config
  })
}

/// The keys of the config files no config field takes, found when
/// [periphery_config] loaded. The config sets up the logger, so they
/// are logged after it ([log_unknown_config_keys]).
static UNKNOWN_CONFIG_KEYS: OnceLock<Vec<UnknownKey>> =
  OnceLock::new();

/// Warns about each key of the config files no config field takes
/// (a typo such as `allowed_ip`, a field renamed or removed), naming
/// the file and the key, never the value: the setting it was meant
/// for has its default. Called once logging is set up.
pub fn log_unknown_config_keys() {
  for key in UNKNOWN_CONFIG_KEYS.get().into_iter().flatten() {
    warn!("{key}");
  }
}

/// Periphery's config: the config files of `--config-path` (else
/// PERIPHERY_CONFIG_PATHS), with the variables of `vars` (the process
/// environment) over them, see [env::periphery_env_source], and
/// `--log-level` over both; and the keys of the config files no
/// config field takes ([UnknownKey]).
fn load_periphery_config(
  args: &CliArgs,
  vars: Vec<(OsString, OsString)>,
) -> anyhow::Result<(PeripheryConfig, Vec<UnknownKey>)> {
  env::refuse_blank_core_public_keys(&vars)?;
  env::refuse_short_raw_key_file(&vars)?;
  let loader = loader_env().read_vars(vars.clone())?;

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
  let Loaded {
    mut config,
    unknown_keys,
    ..
  } = load_config_files(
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
  // Without a service name of its own, Periphery's traces would export
  // under the app's name, "Komodo", like Core's: eg. the Periphery of
  // the bundled compose files, which has no config file.
  if config.logging.opentelemetry_service_name.trim().is_empty() {
    config.logging.opentelemetry_service_name =
      DEFAULT_OPENTELEMETRY_SERVICE_NAME.to_string();
  }
  Ok((config, unknown_keys))
}

/// The OpenTelemetry service name Periphery's traces export under
/// when the config sets none.
const DEFAULT_OPENTELEMETRY_SERVICE_NAME: &str = "Periphery";

/// The variables of the config loading itself, read from the
/// environment before the config files (they say which files), the
/// table every app of mogh_config reads ([LoaderEnv]). The command
/// line arguments of the same name win over them.
///
/// - `PERIPHERY_CONFIG_PATHS` (or `PERIPHERY_CONFIG_PATH`): the
///   config files or directories, merged in order (later ones
///   override earlier ones). Default: none, the defaults with the
///   environment.
/// - `PERIPHERY_CONFIG_KEYWORDS` (or `PERIPHERY_CONFIG_KEYWORD`): the
///   files of the config directories which are loaded, those whose
///   whole name matches one of these wildcard patterns. Default:
///   `*config.*`.
/// - `PERIPHERY_MERGE_NESTED_CONFIG`, `PERIPHERY_EXTEND_CONFIG_ARRAYS`:
///   merge nested config objects / extend arrays (eg. `allowed_ips`,
///   `core_public_keys`) across the config files. Default: `true`.
///
/// No variable prints what the loading reads: `--log-level debug` (or
/// `trace`) does ([load_config_files]).
fn loader_env() -> LoaderEnv {
  LoaderEnv::new("PERIPHERY_").debug(LoaderDebug::NoVariable)
}

const INCLUDE_FILE_NAME: &str = ".peripheryinclude";

/// Loads the config files (the files listed, and in the directories
/// listed the files the keywords match), with the environment's
/// variables over them. A file which exists but doesn't load
/// (doesn't parse, can't be read) is an error naming it, and a
/// variable which doesn't is an error naming it, never a value in
/// them (mogh_config): without its settings this would be a
/// Periphery with an inbound server for any client.
///
/// A key of a config file no config field takes (a typo, a renamed
/// or removed field) is returned beside the config, for Periphery to
/// log once its logger is up ([log_unknown_config_keys]).
fn load_config_files(
  paths: &[&Path],
  keywords: &[&str],
  args: &CliArgs,
  loader: &LoaderSettings,
  env: &EnvSource,
) -> mogh_config::Result<Loaded<PeripheryConfig>> {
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
  .load_with_env_reporting(env)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The config template (config/periphery.config.toml, copied to
  /// eg. /config/periphery.config.toml) holds no key Periphery
  /// doesn't take, loaded as Periphery loads it (D-L9); a typo in a
  /// config file is reported, naming the file and the key, never the
  /// value.
  #[test]
  fn config_file_keys_periphery_does_not_take_are_reported() {
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_unknown_keys_{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("periphery.config.toml");
    let args = CliArgs::parse_from(["periphery"]);
    let load = || {
      load_periphery_config(
        &args,
        vec![(
          OsString::from("PERIPHERY_CONFIG_PATHS"),
          OsString::from(dir.as_os_str()),
        )],
      )
      .unwrap_or_else(|e| panic!("{e:#}"))
    };
    std::fs::write(
      &file,
      include_str!("../../../../config/periphery.config.toml"),
    )
    .unwrap();
    let (_, unknown_keys) = load();
    assert!(unknown_keys.is_empty(), "{unknown_keys:#?}");

    std::fs::write(
      &file,
      "allowed_ip = [\"10.0.0.1\"]\n[logging]\nlevell = \"hunter2\"\n",
    )
    .unwrap();
    let (config, unknown_keys) = load();
    assert!(config.allowed_ips.networks().is_empty());
    let mut unknown = unknown_keys
      .iter()
      .map(|key| (key.file.as_path(), key.path.as_str()))
      .collect::<Vec<_>>();
    unknown.sort();
    assert_eq!(
      unknown,
      [
        (file.as_path(), "allowed_ip"),
        (file.as_path(), "logging.levell")
      ]
    );
    assert!(
      unknown_keys
        .iter()
        .all(|key| !key.to_string().contains("hunter2"))
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// mogh_pki's key subcommands say nothing of what the keys are
  /// for: `periphery key` says they are Core - Periphery keys.
  #[test]
  fn key_help_names_core_periphery_keys() {
    use clap::CommandFactory as _;
    let cli = CliArgs::command();
    let key = cli.find_subcommand("key").unwrap();
    let about = key.get_about().unwrap().to_string();
    assert!(about.contains("Core - Periphery"), "{about}");
  }

  /// `periphery key compute` reads the private key from stdin (`-`,
  /// the default) or a key file (`file:<path>`), as its help says:
  /// the key itself as the argument is refused (mogh_pki 4.1, D-L13;
  /// it was used, visible in the process list and the shell
  /// history), the error naming no part of it.
  #[tokio::test]
  async fn key_compute_refuses_the_key_on_the_command_line() {
    use clap::CommandFactory as _;
    use komodo_client::entities::config::periphery::Command;
    let cli = CliArgs::command();
    let compute = cli
      .find_subcommand("key")
      .and_then(|key| key.find_subcommand("compute"))
      .unwrap();
    let help = compute
      .get_arguments()
      .find(|arg| arg.get_id() == "private_key")
      .and_then(|arg| arg.get_help())
      .unwrap()
      .to_string();
    for says in ["`-`", "stdin", "`file:", "refused"] {
      assert!(help.contains(says), "{help}");
    }
    let compute = async |argument: &str| {
      let args = CliArgs::parse_from([
        "periphery",
        "key",
        "compute",
        argument,
      ]);
      let Some(Command::Key { command }) = &args.command else {
        unreachable!()
      };
      mogh_pki::cli::handle(command, mogh_pki::PkiKind::Mutual).await
    };
    let keys =
      mogh_pki::EncodedKeyPair::generate(mogh_pki::PkiKind::Mutual)
        .unwrap();
    let e = compute(keys.private.as_str()).await.unwrap_err();
    let e = format!("{e:#} | {e:?}");
    assert!(e.contains("isn't taken on the command line"), "{e}");
    assert!(!e.contains(keys.private.as_str()), "{e}");
    let file = std::env::temp_dir().join(format!(
      "periphery-key-compute-{}.key",
      std::process::id()
    ));
    std::fs::write(&file, keys.private.as_str()).unwrap();
    compute(&format!("file:{}", file.display())).await.unwrap();
    let _ = std::fs::remove_file(&file);
  }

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

  /// KD1-12: Periphery's traces export as "Periphery" when the config
  /// sets no service name (eg. no config file), and as the name set
  /// otherwise. The scope name keeps the app's default.
  #[test]
  fn the_opentelemetry_service_name_defaults_to_periphery() {
    use mogh_logger::LogConfig as _;
    let args = CliArgs::parse_from(["periphery"]);
    let service_name = |vars: Vec<(&str, &str)>| {
      let vars = vars
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect();
      let (config, _) = load_periphery_config(&args, vars).unwrap();
      let logging = config
        .logging
        .with_app(komodo_client::entities::logger::LOG_APP);
      (
        logging.opentelemetry_service_name(),
        logging.opentelemetry_scope_name(),
      )
    };
    assert_eq!(
      service_name(Vec::new()),
      (String::from("Periphery"), String::from("Komodo"))
    );
    assert_eq!(
      service_name(vec![(
        "PERIPHERY_LOGGING_OPENTELEMETRY_SERVICE_NAME",
        " "
      )])
      .0,
      "Periphery"
    );
    assert_eq!(
      service_name(vec![(
        "PERIPHERY_LOGGING_OPENTELEMETRY_SERVICE_NAME",
        "edge-1"
      )])
      .0,
      "edge-1"
    );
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
    let loader = loader_env()
      .read_vars(Vec::<(OsString, OsString)>::new())
      .unwrap();
    let env = env::periphery_env_source()
      .with_vars(Vec::<(&str, &str)>::new());
    std::fs::write(
      &file,
      "core_address = \"wss://komodo.example.com\"\nallowed_ips = [\"10.0.0.1\"]",
    )
    .unwrap();
    let config =
      load_config_files(&[&file], &[], &args, &loader, &env)
        .unwrap()
        .config;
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
