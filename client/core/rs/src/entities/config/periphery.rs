//! # Configuring the Komodo Periphery Agent
//!
//! The periphery configuration is passed in three ways:
//! 1. Command line args ([CliArgs])
//! 2. Environment Variables: `PERIPHERY_` and the field's path in
//!    uppercase (`PERIPHERY_LOGGING_LEVEL` for `logging.level`), each
//!    also as `<NAME>_FILE` holding the value in a file. The
//!    [example file](https://github.com/moghtech/komodo/blob/main/config/periphery.config.toml)
//!    names the variable of each field. A blank variable counts as
//!    unset.
//! 3. Configuration File ([PeripheryConfig])
//!
//! The final configuration is built by combining parameters
//! passed through the different methods. The priority of the args is
//! strictly hierarchical, meaning params passed with [CliArgs] have top priority,
//! followed by those passed in the environment, followed by those passed in
//! the configuration file.
//!

use clap::Parser;
use mogh_request_ip::cidr::{CidrSet, parse_cidr};
use serde::Deserialize;
use std::{collections::HashMap, path::PathBuf, sync::OnceLock};

use crate::{
  deserializers::{
    option_string_list_deserializer, string_list_deserializer,
  },
  entities::{
    Timelength,
    logger::{self, LogConfig},
  },
};

use super::{
  GitProvider, ImageRegistry, ProviderAccount, empty_or_redacted,
};

/// # Periphery Command Line Arguments.
///
/// This structure represents the periphery command line arguments used to
/// configure the periphery agent. A help manual for the periphery binary
/// can be printed using `/path/to/periphery --help`.
///
/// Example command:
/// ```sh
/// periphery \
///   --config-path /path/to/periphery.config.base.toml \
///   --config-path /other_path/to/overide-periphery-config-directory \
///   --config-keyword '*periphery*' \
///   --config-keyword '*config.*' \
///   --merge-nested-config true \
///   --extend-config-arrays false \
///   --log-level info
/// ```
#[derive(Parser)]
#[command(name = "periphery", author, about, version)]
pub struct CliArgs {
  /// Additional utilities.
  #[command(subcommand)]
  pub command: Option<Command>,

  /// Sets the path of a config file or directory to use.
  /// Can use multiple times
  #[arg(long, short = 'c')]
  pub config_path: Option<Vec<PathBuf>>,

  /// Sets the keywords to match directory periphery config file names on:
  /// wildcard patterns matching the whole file name
  /// (`*` matches any sequence, `?` one character).
  /// Can use multiple times to match multiple patterns independently.
  /// Default: `*config.*`
  #[arg(long, short = 'm')]
  pub config_keyword: Option<Vec<String>>,

  /// Merges nested configs, eg. secrets, providers.
  /// Will override the equivalent env configuration.
  /// Default: true
  #[arg(long)]
  pub merge_nested_config: Option<bool>,

  /// Extends config arrays, eg. allowed_ips, core_public_keys.
  /// Will override the equivalent env configuration.
  /// Default: true
  #[arg(long)]
  pub extend_config_arrays: Option<bool>,

  /// Configure the logging level: error, warn, info, debug, trace.
  /// Default: info
  /// If passed, will override any other log_level set.
  #[arg(long)]
  pub log_level: Option<tracing::Level>,
}

#[cfg(feature = "cli")]
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Command {
  /// Core - Periphery private / public key utilities. (alias: `k`)
  ///
  /// The X25519 key pairs Core and Periphery authenticate their
  /// connection with (`private_key`, `core_public_keys`, a Server's
  /// public key, an onboarding key).
  #[clap(alias = "k")]
  Key {
    #[command(subcommand)]
    command: mogh_pki::cli::KeyCommand,
  },
}

