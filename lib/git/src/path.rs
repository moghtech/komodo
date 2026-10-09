//! Keeps user given file paths inside the directory they
//! are relative to.
//!
//! Stack, Build and Sync file paths are user input, joined onto a
//! directory Core manages (a repo clone, or a Sync's directory on
//! the Core host). An absolute path or `..` leaves that directory,
//! as does a symlink committed to a repo. Reading through one would
//! return files on the Core host (the encryption key, the Core
//! config) to anyone who can read the resource, and writing through
//! one would overwrite them. `.git` holds the hooks / config which
//! git runs on the next command (and, in clones made before the git
//! token moved out of the remote url, the token), so it is off
//! limits as well.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, anyhow};

/// Joins the user given `path` onto `root`, and returns it for
/// reading only if it stays inside `root`, outside any `.git`.
/// Symlinks are followed, and the resolved path is returned.
///
/// A missing path resolves its nearest existing ancestor (reading
/// it fails). An existing entry which can't be resolved is rejected:
/// a dangling symlink, or a link which opens without pointing to a
/// path, like `/proc/self/fd/1` pointing to a pipe.
///
/// If `root` itself doesn't exist, the path is returned as joined.
pub fn contained_path(
  root: &Path,
  path: impl AsRef<Path>,
) -> anyhow::Result<PathBuf> {
  let path = path.as_ref();
  let root = normalize(root);
  let full_path = normalize(&root.join(path));
  // Check the path as given first, before touching the filesystem,
  // so the error doesn't show whether a path outside `root` exists.
  check_contained(path, &full_path, &root)?;
  let real_root = match root.canonicalize() {
    Ok(real_root) => real_root,
    // Nothing below a missing root exists to be read.
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      return Ok(full_path);
    }
    Err(e) => {
      return Err(
        anyhow::Error::from(e)
          .context(format!("Failed to resolve {root:?}")),
      );
    }
  };
  // Then check where it really points, following symlinks.
  let real = resolve_existing(&full_path)?;
  check_contained(path, &real, &real_root)?;
  Ok(real)
}

/// Joins the user given `path` onto `root`, and returns it for
/// writing only if the write lands inside `root`, outside any `.git`.
///
/// The file, and any of its parent directories, may not exist yet.
/// The nearest existing ancestor is resolved, following symlinks, and
/// the missing rest is appended to it, so a symlinked directory can't
/// carry the write outside `root`. An existing file which is a symlink
/// is resolved as well, and the resolved path is returned: the write
/// goes to the file it points to, which must also be inside `root`.
/// A symlink which can't be resolved is rejected.
///
/// If `root` itself doesn't exist yet, nothing below it can be a
/// symlink, and only the path as given is checked.
pub fn contained_write_path(
  root: &Path,
  path: impl AsRef<Path>,
) -> anyhow::Result<PathBuf> {
  let path = path.as_ref();
  let root = normalize(root);
  let full_path = normalize(&root.join(path));
  check_contained(path, &full_path, &root)?;
  if full_path == root {
    return Err(anyhow!("Path {path:?} does not point to a file"));
  }
  let real_root = match root.canonicalize() {
    Ok(real_root) => real_root,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      return Ok(full_path);
    }
    Err(e) => {
      return Err(
        anyhow::Error::from(e)
          .context(format!("Failed to resolve {root:?}")),
      );
    }
  };
  let real = resolve_existing(&full_path)?;
  check_contained(path, &real, &real_root)?;
  Ok(real)
}

/// Resolves the longest existing ancestor of `path` (which may be
/// `path` itself), following symlinks, and appends the missing rest.
/// `path` must be normalized, without any `.` or `..`.
fn resolve_existing(path: &Path) -> anyhow::Result<PathBuf> {
  let mut existing = path;
  let mut missing = Vec::new();
  loop {
    // 'symlink_metadata' so a dangling symlink counts
    // as existing, and fails to resolve below.
    match existing.symlink_metadata() {
      Ok(_) => break,
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
        let (Some(name), Some(parent)) =
          (existing.file_name(), existing.parent())
        else {
          return Err(anyhow!("No part of {path:?} exists"));
        };
        missing.push(name);
        existing = parent;
      }
      Err(e) => {
        return Err(
          anyhow::Error::from(e)
            .context(format!("Failed to read {existing:?}")),
        );
      }
    }
  }
  let mut real = existing
    .canonicalize()
    .with_context(|| format!("Failed to resolve {existing:?}"))?;
  real.extend(missing.into_iter().rev());
  Ok(real)
}

