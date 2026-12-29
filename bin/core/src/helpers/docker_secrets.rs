//! Key files under `/run/secrets/`, which Core doesn't rotate: Docker
//! puts secrets there, and the file may be a copy which the next
//! start of the container writes again, with the previous key.

use std::path::Path;

/// Where Docker puts the secrets of a container: Docker Compose (the
/// default `target` of a secret) and Swarm services.
pub const DOCKER_SECRETS: &str = "/run/secrets";

/// Whether the key file at `path`, resolved, is under
/// [DOCKER_SECRETS], whatever its mode and whatever mount it is on.
/// Core doesn't rotate such a key file: it may be a copy of a secret.
/// Docker Compose writes a secret given by `environment:` into the
/// container's own files at each start of the container, with the
/// compose file's `mode` (writable too), and root writes it either
/// way. A rotation would go through, and the next start would bring
/// back the previous key: the Peripheries no longer accept a previous
/// Core key, and a previous encryption key can't open what the
/// rotation encrypted again.
///
/// This is mogh_pki's rule from 4.2.1 (`under_docker_secrets`: the
/// resolved path, by its components, so `/run/secrets2` is another
/// directory), where its rotations refuse such a key file. Komodo
/// builds on mogh_pki 4.2.0, which rotates it, and the encryption key
/// file isn't a mogh_pki key file at all: Core checks the rule
/// itself.
pub fn under_docker_secrets(path: &Path) -> bool {
  resolves_under(path, Path::new(DOCKER_SECRETS))
}

/// Whether `path` resolved (absolute, every symlink followed) is
/// under `dir`, by components. A path which doesn't resolve (eg. no
/// file is there) is taken as it is.
pub fn resolves_under(path: &Path, dir: &Path) -> bool {
  std::fs::canonicalize(path)
    .unwrap_or_else(|_| path.to_path_buf())
    .starts_with(dir)
}

#[cfg(test)]
pub mod tests {
  use std::{
    path::PathBuf,
    sync::{RwLock, RwLockReadGuard},
  };

  use super::*;

  /// Held exclusively by [run_in_namespace] while it starts its
  /// process and waits for it, and shared by the tests which need no
  /// process started meanwhile ([no_process_started]). A process
  /// started gets a copy of each file this one has open, until it runs
  /// its program. With it, it holds a `flock` taken on such a file,
  /// also when this process released it: the encryption key file
  /// tests, which take the key files lock again at once, then found it
  /// taken by "another Core process", at random.
  static PROCESSES: RwLock<()> = RwLock::new(());

  /// Keeps [run_in_namespace] from starting a process while the guard
  /// is held (see [PROCESSES]).
  pub fn no_process_started() -> RwLockReadGuard<'static, ()> {
    PROCESSES.read().unwrap_or_else(|e| e.into_inner())
  }

  /// A directory of its own for a test, removed when it is dropped
  /// (also when the test fails).
  pub struct TestDir(pub PathBuf);

  impl TestDir {
    pub fn new(name: &str) -> TestDir {
      use std::sync::atomic::{AtomicUsize, Ordering};
      static NEXT: AtomicUsize = AtomicUsize::new(0);
      let path = std::env::temp_dir().join(format!(
        "komodo_core_secrets_test_{}_{}_{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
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

  /// The env var which names the directory of a test that
  /// [run_in_namespace] runs, outside `/run`.
  const NAMESPACE_TEST_DIR: &str = "KOMODO_CORE_RUN_SECRETS_TEST_DIR";

  /// Runs the ignored test `test` (its full name) as root of a new
  /// user and mount namespace, where [tmpfs_over_run] mounts a tmpfs
  /// over `/run`: real files at the real `/run/secrets/` path, which
  /// no other process sees. Skipped where unshare or user namespaces
  /// aren't available.
  pub fn run_in_namespace(test: &str) {
    let dir = TestDir::new("namespace");
    let processes =
      PROCESSES.write().unwrap_or_else(|e| e.into_inner());
    let output = std::process::Command::new("unshare")
      .args(["--user", "--map-root-user", "--mount", "--"])
      .arg(std::env::current_exe().unwrap())
      .args([
        "--exact",
        test,
        "--ignored",
        "--nocapture",
        "--test-threads=1",
      ])
      .env(NAMESPACE_TEST_DIR, &dir.0)
      .output();
    drop(processes);
    let output = match output {
      Ok(output) => output,
      Err(e) => {
        eprintln!("Can't run unshare, skipping: {e}");
        return;
      }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() && stdout.is_empty() {
      eprintln!("No user namespaces, skipping: {stderr}");
      return;
    }
    assert!(
      output.status.success()
        && stdout.contains("1 passed")
        && !stdout.contains("skipping")
        && !stderr.contains("skipping"),
      "{stdout}\n{stderr}"
    );
  }

  /// In the namespace of [run_in_namespace]: mounts a tmpfs over
  /// `/run`, as a container has its own, and makes [DOCKER_SECRETS]
  /// there, owned by root. The test's directory outside `/run`, or
  /// `None` (skipping) when not run there.
  pub fn tmpfs_over_run() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let Some(dir) = std::env::var_os(NAMESPACE_TEST_DIR) else {
      eprintln!("Not in a mount namespace, skipping");
      return None;
    };
    let status = std::process::Command::new("mount")
      .args(["-t", "tmpfs", "tmpfs", "/run"])
      .status()
      .unwrap();
    assert!(status.success());
    std::fs::create_dir(DOCKER_SECRETS).unwrap();
    // Root, which writes each file there whatever its mode.
    assert_eq!(std::fs::metadata(DOCKER_SECRETS).unwrap().uid(), 0);
    Some(dir.into())
  }

  /// mogh_pki's rule (4.2.1): by the components of the path, which
  /// is resolved first. Real files in a directory standing in for
  /// `/run/secrets`.
  #[test]
  fn key_files_are_told_by_their_resolved_path() {
    let dir = TestDir::new("resolves_under");
    // Resolved too: the temporary directory may be behind a symlink.
    let root = std::fs::canonicalize(&dir.0).unwrap();
    let secrets = root.join("secrets");
    let beside = root.join("secrets2");
    for dir in [&secrets, &beside] {
      std::fs::create_dir(dir).unwrap();
      std::fs::write(dir.join("key"), "").unwrap();
    }
    let link = root.join("link");
    std::os::unix::fs::symlink(secrets.join("key"), &link).unwrap();
    let dir_link = root.join("dir-link");
    std::os::unix::fs::symlink(&secrets, &dir_link).unwrap();
    let to_beside = secrets.join("to-beside");
    std::os::unix::fs::symlink(beside.join("key"), &to_beside)
      .unwrap();

    for path in [
      secrets.join("key"),
      // Followed into it.
      link,
      dir_link.join("key"),
      // No file there (yet): taken as it is.
      secrets.join("missing"),
    ] {
      assert!(resolves_under(&path, &secrets), "{path:?}");
    }
    for path in [
      beside.join("key"),
      root.join("secretsx"),
      // Followed out of it.
      to_beside,
    ] {
      assert!(!resolves_under(&path, &secrets), "{path:?}");
    }
  }
}