/// # Periphery Configuration File
///
/// Refer to the [example file](https://github.com/moghtech/komodo/blob/main/config/periphery.config.toml) for a full example.
#[derive(Debug, Clone, Deserialize)]
pub struct PeripheryConfig {
  /// The private key used with noise handshake.
  ///
  /// Supports openssl generated pem file, `openssl genpkey -algorithm X25519 -out private.key`.
  /// To load from file, use `private_key = "file:/path/to/private.key"`
  ///
  /// A key given inline must be PKCS#8 (pem, or base64 der as
  /// `periphery key gen` prints it) or exactly 32 raw bytes: a shorter
  /// value would make a guessable key, and stops Periphery at startup.
  ///
  /// If a file is specified and does not exist, will try to generate one at the path
  /// and use it going forward.
  ///
  /// Default: ${root_directory}/keys/periphery.key
  ///
  /// The Periphery image sets it through the environment
  /// (`PERIPHERY_PRIVATE_KEY=file:/config/keys/periphery.key`), which
  /// overrides a config file: change it there with
  /// `PERIPHERY_PRIVATE_KEY` / `PERIPHERY_PRIVATE_KEY_FILE`.
  /// `PERIPHERY_PRIVATE_KEY_FILE=/path` names the key file (the same
  /// as `PERIPHERY_PRIVATE_KEY=file:/path`), it doesn't hold the key.
  /// A key file holds pem, base64 der, or exactly 32 raw bytes (one
  /// trailing line break allowed); one named by
  /// `PERIPHERY_PRIVATE_KEY_FILE` holding a shorter raw value (the
  /// value was trimmed and zero padded before 2.4) stops Periphery at
  /// startup.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub private_key: Option<String>,

  /// Provide an onboarding key to use with the new Server
  /// creation flow.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub onboarding_key: Option<String>,

