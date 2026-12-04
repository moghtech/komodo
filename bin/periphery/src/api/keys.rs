use std::{
  collections::{HashMap, HashSet},
  path::{Path, PathBuf},
  sync::{Mutex, OnceLock},
};

use anyhow::{Context, anyhow};
use komodo_client::entities::NoData;
use mogh_pki::{
  EncodedKeyPair, PkiKind, RotatableKeyPair, pq::HybridPublicKey,
};
use mogh_resolver::Resolve;
use periphery_client::api::keys::{
  AbortCorePublicKeyRotation, BeginPrivateKeyRotation,
  BeginPrivateKeyRotationResponse, CommitCorePublicKeyRotation,
  CommitPrivateKeyRotation, CommitPrivateKeyRotationResponse,
  PrepareCorePublicKeyRotation, RotateCorePublicKey,
};

use crate::{
  config::periphery_config,
  state::{
    core_public_keys, hybrid_public_key, periphery_keys, rotation_pin,
  },
};

//

impl Resolve<crate::api::Args> for BeginPrivateKeyRotation {
  #[instrument(
    "BeginPrivateKeyRotation",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<BeginPrivateKeyRotationResponse> {
    let response = begin_rotation(periphery_keys())?;
    if response.next_public_key != response.public_key {
      info!(
        "Began a key rotation, the next public key: {}",
        response.next_public_key
      );
    }
    Ok(response)
  }
}

impl Resolve<crate::api::Args> for CommitPrivateKeyRotation {
  #[instrument(
    "CommitPrivateKeyRotation",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<CommitPrivateKeyRotationResponse> {
    let response =
      commit_rotation(periphery_keys(), &self.public_key)?;
    if response.aborted.is_none() {
      info!("New Public Key: {}", self.public_key);
    }
    Ok(response)
  }
}

/// [BeginPrivateKeyRotation] of `keys`: the next key pair is written
/// beside the key file (`<key file>.next`, mogh_pki's two phase
/// rotation), or the one a rotation which wasn't committed left there
/// is resumed (its begin's response may not have reached Core). The
/// key file, and the key in use, stay the current ones: a restart
/// before the commit logs in with the key Core has.
///
/// A key which can't be rotated is answered as such (its next key is
/// itself), with nothing written: a key given inline, and a key file
/// which can't be rotated where it is ([not_rotatable_key_file]: a
/// read-only directory, a single file mount Periphery can't write).
/// Core skips the Server then, rather than failing on it at every
/// rotation (a key file in a read-only secret mount was a key given
/// inline before v2.4, which was skipped).
///
/// Both keys are answered as Core pins them ([public_key_for_core]):
/// the next key comes with the fingerprint of its post-quantum key,
/// so Core requires both from its first login.
fn begin_rotation(
  keys: &RotatableKeyPair,
) -> anyhow::Result<BeginPrivateKeyRotationResponse> {
  // A key given inline, which can't be rotated: its commit is
  // the key in use, which changes nothing.
  let Some(path) = keys.path() else {
    return not_rotated(keys, None);
  };
  if let Some(reason) = not_rotatable_key_file(path) {
    drop_candidate(keys);
    return not_rotated(keys, Some(reason));
  }
  finish_previous_rotation(keys)?;
  let rotation = match keys.begin_rotation() {
    Ok(rotation) => rotation,
    Err(e) => {
      let Some(blocked) = blocked_write(&e) else {
        return Err(e);
      };
      let reason = format!(
        "Periphery can't write beside its key file {path:?} ({blocked}), where a key rotation writes the next key, so its key isn't rotated. Keep the key file in a directory Periphery can write to, to rotate it"
      );
      log_not_rotatable(&reason);
      return not_rotated(keys, Some(reason));
    }
  };
  Ok(BeginPrivateKeyRotationResponse {
    public_key: public_key_for_core(&rotation.previous())?,
    next_public_key: public_key_for_core(rotation.candidate())?,
    not_rotatable: None,
  })
  // Dropped uncommitted, the rotation leaves its next key in place
  // for the commit (or the next begin) to resume.
}

/// The answer to [BeginPrivateKeyRotation] for a key which isn't
/// rotated: its next key is the key in use, and `reason` says why
/// when it is a key file.
fn not_rotated(
  keys: &RotatableKeyPair,
  reason: Option<String>,
) -> anyhow::Result<BeginPrivateKeyRotationResponse> {
  let public_key = public_key_for_core(&keys.load())?;
  Ok(BeginPrivateKeyRotationResponse {
    next_public_key: public_key.clone(),
    public_key,
    not_rotatable: reason,
  })
}

/// The public key of `keys` as a key rotation tells it to Core: the
/// form Core pins ([hybrid_public_key]), `<public key>`, or
/// `<public key>.<fingerprint>` for a key with a post-quantum key.
fn public_key_for_core(
  keys: &EncodedKeyPair,
) -> anyhow::Result<String> {
  hybrid_public_key(keys).map(|public_key| public_key.to_string())
}

