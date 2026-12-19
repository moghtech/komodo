//! A directory of its own for a test ([TestDir]), which leaves
//! nothing in the system's temporary directory, also when the test
//! fails.

use std::{
  path::{Path, PathBuf},
  sync::atomic::{AtomicUsize, Ordering},
};

/// A directory in the system's temporary directory for one test,
/// removed when it is dropped: when the test ends, and also when it
/// fails, as the panic drops it. A test which removed its directory
/// on its last line left it behind each time it failed (a key file
/// with a private key in it, too).
pub struct TestDir(PathBuf);

impl TestDir {
  /// A directory of this process for `name`, which doesn't exist
  /// (yet). The name is for whoever reads a path in a failure. A
  /// number makes each directory unique, so that tests which run at
  /// the same time and name theirs alike (eg. "rotation" in two
  /// modules) don't remove each other's.
  pub fn absent(name: &str) -> TestDir {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
      "komodo_periphery_test_{}_{}_{name}",
      std::process::id(),
      NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    TestDir(dir)
  }
}

impl std::ops::Deref for TestDir {
  type Target = Path;

  fn deref(&self) -> &Path {
    &self.0
  }
}

impl AsRef<Path> for TestDir {
  fn as_ref(&self) -> &Path {
    &self.0
  }
}

impl Drop for TestDir {
  fn drop(&mut self) {
    // A test which failed while a directory in it had no write
    // permission (`set_writable`, a read-only key directory) left
    // it that way, and nothing in it could be removed.
    allow_writes(&self.0);
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

/// Gives the owner every permission on the directory at `path` and
/// the directories in it. Not through a symlink: a test's links
/// point out of its directory.
fn allow_writes(path: &Path) {
  use std::os::unix::fs::PermissionsExt as _;
  let Ok(metadata) = std::fs::symlink_metadata(path) else {
    return;
  };
  if !metadata.is_dir() {
    return;
  }
  let mode = metadata.permissions().mode() | 0o700;
  let _ = std::fs::set_permissions(
    path,
    std::fs::Permissions::from_mode(mode),
  );
  let Ok(entries) = std::fs::read_dir(path) else {
    return;
  };
  for entry in entries.flatten() {
    allow_writes(&entry.path());
  }
}

/// A directory of its own for a test, empty ([TestDir]).
pub fn test_dir(name: &str) -> TestDir {
  let dir = TestDir::absent(name);
  std::fs::create_dir_all(&dir).unwrap();
  dir
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Tests which name their directories alike (eg. "rotation" in the
  /// keys and in the key api) each get one of their own.
  #[test]
  fn directories_named_alike_are_different_directories() {
    let (first, second) = (test_dir("alike"), test_dir("alike"));
    assert_ne!(first.to_path_buf(), second.to_path_buf());
    std::fs::write(first.join("file"), "").unwrap();
    drop(second);
    assert!(first.join("file").exists());
  }
}
