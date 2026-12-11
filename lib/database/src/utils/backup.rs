use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use async_compression::tokio::write::GzipEncoder;
use futures_util::{
  SinkExt, Stream, StreamExt, TryStreamExt, stream::FuturesUnordered,
};
use mungos::mongodb::{
  Collection, Database,
  bson::{Document, RawDocumentBuf},
};
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio_util::codec::{FramedWrite, LinesCodec};
use tracing::{error, info, warn};

use super::folders::{
  backup_folder_name, mark_complete, mark_started,
};

/// The backups are a full dump of the database. Secrets stay
/// ciphertext, but everything else is readable as is (user documents
/// with password hashes, resource configs, update logs), so they are
/// only readable by the user running the backup.
const BACKUP_DIR_MODE: u32 = 0o700;
const BACKUP_FILE_MODE: u32 = 0o600;

/// Backs up every collection of `db` into a new dated folder of
/// `backups_folder`, named for the time now in `timezone`
/// ([backup_folder_name]).
pub async fn backup(
  db: &Database,
  backups_folder: &Path,
  timezone: &jiff::tz::TimeZone,
) -> anyhow::Result<()> {
  let collections = db
    .list_collection_names()
    .await
    .context("Failed to list collections on source db")?;

  let now_backups_folder = backups_folder
    .join(backup_folder_name(jiff::Timestamp::now(), timezone));

  tokio::fs::DirBuilder::new()
    .recursive(true)
    .mode(BACKUP_DIR_MODE)
    .create(&now_backups_folder)
    .await
    .context("Failed to create backup folder")?;

  // Before any collection: a folder this backup leaves without the
  // completion marker is then told apart from a backup made before
  // the markers existed, which prune keeps (see prune_plan).
  if let Err(e) = mark_started(&now_backups_folder).await {
    // Nothing else is in it yet.
    let _ = tokio::fs::remove_dir(&now_backups_folder).await;
    return Err(e.context("Failed to mark the backup started"));
  }

  info!("Backing up to {now_backups_folder:?}...");

  let mut handles = collections
    .into_iter()
    .map(|collection| {
      let source = db.collection::<RawDocumentBuf>(&collection);
      // Stats are kept outside the dated folders,
      // each backup replaces the one before.
      let file_path = if collection == "Stats" {
        backups_folder.join("Stats.gz")
      } else {
        now_backups_folder.join(format!("{collection}.gz"))
      };
      let handle =
        tokio::spawn(backup_collection(source, file_path.clone()));
      async move { (collection, file_path, handle.await) }
    })
    .collect::<FuturesUnordered<_>>();

  let mut has_error = false;
  let mut counts = Vec::new();
  while let Some((collection, file_path, res)) = handles.next().await
  {
    match res {
      Ok(Ok(count)) => {
        if count > 0 {
          info!("[{collection}]: Backed up {count} items");
        }
        counts.push((collection, count));
      }
      Ok(Err(e)) => {
        error!("[{collection}]: {e:#}");
        has_error = true;
      }
      // The task panicked, and left its file unfinished.
      Err(e) => {
        error!("[{collection}]: Backup task failed | {e:#}");
        let _ = tokio::fs::remove_file(temp_path(&file_path)).await;
        has_error = true;
      }
    }
  }

  if has_error {
    // No completion marker: the folder holds only some collections,
    // restore doesn't pick it by default.
    return Err(anyhow!(
      "Finished backing up database with errors 🚨 {now_backups_folder:?} is incomplete"
    ));
  }

  counts.sort();
  mark_complete(&now_backups_folder, &counts).await.context(
    "Backed up every collection, but failed to mark the backup complete",
  )?;
  info!("Finished backing up database ✅");
  Ok(())
}

async fn backup_collection(
  source: Collection<RawDocumentBuf>,
  file_path: PathBuf,
) -> anyhow::Result<usize> {
  let documents = source
    .find(Document::new())
    .await
    .context("Failed to query source collection")?
    .map_err(|e| {
      anyhow::Error::from(e).context("Failed to get next document")
    });
  write_backup_file(documents, &file_path).await
}

/// Writes the documents to a gzip compressed file at `file_path`,
/// one json document per line, and gives the number written.
///
/// The file is written to a temporary path first, and only replaces
/// the one at `file_path` once complete. So a failed backup never
/// leaves a truncated file, which a restore would fail on, nor
/// replaces (or deletes) a complete one, like the Stats backup kept
/// across backups.
async fn write_backup_file(
  documents: impl Stream<Item = anyhow::Result<RawDocumentBuf>>,
  file_path: &Path,
) -> anyhow::Result<usize> {
  let temp_path = temp_path(file_path);
  let res = async {
    let count = write_gzip_lines(documents, &temp_path).await?;
    tokio::fs::rename(&temp_path, file_path)
      .await
      .with_context(|| {
        format!("Failed to move backup file to {file_path:?}")
      })?;
    anyhow::Ok(count)
  }
  .await;
  if res.is_err() {
    // Best effort, the next backup replaces it anyway.
    let _ = tokio::fs::remove_file(&temp_path).await;
  }
  res
}