  /// The public keys Core may have. Checked on every Core connection,
  /// inbound (Core -> Periphery) and outbound (Periphery -> Core).
  ///
  /// Supports openssl generated pem file, `openssl pkey -in private.key -pubout -out public.key`.
  /// To load from file, include `file:/path/to/public.key` in the list.
  ///
  /// Default: `["file:${root_directory}/keys/core.pub"]`. Until that
  /// file exists, the first Core which connects (in either direction)
  /// is trusted, and its public key is written there (pinned). To
  /// trust another Core later, update the file and restart Periphery.
  /// A Core key rotation rewrites the pin file of that Core; a pin
  /// file which is a symlink is written where it points (the link
  /// stays).
  ///
  /// Set but without a key (`""`, `[]`, an empty
  /// `PERIPHERY_CORE_PUBLIC_KEYS`) stops Periphery at startup: leave it
  /// out for the default pin.
  #[serde(
    default,
    alias = "core_public_key",
    deserialize_with = "option_string_list_deserializer",
    skip_serializing_if = "Option::is_none"
  )]
  pub core_public_keys: Option<Vec<String>>,

  // =======================
  // = OUTBOUND CONNECTION =
  // =======================
  /// Address of Komodo Core when connecting outbound
  #[serde(
    default,
    alias = "core_address",
    deserialize_with = "string_list_deserializer"
  )]
  pub core_addresses: Vec<String>,

  /// Allow Periphery to connect to Core
  /// without validating the Core certs
  #[serde(default)]
  pub core_tls_insecure_skip_verify: bool,

  /// Server name / id to connect as
  #[serde(default)]
  pub connect_as: String,

  // ======================
  // = INBOUND CONNECTION =
  // ======================
  /// Enable the inbound connection server.
  ///
  /// - If `core_addresses` set, defaults to `false`.
  /// - If `core_addresses` unset, defaults to `true`.
  pub server_enabled: Option<bool>,

  /// The port periphery will run on.
  /// Default: `8120`
  #[serde(default = "default_periphery_port")]
  pub port: u16,

  /// IP address the periphery server binds to.
  /// Default: [::].
  #[serde(default = "default_periphery_bind_ip")]
  pub bind_ip: String,

  /// Limits which IP addresses are allowed to call the api:
  /// ip addresses or subnets (CIDR), eg. `10.0.0.1`, `10.0.0.0/24`.
  /// An entry which is neither keeps Periphery from starting, as
  /// leaving it out could leave the list empty, which allows all.
  /// IPv4 clients connecting over IPv6 (`::ffff:10.0.0.1`) match
  /// their IPv4 entries, and the other way around.
  /// Default: none
  ///
  /// Note: this should be configured to increase security.
  #[serde(default, deserialize_with = "allowed_ips")]
  pub allowed_ips: CidrSet,

  /// Whether to enable ssl.
  /// Default: true
  #[serde(default = "default_ssl_enabled")]
  pub ssl_enabled: bool,

  /// Path to the ssl key.
  /// Default: `${root_directory}/ssl/key.pem`.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub ssl_key_file: Option<String>,

  /// Path to the ssl cert.
  /// Default: `${root_directory}/ssl/cert.pem`.
  ///
  /// A renewed key / cert written to `ssl_key_file` / `ssl_cert_file`
  /// is served within a minute, without a restart.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub ssl_cert_file: Option<String>,

  /// How long a client (Core connecting to Periphery) has to send
  /// the headers of a request, in seconds, counted from the
  /// connection being accepted (after the TLS handshake) or, on a
  /// kept alive HTTP/1 connection, from the previous response.
  /// Clients which don't are disconnected (slowloris). Doesn't affect
  /// established websockets. `0` waits without a limit.
  /// Default: 30
  #[serde(default = "default_http_header_read_timeout_seconds")]
  pub http_header_read_timeout_seconds: u64,

  // ==================
  // = OTHER SETTINGS =
  // ==================
  /// The directory Komodo will use as the default root for the specific (repo, stack, build) directories.
  ///
  /// repo: ${root_directory}/repos
  /// stack: ${root_directory}/stacks
  /// build: ${root_directory}/builds
  ///
  /// Note. These can each be overridden with a specific directory
  /// by specifying `repo_dir`, `stack_dir`, or `build_dir` explicitly
  ///
  /// Default: `/etc/komodo`
  #[serde(default = "default_root_directory")]
  pub root_directory: PathBuf,

  /// The system directory where Komodo managed repos will be cloned.
  /// If not provided, will default to `${root_directory}/repos`.
  /// Default: empty
  #[serde(skip_serializing_if = "Option::is_none")]
  pub repo_dir: Option<PathBuf>,

  /// The system directory where stacks will managed.
  /// If not provided, will default to `${root_directory}/stacks`.
  /// Default: empty
  #[serde(skip_serializing_if = "Option::is_none")]
  pub stack_dir: Option<PathBuf>,

  /// The system directory where builds will managed.
  /// If not provided, will default to `${root_directory}/builds`.
  /// Default: empty
  #[serde(skip_serializing_if = "Option::is_none")]
  pub build_dir: Option<PathBuf>,

  /// Configure the default terminal command
  /// when one isn't provided.
  /// Default: `bash`
  #[serde(default = "default_default_terminal_command")]
  pub default_terminal_command: String,

  /// Whether to disable the create terminal
  /// and disallow direct remote shell access.
  /// Default: false
  #[serde(default)]
  pub disable_terminals: bool,

  /// Whether to disable the container exec / attach api
  /// and disallow remote container shell access.
  /// Default: false
  #[serde(default, alias = "disable_container_exec")]
  pub disable_container_terminals: bool,

  /// The rate at which the system stats will be polled to update the cache.
  /// Options: https://docs.rs/komodo_client/latest/komodo_client/entities/enum.Timelength.html
  /// Default: `5-sec`
  #[serde(default = "default_stats_polling_rate")]
  pub stats_polling_rate: Timelength,

  /// The rate at which the container stats will be polled to update the cache.
  /// Options: https://docs.rs/komodo_client/latest/komodo_client/entities/enum.Timelength.html
  /// Default: `30-sec`
  #[serde(default = "default_container_stats_polling_rate")]
  pub container_stats_polling_rate: Timelength,

  /// Whether stack actions should use `docker-compose ...`
  /// instead of `docker compose ...`.
  /// Default: false
  #[serde(default)]
  pub legacy_compose_cli: bool,

  /// Optional. Path to a file Periphery maintains to reflect its connection status.
  ///
  /// The file is created (containing the connected Core hosts) once a Core connection
  /// is logged in, in either connection direction, and removed when the last connection drops.
  /// Any stale file is removed on startup. The Periphery Docker image uses this for its HEALTHCHECK.
  ///
  /// Default: none, no file is written.
  ///
  /// The Periphery image sets it through the environment
  /// (`PERIPHERY_HEALTH_FILE=/tmp/periphery-healthy`, which its
  /// HEALTHCHECK reads), which overrides a config file: change or
  /// disable it there (`PERIPHERY_HEALTH_FILE=`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub health_file: Option<PathBuf>,

  /// Logging configuration
  #[serde(default)]
  pub logging: LogConfig,

  /// Pretty-log (multi-line) the startup config
  /// for easier human readability.
  #[serde(default)]
  pub pretty_startup_config: bool,

  /// If non-empty, only includes specific mount paths in the disk report.
  #[serde(default)]
  pub include_disk_mounts: Vec<PathBuf>,

  /// Exclude specific mount paths in the disk report.
  #[serde(default)]
  pub exclude_disk_mounts: Vec<PathBuf>,

  /// Mapping on local periphery secrets. These can be interpolated into eg. Deployment environment variables.
  /// Default: none
  #[serde(default)]
  pub secrets: HashMap<String, String>,

  /// Configure git credentials used to clone private repos.
  /// Supports any git provider. An entry which doesn't parse stops
  /// Periphery, with the error naming it (never its values).
  #[serde(default, alias = "git_provider")]
  pub git_providers: Vec<GitProvider>,

  /// Configure image registry credentials used to push / pull images.
  /// An entry which doesn't parse stops Periphery, with the error
  /// naming it (never its values).
  ///
  /// Pre v2.3.0, called `docker_registries`
  #[serde(
    default,
    alias = "image_registry",
    alias = "docker_registry",
    alias = "docker_registries"
  )]
  pub image_registries: Vec<ImageRegistry>,
}