/// [CommitPrivateKeyRotation] of `public_key` for `keys`: switches to
/// the rotation's next key (the live key file is replaced, the key in
/// use from then on), when `public_key` is that key. Committing the
/// key in use is done already (a commit whose response didn't reach
/// Core); any other key is refused, changing nothing. `public_key`
/// is the key as [BeginPrivateKeyRotation] answered it, or the X25519
/// key alone: a fingerprint it names has to be the one of the next
/// key's post-quantum key (Core pinned it with the key).
///
/// A key file which turns out not to be replaceable at the switch
/// (one [not_rotatable_key_file] couldn't tell, eg. without a
/// `/proc/self/mountinfo`) aborts the rotation: the next key is
/// removed, Periphery keeps its key, and the answer says why, for
/// Core to drop the next key it stored. Its next rotations are
/// skipped until Periphery restarts.
fn commit_rotation(
  keys: &RotatableKeyPair,
  public_key: &str,
) -> anyhow::Result<CommitPrivateKeyRotationResponse> {
  let named = HybridPublicKey::parse(PkiKind::Mutual, public_key)
    .context("Invalid public key to commit")?;
  let public_key = named.public_key.clone();
  if keys.load().public != public_key {
    finish_previous_rotation(keys)?;
    let rotation = keys.begin_rotation()?;
    let candidate = hybrid_public_key(rotation.candidate())?;
    if candidate.public_key != public_key
      || (named.is_post_quantum() && named != candidate)
    {
      return Err(anyhow!(
        "{named} is not the next key of this Periphery's key rotation, {candidate}: begin the rotation again"
      ));
    }
    if let Err(e) = rotation.commit() {
      // Memory follows the live key file: still on the previous key,
      // the commit switched nothing.
      if keys.load().public != public_key
        && let Some(blocked) = blocked_write(&e)
        && let Some(path) = keys.path()
      {
        let reason = format!(
          "Periphery couldn't put its next key in place of its key file {path:?} ({blocked}), so its key isn't rotated: the rotation was aborted, and Periphery keeps its key. Keep the key file in a directory Periphery can write to (not a read-only single file mount), to rotate it"
        );
        drop_candidate(keys);
        uncommittable_key_files()
          .lock()
          .unwrap_or_else(|e| e.into_inner())
          .insert(path.to_path_buf(), reason.clone());
        log_not_rotatable(&reason);
        return Ok(CommitPrivateKeyRotationResponse {
          aborted: Some(reason),
        });
      }
      return Err(e);
    }
  }
  // The previous key (`<key file>.old`) needs revoking nowhere: Core
  // stored the new key before the commit, and accepts it from here.
  // One which can't be removed now is by the next rotation.
  if let Err(e) = keys.finish_rotation() {
    warn!(
      "Switched to the new key, but failed to remove the previous one | {e:#}"
    );
  }
  Ok(CommitPrivateKeyRotationResponse::default())
}

/// Why the key file at `path` (resolved) can't be rotated where it
/// is, when that is known before anything is written: its commit
/// failed since Periphery started ([commit_rotation]), or it is a
/// single file mount Periphery can't write ([unwritable_mount]).
fn not_rotatable_key_file(path: &Path) -> Option<String> {
  if let Some(reason) = uncommittable_key_files()
    .lock()
    .unwrap_or_else(|e| e.into_inner())
    .get(path)
  {
    return Some(reason.clone());
  }
  let reason = unwritable_mount(path)?;
  log_not_rotatable(&reason);
  Some(reason)
}

/// The key files whose rotation couldn't be committed, with why, kept
/// until Periphery restarts: their next rotations are skipped, rather
/// than written beside them and aborted again at every one.
fn uncommittable_key_files()
-> &'static Mutex<HashMap<PathBuf, String>> {
  static FILES: OnceLock<Mutex<HashMap<PathBuf, String>>> =
    OnceLock::new();
  FILES.get_or_init(Default::default)
}

/// Logs why a key file isn't rotated, once per reason: the daily
/// "Rotate Server Keys" asks again every day, and the answer stays
/// the same until the operator changes the mount.
fn log_not_rotatable(reason: &str) {
  static LOGGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
  let first = LOGGED
    .get_or_init(Default::default)
    .lock()
    .unwrap_or_else(|e| e.into_inner())
    .insert(reason.to_string());
  if first {
    warn!("{reason}");
  } else {
    debug!("{reason}");
  }
}

/// Removes the next key a rotation of `keys` left waiting, if any: one
/// which can't be committed (a key file found not rotatable), whose
/// public key Core drops too. Best effort, logged.
fn drop_candidate(keys: &RotatableKeyPair) {
  if !keys.candidate_waiting() {
    return;
  }
  if let Err(e) =
    keys.begin_rotation().and_then(|rotation| rotation.abort())
  {
    warn!(
      "Failed to remove the next key of a key rotation which can't be committed | {e:#}"
    );
  }
}