async fn write_gzip_lines(
  documents: impl Stream<Item = anyhow::Result<RawDocumentBuf>>,
  path: &Path,
) -> anyhow::Result<usize> {
  // Left behind by a backup which was killed. Removed
  // first, so the new file is created owner only.
  match tokio::fs::remove_file(path).await {
    Ok(()) => {}
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
    Err(e) => {
      return Err(e).with_context(|| {
        format!("Failed to remove leftover file at {path:?}")
      });
    }
  }
  let file = tokio::fs::OpenOptions::new()
    .write(true)
    .create_new(true)
    .mode(BACKUP_FILE_MODE)
    .open(path)
    .await
    .with_context(|| format!("Failed to create file at {path:?}"))?;
  let mut writer = FramedWrite::new(
    BufWriter::new(GzipEncoder::with_quality(
      file,
      async_compression::Level::Best,
    )),
    LinesCodec::new(),
  );

  let mut documents = std::pin::pin!(documents);
  let mut count = 0;
  while let Some(doc) = documents.try_next().await? {
    let line = match serde_json::to_string(&doc)
      .context("Failed to serialize document")
    {
      Ok(line) => line,
      Err(e) => {
        warn!("{e:#}");
        continue;
      }
    };
    // Only buffered, `send` would also flush the gzip
    // stream (and the file) after every document.
    writer
      .feed(line)
      .await
      .context("Failed to write document to file")?;
    count += 1;
  }

  <_ as SinkExt<String>>::flush(&mut writer)
    .await
    .context("Failed to flush writer")?;
  let mut writer = writer.into_inner();
  // Writes the end of the gzip stream,
  // without it the file is truncated.
  writer
    .shutdown()
    .await
    .context("Failed to finish writer compression")?;
  writer
    .into_inner()
    .into_inner()
    .sync_all()
    .await
    .context("Failed to sync file to disk")?;

  Ok(count)
}

/// Where the file is written before it is complete. Restore only
/// reads `.gz` files, so it never picks up a leftover one.
fn temp_path(file_path: &Path) -> PathBuf {
  let mut path = file_path.as_os_str().to_owned();
  path.push(".tmp");
  path.into()
}

#[cfg(test)]
mod tests {
  use std::os::unix::fs::PermissionsExt;

  use async_compression::tokio::bufread::GzipDecoder;
  use futures_util::stream;
  use mungos::mongodb::bson::doc;
  use tokio::io::{AsyncReadExt, BufReader};

  use super::*;

  fn documents(count: usize) -> Vec<anyhow::Result<RawDocumentBuf>> {
    (0..count)
      .map(|i| {
        Ok(
          RawDocumentBuf::from_document(
            &doc! { "name": format!("doc-{i}") },
          )
          .unwrap(),
        )
      })
      .collect()
  }

  async fn read_gzip(path: &Path) -> String {
    let file = tokio::fs::File::open(path).await.unwrap();
    let mut contents = String::new();
    GzipDecoder::new(BufReader::new(file))
      .read_to_string(&mut contents)
      .await
      .unwrap();
    contents
  }

  fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
  }

  /// A fresh temporary directory, removed when dropped.
  struct TestDir(PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let path = std::env::temp_dir().join(format!(
        "komodo-backup-test-{name}-{}",
        std::process::id()
      ));
      let _ = std::fs::remove_dir_all(&path);
      std::fs::create_dir_all(&path).unwrap();
      TestDir(path)
    }
  }

  impl Drop for TestDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  #[tokio::test]
  async fn writes_complete_owner_only_files() {
    let dir = TestDir::new("complete");
    let path = dir.0.join("Server.gz");
    let count = write_backup_file(stream::iter(documents(3)), &path)
      .await
      .unwrap();
    assert_eq!(count, 3);
    let contents = read_gzip(&path).await;
    assert_eq!(contents.lines().count(), 3);
    assert!(contents.contains("\"name\":\"doc-2\""), "{contents}");
    assert_eq!(mode(&path), 0o600);
    assert!(!temp_path(&path).exists());
  }

  /// A failed backup (here the cursor failing) leaves the file
  /// of the backup before it as it was.
  #[tokio::test]
  async fn failed_backup_keeps_previous_file() {
    let dir = TestDir::new("failed");
    let path = dir.0.join("Stats.gz");
    write_backup_file(stream::iter(documents(2)), &path)
      .await
      .unwrap();
    let previous = std::fs::read(&path).unwrap();

    let mut failing = documents(5);
    failing.push(Err(anyhow!("Failed to get next document")));
    let e = write_backup_file(stream::iter(failing), &path)
      .await
      .unwrap_err();
    assert!(format!("{e:#}").contains("next document"), "{e:#}");
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    assert!(!temp_path(&path).exists());
  }

  /// A file left by a backup which was killed is replaced,
  /// and the new one is still owner only.
  #[tokio::test]
  async fn replaces_leftover_temp_file() {
    let dir = TestDir::new("leftover");
    let path = dir.0.join("User.gz");
    let temp = temp_path(&path);
    std::fs::write(&temp, "partial").unwrap();
    std::fs::set_permissions(
      &temp,
      std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    write_backup_file(stream::iter(documents(1)), &path)
      .await
      .unwrap();
    assert_eq!(read_gzip(&path).await.lines().count(), 1);
    assert_eq!(mode(&path), 0o600);
    assert!(!temp.exists());
  }

  #[tokio::test]
  async fn file_creation_failure_is_an_error() {
    let dir = TestDir::new("missing");
    let path = dir.0.join("does-not-exist").join("Server.gz");
    assert!(
      write_backup_file(stream::iter(documents(1)), &path)
        .await
        .is_err()
    );
  }
}
