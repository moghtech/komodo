//! Who can access a key file: its owner, group and mode, and on Linux
//! its access ACL (`setfacl`) and SELinux / Smack security label.
//!
//! A rotation writes the new key to a new file and renames it onto
//! the key file (see [KeyFiles](super::KeyFiles)), so without this the
//! key file would become Core's, `0600`, dropping what the operator
//! set up (eg. a group or ACL letting a backup sidecar read it).
//! `mogh_secret_file` keeps the same when it replaces a file, but has
//! no public helper for a file written next to another one.

use std::{
  fs::{File, Metadata, OpenOptions},
  io::ErrorKind,
  os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, fchown},
  path::Path,
};

/// Gives the file at `to` (just written by Core) the owner, group,
/// mode and access control extended attributes of the file at `from`.
/// Only a regular file at `from` has them to give: a symlink there
/// (or anything else) is not followed, like `mogh_secret_file`, and
/// `to` stays as written (Core's, `0600`). The rename puts `to` where
/// the link is, not where it points, where what the target's
/// directory kept private may not be. Symlinks are not followed at
/// `to` either.
///
/// Fails when they can't be given, eg. a process which isn't root
/// can't give a file to another user, or relabeling it is not
/// permitted. Like `mogh_secret_file`, the caller then refuses to
/// replace the file rather than change who can access it ([not_permitted]
/// tells these errors apart from I/O errors).
pub fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
  #[cfg(test)]
  if tests::NOT_PERMITTED.get() {
    return Err(ErrorKind::PermissionDenied.into());
  }
  // The entry at the path itself, not following a symlink.
  let existing = std::fs::symlink_metadata(from)?;
  if !existing.is_file() {
    return Ok(());
  }
  let file = OpenOptions::new()
    .read(true)
    .custom_flags(libc::O_NOFOLLOW)
    .open(to)?;
  let created = file.metadata()?;
  copy_onto(from, &existing, &file, &created)
}

fn copy_onto(
  from: &Path,
  existing: &Metadata,
  file: &File,
  created: &Metadata,
) -> std::io::Result<()> {
  let uid =
    (created.uid() != existing.uid()).then_some(existing.uid());
  let gid =
    (created.gid() != existing.gid()).then_some(existing.gid());
  if uid.is_some() || gid.is_some() {
    fchown(file, uid, gid)?;
  }
  // Through the handle, so nothing can redirect it. The ACL before
  // the mode: an ACL's owning group entry may deny what the mode's
  // group bits (its mask) allow, which the mode alone would grant
  // meanwhile. The mode after the chown, which clears setuid /
  // setgid.
  let res = copy_access_control(from, file)
    .and_then(|()| file.set_permissions(existing.permissions()));
  if res.is_err() && uid.is_some() {
    // Given away (CAP_CHOWN), but no longer this process's to set
    // the mode / ACL of (no CAP_FOWNER): take it back, so Core can
    // still remove it.
    let _ = fchown(file, Some(created.uid()), Some(created.gid()));
  }
  res
}

/// Whether copying failed because it is not permitted (or not
/// supported), rather than eg. an I/O error.
pub fn not_permitted(e: &std::io::Error) -> bool {
  matches!(
    e.kind(),
    ErrorKind::PermissionDenied
      | ErrorKind::InvalidInput
      | ErrorKind::Unsupported
  )
}

#[cfg(target_os = "linux")]
use xattr::copy_access_control;

/// Extended attributes are only carried over on Linux.
#[cfg(not(target_os = "linux"))]
fn copy_access_control(
  _from: &Path,
  _file: &File,
) -> std::io::Result<()> {
  Ok(())
}

#[cfg(target_os = "linux")]
mod xattr {
  use std::{
    ffi::{CStr, CString},
    fs::File,
    io::ErrorKind,
    os::{fd::AsRawFd as _, unix::ffi::OsStrExt as _},
    path::Path,
  };

  /// The extended attributes which decide who can access a file,
  /// next to its owner, group and mode: the POSIX access ACL, and
  /// the SELinux / Smack security label.
  pub(super) const ACCESS_CONTROL: [&CStr; 3] = [
    c"system.posix_acl_access",
    c"security.selinux",
    c"security.SMACK64",
  ];