fn default_periphery_port() -> u16 {
  8120
}

fn default_periphery_bind_ip() -> String {
  "[::]".to_string()
}

fn default_root_directory() -> PathBuf {
  "/etc/komodo".parse().unwrap()
}

fn default_default_terminal_command() -> String {
  String::from("bash")
}

fn default_stats_polling_rate() -> Timelength {
  Timelength::FiveSeconds
}

fn default_container_stats_polling_rate() -> Timelength {
  Timelength::ThirtySeconds
}

fn default_ssl_enabled() -> bool {
  true
}

fn default_http_header_read_timeout_seconds() -> u64 {
  30
}

/// `allowed_ips`, trimmed entries (empty ones dropped), each an ip
/// address or subnet. One which isn't is an error naming it: left
/// out, the list could end up empty, which allows every ip.
fn allowed_ips<'de, D>(deserializer: D) -> Result<CidrSet, D::Error>
where
  D: serde::Deserializer<'de>,
{
  parse_allowed_ips(Vec::<String>::deserialize(deserializer)?)
}

/// The entries as mogh_request_ip's [CidrSet], which the request
/// guard matches the client ip against (IPv4-mapped IPv6 entries
/// and ips in their IPv4 form).
fn parse_allowed_ips<E: serde::de::Error>(
  entries: Vec<String>,
) -> Result<CidrSet, E> {
  entries
    .iter()
    .map(|entry| entry.trim())
    .filter(|entry| !entry.is_empty())
    .map(|entry| {
      // No double quotes: the config loader would redact
      // the entry as a possible secret.
      parse_cidr(entry).map_err(|_| {
        E::custom(format!(
          "Invalid 'allowed_ips' entry '{entry}'. Entries are ip addresses or subnets (CIDR), eg. 10.0.0.1 or 10.0.0.0/24"
        ))
      })
    })
    .collect()
}

impl Default for PeripheryConfig {
  fn default() -> Self {
    Self {
      private_key: None,
      onboarding_key: None,
      core_public_keys: None,
      core_addresses: Default::default(),
      core_tls_insecure_skip_verify: Default::default(),
      connect_as: Default::default(),
      server_enabled: Default::default(),
      port: default_periphery_port(),
      bind_ip: default_periphery_bind_ip(),
      root_directory: default_root_directory(),
      repo_dir: None,
      stack_dir: None,
      build_dir: None,
      default_terminal_command: default_default_terminal_command(),
      disable_terminals: Default::default(),
      disable_container_terminals: Default::default(),
      stats_polling_rate: default_stats_polling_rate(),
      container_stats_polling_rate:
        default_container_stats_polling_rate(),
      legacy_compose_cli: Default::default(),
      health_file: None,
      logging: Default::default(),
      pretty_startup_config: Default::default(),
      allowed_ips: Default::default(),
      include_disk_mounts: Default::default(),
      exclude_disk_mounts: Default::default(),
      secrets: Default::default(),
      git_providers: Default::default(),
      image_registries: Default::default(),
      ssl_enabled: default_ssl_enabled(),
      ssl_key_file: None,
      ssl_cert_file: None,
      http_header_read_timeout_seconds:
        default_http_header_read_timeout_seconds(),
    }
  }
}

