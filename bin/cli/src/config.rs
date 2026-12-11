use std::{path::PathBuf, sync::OnceLock};

use anyhow::{Context, anyhow};
use clap::Parser;
use colored::Colorize;
use komodo_client::entities::{
  config::{
    DatabaseConfig, ShadowedEnvAlias,
    cli::{
      CliConfig, Env,
      args::{CliArgs, Command, Execute, database::DatabaseCommand},
    },
    drop_shadowed_env_aliases,
  },
  logger::LogConfig,
};
use mogh_secret_file::maybe_read_item_from_file;

pub fn cli_args() -> &'static CliArgs {
  static CLI_ARGS: OnceLock<CliArgs> = OnceLock::new();
  CLI_ARGS.get_or_init(CliArgs::parse)
}

pub fn cli_env() -> &'static Env {
  static CLI_ENV: OnceLock<Env> = OnceLock::new();
  CLI_ENV.get_or_init(|| {
    // Like Core: an old variable name set together with its current
    // one gives way, with a warning. Core runs `km database backup`
    // with its own environment, which may hold both.
    let (vars, dropped) =
      drop_shadowed_env_aliases(std::env::vars(), Env::ALIASES);
    for ShadowedEnvAlias { current, old } in dropped {
      eprintln!(
        "{}: {old} is ignored, as {current} is set too. Remove {old}, the old name of {current}.",
        "WARN".yellow(),
      );
    }
    match envy::from_iter(vars)
      .context("Failed to parse Komodo CLI environment")
    {
      Ok(env) => env,
      Err(e) => {
        panic!("{e:?}")
      }
    }
  })
}

/// Parses a config, with errors naming the field and never its value
/// (eg. a secret, [mogh_config::deserialize_final]).
fn parse_config(
  config: &serde_json::Map<String, serde_json::Value>,
) -> anyhow::Result<CliConfig> {
  Ok(mogh_config::deserialize_final(&serde_json::Value::Object(
    config.clone(),
  ))?)
}

/// Removes the `profile` list from `config`, and gives the profile
/// named (or aliased) `name`. A profile which doesn't parse is an
/// error naming it: skipping it would take a profile of the same name
/// further down the list, or fail with "no profile matching".
fn take_profile(
  config: &mut serde_json::Map<String, serde_json::Value>,
  name: &str,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
  let Some(profiles) = config.remove("profile") else {
    return Err(anyhow!(
      "Profile '{name}' was asked for, but the config has no profiles"
    ));
  };
  let serde_json::Value::Array(profiles) = profiles else {
    return Err(anyhow!("`profile` in the config is not a list"));
  };
  for (index, profile) in profiles.into_iter().enumerate() {
    let serde_json::Value::Object(profile) = profile else {
      return Err(anyhow!("Profile {} is not a table", index + 1));
    };
    let parsed = parse_config(&profile).with_context(|| {
      format!("Failed to parse profile {}", index + 1)
    })?;
    if parsed.config_profile == name
      || parsed.config_aliases.iter().any(|alias| alias == name)
    {
      return Ok(profile);
    }
  }
  Err(anyhow!("No profile matching '{name}' was found."))
}