  /// No extended attribute value is larger (`XATTR_SIZE_MAX`).
  const MAX_VALUE_SIZE: usize = 64 * 1024;

  /// Gives `file` the [ACCESS_CONTROL] attributes of the file at
  /// `from`: sets the ones it has, and removes the ones it doesn't
  /// have which `file` got on creation (eg. an access ACL from the
  /// directory's default ACL).
  pub(super) fn copy_access_control(
    from: &Path,
    file: &File,
  ) -> std::io::Result<()> {
    let c_from = CString::new(from.as_os_str().as_bytes())
      .map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))?;
    let fd = file.as_raw_fd();
    let mut buf = vec![0u8; MAX_VALUE_SIZE];
    for name in ACCESS_CONTROL {
      // Of the entry at the path, not following a symlink, like the
      // metadata the owner, group and mode are taken from.
      // SAFETY: c_from and name are nul terminated,
      // buf is valid for writes of buf.len() bytes.
      let existing = read(name, &mut buf, |buf| unsafe {
        libc::lgetxattr(
          c_from.as_ptr(),
          name.as_ptr(),
          buf.as_mut_ptr().cast(),
          buf.len(),
        )
      })?
      .map(<[u8]>::to_vec);
      // SAFETY: fd is open (borrowed from file), name is nul
      // terminated, buf is valid for writes of buf.len() bytes.
      let current = read(name, &mut buf, |buf| unsafe {
        libc::fgetxattr(
          fd,
          name.as_ptr(),
          buf.as_mut_ptr().cast(),
          buf.len(),
        )
      })?;
      if existing.as_deref() == current {
        continue;
      }
      let res = match &existing {
        // SAFETY: fd is open (borrowed from file), name is nul
        // terminated, value is valid for reads of value.len() bytes.
        Some(value) => unsafe {
          libc::fsetxattr(
            fd,
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
          )
        },
        // SAFETY: fd is open (borrowed from file),
        // name is nul terminated.
        None => unsafe { libc::fremovexattr(fd, name.as_ptr()) },
      };
      if res != 0 {
        let action =
          if existing.is_some() { "set" } else { "remove" };
        return Err(error(
          action,
          name,
          std::io::Error::last_os_error(),
        ));
      }
    }
    Ok(())
  }

  /// Reads an extended attribute into `buf` with `get` (a getxattr
  /// call). `None` when the file doesn't have it, or its filesystem
  /// doesn't support it.
  fn read<'a>(
    name: &CStr,
    buf: &'a mut [u8],
    get: impl FnOnce(&mut [u8]) -> libc::ssize_t,
  ) -> std::io::Result<Option<&'a [u8]>> {
    let len = get(buf);
    if let Ok(len) = usize::try_from(len) {
      return Ok(Some(&buf[..len]));
    }
    let e = std::io::Error::last_os_error();
    match e.raw_os_error() {
      Some(libc::ENODATA | libc::ENOTSUP) => Ok(None),
      _ => Err(error("read", name, e)),
    }
  }

  /// The OS error `e`, of the same kind, naming the attribute.
  fn error(
    action: &str,
    name: &CStr,
    e: std::io::Error,
  ) -> std::io::Error {
    std::io::Error::new(
      e.kind(),
      format!("Failed to {action} {}: {e}", name.to_string_lossy()),
    )
  }
}

#[cfg(test)]
pub mod tests {
  use std::{cell::Cell, os::unix::fs::PermissionsExt as _};

  use super::*;

  thread_local! {
    /// Makes [copy] fail as not permitted, in this thread.
    pub static NOT_PERMITTED: Cell<bool> = const { Cell::new(false) };
  }

