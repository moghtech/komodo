//! Module for parsing the Komodo CLI arguments

use std::path::PathBuf;

use crate::api::execute::Execution;

pub mod container;
pub mod create;
pub mod database;
pub mod list;
pub mod terminal;
pub mod update;

#[derive(Debug, clap::Parser)]
#[command(name = "komodo-cli", version, about = "", author)]
pub struct CliArgs {
  /// The command to run
  #[command(subcommand)]
  pub command: Command,

  /// Choose a custom [[profile]] name / alias set in a `komodo.cli.toml` file.
  #[arg(long, short = 'p')]
  pub profile: Option<String>,

  /// Sets the path of a config file or directory to use.
  /// Can use multiple times
  #[arg(long, short = 'c')]
  pub config_path: Option<Vec<PathBuf>>,

  /// Sets the keywords to match directory cli config file names on.
  /// Supports wildcard syntax.
  /// Can use multiple times to match multiple patterns independently.
  #[arg(long, short = 'm')]
  pub config_keyword: Option<Vec<String>>,

  /// Whether to debug print on configuration load (on startup)
  #[arg(alias = "debug", long, short = 'd')]
  pub debug_startup: Option<bool>,
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum Command {
  /// Print the CLI config being used. (aliases: `cfg`, `cf`)
  #[clap(alias = "cfg", alias = "cf")]
  Config {
    /// Whether to print the additional profiles picked up
    #[arg(long, short = 'a', default_value_t = false)]
    all_profiles: bool,

    /// Whether to print unsanitized config,
    /// including sensitive credentials.
    #[arg(long, action)]
    unsanitized: bool,
  },

  /// Print information about the connected Komodo Core. (alias: `core`)
  #[clap(alias = "core")]
  CoreInfo,

  /// List Komodo resources (aliases: `ls`, `resources`)
  #[clap(alias = "ls", alias = "resources")]
  List(list::List),

  /// Run Komodo executions. (aliases: `x`, `run`, `deploy`, `dep`, `send`)
  #[clap(
    alias = "x",
    alias = "run",
    alias = "deploy",
    alias = "dep",
    alias = "send"
  )]
  Execute(Execute),

  /// Create resources. (aliases: `new`, `cr`)
  #[clap(alias = "new", alias = "cr")]
  Create {
    #[command(subcommand)]
    command: create::CreateCommand,
  },

  /// Update resource configuration. (alias: `set`)
  #[clap(alias = "set")]
  Update {
    #[command(subcommand)]
    command: update::UpdateCommand,
  },

  /// Container info (aliases: `ps`, `cn`, `containers`)
  #[clap(alias = "ps", alias = "cn", alias = "containers")]
  Container(container::Container),

  /// Inspect containers (alias: `i`)
  #[clap(alias = "i")]
  Inspect(container::InspectContainer),

  /// Connect to Server Terminals. (alias: `ssh`)
  #[clap(alias = "ssh")]
  Connect(terminal::Connect),

  /// Connect to Container Terminals. `docker exec` analogue.
  Exec(terminal::Exec),

  /// Attach to Container Terminals. `docker attach` analogue.
  Attach(terminal::Attach),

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

  /// Database utilities. (alias: `db`)
  #[clap(alias = "db")]
  Database {
    #[command(subcommand)]
    command: database::DatabaseCommand,
  },

  /// Database encryption key utilities. (alias: `ek`)
  #[clap(alias = "ek")]
  EncryptionKey {
    #[command(subcommand)]
    command: EncryptionKeyCommand,
  },
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum EncryptionKeyCommand {
  /// Generate a new database encryption key. (alias: `gen`)
  #[clap(alias = "gen")]
  Generate {
    /// Write the key to this file (with 0600 permissions)
    /// instead of printing it.
    #[arg(long, short = 'o')]
    out: Option<PathBuf>,
  },
  /// Print the id of an encryption key, as used in Core logs
  /// and errors to tell keys apart.
  Id {
    /// Where to read the key from: `file:/path/to/key`, or `-`
    /// (the default) to type it (hidden) or pipe it in. Never the key
    /// itself, which the process list and shell history would show.
    #[arg(default_value = "-")]
    key: String,
  },
}

#[derive(Debug, Clone, clap::Parser)]
pub struct Execute {
  /// The execution to run.
  #[command(subcommand)]
  pub execution: Execution,
  /// Top priority Komodo host.
  /// Eg. "https://demo.komo.do"
  #[arg(long, short = 'a')]
  pub host: Option<String>,
  /// Top priority api key.
  #[arg(long, short = 'k')]
  pub key: Option<String>,
  /// Top priority api secret, read from `-` (typed hidden, or piped
  /// in) or `file:/path/to/secret`. Never the secret itself, which
  /// the process list and shell history would show: it can also
  /// come from `KOMODO_CLI_SECRET(_FILE)` or the config file.
  #[arg(long, short = 's', value_name = "SOURCE")]
  pub secret: Option<String>,
  /// Top priority signing key, used instead of an api key: the
  /// private key, read from `-` (typed hidden, or piped in) or
  /// `file:/path/to/key`. Never the key itself, which the process
  /// list and shell history would show: it can also come from
  /// `KOMODO_CLI_SIGNING_KEY(_FILE)` or the config file.
  #[arg(long, value_name = "SOURCE", conflicts_with = "key")]
  pub signing_key: Option<String>,
  /// Always continue on user confirmation prompts.
  #[arg(long, short = 'y', default_value_t = false)]
  pub yes: bool,
}

#[derive(
  Debug, Clone, Copy, Default, strum::Display, clap::ValueEnum,
)]
#[strum(serialize_all = "lowercase")]
pub enum CliFormat {
  /// Table output format. Default. (alias: `t`)
  #[default]
  #[clap(alias = "t")]
  Table,
  /// Json output format. (alias: `j`)
  #[clap(alias = "j")]
  Json,
}

#[derive(
  Debug, Clone, Copy, Default, clap::ValueEnum, strum::Display,
)]
#[strum(serialize_all = "lowercase")]
pub enum CliEnabled {
  #[default]
  #[clap(alias = "y", alias = "true", alias = "t")]
  Yes,
  #[clap(alias = "n", alias = "false", alias = "f")]
  No,
}

impl From<CliEnabled> for bool {
  fn from(value: CliEnabled) -> Self {
    match value {
      CliEnabled::Yes => true,
      CliEnabled::No => false,
    }
  }
}
