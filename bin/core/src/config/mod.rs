use std::{
  ffi::OsString,
  path::{Path, PathBuf},
  sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
  },
};

use anyhow::Context;
use colored::Colorize;
use komodo_client::entities::config::{
  cli::CliConfig, core::CoreConfig,
};
use mogh_config::{
  ConfigLoader, EnvSource, Loaded, LoaderEnv, LoaderSettings,
  UnknownKey,
};
use mogh_pki::{PkiKind, RotatableKeyPair, SpkiPublicKey};
use serde::de::DeserializeOwned;

mod env;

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

/// The `periphery_public_keys` of the config: each a key (pem or base64
/// der) or `file:/path` (pki's own spec rule, `SpkiPublicKey::from_spec`:
/// the path trimmed, read and parse errors name the file). One which
/// can't be read is left out with a warning: no Periphery logs in
/// with it.
pub fn periphery_public_keys() -> Option<&'static [SpkiPublicKey]> {
  static PERIPHERY_PUBLIC_KEYS: OnceLock<Option<Vec<SpkiPublicKey>>> =
    OnceLock::new();
  PERIPHERY_PUBLIC_KEYS
    .get_or_init(|| {
      core_config()
        .periphery_public_keys
        .as_ref()
        .map(|public_keys| read_public_keys(public_keys))
    })
    .as_deref()
}

fn read_public_keys(specs: &[String]) -> Vec<SpkiPublicKey> {
  specs
    .iter()
    .filter_map(|spec| {
      SpkiPublicKey::from_spec(PkiKind::Mutual, spec)
        .inspect_err(|e| {
          warn!("Failed to read periphery public key | {e:#}")
        })
        .ok()
    })
    .collect()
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

/// Loads the config files (the files listed, and in the directories
/// listed the files the keywords match), with the environment's
/// variables over them. A file which exists but doesn't load
/// (doesn't parse, can't be read) is an error naming it, and a
/// variable which doesn't is an error naming it, never a value in
/// them (mogh_config): Core doesn't start without the settings they
/// hold, eg. a 'disable_user_registration' or 'trusted_proxies'.
///
/// A key of a config file no config field takes (a typo, a renamed
/// or removed field) is returned beside the config, for Core to log
/// once its logger is up ([log_unknown_config_keys]).
fn load_config_files(
  paths: &[&Path],
  keywords: &[&str],
  loader: &LoaderSettings,
  env: &EnvSource,
) -> mogh_config::Result<Loaded<CoreConfig>> {
  ConfigLoader {
    paths,
    match_wildcards: keywords,
    include_file_name: INCLUDE_FILE_NAME,
    merge_nested: loader.merge_nested_config,
    extend_array: loader.extend_config_arrays,
    debug_print: loader.config_debug,
  }
  .load_with_env_reporting(env)
}

/// The variables of the config loading itself, read from the
/// environment before the config files (they say which files), the
/// table every app of mogh_config reads ([LoaderEnv]):
///
/// - `KOMODO_CONFIG_PATHS` (or `KOMODO_CONFIG_PATH`): the config
///   files or directories, merged in order (later ones override
///   earlier ones). Default: `/config`, which in the image holds the
///   bundled default config (`/config/.default.config.toml`). Blank
///   loads no file: the defaults, with the environment.
/// - `KOMODO_CONFIG_KEYWORDS` (or `KOMODO_CONFIG_KEYWORD`): the files
///   of the config directories which are loaded, those whose whole
///   name matches one of these wildcard patterns. Default:
///   `*config.*`.
/// - `KOMODO_MERGE_NESTED_CONFIG`, `KOMODO_EXTEND_CONFIG_ARRAYS`:
///   merge nested config objects / extend arrays across the config
///   files. Default: `true`.
/// - `KOMODO_CONFIG_DEBUG`: print which files and variables the config
///   is loaded from.
fn loader_env() -> LoaderEnv {
  LoaderEnv::new("KOMODO_")
    .default_paths(["/config"])
    .allow_empty_paths()
}

pub fn core_config() -> &'static CoreConfig {
  static CORE_CONFIG: OnceLock<CoreConfig> = OnceLock::new();
  CORE_CONFIG.get_or_init(|| {
    let (config, unknown_keys) =
      load_core_config(std::env::vars_os().collect()).unwrap_or_else(
        |e| panic!("Failed to load the Core config | {e:#}"),
      );
    let _ = UNKNOWN_CONFIG_KEYS.set(unknown_keys);
    config
  })
}