pub fn cli_config() -> &'static CliConfig {
  static CLI_CONFIG: OnceLock<CliConfig> = OnceLock::new();
  CLI_CONFIG.get_or_init(|| {
    let args = cli_args();
    let env = cli_env().clone();
    let config_paths = args
      .config_path
      .clone()
      .unwrap_or(env.komodo_cli_config_paths);
    let debug_startup =
      args.debug_startup.unwrap_or(env.komodo_cli_debug_startup);

    if debug_startup {
      println!(
        "{}: Komodo CLI version: {}",
        "DEBUG".cyan(),
        env!("CARGO_PKG_VERSION").blue().bold()
      );
      println!(
        "{}: {}: {config_paths:?}",
        "DEBUG".cyan(),
        "Config Paths".dimmed(),
      );
    }

    let config_keywords = args
      .config_keyword
      .clone()
      .unwrap_or(env.komodo_cli_config_keywords);
    let config_keywords = config_keywords
      .iter()
      .map(String::as_str)
      .collect::<Vec<_>>();
    if debug_startup {
      println!(
        "{}: {}: {config_keywords:?}",
        "DEBUG".cyan(),
        "Config File Keywords".dimmed(),
      );
    }
    let mut unparsed_config = (mogh_config::ConfigLoader {
      paths: &config_paths
        .iter()
        .map(PathBuf::as_path)
        .collect::<Vec<_>>(),
      match_wildcards: &config_keywords,
      include_file_name: ".kminclude",
      merge_nested: env.komodo_cli_merge_nested_config,
      extend_array: env.komodo_cli_extend_config_arrays,
      debug_print: debug_startup,
    })
    .load::<serde_json::Map<String, serde_json::Value>>()
    .expect("failed at parsing config from paths");
    let init_parsed_config = parse_config(&unparsed_config)
      .context("Failed to parse config")
      .unwrap_or_else(|e| panic!("{e:#}"));

    // `--secret` is read when the client is created
    // ([crate::command::komodo_client]), not here: it says where to
    // read the secret from, and reading it can fail.
    let (host, key) = match &args.command {
      Command::Execute(Execute { host, key, .. }) => {
        (host.clone(), key.clone())
      }
      _ => (None, None),
    };

    let backups_folder = match &args.command {
      Command::Database {
        command: DatabaseCommand::Backup { backups_folder, .. },
      } => backups_folder.clone(),
      Command::Database {
        command: DatabaseCommand::Restore { backups_folder, .. },
      } => backups_folder.clone(),
      Command::Database {
        command: DatabaseCommand::Prune { backups_folder, .. },
      } => backups_folder.clone(),
      _ => None,
    };
    // `--uri` / `--password` are read by `km database copy` itself
    // (they say where to read a secret from, which can fail).
    let (address, username, db_name) = match &args.command {
      Command::Database {
        command:
          DatabaseCommand::Copy {
            address,
            username,
            db_name,
            ..
          },
      } => (address.clone(), username.clone(), db_name.clone()),
      _ => (None, None, None),
    };

    // `-p`, else KOMODO_CLI_DEFAULT_PROFILE, else the config file.
    let profile = args
      .profile
      .as_ref()
      .or(env.komodo_cli_default_profile.as_ref())
      .or(init_parsed_config.default_profile.as_ref());

    let unparsed_config = if let Some(profile) = profile
      && !profile.is_empty()
    {
      // Find the profile config,
      // then merge it with the Default config.
      let profile_config =
        take_profile(&mut unparsed_config, profile)
          .unwrap_or_else(|e| panic!("{e:#}"));
      mogh_config::merge_config(
        unparsed_config,
        profile_config.clone(),
        env.komodo_cli_merge_nested_config,
        env.komodo_cli_extend_config_arrays,
      )
      .unwrap_or(profile_config)
    } else {
      unparsed_config
    };
    let config = parse_config(&unparsed_config)
      .context("Failed to parse final config")
      .unwrap_or_else(|e| panic!("{e:#}"));
    let config_profile = if config.config_profile.is_empty() {
      String::from("None")
    } else {
      config.config_profile
    };

    CliConfig {
      config_profile,
      config_aliases: config.config_aliases,
      default_profile: config.default_profile,
      table_borders: env
        .komodo_cli_table_borders
        .or(config.table_borders),
      host: host
        .or(env.komodo_cli_host)
        .or(env.komodo_host)
        .unwrap_or(config.host),
      cli_key: key.or(env.komodo_cli_key).or(config.cli_key),
      cli_secret: maybe_read_item_from_file(
        env.komodo_cli_secret_file,
        env.komodo_cli_secret,
      )
      .or(config.cli_secret),
      cli_signing_key: maybe_read_item_from_file(
        env.komodo_cli_signing_key_file,
        env.komodo_cli_signing_key,
      )
      .or(config.cli_signing_key),
      backups_folder: backups_folder
        .or(env.komodo_cli_backups_folder)
        .unwrap_or(config.backups_folder),
      max_backups: env
        .komodo_cli_max_backups
        .unwrap_or(config.max_backups),
      database_target: DatabaseConfig {
        uri: maybe_read_item_from_file(
          env.komodo_cli_database_target_uri_file,
          env.komodo_cli_database_target_uri,
        )
        .unwrap_or(config.database_target.uri),
        address: address
          .or(env.komodo_cli_database_target_address)
          .unwrap_or(config.database_target.address),
        username: username
          .or(env.komodo_cli_database_target_username)
          .unwrap_or(config.database_target.username),
        password: maybe_read_item_from_file(
          env.komodo_cli_database_target_password_file,
          env.komodo_cli_database_target_password,
        )
        .unwrap_or(config.database_target.password),
        db_name: db_name
          .or(env.komodo_cli_database_target_db_name)
          .unwrap_or(config.database_target.db_name),
        app_name: config.database_target.app_name,
      },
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
        db_name: env
          .komodo_database_db_name
          .unwrap_or(config.database.db_name),
        app_name: config.database.app_name,
      },
      cli_logging: LogConfig {
        level: env
          .komodo_cli_logging_level
          .unwrap_or(config.cli_logging.level),
        stdio: env
          .komodo_cli_logging_stdio
          .unwrap_or(config.cli_logging.stdio),
        pretty: env
          .komodo_cli_logging_pretty
          .unwrap_or(config.cli_logging.pretty),
        location: false,
        ansi: env
          .komodo_cli_logging_ansi
          .unwrap_or(config.cli_logging.ansi),
        timestamps: env
          .komodo_cli_logging_timestamps
          .unwrap_or(config.cli_logging.timestamps),
        otlp_endpoint: env
          .komodo_cli_logging_otlp_endpoint
          .unwrap_or(config.cli_logging.otlp_endpoint),
        opentelemetry_service_name: env
          .komodo_cli_logging_opentelemetry_service_name
          .unwrap_or(config.cli_logging.opentelemetry_service_name),
        opentelemetry_scope_name: env
          .komodo_cli_logging_opentelemetry_scope_name
          .unwrap_or(config.cli_logging.opentelemetry_scope_name),
      },
      profile: config.profile,
    }
  })
}

