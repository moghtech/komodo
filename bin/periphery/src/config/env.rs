//! Periphery's environment, read as a config source by mogh_config's
//! [EnvSource]: each variable of [periphery_env_source] overrides one
//! config field, whatever the config files hold (the command line
//! arguments override both). See [EnvSource] for the rules every
//! variable follows: names in any case, `<NAME>_FILE` holding the
//! value in a file (eg. a docker secret), blank meaning unset, the
//! older names still read (with a warning when the current name is
//! set too), errors naming the variable and never its value.

use std::ffi::OsString;

use anyhow::anyhow;
use mogh_config::{EnvSource, FILE_SUFFIX};
use zeroize::Zeroizing;

/// The config fields with a variable: `PERIPHERY_` and the path,
/// uppercased (`logging.level` is `PERIPHERY_LOGGING_LEVEL`). Listed
/// rather than derived from the config type, which doesn't
/// serialize. `secrets`, `git_providers` and `image_registries` are
/// only read from config files.
const FIELDS: [&str; 37] = [
  "private_key",
  "onboarding_key",
  "core_public_keys",
  "core_addresses",
  "core_tls_insecure_skip_verify",
  "connect_as",
  "server_enabled",
  "port",
  "bind_ip",
  "root_directory",
  "repo_dir",
  "stack_dir",
  "build_dir",
  "default_terminal_command",
  "disable_terminals",
  "disable_container_terminals",
  "stats_polling_rate",
  "container_stats_polling_rate",
  "legacy_compose_cli",
  "health_file",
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
  "allowed_ips",
  "include_disk_mounts",
  "exclude_disk_mounts",
  "ssl_enabled",
  "http_header_read_timeout_seconds",
  "ssl_key_file",
  "ssl_cert_file",
];

/// The older names of variables, still read: `(older, current)`.
/// With both set, the current one is used and the older one ignored
/// with a warning.
pub(super) const ALIASES: [(&str, &str); 3] = [
  ("PERIPHERY_CORE_PUBLIC_KEY", "PERIPHERY_CORE_PUBLIC_KEYS"),
  ("PERIPHERY_CORE_ADDRESS", "PERIPHERY_CORE_ADDRESSES"),
  (
    "PERIPHERY_DISABLE_CONTAINER_EXEC",
    "PERIPHERY_DISABLE_CONTAINER_TERMINALS",
  ),
];

/// The config fields the config type also takes under another key
/// (`#[serde(alias)]`), which a config file may use: `(field, key)`.
const KEY_ALIASES: [(&str, &str); 3] = [
  ("core_public_keys", "core_public_key"),
  ("core_addresses", "core_address"),
  ("disable_container_terminals", "disable_container_exec"),
];

/// Periphery's environment variables, see the module docs.
pub(super) fn periphery_env_source() -> EnvSource {
  let env = ALIASES.into_iter().fold(
    EnvSource::new("PERIPHERY_").fields(FIELDS),
    |env, (older, current)| env.alias(older, current),
  );
  KEY_ALIASES
    .into_iter()
    .fold(env, |env, (path, key)| env.key_alias(path, key))
    // `PERIPHERY_HEALTH_FILE=` disables the health file, also one a
    // config file sets (the image sets the variable).
    .allow_empty(["PERIPHERY_HEALTH_FILE"])
    // The key file Periphery reads itself, creates when there is none
    // and rotates the key in: the field gets `file:<path>`, mogh_pki's
    // key spec (as CICADA_PRIVATE_KEY_FILE).
    .file_spec(["PERIPHERY_PRIVATE_KEY"])
}

/// What to do about a `core_public_keys` which holds no key, appended
/// to the refusals.
pub(super) const NO_CORE_KEY_FIX: &str = "Remove it to pin the first Core which connects at the default 'keys/core.pub' (in the root directory), or set it to Core's public key (on the Komodo Settings page).";