/// The keys of the config files no config field takes, found when
/// [core_config] loaded. The config sets up the logger, so they are
/// logged after it ([log_unknown_config_keys]).
static UNKNOWN_CONFIG_KEYS: OnceLock<Vec<UnknownKey>> =
  OnceLock::new();

/// Warns about each key of the config files no config field takes
/// (a typo such as `disable_user_registraton`, a field renamed or
/// removed), naming the file and the key, never the value: the
/// setting it was meant for has its default. Called once logging is
/// set up.
pub fn log_unknown_config_keys() {
  for key in UNKNOWN_CONFIG_KEYS.get().into_iter().flatten() {
    warn!("{key}");
  }
}

/// The keys of Core's config files which neither Core nor `km`
/// takes, of `unknown_keys`, those [CoreConfig] doesn't (K-D-4). The
/// `km` in Core's image reads Core's config files too (its
/// KOMODO_CLI_CONFIG_PATHS is `/config`, with Core's `*config.*`
/// among its keywords), and the backup docs put its settings there
/// (`max_backups`, `backups_folder`, `database_target`): reported, they
/// read as ignored, while km honours them at the next backup. So a
/// top-level key [CliConfig] takes is left out ([cli_config_keys]).
/// A nested key stays reported: the tables both take (`database`)
/// are the same type in both, and a table only km takes is reported
/// whole, by its top-level key.
fn unknown_to_core_and_cli(
  unknown_keys: Vec<UnknownKey>,
) -> Vec<UnknownKey> {
  let cli_keys = cli_config_keys();
  unknown_keys
    .into_iter()
    .filter(|key| !cli_keys.contains(&key.path.as_str()))
    .collect()
}

/// The top-level keys [CliConfig] takes: its fields and their
/// aliases, as serde's derive lists them, so a field added to the
/// CLI config is known here without another edit.
fn cli_config_keys() -> &'static [&'static str] {
  static KEYS: OnceLock<&'static [&'static str]> = OnceLock::new();
  KEYS.get_or_init(struct_keys::<CliConfig>)
}

/// The keys the derived `Deserialize` of the struct `T` takes (its
/// fields and their aliases), which it hands its deserializer.
/// Empty for a type which doesn't deserialize as a struct (eg. one
/// with a flattened field).
fn struct_keys<T: DeserializeOwned>() -> &'static [&'static str] {
  let mut keys = None;
  let _ = T::deserialize(StructKeys(&mut keys));
  keys.unwrap_or_default()
}

/// A deserializer which only records the keys of the struct asked of
/// it, see [struct_keys]. Anything else is an error, as is the struct
/// once its keys are read (nothing is deserialized).
struct StructKeys<'a>(&'a mut Option<&'static [&'static str]>);

impl<'de> serde::Deserializer<'de> for StructKeys<'_> {
  type Error = serde::de::value::Error;

  fn deserialize_any<V: serde::de::Visitor<'de>>(
    self,
    _: V,
  ) -> Result<V::Value, Self::Error> {
    Err(serde::de::Error::custom("not a struct"))
  }

  fn deserialize_struct<V: serde::de::Visitor<'de>>(
    self,
    _: &'static str,
    fields: &'static [&'static str],
    _: V,
  ) -> Result<V::Value, Self::Error> {
    *self.0 = Some(fields);
    Err(serde::de::Error::custom("only the keys are read"))
  }

  serde::forward_to_deserialize_any! {
    bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str
    string bytes byte_buf option unit unit_struct newtype_struct seq
    tuple tuple_struct map enum identifier ignored_any
  }
}