#[cfg(test)]
mod tests {
  use clap::CommandFactory as _;
  use komodo_client::entities::config::cli::args::update::{
    UpdateCommand, UpdateUserCommand,
  };

  use super::*;

  /// clap checks the argument definitions (eg. two arguments sharing
  /// a short flag) only when they are used: check all of them.
  #[test]
  fn cli_args_are_valid() {
    CliArgs::command().debug_assert();
  }

  /// mogh_pki's key subcommands say nothing of what the keys are
  /// for: `km key` says they are Core - Periphery keys.
  #[test]
  fn key_help_names_core_periphery_keys() {
    let cli = CliArgs::command();
    let key = cli.find_subcommand("key").unwrap();
    let about = key.get_about().unwrap().to_string();
    assert!(about.contains("Core - Periphery"), "{about}");
  }

  /// `km key compute` reads the private key from stdin (`-`, the
  /// default) or a key file (`file:<path>`), as its help says: the
  /// key itself as the argument is refused (mogh_pki 4.1, D-L13;
  /// it was used, visible in the process list and the shell
  /// history), the error naming no part of it.
  #[tokio::test]
  async fn key_compute_refuses_the_key_on_the_command_line() {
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
      let args =
        CliArgs::try_parse_from(["km", "key", "compute", argument])
          .unwrap();
      let Command::Key { command } = &args.command else {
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
    // A key file is read.
    let file = std::env::temp_dir()
      .join(format!("km-key-compute-{}.key", std::process::id()));
    std::fs::write(&file, keys.private.as_str()).unwrap();
    compute(&format!("file:{}", file.display())).await.unwrap();
    let _ = std::fs::remove_file(&file);
  }

  fn profiles(
    profiles: serde_json::Value,
  ) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(config) = serde_json::json!({ "host": "https://default", "profile": profiles })
    else {
      unreachable!()
    };
    config
  }

  #[test]
  fn profiles_are_found_by_name_or_alias() {
    let list = serde_json::json!([
      { "name": "prod", "host": "https://prod" },
      { "name": "staging", "aliases": ["s", "stg"], "host": "https://staging" },
    ]);
    for name in ["staging", "stg"] {
      let mut config = profiles(list.clone());
      let profile = take_profile(&mut config, name).unwrap();
      assert_eq!(profile["host"], "https://staging");
      // The list is taken out, the rest stays to merge with.
      assert!(!config.contains_key("profile"));
      assert_eq!(config["host"], "https://default");
    }
    let e = take_profile(&mut profiles(list), "dev").unwrap_err();
    assert!(
      e.to_string().contains("No profile matching 'dev'"),
      "{e}"
    );
  }

