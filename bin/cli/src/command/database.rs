use std::path::Path;

use anyhow::Context;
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
    "The backup is unfinished: its folder isn't marked complete, so restore skips it and prune counts it as a failed backup.",
  );

  let backup = async {
    let db = database::init(&config.database).await?;
    database::utils::backup(
      &db,
      &config.backups_folder,
      crate::timezone::local_timezone(),
    )
    .await
  }
  .await;

  prune_after_backup(backup, config.max_backups, prune_inner).await
}

/// Prunes after the backup, a failed one too (K9-4): a backup failing
/// every night leaves a failed folder each time, which only a prune
/// caps ([database::utils::prune_plan]). The prune never removes
/// a complete backup a failed one would have replaced: failed backups
/// don't count towards the complete ones kept. Answers the backup's
/// result, after the prune.
async fn prune_after_backup(
  backup: anyhow::Result<()>,
  max_backups: u16,
  prune: impl AsyncFnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
  // Backup pruning disabled.
  if max_backups == 0 {
    return backup;
  }
  if let Err(e) = &backup {
    warn!(
      "The backup failed, pruning the backups folder anyway | {e:#}"
    );
  }
  let pruned = prune().await;
  backup?;
  pruned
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
  // Picked by the database lib, the one place restores pick it, and
  // shown before the confirmation, which is the moment to call off a
  // restore of an incomplete backup.
  let picked = database::utils::pick_restore_folder(
    &config.backups_folder,
    restore_folder,
  )
  .await?;
  println!(
    "{}: {:?}{}",
    " - Restore Folder".dimmed(),
    picked.path,
    if restore_folder.is_none() {
      " (the newest complete backup)"
    } else {
      ""
    }
  );
  if let Some(note) = incomplete_folder_note(&picked) {
    println!("{}: {:?} {note}", "WARN".yellow(), picked.path);
  }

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

  database::utils::restore(&db, &config.backups_folder, &picked.path)
    .await
}

/// What the restore warns about the folder it picked, when it isn't
/// a complete backup: a failed one (the STARTED marker alone: the
/// backup stopped part way, so only some of the collections are
/// there), or one made before v2.4, which marked no backup complete
/// (neither marker).
fn incomplete_folder_note(
  folder: &database::utils::BackupFolder,
) -> Option<&'static str> {
  if folder.complete {
    None
  } else if folder.failed() {
    Some(
      "is a failed backup: it was stopped part way, so it holds only some of the collections",
    )
  } else {
    Some(
      "isn't marked complete: it was made before v2.4, which didn't mark backups complete",
    )
  }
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
    " - Keeps the newest `max_backups` complete backups, and the newest `max_backups` failed ones."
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

/// Keeps the newest `max_backups` complete backups and the newest
/// `max_backups` failed ones, see [database::utils::prune_plan]: only
/// dated backup folders count, failed ones never push a complete one
/// out, and backups made before v2.4 (no marker) go only once
/// `max_backups` complete ones are newer.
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

#[cfg(test)]
mod tests {
  use std::cell::Cell;

  use super::*;

  /// The prune runs after a failed backup too (it didn't: the
  /// backup's error returned first), and the backup's error is what
  /// km answers. Pruning disabled: no prune either way.
  #[tokio::test]
  async fn a_failed_backup_is_pruned_after_too() {
    let prunes = Cell::new(0);
    let prune = async || {
      prunes.set(prunes.get() + 1);
      Ok(())
    };
    let failed = || Err(anyhow::anyhow!("Failed to backup Update"));
    let e =
      prune_after_backup(failed(), 14, prune).await.unwrap_err();
    assert_eq!(e.to_string(), "Failed to backup Update");
    assert_eq!(prunes.get(), 1);
    prune_after_backup(Ok(()), 14, prune).await.unwrap();
    assert_eq!(prunes.get(), 2);
    prune_after_backup(failed(), 0, prune).await.unwrap_err();
    prune_after_backup(Ok(()), 0, prune).await.unwrap();
    assert_eq!(prunes.get(), 2);
  }

  /// The restore's warning tells a failed backup (STARTED alone) from
  /// one made before v2.4 (neither marker), and has none for a
  /// complete one (K-D-2).
  #[test]
  fn incomplete_folders_are_told_apart() {
    let folder = |complete, started| database::utils::BackupFolder {
      path: std::path::PathBuf::from("/backups/2026-11-17_01-00-00"),
      complete,
      started,
    };
    assert_eq!(incomplete_folder_note(&folder(true, true)), None);
    assert_eq!(incomplete_folder_note(&folder(true, false)), None);
    let failed =
      incomplete_folder_note(&folder(false, true)).unwrap();
    assert!(failed.contains("failed backup"), "{failed}");
    assert!(!failed.contains("v2.4"), "{failed}");
    let unmarked =
      incomplete_folder_note(&folder(false, false)).unwrap();
    assert!(unmarked.contains("before v2.4"), "{unmarked}");
    assert!(!unmarked.contains("failed"), "{unmarked}");
  }
}