/// Refuses PERIPHERY_CORE_PUBLIC_KEYS (or its older name) set to no
/// key: blank, nothing but commas, or a `_FILE` naming no file or a
/// file holding nothing. The environment source takes a blank value
/// for unset (the default pin), but this one may well be a compose
/// file's `${CORE_PUBLIC_KEY}` with the variable undefined, which
/// compose substitutes with only a warning: it meant a key or the
/// default pin, and Periphery can't tell which. A `_FILE` which can't
/// be read is left to the environment source, which names it.
pub(super) fn refuse_blank_core_public_keys(
  vars: &[(OsString, OsString)],
) -> anyhow::Result<()> {
  let is_blank = |value: &str| {
    value.chars().all(|c| c.is_whitespace() || c == ',')
  };
  for (name, value) in vars {
    let Some(name) = name.to_str() else {
      continue;
    };
    let upper = name.to_ascii_uppercase();
    let (variable, file) = match upper.strip_suffix(FILE_SUFFIX) {
      Some(variable) => (variable, true),
      None => (upper.as_str(), false),
    };
    if !matches!(
      variable,
      "PERIPHERY_CORE_PUBLIC_KEYS" | "PERIPHERY_CORE_PUBLIC_KEY"
    ) {
      continue;
    }
    let value = value.to_string_lossy();
    let holds_no_key = if file && !is_blank(&value) {
      std::fs::read_to_string(&*value)
        .is_ok_and(|contents| is_blank(&contents))
    } else {
      is_blank(&value)
    };
    if holds_no_key {
      return Err(anyhow!(
        "{name} is set, but holds no key. {NO_CORE_KEY_FIX}"
      ));
    }
  }
  Ok(())
}