  /// A profile which doesn't parse is an error naming it, without
  /// its values, rather than being skipped.
  #[test]
  fn broken_profiles_are_errors() {
    let mut config = profiles(serde_json::json!([
      { "name": "staging", "max_backups": "hunter2" },
      { "name": "staging", "host": "https://other" },
    ]));
    let e = format!(
      "{:#}",
      take_profile(&mut config, "staging").unwrap_err()
    );
    assert!(e.contains("profile 1"), "{e}");
    assert!(e.contains("max_backups"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
  }

  /// `km ls` and `km ls <type>` take the same filters, with
  /// the same flags: `-p` is the page, `-i` in progress.
  #[test]
  fn list_filters_are_the_same_for_every_type() {
    use komodo_client::entities::config::cli::args::list::ListCommand;
    let list = |args: &[&str]| {
      let args = CliArgs::try_parse_from(
        ["km", "ls"].iter().chain(args).copied(),
      )?;
      let Command::List(list) = args.command else {
        panic!("not a list: {:?}", args.command);
      };
      Ok::<_, clap::Error>(list)
    };
    let all = list(&["-p", "2", "-i"]).unwrap();
    assert!(all.command.is_none());
    assert_eq!(all.filters.page, 2);
    assert!(all.filters.in_progress);
    let stacks = list(&["stacks", "-p", "3", "-i"]).unwrap();
    let Some(ListCommand::Stacks(filters)) = stacks.command else {
      panic!("not stacks: {:?}", stacks.command);
    };
    assert_eq!(filters.page, 3);
    assert!(filters.in_progress);
    // The filters go with the type, not before it.
    assert!(list(&["-d", "stacks"]).is_err());
  }

  /// Secrets left out of the command line are read from stdin.
  #[test]
  fn secret_arguments_default_to_stdin() {
    let args = CliArgs::try_parse_from([
      "km", "set", "user", "admin", "password",
    ])
    .unwrap();
    let Command::Update {
      command:
        UpdateCommand::User {
          command: UpdateUserCommand::Password { password, .. },
          ..
        },
    } = args.command
    else {
      panic!("not a password update: {:?}", args.command);
    };
    assert_eq!(password, "-");
    let args =
      CliArgs::try_parse_from(["km", "set", "var", "DB_PASSWORD"])
        .unwrap();
    let Command::Update {
      command: UpdateCommand::Variable { value, .. },
    } = args.command
    else {
      panic!("not a variable update: {:?}", args.command);
    };
    assert_eq!(value, "-");
  }

  /// `km database restore / copy` index the target unless told
  /// `--index false` / `-i false`. `--index` alone means true, as
  /// before.
  #[test]
  fn database_index_can_be_turned_off() {
    let index = |args: &[&str]| {
      let args = CliArgs::try_parse_from(
        ["km", "database"].iter().chain(args).copied(),
      )?;
      match args.command {
        Command::Database {
          command:
            DatabaseCommand::Restore { index, .. }
            | DatabaseCommand::Copy { index, .. },
        } => Ok::<_, clap::Error>(index),
        command => panic!("not a restore / copy: {command:?}"),
      }
    };
    for command in ["restore", "copy"] {
      assert!(index(&[command, "-y"]).unwrap(), "{command}");
      for off in [
        &["--index", "false"][..],
        &["--index=false"],
        &["-i", "false"],
        &["-i=false"],
      ] {
        let args = [&[command, "-y"][..], off].concat();
        assert!(!index(&args).unwrap(), "{args:?}");
      }
      for on in [
        &["--index", "true"][..],
        &["-i", "true"],
        &["--index"],
        &["-i"],
      ] {
        let args = [&[command][..], on, &["-y"]].concat();
        assert!(index(&args).unwrap(), "{args:?}");
      }
      assert!(index(&[command, "--index", "maybe"]).is_err());
    }
  }
}