impl PeripheryConfig {
  pub fn sanitized(&self) -> PeripheryConfig {
    PeripheryConfig {
      private_key: self.private_key.as_ref().map(|private_key| {
        if private_key.starts_with("file:") {
          private_key.clone()
        } else {
          empty_or_redacted(private_key)
        }
      }),
      onboarding_key: self
        .onboarding_key
        .as_ref()
        .map(|key| empty_or_redacted(key)),
      core_public_keys: self.core_public_keys.clone(),
      // Without the credentials an address may carry in its userinfo
      // or query (eg. one through an authenticating proxy,
      // `wss://user:token@komodo.example.com`).
      core_addresses: self
        .core_addresses
        .iter()
        .map(|address| mogh_logger::redact_url_credentials(address))
        .collect(),
      core_tls_insecure_skip_verify: self
        .core_tls_insecure_skip_verify,
      connect_as: self.connect_as.clone(),
      server_enabled: self.server_enabled,
      port: self.port,
      bind_ip: self.bind_ip.clone(),
      root_directory: self.root_directory.clone(),
      repo_dir: self.repo_dir.clone(),
      stack_dir: self.stack_dir.clone(),
      build_dir: self.build_dir.clone(),
      default_terminal_command: self.default_terminal_command.clone(),
      disable_terminals: self.disable_terminals,
      disable_container_terminals: self.disable_container_terminals,
      stats_polling_rate: self.stats_polling_rate,
      container_stats_polling_rate: self.container_stats_polling_rate,
      legacy_compose_cli: self.legacy_compose_cli,
      health_file: self.health_file.clone(),
      logging: logger::sanitized(&self.logging),
      pretty_startup_config: self.pretty_startup_config,
      allowed_ips: self.allowed_ips.clone(),
      include_disk_mounts: self.include_disk_mounts.clone(),
      exclude_disk_mounts: self.exclude_disk_mounts.clone(),
      secrets: self
        .secrets
        .iter()
        .map(|(var, secret)| {
          (var.to_string(), empty_or_redacted(secret))
        })
        .collect(),
      git_providers: self
        .git_providers
        .iter()
        .map(|provider| GitProvider {
          domain: provider.domain.clone(),
          https: provider.https,
          accounts: provider
            .accounts
            .iter()
            .map(|account| ProviderAccount {
              username: account.username.clone(),
              token: empty_or_redacted(&account.token),
            })
            .collect(),
        })
        .collect(),
      image_registries: self
        .image_registries
        .iter()
        .map(|provider| ImageRegistry {
          domain: provider.domain.clone(),
          organizations: provider.organizations.clone(),
          accounts: provider
            .accounts
            .iter()
            .map(|account| ProviderAccount {
              username: account.username.clone(),
              token: empty_or_redacted(&account.token),
            })
            .collect(),
        })
        .collect(),
      ssl_enabled: self.ssl_enabled,
      ssl_key_file: self.ssl_key_file.clone(),
      ssl_cert_file: self.ssl_cert_file.clone(),
      http_header_read_timeout_seconds: self
        .http_header_read_timeout_seconds,
    }
  }

  /// If `server_enabled` is None, defaults based on
  /// whether there are any core_addresses defined.
  pub fn server_enabled(&self) -> bool {
    self
      .server_enabled
      .unwrap_or(self.core_addresses.is_empty())
  }

  /// The `core_public_keys` in use, see [Self::core_public_keys].
  pub fn core_public_keys_spec(&self) -> Option<Vec<String>> {
    // Return explicitly set public key spec.
    if let Some(public_keys) = self.core_public_keys.clone() {
      return Some(public_keys);
    };
    // Defaults to $root_directory/keys/core.pub, in both connection
    // directions: an inbound server without it would accept any key
    // as Core's. If it doesn't exist, the key of the first Core which
    // connects is written there.
    let path = format!(
      "file:{}",
      self.root_directory.join("keys/core.pub").display()
    );
    Some(vec![path])
  }

  pub fn repo_dir(&self) -> PathBuf {
    if let Some(dir) = &self.repo_dir {
      dir.to_owned()
    } else {
      self.root_directory.join("repos")
    }
  }

  pub fn stack_dir(&self) -> PathBuf {
    if let Some(dir) = &self.stack_dir {
      dir.to_owned()
    } else {
      self.root_directory.join("stacks")
    }
  }

