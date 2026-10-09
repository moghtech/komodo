use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use colored::Colorize;
use database::mungos::mongodb::bson::{Document, doc};
use komodo_client::entities::config::cli::args::database::DatabaseCommand;

use crate::{command::print_database_config, config::cli_config};

pub async fn handle(command: &DatabaseCommand) -> anyhow::Result<()> {
  match command {
    DatabaseCommand::Backup { yes, .. } => backup(*yes).await,
    DatabaseCommand::Restore {
      restore_folder,
      index,
      yes,
      ..
    } => restore(restore_folder.as_deref(), *index, *yes).await,
    DatabaseCommand::Prune { yes, .. } => prune(*yes).await,
    DatabaseCommand::Copy {
      uri,
      password,
      yes,
      index,
      ..
    } => {
      copy(uri.as_deref(), password.as_deref(), *index, *yes).await
    }
    DatabaseCommand::V1Downgrade { yes } => v1_downgrade(*yes).await,
  }
}

async fn backup(yes: bool) -> anyhow::Result<()> {
  let config = cli_config();

  println!(
    "\n🦎  {} Database {} Utility  🦎",
    "Komodo".bold(),
    "Backup".green().bold()
  );
  println!(
    "\n{}\n",
    " - Backup all database contents to gzip compressed files."
      .dimmed()
  );
  print_database_config("Source", &config.database);
  println!();
  println!(
    "{}: {:?}",
    " - Backups Folder".dimmed(),
    config.backups_folder
  );
  if config.max_backups == 0 {
    println!(
      "{}{}",
      " - Backup pruning".dimmed(),
      "disabled".red().dimmed()
    );
  } else {
    println!("{}: {}", " - Max Backups".dimmed(), config.max_backups);
  }

  crate::command::wait_for_enter("start backup", yes)?;

  crate::unfinished(
    "The backup is unfinished: its folder isn't marked complete, so restore and prune skip it.",
  );

  let db = database::init(&config.database).await?;

  database::utils::backup(&db, &config.backups_folder).await?;

  // Early return if backup pruning disabled
  if config.max_backups == 0 {
    return Ok(());
  }

  // Know that new backup was taken successfully at this point,
  // safe to prune old backup folders

  prune_inner().await
}

async fn restore(
  restore_folder: Option<&Path>,
  index: bool,
  yes: bool,
) -> anyhow::Result<()> {
  let config = cli_config();

  println!(
    "\n🦎  {} Database {} Utility  🦎",
    "Komodo".bold(),
    "Restore".purple().bold()
  );
  println!(
    "\n{}\n",
    " - Restores database contents from gzip compressed files."
      .dimmed()
  );
  print_database_config("Target", &config.database_target);
  if !index {
    println!(
      "{}: {}",
      " - Target Db Indexing".dimmed(),
      "DISABLED".red(),
    );
  }
  println!(
    "\n{}: {:?}",
    " - Backups Folder".dimmed(),
    config.backups_folder
  );
  let restore_folder = match restore_folder {
    Some(restore_folder) => {
      println!(
        "{}: {restore_folder:?}",
        " - Restore Folder".dimmed()
      );
      let marker = config
        .backups_folder
        .join(restore_folder)
        .join(database::utils::COMPLETE_MARKER);
      if !tokio::fs::try_exists(marker).await.unwrap_or(false) {
        println!(
          "{}: {restore_folder:?} isn't marked complete: the backup failed or was stopped \
          half way (or was taken before backups were marked complete), so it may hold \
          only some of the collections",
          "WARN".yellow()
        );
      }
      restore_folder.to_path_buf()
    }
    None => {
      let folders =
        database::utils::backup_folders(&config.backups_folder)
          .await?;
      let Some(latest) =
        folders.iter().rev().find(|folder| folder.complete)
      else {
        return Err(no_complete_backup(&folders));
      };
      let latest = folder_name(latest);
      println!(
        "{}: {latest} (the newest complete backup)",
        " - Restore Folder".dimmed(),
      );
      PathBuf::from(latest)
    }
  };

  crate::command::wait_for_enter("start restore", yes)?;

  crate::unfinished(
    "The restore is unfinished: the target database holds part of the backup. \
    Running it again finishes it (documents are replaced, not duplicated).",
  );

  let db = if index {
    database::Client::new(&config.database_target).await?.db
  } else {
    database::init(&config.database_target).await?
  };

  database::utils::restore(
    &db,
    &config.backups_folder,
    Some(&restore_folder),
  )
  .await
}

/// The error of a restore without a given folder, when there is no
/// complete backup to restore.
fn no_complete_backup(
  folders: &[database::utils::BackupFolder],
) -> anyhow::Error {
  let backups_folder = &cli_config().backups_folder;
  match folders.last() {
    Some(newest) => anyhow!(
      "No backup in {backups_folder:?} is marked complete. The newest backup folder, '{}', \
      failed or was stopped half way (or was taken before backups were marked complete). \
      Pass `--restore-folder {}` to restore it anyway",
      folder_name(newest),
      folder_name(newest),
    ),
    None => anyhow!("No backups found in {backups_folder:?}"),
  }
}