  pub fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
  }

  pub fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(
      path,
      std::fs::Permissions::from_mode(mode),
    )
    .unwrap();
  }

  fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "komodo-key-identity-{name}-{}",
      uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  fn write(path: &Path) {
    mogh_secret_file::write(path, "key").unwrap();
  }

  #[test]
  fn mode_is_copied() {
    let dir = scratch("mode");
    let (from, to) = (dir.join("from"), dir.join("to"));
    write(&from);
    write(&to);
    set_mode(&from, 0o640);
    assert_eq!(mode(&to), 0o600);
    copy(&from, &to).unwrap();
    assert_eq!(mode(&to), 0o640);
    std::fs::remove_dir_all(dir).unwrap();
  }

  /// Symlinks are never followed: a symlinked key file has nothing
  /// to give (its target's access may only be safe in the target's
  /// directory), the new file stays `0600`. Nor is `to` followed.
  #[test]
  fn symlinks_are_not_followed() {
    let dir = scratch("symlink");
    let (target, from, to) =
      (dir.join("target"), dir.join("from"), dir.join("to"));
    write(&target);
    set_mode(&target, 0o644);
    std::os::unix::fs::symlink(&target, &from).unwrap();
    write(&to);
    copy(&from, &to).unwrap();
    assert_eq!(mode(&to), 0o600);

    let link = dir.join("link");
    std::os::unix::fs::symlink(&to, &link).unwrap();
    assert!(copy(&target, &link).is_err());
    assert_eq!(mode(&to), 0o600);
    std::fs::remove_dir_all(dir).unwrap();
  }

  /// The group of the key file is kept (a supplementary group of
  /// this process, which it can give files to without being root).
  #[test]
  fn group_is_copied() {
    // SAFETY: getgroups with a null buffer only counts the groups,
    // then fills a buffer of that size.
    let groups = unsafe {
      let count = libc::getgroups(0, std::ptr::null_mut());
      let mut groups = vec![0; count.max(0) as usize];
      let count = libc::getgroups(count, groups.as_mut_ptr());
      groups.truncate(count.max(0) as usize);
      groups
    };
    let dir = scratch("group");
    let (from, to) = (dir.join("from"), dir.join("to"));
    write(&from);
    write(&to);
    let primary = std::fs::metadata(&to).unwrap().gid();
    let Some(&other) = groups.iter().find(|gid| **gid != primary)
    else {
      eprintln!("No supplementary group, skipping");
      std::fs::remove_dir_all(dir).unwrap();
      return;
    };
    std::os::unix::fs::chown(&from, None, Some(other)).unwrap();
    copy(&from, &to).unwrap();
    assert_eq!(std::fs::metadata(&to).unwrap().gid(), other);
    std::fs::remove_dir_all(dir).unwrap();
  }

  /// Another user's key file: root gives the new file to its owner,
  /// anyone else can't, which is refused as not permitted.
  #[test]
  fn owner_is_copied_or_refused() {
    let dir = scratch("owner");
    let (from, to) = (dir.join("from"), dir.join("to"));
    write(&from);
    write(&to);
    let root = unsafe { libc::geteuid() } == 0;
    if root {
      std::os::unix::fs::chown(&from, Some(12345), Some(12345))
        .unwrap();
      copy(&from, &to).unwrap();
      let meta = std::fs::metadata(&to).unwrap();
      assert_eq!((meta.uid(), meta.gid()), (12345, 12345));
    } else {
      // Can't make a file owned by another user: check copying onto
      // one fails as not permitted, as copying another's does.
      let other = std::fs::metadata("/").unwrap();
      if other.uid() == std::fs::metadata(&to).unwrap().uid() {
        eprintln!("/ is owned by this user, skipping");
        std::fs::remove_dir_all(dir).unwrap();
        return;
      }
      let file = OpenOptions::new().read(true).open(&to).unwrap();
      let created = file.metadata().unwrap();
      let e = copy_onto(Path::new("/"), &other, &file, &created)
        .unwrap_err();
      assert!(not_permitted(&e), "{e:?}");
      // Nothing changed.
      let meta = std::fs::metadata(&to).unwrap();
      assert_eq!(meta.uid(), created.uid());
      assert_eq!(mode(&to), 0o600);
    }
    std::fs::remove_dir_all(dir).unwrap();
  }

  #[cfg(target_os = "linux")]
  pub mod linux {
    use std::{
      ffi::{CStr, CString},
      os::unix::ffi::OsStrExt as _,
      path::Path,
    };

    use super::{super::*, mode, scratch, write};

    pub const ACL_ACCESS: &CStr = c"system.posix_acl_access";

    // POSIX ACL entry tags, and the id of the entries without one.
    const USER_OBJ: u16 = 0x01;
    const USER: u16 = 0x02;
    const GROUP_OBJ: u16 = 0x04;
    const MASK: u16 = 0x10;
    const OTHER: u16 = 0x20;
    const NO_ID: u32 = u32::MAX;

    /// `setfacl -m u:<owner>:r` on a `0600` file: a named user can
    /// read it, the owning group can't. The mode shows the mask, `0640`.
    /// The named user is the file's owner, as the id has to be mapped
    /// in the user namespace the tests run in.
    pub fn reader_acl(path: &Path) -> Vec<u8> {
      let uid = std::fs::metadata(path).unwrap().uid();
      let mut acl = 2u32.to_le_bytes().to_vec();
      for (tag, perm, id) in [
        (USER_OBJ, 6u16, NO_ID),
        (USER, 4, uid),
        (GROUP_OBJ, 0, NO_ID),
        (MASK, 4, NO_ID),
        (OTHER, 0, NO_ID),
      ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(perm.to_le_bytes());
        acl.extend(id.to_le_bytes());
      }
      acl
    }

    fn c_path(path: &Path) -> CString {
      CString::new(path.as_os_str().as_bytes()).unwrap()
    }

    pub fn get_xattr(path: &Path, name: &CStr) -> Option<Vec<u8>> {
      let path = c_path(path);
      let mut buf = vec![0u8; 64 * 1024];
      // SAFETY: path and name are nul terminated,
      // buf is valid for writes of buf.len() bytes.
      let len = unsafe {
        libc::lgetxattr(
          path.as_ptr(),
          name.as_ptr(),
          buf.as_mut_ptr().cast(),
          buf.len(),
        )
      };
      if len < 0 {
        return None;
      }
      buf.truncate(len as usize);
      Some(buf)
    }

    /// Sets the xattr. `false` when the filesystem doesn't support
    /// it, and the test is skipped.
    pub fn set_xattr(path: &Path, name: &CStr, value: &[u8]) -> bool {
      let path = c_path(path);
      // SAFETY: path and name are nul terminated,
      // value is valid for reads of value.len() bytes.
      let res = unsafe {
        libc::lsetxattr(
          path.as_ptr(),
          name.as_ptr(),
          value.as_ptr().cast(),
          value.len(),
          0,
        )
      };
      if res == 0 {
        return true;
      }
      let e = std::io::Error::last_os_error();
      eprintln!("Can't set {name:?} here, skipping: {e}");
      false
    }

    #[test]
    fn acl_is_copied() {
      let dir = scratch("acl");
      let (from, to) = (dir.join("from"), dir.join("to"));
      write(&from);
      write(&to);
      let acl = reader_acl(&from);
      if !set_xattr(&from, ACL_ACCESS, &acl) {
        std::fs::remove_dir_all(dir).unwrap();
        return;
      }
      assert_eq!(mode(&from), 0o640);
      copy(&from, &to).unwrap();
      assert_eq!(get_xattr(&to, ACL_ACCESS), Some(acl));
      assert_eq!(mode(&to), 0o640);
      std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file which got an ACL on creation (the directory's default
    /// ACL) loses it when the key file has none.
    #[test]
    fn acl_the_source_lacks_is_removed() {
      let dir = scratch("no-acl");
      let (from, to) = (dir.join("from"), dir.join("to"));
      write(&from);
      write(&to);
      let acl = reader_acl(&to);
      if !set_xattr(&to, ACL_ACCESS, &acl) {
        std::fs::remove_dir_all(dir).unwrap();
        return;
      }
      copy(&from, &to).unwrap();
      assert_eq!(get_xattr(&to, ACL_ACCESS), None);
      assert_eq!(mode(&to), 0o600);
      std::fs::remove_dir_all(dir).unwrap();
    }
  }
}