  pub fn build_dir(&self) -> PathBuf {
    if let Some(dir) = &self.build_dir {
      dir.to_owned()
    } else {
      self.root_directory.join("builds")
    }
  }

  pub fn ssl_key_file(&self) -> PathBuf {
    if let Some(dir) = &self.ssl_key_file {
      dir.into()
    } else {
      self.root_directory.join("ssl/key.pem")
    }
  }

  pub fn ssl_cert_file(&self) -> PathBuf {
    if let Some(dir) = &self.ssl_cert_file {
      dir.into()
    } else {
      self.root_directory.join("ssl/cert.pem")
    }
  }
}

impl mogh_server::ServerConfig for &PeripheryConfig {
  fn bind_ip(&self) -> &str {
    &self.bind_ip
  }
  fn port(&self) -> u16 {
    self.port
  }
  fn ssl_enabled(&self) -> bool {
    self.ssl_enabled
  }
  fn ssl_key_file(&self) -> &str {
    static SSL_KEY_FILE: OnceLock<String> = OnceLock::new();
    SSL_KEY_FILE.get_or_init(|| {
      PeripheryConfig::ssl_key_file(self)
        .into_os_string()
        .into_string()
        .expect("Invalid ssl key file path.")
    })
  }
  fn ssl_cert_file(&self) -> &str {
    static SSL_CERT_FILE: OnceLock<String> = OnceLock::new();
    SSL_CERT_FILE.get_or_init(|| {
      PeripheryConfig::ssl_cert_file(self)
        .into_os_string()
        .into_string()
        .expect("Invalid ssl cert file path.")
    })
  }
  /// `0` waits without a limit.
  fn header_read_timeout(&self) -> Option<std::time::Duration> {
    (self.http_header_read_timeout_seconds > 0).then(|| {
      std::time::Duration::from_secs(
        self.http_header_read_timeout_seconds,
      )
    })
  }
}

#[cfg(test)]
mod tests {
  use mogh_server::ServerConfig as _;

  use super::*;

  /// A provider entry which doesn't parse fails the config (which
  /// mogh_config reports by path, without values): it was printed
  /// whole, tokens included, and skipped.
  #[test]
  fn broken_provider_entries_fail_the_config() {
    let config = serde_json::json!({
      // `[[git_provider]]` + `[git_provider.account]` in toml: a table
      // where a list of accounts is expected.
      "git_provider": [{
        "domain": "git.example.com",
        "account": { "username": "ci", "token": "glpat-hunter2" },
      }],
    });
    let e = serde_json::from_value::<PeripheryConfig>(config)
      .unwrap_err()
      .to_string();
    assert!(e.contains("expected a sequence"), "{e}");
    let ok = serde_json::from_value::<PeripheryConfig>(
      serde_json::json!({
        "git_provider": [{
          "domain": "git.example.com",
          "accounts": [{ "username": "ci", "token": "glpat-hunter2" }],
        }],
        "include_disk_mounts": ["/etc/hostname"],
      }),
    )
    .unwrap();
    assert_eq!(ok.git_providers[0].accounts[0].username, "ci");
    assert_eq!(
      ok.include_disk_mounts,
      [PathBuf::from("/etc/hostname")]
    );
  }

  /// The startup log never shows the OTLP collector credentials.
  #[test]
  fn sanitized_config_redacts_the_otlp_credentials() {
    let config = PeripheryConfig {
      logging: LogConfig {
        otlp_endpoint: String::from(
          "https://123456:hunter2@otlp-gateway.grafana.net/otlp",
        ),
        ..Default::default()
      },
      ..Default::default()
    };
    let sanitized = config.sanitized();
    assert!(!format!("{sanitized:?}").contains("hunter2"));
  }

  /// The startup log never shows a credential written into a Core
  /// address (its userinfo or its query), and shows the addresses
  /// without as they are.
  #[test]
  fn sanitized_config_redacts_core_address_credentials() {
    let config = PeripheryConfig {
      core_addresses: vec![
        String::from("wss://ci:hunter2@komodo.example.com"),
        String::from("https://komodo.example.com?token=hunter3"),
        String::from("https://komodo.internal:9120"),
      ],
      ..Default::default()
    };
    let sanitized = config.sanitized();
    let logged = format!("{sanitized:?}");
    assert!(!logged.contains("hunter2"), "{logged}");
    assert!(!logged.contains("hunter3"), "{logged}");
    assert_eq!(
      sanitized.core_addresses,
      [
        "wss://##############@komodo.example.com/",
        "https://komodo.example.com/?##############",
        "https://komodo.internal:9120",
      ]
    );
  }