/// The I/O error of `e` which says a key file (or its directory) can't
/// be written where it is: read-only, not permitted, or not replaceable
/// (a mount point, another filesystem). Not a full disk or the like,
/// which a later rotation may get past.
fn blocked_write(e: &anyhow::Error) -> Option<&std::io::Error> {
  use std::io::ErrorKind;
  e.chain()
    .filter_map(|e| e.downcast_ref::<std::io::Error>())
    .find(|e| {
      matches!(
        e.kind(),
        ErrorKind::ReadOnlyFilesystem
          | ErrorKind::PermissionDenied
          | ErrorKind::ResourceBusy
          | ErrorKind::CrossesDevices
      )
    })
}

/// Why the key file at `path` (resolved) is a single file mount which
/// Periphery can't write, eg. a docker secret mounted read-only into a
/// directory which is writable. A rotation writes its next key beside
/// the key file, and then renames it onto the key file, or writes it
/// in place where that is refused (mogh_secret_file): a mount point
/// can't be renamed onto (rename(2) answers EBUSY), so a single file
/// mount which can't be opened for writing can't be switched. Found
/// before the begin, so nothing is written and Core stores no next
/// key it could never switch to.
///
/// The mount points come from `/proc/self/mountinfo`, where the kernel
/// lists every mount of this process's mount namespace, single file
/// bind mounts included (the file is the mount point), in the paths
/// this process sees. Comparing the device of the file with the one
/// of its directory wouldn't do: a file bind mounted from the same
/// filesystem has the device of its directory. Without the file (not
/// Linux), nothing is found here, and a commit which fails is aborted
/// instead ([commit_rotation]).
fn unwritable_mount(path: &Path) -> Option<String> {
  let mountinfo =
    std::fs::read_to_string("/proc/self/mountinfo").ok()?;
  if !mount_points(&mountinfo).any(|point| point == path) {
    return None;
  }
  // Opened for writing, written nothing: the file is untouched (no
  // truncate), and the error is the one an in place write would get.
  let e = std::fs::OpenOptions::new().write(true).open(path).err()?;
  Some(format!(
    "Periphery's key file {path:?} is a single file mount it can't write ({e}), so its key isn't rotated: a rotation can neither replace the file nor write it in place. Mount a directory Periphery can write to for the key file instead, to rotate it"
  ))
}

/// The mount points listed in a `/proc/self/mountinfo`: the fifth
/// field of each line, with the kernel's octal escapes (`\040` for a
/// space, ...) decoded.
fn mount_points(
  mountinfo: &str,
) -> impl Iterator<Item = PathBuf> + '_ {
  mountinfo
    .lines()
    .filter_map(|line| line.split(' ').nth(4))
    .map(unescape_mount_point)
}

/// A mountinfo path with its `\ooo` octal escapes (space, tab, line
/// break, backslash) decoded.
fn unescape_mount_point(field: &str) -> PathBuf {
  use std::os::unix::ffi::OsStringExt as _;
  let bytes = field.as_bytes();
  let mut path = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    let escaped = (bytes[i] == b'\\')
      .then(|| bytes.get(i + 1..i + 4))
      .flatten()
      .and_then(|octal| std::str::from_utf8(octal).ok())
      .and_then(|octal| u8::from_str_radix(octal, 8).ok());
    match escaped {
      Some(byte) => {
        path.push(byte);
        i += 4;
      }
      None => {
        path.push(bytes[i]);
        i += 1;
      }
    }
  }
  PathBuf::from(std::ffi::OsString::from_vec(path))
}

/// Removes the previous key a commit left (it couldn't remove it):
/// mogh_pki starts no rotation while one is waiting there.
fn finish_previous_rotation(
  keys: &RotatableKeyPair,
) -> anyhow::Result<()> {
  if keys.retired()?.is_some() {
    keys.finish_rotation()?;
  }
  Ok(())
}

//

impl Resolve<crate::api::Args> for RotateCorePublicKey {
  #[instrument(
    "RotateCorePublicKey",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    // Checked before it is pinned: a pin file which doesn't load
    // stops a Periphery server at every start.
    let public_key =
      HybridPublicKey::parse(PkiKind::Mutual, &self.public_key)
        .context("Invalid Core public key")?;
    let previous = self
      .previous_public_key
      .as_deref()
      .map(|previous| core_key(previous, "previous"))
      .transpose()?
      .map(|previous| previous.public_key);

    // Already pinned, eg. a retried rotation.
    if core_public_keys().load().contains(&public_key.public_key) {
      return Ok(NoData {});
    }

    let spec = periphery_config()
      .core_public_keys_spec()
      .unwrap_or_default();
    let path = rotation_pin(&spec, previous.as_ref())?;
    core_public_keys().write_pin(&path, &public_key).await?;