/// Core's config: the config files at KOMODO_CONFIG_PATHS, with the
/// variables of `vars` (the process environment) over them, see
/// [env::core_env_source], and the keys of the config files no
/// config field takes ([UnknownKey]), of Core or of the `km` reading
/// the same files ([unknown_to_core_and_cli]).
fn load_core_config(
  vars: Vec<(OsString, OsString)>,
) -> anyhow::Result<(CoreConfig, Vec<UnknownKey>)> {
  env::refuse_short_raw_key_file(&vars)?;
  let loader = loader_env().read_vars(vars.clone())?;
  if loader.config_paths.is_empty() {
    println!(
      "{}: No config paths found, using the default config with the environment",
      "INFO".green(),
    );
  } else {
    println!(
      "{}: {}: {:?}",
      "INFO".green(),
      "Config File Keywords".dimmed(),
      loader.config_keywords,
    );
  }
  let paths = loader
    .config_paths
    .iter()
    .map(PathBuf::as_path)
    .collect::<Vec<_>>();
  let keywords = loader
    .config_keywords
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
    &loader,
    &env::core_env_source().with_vars(vars),
  )?;
  config.webhook_secret =
    webhook_secret(std::mem::take(&mut config.webhook_secret));
  // A PEM key ends in a newline; an empty one is no key.
  config.init_admin_signing_key = config
    .init_admin_signing_key
    .map(|key| key.trim().to_string())
    .filter(|key| !key.is_empty());
  // A list variable's entries are trimmed already, a config file's
  // are not.
  config.extra_hosts = config
    .extra_hosts
    .into_iter()
    .map(|host| host.trim().to_string())
    .filter(|host| !host.is_empty())
    .collect();
  Ok((config, unknown_to_core_and_cli(unknown_keys)))
}

#[cfg(test)]
mod tests {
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