/// The name of a backup folder (its dated directory name).
fn folder_name(folder: &database::utils::BackupFolder) -> String {
  folder
    .path
    .file_name()
    .map(|name| name.to_string_lossy().into_owned())
    .unwrap_or_else(|| folder.path.display().to_string())
}

async fn prune(yes: bool) -> anyhow::Result<()> {
  let config = cli_config();

  println!(
    "\n🦎  {} Database {} Utility  🦎",
    "Komodo".bold(),
    "Backup Prune".cyan().bold()
  );
  println!(
    "\n{}\n",
    " - Prunes database backup folders when greater than the configured amount."
      .dimmed()
  );
  println!(
    "{}: {:?}",
    " - Backups Folder".dimmed(),
    config.backups_folder
  );
  if config.max_backups == 0 {
    println!(
      "{}{}",
      " - Backup pruning".dimmed(),
      "disabled".red().dimmed()
    );
  } else {
    println!("{}: {}", " - Max Backups".dimmed(), config.max_backups);
  }

  // Early return if backup pruning disabled
  if config.max_backups == 0 {
    info!(
      "Backup pruning is disabled, enabled using 'max_backups' (KOMODO_CLI_MAX_BACKUPS)"
    );
    return Ok(());
  }

  crate::command::wait_for_enter("start backup prune", yes)?;

  prune_inner().await
}

/// Keeps the newest `max_backups` complete backups, see
/// [database::utils::prune_plan]: only dated backup folders count,
/// incomplete ones (a failed backup) don't.
async fn prune_inner() -> anyhow::Result<()> {
  let config = cli_config();

  let backup_folders =
    match database::utils::backup_folders(&config.backups_folder)
      .await
      .context("Failed to read backups folder for prune")
    {
      Ok(backup_folders) => backup_folders,
      Err(e) => {
        warn!("{e:#}");
        return Ok(());
      }
    };

  let to_delete = database::utils::prune_plan(
    &backup_folders,
    config.max_backups as usize,
  );

  if to_delete.is_empty() {
    info!("No backups to prune");
    return Ok(());
  }

  info!("Pruning old backups: {to_delete:?}");

  for path in &to_delete {
    if let Err(e) =
      tokio::fs::remove_dir_all(path).await.with_context(|| {
        format!("Failed to delete backup folder at {path:?}")
      })
    {
      warn!("{e:#}");
    }
  }

  Ok(())
}

/// `uri` / `password`: the `--uri` / `--password` arguments, which
/// say where to read them from when they hold a secret
/// ([crate::secret]).
async fn copy(
  uri: Option<&str>,
  password: Option<&str>,
  index: bool,
  yes: bool,
) -> anyhow::Result<()> {
  let config = cli_config();
  let mut database_target = config.database_target.clone();
  if let Some(uri) = uri {
    database_target.uri =
      crate::secret::read_uri(uri, "target database uri")?;
  }
  if let Some(password) = password {
    database_target.password = crate::secret::read_secret(
      password,
      "target database password",
      false,
    )?;
  }

  println!(
    "\n🦎  {} Database {} Utility  🦎",
    "Komodo".bold(),
    "Copy".blue().bold()
  );
  println!(
    "\n{}\n",
    " - Copies database contents to another database.".dimmed()
  );

  print_database_config("Source", &config.database);
  println!();

  print_database_config("Target", &database_target);
  if !index {
    println!(
      "{}: {}",
      " - Target Db Indexing".dimmed(),
      "DISABLED".red(),
    );
  }

  crate::command::wait_for_enter("start copy", yes)?;

  crate::unfinished(
    "The copy is unfinished: the target database holds part of the source. \
    Running it again finishes it (documents are replaced, not duplicated).",
  );

  let source_db = database::init(&config.database).await?;
  let target_db = if index {
    database::Client::new(&database_target).await?.db
  } else {
    database::init(&database_target).await?
  };

  database::utils::copy(&source_db, &target_db).await
}

async fn v1_downgrade(yes: bool) -> anyhow::Result<()> {
  let config = cli_config();

  println!(
    "\n🦎  {} Database {}  🦎",
    "Komodo".bold(),
    "V1 Downgrade".purple().bold()
  );
  println!(
    "\n{}\n",
    " - Downgrade the database to V1 compatible data structures."
      .dimmed()
  );
  print_database_config("", &config.database);
  println!();

  crate::command::wait_for_enter("run downgrade", yes)?;

  let db = database::init(&config.database).await?;

  db.collection::<Document>("Server")
    .update_many(doc! {}, doc! { "$set": { "info": null } })
    .await
    .context("Failed to downgrade Server schema")?;

  db.collection::<Document>("Deployment")
    .update_many(doc! {}, doc! { "$set": { "info": null } })
    .await
    .context("Failed to downgrade Deployment schema")?;

  info!(
    "V1 Downgrade complete. Ready to downgrade to komodo-core:1 ✅"
  );

  Ok(())
}