    // Core is told if its next login wouldn't be accepted,
    // rather than answered as if it would.
    if !core_public_keys().load().contains(&public_key.public_key) {
      return Err(anyhow::anyhow!(
        "Wrote the new Core public key to {path:?}, but it isn't pinned after reloading the Core public keys"
      ));
    }

    Ok(NoData {})
  }
}

//

/// A Core public key a Core key rotation request names: as Core
/// shows it, `<public key>`, or `<public key>.<fingerprint>` when
/// the key has a post-quantum key.
fn core_key(
  public_key: &str,
  what: &str,
) -> anyhow::Result<HybridPublicKey> {
  HybridPublicKey::parse(PkiKind::Mutual, public_key)
    .with_context(|| format!("Invalid {what} Core public key"))
}

impl Resolve<crate::api::Args> for PrepareCorePublicKeyRotation {
  #[instrument(
    "PrepareCorePublicKeyRotation",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    let next = core_key(&self.public_key, "next")?;
    let previous =
      core_key(&self.previous_public_key, "previous")?.public_key;
    let pin = core_public_keys()
      .prepare_rotation(&next, &previous)
      .await?;
    info!(
      "Core is rotating its key: its next public key {next} is accepted too (beside {pin:?}) until the rotation is committed"
    );
    Ok(NoData {})
  }
}

impl Resolve<crate::api::Args> for CommitCorePublicKeyRotation {
  #[instrument(
    "CommitCorePublicKeyRotation",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    let next = core_key(&self.public_key, "new")?.public_key;
    if core_public_keys().commit_rotation(&next).await? {
      info!(
        "Core switched to its new public key {next}: pinned it, the previous Core key is no longer accepted"
      );
    }
    Ok(NoData {})
  }
}

impl Resolve<crate::api::Args> for AbortCorePublicKeyRotation {
  #[instrument(
    "AbortCorePublicKeyRotation",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    let candidate = core_key(&self.public_key, "next")?.public_key;
    if core_public_keys().abort_rotation(&candidate).await? {
      info!(
        "Core aborted its key rotation: its next public key {candidate} is no longer accepted"
      );
    }
    Ok(NoData {})
  }
}

#[cfg(test)]
mod tests {
  use std::path::{Path, PathBuf};

  use komodo_client::entities::config::periphery::PeripheryConfig;
  use mogh_pki::{EncodedKeyPair, SpkiPublicKey};

  use crate::state::{
    abort_core_rotation, candidate_keys, candidate_pin,
    commit_core_rotation, prepare_core_rotation,
  };

  use super::*;

