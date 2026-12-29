use std::path::PathBuf;

#[derive(Debug, Clone, clap::Subcommand)]
pub enum DatabaseCommand {
  /// Triggers database backup to compressed files
  /// organized by time the backup was taken. (alias: `bkp`)
  #[clap(alias = "bkp")]
  Backup {
    /// Optionally provide a specific backups folder.
    /// Default: `/backups`
    #[arg(long, short = 'f')]
    backups_folder: Option<PathBuf>,
    /// Always continue on user confirmation prompts.
    #[arg(long, short = 'y', default_value_t = false)]
    yes: bool,
  },
  /// Restores the database from backup files. (alias: `rst`)
  #[clap(alias = "rst")]
  Restore {
    /// Optionally provide a specific backups folder.
    /// Default: `/backups`
    #[arg(long, short = 'f')]
    backups_folder: Option<PathBuf>,
    /// Optionally provide a specific restore folder.
    /// If not provided, will use the most recent complete backup
    /// (a failed backup's folder isn't marked complete).
    ///
    /// Example: `2025-08-01_05-04-53`
    #[arg(long, short = 'r')]
    restore_folder: Option<PathBuf>,
    /// Whether to create the indexes of the target database:
    /// `--index false` (`-i false`) skips them, eg. for a target where
    /// creating them is slow or unsupported. Default: true
    #[arg(
      long,
      short = 'i',
      action = clap::ArgAction::Set,
      value_name = "true|false",
      default_value_t = true,
      // `--index` alone (all it took before) is still true.
      num_args = 0..=1,
      default_missing_value = "true",
    )]
    index: bool,
    /// Always continue on user confirmation prompts.
    #[arg(long, short = 'y', default_value_t = false)]
    yes: bool,
  },
  /// Prunes the backups folder by `max_backups`
  /// (KOMODO_CLI_MAX_BACKUPS, `0` prunes nothing): keeps the newest
  /// `max_backups` complete backups (once there are that many, every
  /// backup folder older than them goes) and the newest `max_backups`
  /// failed ones (older failed ones go). A backup made before v2.4
  /// (marked neither complete nor failed) goes only once
  /// `max_backups` complete backups are newer. Only touches backup
  /// folders (named like `2025-08-01_05-04-53`).
  Prune {
    /// Optionally provide a specific backups folder.
    /// Default: `/backups`
    #[arg(long, short = 'f')]
    backups_folder: Option<PathBuf>,
    /// Always continue on user confirmation prompts.
    #[arg(long, short = 'y', default_value_t = false)]
    yes: bool,
  },
  /// Copy the database to another running database. (alias: `cp`)
  #[clap(alias = "cp")]
  Copy {
    /// The target database uri to copy to. One with credentials
    /// (`mongodb://user:password@host`) is read from `-` (typed
    /// hidden, or piped in) or `file:/path/to/uri`, never taken from
    /// the command line itself.
    #[arg(long)]
    uri: Option<String>,
    /// The target database address to copy to
    #[arg(long, short = 'a')]
    address: Option<String>,
    /// The target database username
    #[arg(long, short = 'u')]
    username: Option<String>,
    /// The target database password, read from `-` (typed hidden,
    /// or piped in) or `file:/path/to/password`. Never the password
    /// itself, which the process list and shell history would show.
    #[arg(long, short = 'p', value_name = "SOURCE")]
    password: Option<String>,
    /// The target db name to copy to.
    #[arg(long, short = 'd')]
    db_name: Option<String>,
    /// Whether to create the indexes of the target database:
    /// `--index false` (`-i false`) skips them, eg. for a target where
    /// creating them is slow or unsupported. Default: true
    #[arg(
      long,
      short = 'i',
      action = clap::ArgAction::Set,
      value_name = "true|false",
      default_value_t = true,
      // `--index` alone (all it took before) is still true.
      num_args = 0..=1,
      default_missing_value = "true",
    )]
    index: bool,
    /// Always continue on user confirmation prompts.
    #[arg(long, short = 'y', default_value_t = false)]
    yes: bool,
  },
  /// Downgrade the database to V1 compatible data structures.
  V1Downgrade {
    /// Always continue on user confirmation prompts.
    #[arg(long, short = 'y', default_value_t = false)]
    yes: bool,
  },
}