  /// A config file which doesn't load keeps Core from starting,
  /// rather than Core starting without its settings. The error names
  /// the file, never a value in it.
  #[test]
  fn config_files_which_do_not_parse_fail_the_load() {
    let dir = TestDir::new("unloadable");
    let loader = loader_env()
      .read_vars(Vec::<(OsString, OsString)>::new())
      .unwrap();
    let env =
      env::core_env_source().with_vars(Vec::<(&str, &str)>::new());
    dir.write(".default.config.toml", "title = \"Komodo\"");
    dir.write("config.toml", "# nothing set yet\n");
    let paths = [dir.0.as_path()];
    load_config_files(&paths, &["*config.*"], &loader, &env).unwrap();
    for (file, contents) in [
      (
        "config.toml",
        "disable_user_registration = true\ntrusted_proxies = [\"hunter2\"",
      ),
      (
        "config.toml",
        "jwt_secret = \"hunter2\"\njwt_secret = \"x\"",
      ),
      ("config.yaml", "jwt_secret: [hunter2"),
      ("config.json", r#"{ "jwt_secret": "hunter2" "#),
    ] {
      let _ = std::fs::remove_file(dir.0.join("config.toml"));
      let path = dir.write(file, contents);
      let e =
        load_config_files(&paths, &["*config.*"], &loader, &env)
          .unwrap_err()
          .to_string();
      assert!(e.contains(&path.display().to_string()), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
      std::fs::remove_file(path).unwrap();
    }
  }

  /// Periphery public keys are read with pki's spec rule: a file
  /// spec with whitespace around its path is the file (it was taken
  /// as a path with the spaces), inline keys as they are, and a key
  /// which can't be read is left out.
  #[test]
  fn periphery_public_keys_are_read_like_pki_specs() {
    let dir = TestDir::new("periphery_keys");
    let file_key =
      mogh_pki::EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let path = dir.0.join("periphery.pub");
    file_key.public.write_pem_sync(&path).unwrap();
    let inline_key =
      mogh_pki::EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let keys = read_public_keys(&[
      format!(" file: {} ", path.display()),
      inline_key.public.to_string(),
      format!("file:{}", dir.0.join("missing.pub").display()),
      String::from("file:"),
    ]);
    assert_eq!(keys, [file_key.public, inline_key.public]);
  }

  /// The init admin's signing key is trimmed (a PEM ends in a
  /// newline), an empty one is none, and the extra hosts are trimmed
  /// with blank entries dropped, from a config file as from the
  /// environment.
  #[test]
  fn the_init_admin_signing_key_and_extra_hosts_are_trimmed() {
    let dir = TestDir::new("signing_key");
    let load = |file: &str, vars: &[(&str, &str)]| {
      dir.write("config.toml", file);
      let mut env = vec![(
        OsString::from("KOMODO_CONFIG_PATHS"),
        OsString::from(dir.0.as_os_str()),
      )];
      env.extend(
        vars.iter().map(|(name, value)| (name.into(), value.into())),
      );
      load_core_config(env).unwrap_or_else(|e| panic!("{e:#}")).0
    };
    let config = load("", &[]);
    assert_eq!(config.init_admin_signing_key, None);
    assert!(config.extra_hosts.is_empty());
    let config = load(
      "init_admin_signing_key = \"  \"\nextra_hosts = [\" \", \"\"]\n",
      &[],
    );
    assert_eq!(config.init_admin_signing_key, None);
    assert!(config.extra_hosts.is_empty());
    let pem = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAx\n-----END PUBLIC KEY-----";
    // The PEM's line breaks as a TOML basic string escapes them.
    let pem_toml = pem.replace('\n', "\\n");
    let config = load(
      &format!(
        "init_admin_signing_key = \"{pem_toml}\\n\"\nextra_hosts = [\" http://komodo-core:9120 \", \"\", \"https://10.0.0.5:9120\"]\n"
      ),
      &[],
    );
    assert_eq!(config.init_admin_signing_key.as_deref(), Some(pem));
    assert_eq!(
      config.extra_hosts,
      ["http://komodo-core:9120", "https://10.0.0.5:9120"]
    );
    // The variables too, a file holding the key included.
    let key_file = dir
      .write("init-admin.pub", &format!("{pem}\n"))
      .display()
      .to_string();
    let config = load(
      "",
      &[
        ("KOMODO_INIT_ADMIN_SIGNING_KEY_FILE", &key_file),
        ("KOMODO_EXTRA_HOSTS", " http://a:9120 , ,http://b:9120"),
      ],
    );
    assert_eq!(config.init_admin_signing_key.as_deref(), Some(pem));
    assert_eq!(
      config.extra_hosts,
      ["http://a:9120", "http://b:9120"]
    );
    let config = load("", &[("KOMODO_INIT_ADMIN_SIGNING_KEY", " ")]);
    assert_eq!(config.init_admin_signing_key, None);
  }

  /// The config template the image ships (config/core.config.toml,
  /// `/config/.default.config.toml` in the image) holds no key Core
  /// doesn't take, loaded as Core loads it (D-L9); a typo in a config
  /// file is reported, naming the file and the key, never the value
  /// (it was dropped silently, then printed by mogh_config before
  /// the logger ran).
  #[test]
  fn config_file_keys_core_does_not_take_are_reported() {
    let dir = TestDir::new("unknown_keys");
    let template =
      include_str!("../../../../config/core.config.toml");
    dir.write(".default.config.toml", template);
    let load = || {
      load_core_config(vec![(
        OsString::from("KOMODO_CONFIG_PATHS"),
        OsString::from(dir.0.as_os_str()),
      )])
      .unwrap_or_else(|e| panic!("{e:#}"))
    };
    let (_, unknown_keys) = load();
    assert!(unknown_keys.is_empty(), "{unknown_keys:#?}");

    let file = dir.write(
      "config.toml",
      "disable_user_registraton = true
       oidc_enabeld = true
       [database]
       pasword = \"hunter2\"
",
    );
    let (config, unknown_keys) = load();
    assert!(!config.disable_user_registration);
    let mut unknown = unknown_keys
      .iter()
      .map(|key| (key.file.as_path(), key.path.as_str()))
      .collect::<Vec<_>>();
    unknown.sort();
    assert_eq!(
      unknown,
      [
        (file.as_path(), "database.pasword"),
        (file.as_path(), "disable_user_registraton"),
        (file.as_path(), "oidc.enabeld"),
      ]
    );
    for key in &unknown_keys {
      let line = key.to_string();
      assert!(line.contains("is no config field"), "{line}");
      assert!(!line.contains("hunter2"), "{line}");
    }
  }

  /// The settings of the `km` in Core's image, which reads Core's
  /// config files and which backup.md puts there (`max_backups`,
  /// `backups_folder`, `database_target`, under an alias too), are
  /// not reported as ignored (K-D-4): km takes them. A key neither
  /// takes still is, top-level or nested in a table both take.
  #[test]
  fn km_settings_in_core_config_files_are_not_reported() {
    let keys = cli_config_keys();
    for key in [
      "max_backups",
      "backups_folder",
      "database_target",
      "database_copy",
      "cli_logging",
      "profile",
    ] {
      assert!(keys.contains(&key), "{key}: {keys:?}");
    }
    assert!(!keys.contains(&"disable_user_registraton"));

    let dir = TestDir::new("cli_keys");
    let file = dir.write(
      "core.config.toml",
      "title = \"Komodo\"
       max_backups = 30
       backups_folder = \"/mnt/backups\"
       max_backup = 3
       [database_target]
       address = \"mongo-copy:27017\"
       [database]
       adress = \"mongo:27017\"
",
    );
    let (_, unknown_keys) = load_core_config(vec![(
      OsString::from("KOMODO_CONFIG_PATHS"),
      OsString::from(dir.0.as_os_str()),
    )])
    .unwrap_or_else(|e| panic!("{e:#}"));
    let mut unknown = unknown_keys
      .iter()
      .map(|key| (key.file.as_path(), key.path.as_str()))
      .collect::<Vec<_>>();
    unknown.sort();
    assert_eq!(
      unknown,
      [
        (file.as_path(), "database.adress"),
        (file.as_path(), "max_backup"),
      ]
    );
  }

  /// Core's security headers default to mogh_server's (D-L11):
  /// `X-XSS-Protection: 0` (it was `1; mode=block`, which Core
  /// set itself over the lib's default), and the config template
  /// states that default.
  #[test]
  fn security_header_defaults_are_mogh_servers() {
    use mogh_server::ServerConfig;
    struct LibDefaults;
    impl ServerConfig for LibDefaults {
      fn port(&self) -> u16 {
        0
      }
    }
    let config = CoreConfig::default();
    let core = &config;
    assert_eq!(core.x_xss_protection(), "0");
    for (core, lib) in [
      (core.x_xss_protection(), LibDefaults.x_xss_protection()),
      (
        core.x_content_type_options(),
        LibDefaults.x_content_type_options(),
      ),
      (core.x_frame_options(), LibDefaults.x_frame_options()),
      (core.referrer_policy(), LibDefaults.referrer_policy()),
      (
        core.content_security_policy(),
        LibDefaults.content_security_policy(),
      ),
    ] {
      assert_eq!(core, lib);
    }
    let dir = TestDir::new("security_headers");
    dir.write(
      ".default.config.toml",
      include_str!("../../../../config/core.config.toml"),
    );
    let (template, _) = load_core_config(vec![(
      OsString::from("KOMODO_CONFIG_PATHS"),
      OsString::from(dir.0.as_os_str()),
    )])
    .unwrap();
    assert_eq!(template.x_xss_protection, "0");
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