  /// A key pair in a key file of its own, as Periphery's default.
  fn key_file(name: &str) -> (PathBuf, String) {
    let dir = std::env::temp_dir().join(format!(
      "komodo-periphery-key-rotation-{}-{name}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let spec =
      format!("file:{}", dir.join("periphery.key").display());
    (dir, spec)
  }

  fn load(spec: &str) -> RotatableKeyPair {
    RotatableKeyPair::from_private_key_spec(PkiKind::Mutual, spec)
      .unwrap()
  }

  /// The X25519 key of a public key as a rotation answers it
  /// (`<public key>.<fingerprint>`).
  fn classical(public_key: &str) -> String {
    let public_key =
      HybridPublicKey::parse(PkiKind::Mutual, public_key).unwrap();
    assert!(
      public_key.is_post_quantum(),
      "a key Periphery generates has a post-quantum key"
    );
    public_key.public_key.into_inner()
  }

  /// Periphery keeps its key until the commit: a begin whose response
  /// is lost, or a Core which never commits (its database write
  /// failed), leave it logging in with the key Core has, also after
  /// a restart. The commit switches, in memory and in the key file.
  #[test]
  fn the_key_changes_only_on_the_commit() {
    let (dir, spec) = key_file("commit");
    let keys = load(&spec);
    let current = keys.load().public.clone();

    let begun = begin_rotation(&keys).unwrap();
    // Both keys as Core pins them: with the fingerprint of their
    // post-quantum key.
    assert_eq!(
      begun.public_key,
      hybrid_public_key(&keys.load()).unwrap().to_string()
    );
    assert_eq!(classical(&begun.public_key), current.as_str());
    let next_key = classical(&begun.next_public_key);
    assert_ne!(next_key, current.as_str());
    assert_eq!(keys.load().public, current);
    assert_eq!(load(&spec).load().public, current);
    // Begun again (the response didn't arrive): the same next key.
    assert_eq!(
      begin_rotation(&keys).unwrap().next_public_key,
      begun.next_public_key
    );

    // Another key isn't committed, nor the next key named with
    // another post-quantum key than its own.
    let other = key();
    assert!(commit_rotation(&keys, other.as_str()).is_err());
    let other_fingerprint = hybrid_public_key(
      &EncodedKeyPair::generate(PkiKind::Mutual).unwrap(),
    )
    .unwrap()
    .post_quantum
    .unwrap();
    assert!(
      commit_rotation(
        &keys,
        &format!("{next_key}.{other_fingerprint}")
      )
      .is_err()
    );
    assert_eq!(keys.load().public, current);
    assert_eq!(load(&spec).load().public, current);

    commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert_eq!(keys.load().public.as_str(), next_key);
    assert_eq!(load(&spec).load().public.as_str(), next_key);
    // The key Periphery switched to proves the post-quantum key
    // the begin named.
    assert_eq!(
      hybrid_public_key(&load(&spec).load()).unwrap().to_string(),
      begun.next_public_key
    );
    assert!(!keys.rotation_pending());
    // Committed again (the response didn't arrive): done already.
    commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert_eq!(keys.load().public.as_str(), next_key);

    // The next rotation starts from the new key.
    let next = begin_rotation(&keys).unwrap();
    assert_eq!(next.public_key, begun.next_public_key);
    assert_ne!(next.next_public_key, begun.next_public_key);
    // Committed by the X25519 key alone too.
    commit_rotation(&keys, &classical(&next.next_public_key))
      .unwrap();
    assert_eq!(
      keys.load().public.as_str(),
      classical(&next.next_public_key)
    );

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A Periphery restarted between the phases still holds the next
  /// key Core stored, and commits it.
  #[test]
  fn a_restart_between_the_phases_keeps_the_next_key() {
    let (dir, spec) = key_file("restart");
    let begun = begin_rotation(&load(&spec)).unwrap();
    let restarted = load(&spec);
    assert_eq!(
      restarted.load().public.as_str(),
      classical(&begun.public_key)
    );
    commit_rotation(&restarted, &begun.next_public_key).unwrap();
    assert_eq!(
      load(&spec).load().public.as_str(),
      classical(&begun.next_public_key)
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A private key given inline can't be rotated: its next key is
  /// itself, whose commit changes nothing.
  #[test]
  fn an_inline_key_is_not_rotated() {
    let pair = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let keys = load(pair.private());
    let begun = begin_rotation(&keys).unwrap();
    assert_eq!(classical(&begun.public_key), pair.public());
    assert_eq!(begun.next_public_key, begun.public_key);
    commit_rotation(&keys, pair.public()).unwrap();
    commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert!(commit_rotation(&keys, key().as_str()).is_err());
    assert_eq!(keys.load().public.as_str(), pair.public());
  }

  fn key() -> SpkiPublicKey {
    EncodedKeyPair::generate(PkiKind::Mutual).unwrap().public
  }

  /// K-C-1: the mount points of a mountinfo, its escapes decoded (a
  /// single file bind mount is listed with the file as mount point).
  #[test]
  fn mount_points_are_read_from_mountinfo() {
    let mountinfo = "\
24 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
512 498 0:52 / /run/secrets rw,nosuid - tmpfs tmpfs rw
520 498 8:1 /var/lib/keys/periphery.key /config/keys/periphery.key ro,relatime - ext4 /dev/sda1 rw
521 498 8:1 /srv/a\\040b /config/my\\040keys/back\\134slash.key ro - ext4 /dev/sda1 rw
";
    assert_eq!(
      mount_points(mountinfo).collect::<Vec<_>>(),
      [
        PathBuf::from("/"),
        PathBuf::from("/run/secrets"),
        PathBuf::from("/config/keys/periphery.key"),
        PathBuf::from("/config/my keys/back\\slash.key"),
      ]
    );
    // A lone backslash, or one before what is no octal escape, stays.
    assert_eq!(
      unescape_mount_point("/a\\b\\0x9\\"),
      PathBuf::from("/a\\b\\0x9\\")
    );
  }

  /// K-C-1: a key file in a directory Periphery can't write (a
  /// read-only secret mount) isn't rotated: the begin answers its
  /// current key as the next one with why, writes nothing, and the
  /// commit of any other key changes nothing. Before, the begin
  /// failed, and the daily "Rotate Server Keys" with it. Once the
  /// directory is writable, it rotates. Skipped as root, which writes
  /// anyway.
  #[test]
  fn a_key_file_in_a_read_only_directory_is_not_rotated() {
    use std::os::unix::fs::PermissionsExt as _;
    if unsafe { libc::geteuid() } == 0 {
      eprintln!("Running as root, which writes anyway: skipping");
      return;
    }
    let (dir, spec) = key_file("read-only-dir");
    let keys = load(&spec);
    let current = keys.load().public.clone();
    let set_mode = |mode| {
      std::fs::set_permissions(
        &dir,
        std::fs::Permissions::from_mode(mode),
      )
      .unwrap()
    };
    set_mode(0o500);
    let begun = begin_rotation(&keys);
    let entries = std::fs::read_dir(&dir)
      .unwrap()
      .map(|entry| entry.unwrap().file_name())
      .collect::<Vec<_>>();
    set_mode(0o700);
    let begun = begun.unwrap();
    assert_eq!(classical(&begun.public_key), current.as_str());
    assert_eq!(begun.next_public_key, begun.public_key);
    let reason = begun.not_rotatable.unwrap();
    assert!(reason.contains("can't write beside"), "{reason}");
    assert!(reason.contains("periphery.key"), "{reason}");
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(commit_rotation(&keys, key().as_str()).is_err());
    assert_eq!(keys.load().public, current);

    // Writable again: rotated (nothing remembered for a begin).
    let begun = begin_rotation(&keys).unwrap();
    assert!(begun.not_rotatable.is_none());
    assert_ne!(begun.next_public_key, begun.public_key);
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// The directory of [a_key_file_mount_which_cannot_be_written_is_not_rotated]
  /// in its mount namespace.
  const MOUNT_TEST_DIR: &str = "KOMODO_PERIPHERY_KEY_MOUNT_TEST_DIR";

  /// K-C-1: a key file which is a single file mount Periphery can't
  /// write (eg. a docker secret mounted read-only into a writable
  /// directory) isn't rotated. Runs
  /// [key_file_mounts_in_namespace] in a new user and mount
  /// namespace (where it can bind mount), skipped where these aren't
  /// available.
  #[test]
  fn a_key_file_mount_which_cannot_be_written_is_not_rotated() {
    let dir = std::env::temp_dir().join(format!(
      "komodo-periphery-key-mount-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let output = std::process::Command::new("unshare")
      .args(["--user", "--map-root-user", "--mount", "--"])
      .arg(std::env::current_exe().unwrap())
      .args([
        "--exact",
        "api::keys::tests::key_file_mounts_in_namespace",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
      ])
      .env(MOUNT_TEST_DIR, &dir)
      .output();
    let _ = std::fs::remove_dir_all(&dir);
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
        && !stdout.contains("skipping"),
      "{stdout}\n{stderr}"
    );
  }

  fn mount(args: &[&str]) {
    let status = std::process::Command::new("mount")
      .args(args)
      .status()
      .unwrap();
    assert!(status.success(), "mount {args:?}");
  }

  /// Run by [a_key_file_mount_which_cannot_be_written_is_not_rotated]
  /// in a mount namespace of its own:
  /// - A read-only single file mount is found before the begin:
  ///   nothing is written, the begin answers why.
  /// - A writable one rotates (written in place).
  /// - One which turns read-only after the begin (a failure only the
  ///   commit sees, as on a system without a mountinfo): the commit
  ///   aborts, removing the next key, Periphery keeps its key and
  ///   answers why, and its next rotation is skipped.
  #[test]
  #[ignore = "run in a mount namespace by a_key_file_mount_which_cannot_be_written_is_not_rotated"]
  fn key_file_mounts_in_namespace() {
    let Some(dir) = std::env::var_os(MOUNT_TEST_DIR) else {
      eprintln!("Not in a mount namespace, skipping");
      return;
    };
    let dir = PathBuf::from(dir);
    // A key file outside the directory Periphery keeps it in, bind
    // mounted onto a file there, as docker mounts a secret.
    let mounted = |name: &str, read_only: bool| {
      let source = dir.join(format!("{name}-source")).join("key");
      let target_dir = dir.join(name);
      std::fs::create_dir_all(&target_dir).unwrap();
      let target = target_dir.join("periphery.key");
      load(&format!("file:{}", source.display()));
      std::fs::write(&target, "").unwrap();
      let (source, target_path) =
        (source.display().to_string(), target.display().to_string());
      mount(&["--bind", &source, &target_path]);
      if read_only {
        mount(&["-o", "remount,bind,ro", &target_path]);
      }
      (target_dir, target_path)
    };

    // Read-only from the start.
    let (target_dir, target) = mounted("read-only", true);
    let keys = load(&format!("file:{target}"));
    let current = keys.load().public.clone();
    let begun = begin_rotation(&keys).unwrap();
    assert_eq!(classical(&begun.next_public_key), current.as_str());
    let reason = begun.not_rotatable.unwrap();
    assert!(reason.contains("single file mount"), "{reason}");
    assert_eq!(std::fs::read_dir(&target_dir).unwrap().count(), 1);

    // Writable: rotated in place.
    let (_, target) = mounted("writable", false);
    let keys = load(&format!("file:{target}"));
    let begun = begin_rotation(&keys).unwrap();
    assert!(begun.not_rotatable.is_none());
    let committed =
      commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert!(committed.aborted.is_none());
    assert_eq!(
      load(&format!("file:{target}")).load().public.as_str(),
      classical(&begun.next_public_key)
    );

    // Read-only only by the commit.
    let (target_dir, target) = mounted("read-only-later", false);
    let keys = load(&format!("file:{target}"));
    let current = keys.load().public.clone();
    let begun = begin_rotation(&keys).unwrap();
    assert!(begun.not_rotatable.is_none());
    mount(&["-o", "remount,bind,ro", &target]);
    let committed =
      commit_rotation(&keys, &begun.next_public_key).unwrap();
    let reason = committed.aborted.unwrap();
    assert!(reason.contains("aborted"), "{reason}");
    assert_eq!(keys.load().public, current);
    assert_eq!(
      load(&format!("file:{target}")).load().public,
      current
    );
    assert!(!keys.candidate_waiting());
    assert_eq!(std::fs::read_dir(&target_dir).unwrap().count(), 1);
    // The next rotation is skipped, with why, writing nothing.
    let begun = begin_rotation(&keys).unwrap();
    assert_eq!(classical(&begun.next_public_key), current.as_str());
    assert_eq!(begun.not_rotatable.as_deref(), Some(reason.as_str()));
    assert_eq!(std::fs::read_dir(&target_dir).unwrap().count(), 1);
  }

  fn file(path: &Path) -> String {
    format!("file:{}", path.display())
  }

  /// The pin files are read with pki's spec rule: whitespace around
  /// the spec or its path (a stray space in the env) is no part of
  /// the path.
  #[test]
  fn pin_files_are_read_like_pki_specs() {
    let spec = [String::from(" file: /config/keys/core.pub ")];
    assert_eq!(
      rotation_pin(&spec, None).unwrap(),
      PathBuf::from("/config/keys/core.pub")
    );
  }

  /// A Periphery trusting two Cores (a pin file each): a rotation
  /// rewrites the pin of the Core rotating, never the other one.
  #[test]
  fn a_rotation_rewrites_the_pin_of_the_rotating_core() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-rotation-pin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (core_a, core_b) = (key(), key());
    let (pin_a, pin_b) =
      (dir.join("core-a.pub"), dir.join("core-b.pub"));
    core_a.write_pem_sync(&pin_a).unwrap();
    core_b.write_pem_sync(&pin_b).unwrap();
    let spec = [file(&pin_a), file(&pin_b)];

    assert_eq!(rotation_pin(&spec, Some(&core_b)).unwrap(), pin_b);
    assert_eq!(rotation_pin(&spec, Some(&core_a)).unwrap(), pin_a);
    // An older Core, which doesn't say which key it replaces.
    assert!(rotation_pin(&spec, None).is_err());
    assert_eq!(rotation_pin(&[file(&pin_a)], None).unwrap(), pin_a);
    // A key no pin holds, with every pin file in place.
    assert!(rotation_pin(&spec, Some(&key())).is_err());

    // A Core pinned inline: its pin is the config's.
    let inline = [core_a.to_string(), file(&pin_b)];
    assert!(rotation_pin(&inline, Some(&core_a)).is_err());
    assert_eq!(rotation_pin(&inline, Some(&core_b)).unwrap(), pin_b);

    // No file holds it, and a pin file doesn't exist yet (the first
    // Core's pin, eg. kept in memory as it couldn't be written).
    let pending = dir.join("core.pub");
    let spec = [file(&pin_a), file(&pending)];
    assert_eq!(rotation_pin(&spec, Some(&core_b)).unwrap(), pending);

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// The Core keys a Periphery accepts with the pin files of `spec`
  /// (as a start, or [crate::state::CorePublicKeys::refresh], reads
  /// them): the pins, then the next keys of rotations in progress.
  fn accepted(spec: &[String]) -> Vec<SpkiPublicKey> {
    let mut keys = spec
      .iter()
      .filter_map(|entry| {
        let path = mogh_pki::key_spec_path(entry).ok().flatten()?;
        SpkiPublicKey::from_file(PkiKind::Mutual, path).ok()
      })
      .collect::<Vec<_>>();
    keys.extend(candidate_keys(spec).into_iter().map(|(_, key)| key));
    keys
  }

  fn pin_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
      "komodo-core-rotation-{}-{name}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
  }

  /// D-K12: Periphery's Core keys through a two phase Core key
  /// rotation. Prepared, the current and the next key are accepted,
  /// so a Core (re)starting on either logs in, also after a Periphery
  /// restart (the keys are read from the files). Committed, only the
  /// new one; aborted, only the current one. Repeating a step changes
  /// nothing, and nothing is committed which wasn't prepared.
  #[test]
  fn a_core_key_rotation_prepares_then_commits_or_aborts() {
    let dir = pin_dir("phases");
    let pin = dir.join("core.pub");
    let current = key();
    current.write_pem_sync(&pin).unwrap();
    let spec = [file(&pin)];
    assert_eq!(accepted(&spec), std::slice::from_ref(&current));

    let next = key();
    assert_eq!(
      prepare_core_rotation(&spec, &next, &current).unwrap(),
      pin
    );
    assert_eq!(accepted(&spec), [current.clone(), next.clone()]);
    assert_eq!(
      std::fs::read_dir(&dir).unwrap().count(),
      2,
      "the pin and its next key"
    );
    // Prepared again (the response didn't arrive): the same.
    prepare_core_rotation(&spec, &next, &current).unwrap();
    assert_eq!(accepted(&spec), [current.clone(), next.clone()]);
    // Nothing which wasn't prepared is committed.
    assert!(commit_core_rotation(&spec, &key()).is_err());
    assert_eq!(accepted(&spec), [current.clone(), next.clone()]);

    assert!(commit_core_rotation(&spec, &next).unwrap());
    assert_eq!(accepted(&spec), std::slice::from_ref(&next));
    assert!(!candidate_pin(&pin).exists());
    // Committed again (the response didn't arrive, or Core logged in
    // with the new key first): done already.
    assert!(!commit_core_rotation(&spec, &next).unwrap());
    assert_eq!(accepted(&spec), std::slice::from_ref(&next));

    // The next rotation, aborted: back to the key in use.
    let aborted = key();
    prepare_core_rotation(&spec, &aborted, &next).unwrap();
    assert_eq!(accepted(&spec), [next.clone(), aborted.clone()]);
    assert!(abort_core_rotation(&spec, &aborted).unwrap());
    assert_eq!(accepted(&spec), std::slice::from_ref(&next));
    assert!(!abort_core_rotation(&spec, &aborted).unwrap());
    // An abort of another key leaves a prepared one alone.
    let prepared = key();
    prepare_core_rotation(&spec, &prepared, &next).unwrap();
    assert!(!abort_core_rotation(&spec, &key()).unwrap());
    assert_eq!(accepted(&spec), [next.clone(), prepared.clone()]);
    // A later prepare replaces a next key left there.
    let replacing = key();
    prepare_core_rotation(&spec, &replacing, &next).unwrap();
    assert_eq!(accepted(&spec), [next, replacing]);

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// D-K12: a Periphery the commit didn't reach (eg. not connected
  /// then) still accepts the Core's new key, and the Core's next
  /// rotation, naming that key as the one it replaces, finishes the
  /// missed commit first.
  #[test]
  fn a_missed_commit_is_finished_by_the_next_rotation() {
    let dir = pin_dir("missed");
    let pin = dir.join("core.pub");
    let (current, first, second) = (key(), key(), key());
    current.write_pem_sync(&pin).unwrap();
    let spec = [file(&pin)];
    prepare_core_rotation(&spec, &first, &current).unwrap();
    // Core committed `first`, the commit never arrived.
    assert!(accepted(&spec).contains(&first));

    prepare_core_rotation(&spec, &second, &first).unwrap();
    assert_eq!(accepted(&spec), [first.clone(), second.clone()]);
    assert_eq!(
      SpkiPublicKey::from_file(PkiKind::Mutual, &pin).unwrap(),
      first
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// D-K12: a Periphery trusting two Cores: a rotation prepares,
  /// commits and aborts beside the pin of the Core rotating, never
  /// the other one. An inline pin can't be prepared (the rotation is
  /// aborted, the key added in the config by hand).
  #[test]
  fn a_core_key_rotation_touches_the_rotating_core_only() {
    let dir = pin_dir("two-cores");
    let (core_a, core_b) = (key(), key());
    let (pin_a, pin_b) =
      (dir.join("core-a.pub"), dir.join("core-b.pub"));
    core_a.write_pem_sync(&pin_a).unwrap();
    core_b.write_pem_sync(&pin_b).unwrap();
    let spec = [file(&pin_a), file(&pin_b)];
    let next_b = key();
    assert_eq!(
      prepare_core_rotation(&spec, &next_b, &core_b).unwrap(),
      pin_b
    );
    assert!(!candidate_pin(&pin_a).exists());
    assert!(commit_core_rotation(&spec, &next_b).unwrap());
    assert_eq!(accepted(&spec), [core_a.clone(), next_b.clone()]);

    let inline = [core_a.to_string(), file(&pin_b)];
    let e = prepare_core_rotation(&inline, &key(), &core_a)
      .unwrap_err()
      .to_string();
    assert_eq!(candidate_keys(&inline), []);
    // K-C-4: the ways out which work, never a new key to add while
    // the rotation is aborted (Core keeps its key, there is none).
    for says in [
      "inline",
      "<root_directory>/keys/core.pub",
      "'file:<path>'",
      "disable this Server",
      "once Core has its new key",
      "enable the Server again",
    ] {
      assert!(e.contains(says), "{e}");
    }
    assert!(!e.contains("add the new key"), "{e}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// The default pin, of a Periphery without 'core_public_keys'.
  #[test]
  fn the_default_pin_is_rotated() {
    let outbound = PeripheryConfig {
      core_addresses: vec![String::from("wss://komodo.example.com")],
      root_directory: PathBuf::from("/nonexistent/komodo"),
      ..Default::default()
    };
    let spec = outbound.core_public_keys_spec().unwrap();
    assert_eq!(
      rotation_pin(&spec, Some(&key())).unwrap(),
      PathBuf::from("/nonexistent/komodo/keys/core.pub")
    );
    assert_eq!(
      rotation_pin(&spec, None).unwrap(),
      PathBuf::from("/nonexistent/komodo/keys/core.pub")
    );
  }
}