fn check_contained(
  path: &Path,
  full_path: &Path,
  root: &Path,
) -> anyhow::Result<()> {
  let relative = full_path.strip_prefix(root).map_err(|_| {
    anyhow!("Path {path:?} is outside of the allowed directory")
  })?;
  if relative
    .components()
    .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
  {
    return Err(anyhow!(
      "Path {path:?} is inside a '.git' directory"
    ));
  }
  Ok(())
}

/// Resolves `.` and `..` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
  let mut res = PathBuf::new();
  for component in path.components() {
    match component {
      Component::CurDir => {}
      Component::ParentDir => match res.components().next_back() {
        Some(Component::Normal(_)) => {
          res.pop();
        }
        // '..' at the root stays at the root.
        Some(Component::RootDir | Component::Prefix(_)) => {}
        // A relative path keeps going up.
        _ => res.push(".."),
      },
      component => res.push(component),
    }
  }
  res
}

#[cfg(all(test, unix))]
mod tests {
  use std::{fs, os::unix::fs::symlink};

  use super::*;

  /// Sets up under a fresh temp dir:
  ///
  /// ```text
  /// base/
  ///   secret
  ///   outside/
  ///   repo/            <- the root
  ///     compose.yaml
  ///     in.yaml        -> repo/compose.yaml
  ///     out.yaml       -> base/secret
  ///     dangling.yaml  -> base/missing
  ///     git-link       -> repo/.git
  ///     .git/config
  ///     dir/
  ///       up           -> base
  ///       outside      -> base/outside
  ///       inside       -> repo/dir
  /// ```
  ///
  /// Returns (base, root).
  fn setup(name: &str) -> (PathBuf, PathBuf) {
    let base = std::env::temp_dir().join(format!(
      "komodo-contained-{name}-{}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("repo");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(base.join("outside")).unwrap();
    fs::write(root.join("compose.yaml"), "").unwrap();
    fs::write(root.join(".git/config"), "").unwrap();
    fs::write(base.join("secret"), "").unwrap();
    symlink(base.join("secret"), root.join("out.yaml")).unwrap();
    symlink(root.join("compose.yaml"), root.join("in.yaml")).unwrap();
    symlink(base.join("missing"), root.join("dangling.yaml"))
      .unwrap();
    symlink(root.join(".git"), root.join("git-link")).unwrap();
    symlink(&base, root.join("dir/up")).unwrap();
    symlink(base.join("outside"), root.join("dir/outside")).unwrap();
    symlink(root.join("dir"), root.join("dir/inside")).unwrap();
    (base, root)
  }

  #[test]
  fn contained_path_stays_inside_root() {
    let (base, root) = setup("read");

    let real_root = root.canonicalize().unwrap();
    for (inside, expected) in [
      ("compose.yaml", "compose.yaml"),
      ("./dir/../compose.yaml", "compose.yaml"),
      ("in.yaml", "compose.yaml"),
      ("missing.yaml", "missing.yaml"),
      ("dir/missing.yaml", "dir/missing.yaml"),
      ("dir/inside/missing.yaml", "dir/missing.yaml"),
      ("dir/inside", "dir"),
      ("", ""),
      (".", ""),
    ] {
      assert_eq!(
        contained_path(&root, inside).unwrap(),
        real_root.join(expected),
        "{inside}"
      );
    }
    let absolute = base.join("secret");
    for outside in [
      Path::new("../secret"),
      Path::new("dir/../../secret"),
      Path::new("../missing"),
      &absolute,
      Path::new("out.yaml"),
      Path::new("dir/up/secret"),
      // Missing files below a symlink out of the root.
      Path::new("dir/up/missing"),
      Path::new("dir/outside/missing.yaml"),
      // An existing entry which can't be resolved.
      Path::new("dangling.yaml"),
      Path::new(".git/config"),
      Path::new("dir/../.GIT/config"),
      Path::new("git-link/config"),
    ] {
      assert!(contained_path(&root, outside).is_err(), "{outside:?}");
    }

    fs::remove_dir_all(&base).unwrap();
  }

  /// A '/proc/self/fd' link to a pipe or socket opens (and a read
  /// from Core's own stdout pipe blocks), but has no path to resolve.
  #[cfg(target_os = "linux")]
  #[test]
  fn contained_path_rejects_unresolvable_links() {
    use std::os::{fd::AsRawFd, unix::net::UnixDatagram};

    let (base, root) = setup("proc");
    let socket = UnixDatagram::unbound().unwrap();
    let link = format!("/proc/self/fd/{}", socket.as_raw_fd());
    symlink(&link, root.join("proc.yaml")).unwrap();
    // The link itself opens fine.
    assert!(fs::metadata(root.join("proc.yaml")).is_ok());

    assert!(contained_path(&root, "proc.yaml").is_err());
    assert!(contained_write_path(&root, "proc.yaml").is_err());

    fs::remove_dir_all(&base).unwrap();
  }

  #[test]
  fn contained_path_with_missing_root() {
    let root = std::env::temp_dir().join(format!(
      "komodo-contained-read-missing-{}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);

    assert_eq!(
      contained_path(&root, "./dir/../compose.yaml").unwrap(),
      root.join("compose.yaml")
    );
    for outside in ["../secret", "/etc/passwd", ".git/config"] {
      assert!(contained_path(&root, outside).is_err(), "{outside}");
    }
  }

  #[test]
  fn contained_write_path_stays_inside_root() {
    let (base, root) = setup("write");
    let real_root = root.canonicalize().unwrap();

    for (inside, expected) in [
      ("compose.yaml", "compose.yaml"),
      ("./dir/../compose.yaml", "compose.yaml"),
      // The write goes to the file the symlink points to.
      ("in.yaml", "compose.yaml"),
      ("new.yaml", "new.yaml"),
      ("new/nested/compose.yaml", "new/nested/compose.yaml"),
      ("dir/new.yaml", "dir/new.yaml"),
      // Symlinked directories inside the root are resolved.
      ("dir/inside/new.yaml", "dir/new.yaml"),
      ("dir/inside/new/compose.yaml", "dir/new/compose.yaml"),
    ] {
      assert_eq!(
        contained_write_path(&root, inside).unwrap(),
        real_root.join(expected),
        "{inside}"
      );
    }

    let absolute = base.join("secret");
    for outside in [
      Path::new("../secret"),
      Path::new("dir/../../secret"),
      Path::new("../new.yaml"),
      &absolute,
      // An existing symlink to a file outside.
      Path::new("out.yaml"),
      // A symlink which can't be resolved.
      Path::new("dangling.yaml"),
      // A symlinked parent directory outside,
      // for both existing and new files.
      Path::new("dir/up/secret"),
      Path::new("dir/up/new.yaml"),
      Path::new("dir/outside/new.yaml"),
      Path::new("dir/outside/new/nested.yaml"),
      Path::new(".git/config"),
      Path::new(".git/hooks/pre-commit"),
      Path::new("dir/../.GIT/new"),
      Path::new("git-link/config"),
      Path::new("git-link/hooks/pre-commit"),
      // The root itself is not a file.
      Path::new(""),
      Path::new("dir/.."),
    ] {
      assert!(
        contained_write_path(&root, outside).is_err(),
        "{outside:?}"
      );
    }
    // Nothing was created outside.
    assert!(!base.join("new.yaml").exists());
    assert!(
      fs::read_dir(base.join("outside")).unwrap().next().is_none()
    );

    fs::remove_dir_all(&base).unwrap();
  }

  #[test]
  fn contained_write_path_with_missing_root() {
    let root = std::env::temp_dir().join(format!(
      "komodo-contained-missing-{}",
      std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);

    assert_eq!(
      contained_write_path(&root, "./dir/../compose.yaml").unwrap(),
      root.join("compose.yaml")
    );
    for outside in ["../secret", "/etc/passwd", ".git/config", ""] {
      assert!(
        contained_write_path(&root, outside).is_err(),
        "{outside}"
      );
    }
  }
}
