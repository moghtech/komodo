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
use komodo_client::entities::config::core::CoreConfig;
use mogh_config::{ConfigLoader, EnvSource};
use mogh_pki::{PkiKind, RotatableKeyPair, SpkiPublicKey};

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
fn load_config_files(
  paths: &[&Path],
  keywords: &[&str],
  loader: &env::LoaderEnv,
  env: &EnvSource,
) -> mogh_config::Result<CoreConfig> {
  ConfigLoader {
    paths,
    match_wildcards: keywords,
    include_file_name: INCLUDE_FILE_NAME,
    merge_nested: loader.merge_nested_config,
    extend_array: loader.extend_config_arrays,
    debug_print: loader.config_debug,
  }
  .load_with_env(env)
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

pub fn core_config() -> &'static CoreConfig {
  static CORE_CONFIG: OnceLock<CoreConfig> = OnceLock::new();
  CORE_CONFIG.get_or_init(|| {
    load_core_config(std::env::vars_os().collect()).unwrap_or_else(
      |e| panic!("Failed to load the Core config | {e:#}"),
    )
  })
}

/// Core's config: the config files at KOMODO_CONFIG_PATHS, with the
/// variables of `vars` (the process environment) over them, see
/// [env::core_env_source].
fn load_core_config(
  vars: Vec<(OsString, OsString)>,
) -> anyhow::Result<CoreConfig> {
  let loader = loader_env(vars.clone())?;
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
  let mut config = load_config_files(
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
  Ok(config)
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
    let loader = loader_env(Vec::new()).unwrap();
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
      load_core_config(env).unwrap_or_else(|e| panic!("{e:#}"))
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