  #[test]
  fn header_read_timeout_defaults_to_30_seconds() {
    let config: PeripheryConfig =
      serde_json::from_value(serde_json::json!({})).unwrap();
    for config in [&config, &PeripheryConfig::default()] {
      assert_eq!(config.http_header_read_timeout_seconds, 30);
      assert_eq!(
        config.header_read_timeout(),
        Some(std::time::Duration::from_secs(30))
      );
    }
  }

  #[test]
  fn header_read_timeout_is_passed_to_the_server() {
    let config: PeripheryConfig =
      serde_json::from_value(serde_json::json!({
        "http_header_read_timeout_seconds": 0,
      }))
      .unwrap();
    // 0 waits without a limit.
    assert_eq!((&config).header_read_timeout(), None);
    assert_eq!(
      config.sanitized().http_header_read_timeout_seconds,
      0
    );
  }

  /// An entry which isn't an ip or subnet stops Periphery, rather
  /// than being left out: the list could end up empty, allowing all.
  #[test]
  fn allowed_ips_entries_must_be_ips_or_subnets() {
    let config: PeripheryConfig =
      serde_json::from_value(serde_json::json!({
        "allowed_ips": [" 10.0.0.1", "10.0.0.0/24", "::1", ""],
      }))
      .unwrap();
    assert_eq!(
      config.allowed_ips,
      CidrSet::parse(["10.0.0.1", "10.0.0.0/24", "::1"]).unwrap()
    );
    for invalid in ["192.168.1.*", "10.0.0.0/33", "localhost"] {
      let e = serde_json::from_value::<PeripheryConfig>(
        serde_json::json!({ "allowed_ips": ["10.0.0.1", invalid] }),
      )
      .unwrap_err();
      assert!(e.to_string().contains(&format!("'{invalid}'")), "{e}");
    }
  }

  /// A client is matched in its IPv4 form, the entries too: an IPv4
  /// client connecting over IPv6 matches its IPv4 entry, an
  /// IPv4-mapped entry matches IPv4 clients.
  #[test]
  fn allowed_ips_match_ipv4_clients_in_either_form() {
    let config: PeripheryConfig =
      serde_json::from_value(serde_json::json!({
        "allowed_ips": ["10.0.0.1", "::ffff:192.168.0.0/112", "fd00::/8"],
      }))
      .unwrap();
    let allowed =
      |ip: &str| config.allowed_ips.contains(ip.parse().unwrap());
    assert!(allowed("10.0.0.1"));
    assert!(allowed("::ffff:10.0.0.1"));
    assert!(allowed("192.168.3.4"));
    assert!(allowed("::ffff:192.168.3.4"));
    assert!(allowed("fd00::1"));
    assert!(!allowed("10.0.0.2"));
    assert!(!allowed("::ffff:10.0.0.2"));
    assert!(!allowed("fe80::1"));
  }

  /// Without 'core_public_keys', Core's key is pinned at the default
  /// file in both directions: inbound too, where any client may
  /// connect, and with both directions enabled.
  #[test]
  fn core_public_keys_default_to_the_core_pub_pin() {
    let pin = vec![String::from("file:/etc/komodo/keys/core.pub")];
    let inbound = PeripheryConfig::default();
    assert!(inbound.server_enabled());
    assert_eq!(inbound.core_public_keys_spec(), Some(pin.clone()));
    let outbound = PeripheryConfig {
      core_addresses: vec![String::from("wss://komodo.example.com")],
      ..Default::default()
    };
    assert!(!outbound.server_enabled());
    assert_eq!(outbound.core_public_keys_spec(), Some(pin.clone()));
    let both = PeripheryConfig {
      server_enabled: Some(true),
      ..outbound.clone()
    };
    assert_eq!(both.core_public_keys_spec(), Some(pin));
    let configured = PeripheryConfig {
      core_public_keys: Some(vec![String::from(
        "file:/keys/core.pub",
      )]),
      ..both
    };
    assert_eq!(
      configured.core_public_keys_spec(),
      Some(vec![String::from("file:/keys/core.pub")])
    );
  }
}