/// Refuses (stops Periphery at startup) `PERIPHERY_PRIVATE_KEY_FILE`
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
    if !name.eq_ignore_ascii_case("PERIPHERY_PRIVATE_KEY_FILE") {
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
        variable held the key, trimmed and zero padded. Generate a key (`periphery key gen`) and write it to the file."
      ));
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use std::{ffi::OsString, path::Path};

  use clap::Parser as _;
  use komodo_client::entities::{
    Timelength,
    config::periphery::{CliArgs, PeripheryConfig},
    logger::{LogLevel, StdioLogMode},
  };

  use super::{
    super::{load_periphery_config, loader_env},
    ALIASES, periphery_env_source,
  };

  /// A temporary directory, removed on drop.
  struct TestDir(std::path::PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let path = std::env::temp_dir().join(format!(
        "komodo_periphery_env_test_{}_{name}",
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

  fn vars(vars: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    vars
      .iter()
      .map(|(name, value)| {
        (OsString::from(name), OsString::from(value))
      })
      .collect()
  }

  /// Loads the config as Periphery does without arguments, with
  /// `vars` as its whole environment.
  fn load(vars_: &[(&str, &str)]) -> anyhow::Result<PeripheryConfig> {
    load_periphery_config(
      &CliArgs::parse_from(["periphery"]),
      vars(vars_),
    )
    .map(|(config, _)| config)
  }

  /// A variable, a value of it, and whether the config holds it.
  struct Row {
    var: &'static str,
    value: &'static str,
    check: fn(&PeripheryConfig) -> bool,
  }

  macro_rules! rows {
    ($($var:literal = $value:literal => $check:expr;)*) => {
      &[$(Row { var: $var, value: $value, check: $check },)*]
    };
  }

  /// Every variable Periphery reads, by the name it had before the
  /// environment became a mogh_config source (the fields of the
  /// `Env` struct it was read into, and the config template's `Env:`
  /// lines): each keeps working under that name.
  const ROWS: &[Row] = rows! {
    "PERIPHERY_PRIVATE_KEY" = "file:/env/periphery.key" => |c| c.private_key.as_deref() == Some("file:/env/periphery.key");
    "PERIPHERY_ONBOARDING_KEY" = "env-onboarding-key" => |c| c.onboarding_key.as_deref() == Some("env-onboarding-key");
    "PERIPHERY_CORE_PUBLIC_KEYS" = "file:/a.pub, file:/b.pub" => |c| c.core_public_keys.as_ref().is_some_and(|keys| keys == &["file:/a.pub", "file:/b.pub"]);
    "PERIPHERY_CORE_ADDRESSES" = " wss://komodo.env.example" => |c| c.core_addresses == ["wss://komodo.env.example"];
    "PERIPHERY_CORE_TLS_INSECURE_SKIP_VERIFY" = "true" => |c| c.core_tls_insecure_skip_verify;
    "PERIPHERY_CONNECT_AS" = "env-server" => |c| c.connect_as == "env-server";
    "PERIPHERY_SERVER_ENABLED" = "true" => |c| c.server_enabled == Some(true);
    "PERIPHERY_PORT" = "8121" => |c| c.port == 8121;
    "PERIPHERY_BIND_IP" = "127.0.0.2" => |c| c.bind_ip == "127.0.0.2";
    "PERIPHERY_ROOT_DIRECTORY" = "/env/komodo" => |c| c.root_directory == Path::new("/env/komodo");
    "PERIPHERY_REPO_DIR" = "/env/repos" => |c| c.repo_dir.as_deref() == Some(Path::new("/env/repos"));
    "PERIPHERY_STACK_DIR" = "/env/stacks" => |c| c.stack_dir.as_deref() == Some(Path::new("/env/stacks"));
    "PERIPHERY_BUILD_DIR" = "/env/builds" => |c| c.build_dir.as_deref() == Some(Path::new("/env/builds"));
    "PERIPHERY_DEFAULT_TERMINAL_COMMAND" = "sh" => |c| c.default_terminal_command == "sh";
    "PERIPHERY_DISABLE_TERMINALS" = "true" => |c| c.disable_terminals;
    "PERIPHERY_DISABLE_CONTAINER_TERMINALS" = "true" => |c| c.disable_container_terminals;
    "PERIPHERY_STATS_POLLING_RATE" = "10-sec" => |c| c.stats_polling_rate == Timelength::TenSeconds;
    "PERIPHERY_CONTAINER_STATS_POLLING_RATE" = "1-min" => |c| c.container_stats_polling_rate == Timelength::OneMinute;
    "PERIPHERY_LEGACY_COMPOSE_CLI" = "true" => |c| c.legacy_compose_cli;
    "PERIPHERY_HEALTH_FILE" = "/tmp/env-healthy" => |c| c.health_file.as_deref() == Some(Path::new("/tmp/env-healthy"));
    "PERIPHERY_LOGGING_LEVEL" = "debug" => |c| c.logging.level == LogLevel::Debug;
    "PERIPHERY_LOGGING_STDIO" = "json" => |c| c.logging.stdio == StdioLogMode::Json;
    "PERIPHERY_LOGGING_PRETTY" = "true" => |c| c.logging.pretty;
    "PERIPHERY_LOGGING_LOCATION" = "true" => |c| c.logging.location;
    "PERIPHERY_LOGGING_ANSI" = "false" => |c| !c.logging.ansi;
    "PERIPHERY_LOGGING_TIMESTAMPS" = "false" => |c| !c.logging.timestamps;
    "PERIPHERY_LOGGING_OTLP_ENDPOINT" = "http://otel:4318" => |c| c.logging.otlp_endpoint == "http://otel:4318";
    "PERIPHERY_LOGGING_OPENTELEMETRY_SERVICE_NAME" = "env-service" => |c| c.logging.opentelemetry_service_name == "env-service";
    "PERIPHERY_LOGGING_OPENTELEMETRY_SCOPE_NAME" = "env-scope" => |c| c.logging.opentelemetry_scope_name == "env-scope";
    "PERIPHERY_PRETTY_STARTUP_CONFIG" = "true" => |c| c.pretty_startup_config;
    "PERIPHERY_ALLOWED_IPS" = "10.0.0.1, 10.0.0.0/24" => |c| c.allowed_ips.networks().len() == 2;
    "PERIPHERY_INCLUDE_DISK_MOUNTS" = "/etc/hostname, /mnt/data" => |c| c.include_disk_mounts == [Path::new("/etc/hostname"), Path::new("/mnt/data")];
    "PERIPHERY_EXCLUDE_DISK_MOUNTS" = "/snap" => |c| c.exclude_disk_mounts == [Path::new("/snap")];
    "PERIPHERY_SSL_ENABLED" = "false" => |c| !c.ssl_enabled;
    "PERIPHERY_HTTP_HEADER_READ_TIMEOUT_SECONDS" = "90" => |c| c.http_header_read_timeout_seconds == 90;
    "PERIPHERY_SSL_KEY_FILE" = "/env/ssl/key.pem" => |c| c.ssl_key_file.as_deref() == Some("/env/ssl/key.pem");
    "PERIPHERY_SSL_CERT_FILE" = "/env/ssl/cert.pem" => |c| c.ssl_cert_file.as_deref() == Some("/env/ssl/cert.pem");
  };

  /// The older names, still read.
  const OLD_NAME_ROWS: &[Row] = rows! {
    "PERIPHERY_CORE_PUBLIC_KEY" = "file:/a.pub" => |c| c.core_public_keys.as_ref().is_some_and(|keys| keys == &["file:/a.pub"]);
    "PERIPHERY_CORE_ADDRESS" = "wss://komodo.env.example" => |c| c.core_addresses == ["wss://komodo.env.example"];
    "PERIPHERY_DISABLE_CONTAINER_EXEC" = "true" => |c| c.disable_container_terminals;
  };

  fn check_rows(rows: &[Row], dir: &TestDir) {
    for (index, Row { var, value, check }) in rows.iter().enumerate()
    {
      let config = load(&[(var, value)])
        .unwrap_or_else(|e| panic!("{var} | {e:#}"));
      assert!(check(&config), "{var}={value}");
      // Every variable can be given as a file (a docker secret), but
      // the key file, whose `_FILE` names it.
      if *var == "PERIPHERY_PRIVATE_KEY" {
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

  /// D-X2: PERIPHERY_PRIVATE_KEY_FILE names Periphery's key file (a
  /// `file:` spec Periphery creates when missing and rotates), as
  /// CICADA_PRIVATE_KEY_FILE does, rather than holding the key. It
  /// wins over the PERIPHERY_PRIVATE_KEY the image sets. A mounted
  /// secret holding a PKCS#8 key loads as the same key, and so does
  /// one of 32 raw bytes with or without the line break `echo`
  /// writes (mogh_pki 4.1); a raw value shorter than 32 bytes, which
  /// the old variable trimmed and zero padded into a key, stops
  /// Periphery naming the variable and the file, never the value.
  #[test]
  fn the_private_key_file_is_the_key_file() {
    use mogh_pki::{EncodedKeyPair, PkiKind, RotatableKeyPair};
    let config = load(&[
      ("PERIPHERY_PRIVATE_KEY", "file:/config/keys/periphery.key"),
      ("PERIPHERY_PRIVATE_KEY_FILE", "/run/secrets/periphery_key"),
    ])
    .unwrap();
    assert_eq!(
      config.private_key.as_deref(),
      Some("file:/run/secrets/periphery_key")
    );

    let dir = TestDir::new("private_key_file");
    let pair = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let path = dir.write(
      "periphery_key",
      &format!("{}\n", pair.private.as_pem()),
    );
    let config =
      load(&[("PERIPHERY_PRIVATE_KEY_FILE", &path)]).unwrap();
    let spec = config.private_key.unwrap();
    assert_eq!(spec, format!("file:{path}"));
    let keys =
      RotatableKeyPair::from_private_key_spec(PkiKind::Mutual, &spec)
        .unwrap();
    assert_eq!(keys.load().public, pair.public);
    // A key file: rotatable (a key given inline isn't).
    assert!(keys.rotatable());

    let raw = "0123456789abcdefghijklmnopqrstuv";
    let raw_public =
      RotatableKeyPair::from_private_key_spec(PkiKind::Mutual, raw)
        .unwrap()
        .load()
        .public
        .clone();
    for (contents, name) in [
      (raw.to_string(), "raw"),
      (format!("{raw}\n"), "raw-newline"),
    ] {
      let path = dir.write(name, &contents);
      let spec = load(&[("PERIPHERY_PRIVATE_KEY_FILE", &path)])
        .unwrap()
        .private_key
        .unwrap();
      let keys = RotatableKeyPair::from_private_key_spec(
        PkiKind::Mutual,
        &spec,
      )
      .unwrap();
      assert_eq!(keys.load().public, raw_public, "{name}");
    }
    for (contents, name) in
      [("hunter2\n", "short-newline"), ("hunter2", "short")]
    {
      let path = dir.write(name, contents);
      let e =
        load(&[("PERIPHERY_PRIVATE_KEY_FILE", &path)]).unwrap_err();
      let e = format!("{e:#}");
      assert!(e.contains("PERIPHERY_PRIVATE_KEY_FILE"), "{e}");
      assert!(e.contains(&path), "{e}");
      assert!(e.contains("shorter than 32 bytes"), "{e}");
      assert!(e.contains("periphery key gen"), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
    }
  }

  #[test]
  fn the_old_variable_names_still_set_their_field() {
    check_rows(OLD_NAME_ROWS, &TestDir::new("old_names"));
    // With both names set, the current one wins (and the old one is
    // ignored with a warning).
    let config = load(&[
      ("PERIPHERY_DISABLE_CONTAINER_TERMINALS", "true"),
      ("PERIPHERY_DISABLE_CONTAINER_EXEC", "false"),
    ])
    .unwrap();
    assert!(config.disable_container_terminals);
  }

  /// A blank variable leaves the config file's value: a blank
  /// `PERIPHERY_ALLOWED_IPS` (eg. a compose file's `${IPS:-}`) used to
  /// empty the list, which allows every ip.
  #[test]
  fn blank_variables_leave_the_config_file_value() {
    let dir = TestDir::new("blank");
    let file = dir.write(
      "periphery.config.toml",
      "allowed_ips = [\"10.0.0.1\"]\ninclude_disk_mounts = [\"/mnt/file\"]\ncore_addresses = [\"wss://komodo.file.example\"]\nport = 8125\n",
    );
    let config = load(&[
      ("PERIPHERY_CONFIG_PATHS", &file),
      ("PERIPHERY_ALLOWED_IPS", ""),
      ("PERIPHERY_INCLUDE_DISK_MOUNTS", " , "),
      ("PERIPHERY_CORE_ADDRESSES", ","),
      ("PERIPHERY_PORT", " "),
    ])
    .unwrap();
    assert_eq!(config.allowed_ips.networks().len(), 1);
    assert_eq!(config.include_disk_mounts, [Path::new("/mnt/file")]);
    assert_eq!(config.core_addresses, ["wss://komodo.file.example"]);
    assert_eq!(config.port, 8125);
  }

  /// `PERIPHERY_HEALTH_FILE=` disables the health file, also one the
  /// config file sets.
  #[test]
  fn a_blank_health_file_variable_disables_it() {
    let dir = TestDir::new("health");
    let file = dir.write(
      "periphery.config.toml",
      "health_file = \"/tmp/file-healthy\"\n",
    );
    let config = load(&[
      ("PERIPHERY_CONFIG_PATHS", &file),
      ("PERIPHERY_HEALTH_FILE", ""),
    ])
    .unwrap();
    assert_eq!(config.health_file, None);
    let config = load(&[("PERIPHERY_CONFIG_PATHS", &file)]).unwrap();
    assert_eq!(
      config.health_file.as_deref(),
      Some(Path::new("/tmp/file-healthy"))
    );
  }

  /// A value the field can't take stops Periphery with an error naming
  /// the variable, never the value. An `allowed_ips` entry which is
  /// no ip is named (it is no secret, and the list must not lose it).
  #[test]
  fn errors_name_the_variable_never_the_value() {
    for var in [
      "PERIPHERY_PORT",
      "PERIPHERY_SSL_ENABLED",
      "PERIPHERY_STATS_POLLING_RATE",
    ] {
      let e = format!("{:#}", load(&[(var, "hunter2")]).unwrap_err());
      assert!(e.contains(var), "{var} | {e}");
      assert!(!e.contains("hunter2"), "{var} | {e}");
    }
    let e = format!(
      "{:#}",
      load(&[("PERIPHERY_ALLOWED_IPS", "10.0.0.1, localhost")])
        .unwrap_err()
    );
    assert!(e.contains("PERIPHERY_ALLOWED_IPS"), "{e}");
    assert!(e.contains("'localhost'"), "{e}");
  }

  /// `--log-level` wins over PERIPHERY_LOGGING_LEVEL, which wins over
  /// the config file's `logging.level`. `--log-level debug` is debug:
  /// the copied conversion from `tracing::Level` matched its
  /// uppercase name against lowercase ones, so every `--log-level`
  /// was info.
  #[test]
  fn the_log_level_argument_sets_the_level() {
    let dir = TestDir::new("log_level");
    let file = dir.write(
      "periphery.config.toml",
      "[logging]\nlevel = \"error\"\n",
    );
    let env = [
      ("PERIPHERY_CONFIG_PATHS", file.as_str()),
      ("PERIPHERY_LOGGING_LEVEL", "warn"),
    ];
    for (arg, level) in [
      ("trace", LogLevel::Trace),
      ("debug", LogLevel::Debug),
      ("info", LogLevel::Info),
      ("warn", LogLevel::Warn),
      ("error", LogLevel::Error),
    ] {
      let args =
        CliArgs::parse_from(["periphery", "--log-level", arg]);
      let (config, _) =
        load_periphery_config(&args, vars(&env)).unwrap();
      assert_eq!(config.logging.level, level, "{arg}");
    }
    let config = load(&env).unwrap();
    assert_eq!(config.logging.level, LogLevel::Warn);
    let config = load(&env[..1]).unwrap();
    assert_eq!(config.logging.level, LogLevel::Error);
  }

  /// `--config-path` and `--config-keyword` win over their variables.
  #[test]
  fn the_config_path_arguments_win_over_the_variables() {
    let dir = TestDir::new("arguments");
    dir.write("periphery.config.toml", "port = 8122\n");
    dir.write("other.toml", "port = 8123\n");
    let path = dir.0.display().to_string();
    let env = [
      ("PERIPHERY_CONFIG_PATH", path.as_str()),
      ("PERIPHERY_CONFIG_KEYWORD", "other.*"),
    ];
    assert_eq!(load(&env).unwrap().port, 8123);
    let args = CliArgs::parse_from([
      "periphery",
      "--config-keyword",
      "periphery.*",
    ]);
    let (config, _) =
      load_periphery_config(&args, vars(&env)).unwrap();
    assert_eq!(config.port, 8122);
    // Without paths: the defaults, with the environment.
    let config = load(&[("PERIPHERY_PORT", "8124")]).unwrap();
    assert_eq!(config.port, 8124);
    assert_eq!(config.bind_ip, "[::]");
  }

  /// A blank PERIPHERY_CORE_PUBLIC_KEYS, or `core_public_keys` set but
  /// empty in the config file, would leave no Core key to check
  /// against: both stop Periphery, while unset gives the default pin.
  #[test]
  fn core_public_keys_set_but_empty_are_refused() {
    let dir = TestDir::new("core_keys");
    let empty = dir.write("empty.pub", " \n");
    for (var, value) in [
      ("PERIPHERY_CORE_PUBLIC_KEYS", ""),
      ("PERIPHERY_CORE_PUBLIC_KEYS", " "),
      ("PERIPHERY_CORE_PUBLIC_KEYS", " , "),
      ("periphery_core_public_keys", ""),
      ("PERIPHERY_CORE_PUBLIC_KEY", ""),
      ("PERIPHERY_CORE_PUBLIC_KEYS_FILE", ""),
      ("PERIPHERY_CORE_PUBLIC_KEYS_FILE", empty.as_str()),
    ] {
      let e = format!("{:#}", load(&[(var, value)]).unwrap_err());
      assert!(e.contains(var), "{var}={value:?} | {e}");
      // Also over a key the config file sets.
      let file = dir.write(
        "periphery.config.toml",
        "core_public_keys = [\"file:/config/keys/core.pub\"]\n",
      );
      assert!(
        load(&[("PERIPHERY_CONFIG_PATHS", &file), (var, value)])
          .is_err(),
        "{var}={value:?}"
      );
    }
    for empty in ["\"\"", "[]", "[\"\"]"] {
      let file = dir.write(
        "periphery.config.toml",
        &format!("core_public_keys = {empty}\n"),
      );
      let e = format!(
        "{:#}",
        load(&[("PERIPHERY_CONFIG_PATHS", &file)]).unwrap_err()
      );
      assert!(e.contains("'core_public_keys'"), "{empty} | {e}");
    }
    // Unset: the default pin.
    let config = load(&[]).unwrap();
    assert_eq!(config.core_public_keys, None);
    assert_eq!(
      config.core_public_keys_spec(),
      Some(vec![String::from("file:/etc/komodo/keys/core.pub")])
    );
    // A key: the environment's over the file's.
    let file =
      dir.write("periphery.config.toml", "core_public_keys = \"\"\n");
    let config = load(&[
      ("PERIPHERY_CONFIG_PATHS", &file),
      ("PERIPHERY_CORE_PUBLIC_KEYS", "MCowBQYDK2VuAyEA"),
    ])
    .unwrap();
    assert_eq!(
      config.core_public_keys.as_deref(),
      Some(&[String::from("MCowBQYDK2VuAyEA")][..])
    );
  }

  /// The table is the variables of [ROWS]: each old name kept, and
  /// each variable tested.
  #[test]
  fn the_environment_keeps_its_variable_names() {
    let mut names = periphery_env_source().names().unwrap();
    names.sort();
    let mut rows = ROWS.iter().map(|row| row.var).collect::<Vec<_>>();
    rows.sort();
    assert_eq!(names, rows);
  }

  /// The words of `text` which are variable names: uppercase letters,
  /// digits and `_`, starting with `prefix`.
  fn variables_in<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text
      .split(|c: char| {
        !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
      })
      .filter(|word| word.starts_with(prefix))
      .collect()
  }

  /// Every variable the config template (its `Env:` lines) and the
  /// compose env file name is one Periphery reads: a variable of the
  /// table or the loader, an older name, or a `_FILE` of either.
  #[test]
  fn the_documented_variables_are_read() {
    let template =
      include_str!("../../../../config/periphery.config.toml");
    let compose = include_str!("../../../../compose/periphery.env");
    let mut names = periphery_env_source().names().unwrap();
    names.extend(loader_env().names().unwrap());
    names.extend(ALIASES.iter().map(|(older, _)| older.to_string()));
    names.extend(loader_env().alias_names());
    let is_read = |var: &str| {
      names.iter().any(|name| {
        name == var
          || var.strip_suffix("_FILE") == Some(name.as_str())
      })
    };
    let documented = template
      .lines()
      .filter(|line| line.contains("Env:"))
      .flat_map(|line| variables_in(line, "PERIPHERY_"))
      .chain(variables_in(compose, "PERIPHERY_"))
      .collect::<Vec<_>>();
    assert!(documented.len() > 35, "{documented:?}");
    for var in documented {
      assert!(is_read(var), "{var} is documented, but not read");
    }
  }
}
