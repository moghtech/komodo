//! Reads the files of Stacks, Builds and Syncs, capped in size.
//!
//! Their contents are kept on the resource (a Stack's remote and
//! deployed contents, a Build's Dockerfile, a Sync's pending view),
//! which every read, list and cache reload then carries, and the
//! files come from repos (or host paths) the resource's writers
//! choose. Read whole, a file of gigabytes would be held in memory by
//! Core, or by Periphery and then sent to Core, before being refused
//! anywhere.

use std::path::Path;

use anyhow::{Context as _, anyhow};

/// The most bytes Core and Periphery read from a Dockerfile, a Stack's
/// compose / env / config file or a Sync's resource file.
pub const MAX_READ_FILE_BYTES: u64 = 1024 * 1024;

/// Reads a Dockerfile, a Stack file or a resource file. Only a
/// regular file is read (a symlink is followed to the file it points
/// to), and one over [MAX_READ_FILE_BYTES] is refused before reading.
/// The read itself stops past the cap, so a file which grew meanwhile
/// is refused too. The errors name the file.
///
/// Core reads at a path [contained_path][crate::contained_path]
/// resolved, Periphery at the configured path as it is.
///
/// The error of a missing file keeps the io error
/// ([is_not_found] finds it).
pub async fn read_capped_file(path: &Path) -> anyhow::Result<String> {
  use tokio::io::AsyncReadExt as _;
  let metadata = tokio::fs::metadata(path)
    .await
    .with_context(|| read_failed(path))?;
  check_capped_file(path, &metadata)?;
  let file = tokio::fs::File::open(path)
    .await
    .with_context(|| read_failed(path))?;
  let mut bytes = Vec::with_capacity(metadata.len() as usize);
  file
    .take(MAX_READ_FILE_BYTES + 1)
    .read_to_end(&mut bytes)
    .await
    .with_context(|| read_failed(path))?;
  capped_contents(path, bytes)
}

/// [read_capped_file] with blocking io.
pub fn read_capped_file_blocking(
  path: &Path,
) -> anyhow::Result<String> {
  use std::io::Read as _;
  let metadata =
    std::fs::metadata(path).with_context(|| read_failed(path))?;
  check_capped_file(path, &metadata)?;
  let file =
    std::fs::File::open(path).with_context(|| read_failed(path))?;
  let mut bytes = Vec::with_capacity(metadata.len() as usize);
  file
    .take(MAX_READ_FILE_BYTES + 1)
    .read_to_end(&mut bytes)
    .with_context(|| read_failed(path))?;
  capped_contents(path, bytes)
}

/// Whether a [read_capped_file] error is about a missing file.
pub fn is_not_found(e: &anyhow::Error) -> bool {
  e.downcast_ref::<std::io::Error>()
    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

fn read_failed(path: &Path) -> String {
  format!("Failed to read file contents from {path:?}")
}

fn check_capped_file(
  path: &Path,
  metadata: &std::fs::Metadata,
) -> anyhow::Result<()> {
  if !metadata.is_file() {
    return Err(anyhow!("{path:?} is not a file"));
  }
  let len = metadata.len();
  if len > MAX_READ_FILE_BYTES {
    return Err(anyhow!(
      "{path:?} is {len} bytes, more than the {MAX_READ_FILE_BYTES} bytes (1 MiB) Komodo reads"
    ));
  }
  Ok(())
}

fn capped_contents(
  path: &Path,
  bytes: Vec<u8>,
) -> anyhow::Result<String> {
  if bytes.len() as u64 > MAX_READ_FILE_BYTES {
    return Err(anyhow!(
      "{path:?} is more than the {MAX_READ_FILE_BYTES} bytes (1 MiB) Komodo reads"
    ));
  }
  String::from_utf8(bytes)
    .map_err(|e| anyhow!("{path:?} is not valid UTF-8: {e}"))
}

#[cfg(test)]
mod tests {
  use super::*;

  struct TempDir(std::path::PathBuf);

  impl TempDir {
    fn new(name: &str) -> TempDir {
      let path = std::env::temp_dir()
        .join(format!("komodo-{name}-{}", std::process::id()));
      let _ = std::fs::remove_dir_all(&path);
      std::fs::create_dir_all(&path).unwrap();
      TempDir(path)
    }
  }

  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  #[tokio::test]
  async fn files_over_the_cap_are_not_read() {
    let dir = TempDir::new("capped-read");
    let at_cap = dir.0.join("Dockerfile");
    let over_cap = dir.0.join("compose.yaml");
    let missing = dir.0.join("missing.toml");
    std::fs::write(&at_cap, vec![b'#'; MAX_READ_FILE_BYTES as usize])
      .unwrap();
    std::fs::write(
      &over_cap,
      vec![b'#'; MAX_READ_FILE_BYTES as usize + 1],
    )
    .unwrap();

    for read in [
      read_capped_file(&at_cap).await,
      read_capped_file_blocking(&at_cap),
    ] {
      assert_eq!(read.unwrap().len() as u64, MAX_READ_FILE_BYTES);
    }

    for read in [
      read_capped_file(&over_cap).await,
      read_capped_file_blocking(&over_cap),
    ] {
      let e = format!("{:#}", read.unwrap_err());
      assert!(e.contains("compose.yaml"), "{e}");
      assert!(e.contains("is 1048577 bytes"), "{e}");
      assert!(e.contains("(1 MiB)"), "{e}");
    }

    for read in [
      read_capped_file(&dir.0).await,
      read_capped_file_blocking(&dir.0),
    ] {
      let e = format!("{:#}", read.unwrap_err());
      assert!(e.contains("is not a file"), "{e}");
    }

    // The Stack reader lists missing files by this.
    for read in [
      read_capped_file(&missing).await,
      read_capped_file_blocking(&missing),
    ] {
      assert!(is_not_found(&read.unwrap_err()));
    }
    assert!(!is_not_found(
      &read_capped_file(&over_cap).await.unwrap_err()
    ));
  }

  /// A device (or a fifo) is no regular file: reading `/dev/zero`
  /// whole would never end.
  #[cfg(unix)]
  #[tokio::test]
  async fn devices_are_not_read() {
    for read in [
      read_capped_file(Path::new("/dev/zero")).await,
      read_capped_file_blocking(Path::new("/dev/zero")),
    ] {
      let e = format!("{:#}", read.unwrap_err());
      assert!(e.contains("is not a file"), "{e}");
    }
  }

  #[test]
  fn contents_past_the_cap_are_refused() {
    // A file which grew after its size was checked.
    let bytes = vec![b'#'; MAX_READ_FILE_BYTES as usize + 1];
    let e = format!(
      "{:#}",
      capped_contents(Path::new("Dockerfile"), bytes).unwrap_err()
    );
    assert!(e.contains("is more than"), "{e}");
    let e = format!(
      "{:#}",
      capped_contents(Path::new("Dockerfile"), vec![0xff])
        .unwrap_err()
    );
    assert!(e.contains("not valid UTF-8"), "{e}");
  }
}
