use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use mogh_pki::{PkiKind, SpkiPublicKey, pq::HybridPublicKey};

/// The pin files of the `core_public_keys` `spec`: its `file:`
/// entries.
fn pin_files(spec: &[String]) -> Vec<PathBuf> {
  spec
    .iter()
    .filter_map(|entry| mogh_pki::key_spec_path(entry).ok().flatten())
    .map(PathBuf::from)
    .collect()
}

/// Where the next key of a Core key rotation in progress is pinned,
/// beside the pin file `pin`: `<pin>.next`, beside the file `pin`
/// points to (as a rotation writes the pin there, see
/// [resolve_pin_path]).
pub fn candidate_pin(pin: &Path) -> PathBuf {
  let resolved =
    std::fs::canonicalize(pin).unwrap_or_else(|_| pin.to_path_buf());
  let mut path = resolved.into_os_string();
  path.push(".next");
  PathBuf::from(path)
}

/// The key the file at `path` pins, if it holds one: in any form a
/// Core public key is given in, also with the fingerprint of its
/// ML-DSA-65 key behind it (as the Komodo Settings page shows it).
pub fn pinned_at(path: &Path) -> Option<SpkiPublicKey> {
  HybridPublicKey::from_file(PkiKind::Mutual, path)
    .ok()
    .map(|key| key.public_key)
}

/// The next keys of the Core key rotations in progress, beside the
/// pin files of `spec` ([candidate_pin]), each with its pin file:
/// accepted as well as the pins. One which doesn't load is left out,
/// with a warning: no Core logs in with it.
pub fn candidate_keys(
  spec: &[String],
) -> Vec<(PathBuf, SpkiPublicKey)> {
  pin_files(spec)
    .into_iter()
    .filter_map(|pin| {
      let candidate = candidate_pin(&pin);
      if !candidate.exists() {
        return None;
      }
      match SpkiPublicKey::from_file(PkiKind::Mutual, &candidate) {
        Ok(key) => Some((pin, key)),
        Err(e) => {
          warn!(
            "Ignoring the next Core public key at {candidate:?} | {e:#}"
          );
          None
        }
      }
    })
    .collect()
}

/// Phase 1 of a two phase Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: the Core whose key is `previous` will
/// switch to `next`. `next` is written beside the pin holding
/// `previous` ([rotation_pin], [candidate_pin]), so both are accepted
/// until the commit: a Core restarted on either key logs in. Repeated,
/// it changes nothing; the next key of an earlier rotation which wasn't
/// committed there is replaced. The pin file is returned.
///
/// When `previous` is itself the next key of an earlier rotation (the
/// Core switched to it, and its commit never arrived here), that
/// rotation is committed first ([commit_core_rotation]).
pub fn prepare_core_rotation(
  spec: &[String],
  next: &SpkiPublicKey,
  previous: &SpkiPublicKey,
) -> anyhow::Result<PathBuf> {
  if candidate_keys(spec).iter().any(|(_, key)| key == previous) {
    commit_core_rotation(spec, previous)?;
  }
  let pin = rotation_pin(spec, Some(previous))?;
  let candidate = candidate_pin(&pin);
  if pinned_at(&candidate).is_some_and(|key| key == *next) {
    return Ok(pin);
  }
  next.write_pem_sync(&candidate).with_context(|| {
    format!("Failed to write Core's next public key to {candidate:?}")
  })?;
  Ok(pin)
}

/// Phase 2 of a two phase Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: `next`, prepared beside a pin
/// ([prepare_core_rotation]), is written to that pin, and its `.next`
/// removed: the previous key is no longer accepted. Whether it changed
/// anything: a pin holding `next` already is done (a repeated commit).
/// A key neither prepared nor pinned is an error, changing nothing.
pub fn commit_core_rotation(
  spec: &[String],
  next: &SpkiPublicKey,
) -> anyhow::Result<bool> {
  let pins = pin_files(spec);
  for pin in &pins {
    let candidate = candidate_pin(pin);
    if !pinned_at(&candidate).is_some_and(|key| key == *next) {
      continue;
    }
    if !pinned_at(pin).is_some_and(|key| key == *next) {
      next.write_pem_sync(resolve_pin_path(pin)?).with_context(
        || {
          format!("Failed to write Core's new public key to {pin:?}")
        },
      )?;
    }
    remove_candidate(&candidate)?;
    return Ok(true);
  }
  if pins
    .iter()
    .any(|pin| pinned_at(pin).is_some_and(|key| key == *next))
  {
    return Ok(false);
  }
  Err(anyhow!(
    "{next} is not the next key of a Core key rotation on this Periphery (not prepared, or aborted), nor a Core public key it pins"
  ))
}

/// An aborted Core key rotation, on the pin files of the
/// `core_public_keys` `spec`: the next key `candidate` is no longer
/// accepted (its `.next` is removed). Whether one was there.
pub fn abort_core_rotation(
  spec: &[String],
  candidate: &SpkiPublicKey,
) -> anyhow::Result<bool> {
  let mut removed = false;
  for pin in pin_files(spec) {
    let path = candidate_pin(&pin);
    if pinned_at(&path).is_some_and(|key| key == *candidate) {
      remove_candidate(&path)?;
      removed = true;
    }
  }
  Ok(removed)
}

fn remove_candidate(path: &Path) -> anyhow::Result<()> {
  match std::fs::remove_file(path) {
    Ok(()) => Ok(()),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
    Err(e) => Err(e).with_context(|| {
      format!("Failed to remove the next Core public key at {path:?}")
    }),
  }
}

/// The pin file a Core key rotation writes the new key of the Core
/// whose key was `previous` to: the `file:` entry of `spec` (the
/// `core_public_keys` in use) holding `previous`. A Periphery trusting
/// several Cores (a pin file each) keeps the other Cores' pins. Only
/// when no file holds it (eg. Core was pinned in memory as the file
/// couldn't be written), the first `file:` entry which doesn't exist
/// yet: the pin of a first Core.
///
/// Without `previous` (Cores before v2.4 don't send it), only a single
/// pin file is unambiguous.
pub fn rotation_pin(
  spec: &[String],
  previous: Option<&SpkiPublicKey>,
) -> anyhow::Result<PathBuf> {
  let files = spec
    .iter()
    .filter_map(|entry| mogh_pki::key_spec_path(entry).ok().flatten())
    .map(PathBuf::from)
    .collect::<Vec<_>>();
  // Both ways out work whichever Core rotates: one with the two
  // phases (Core keeps its key when this refuses the prepare, so
  // there is no new key to add yet) and an older one (switched).
  let in_config = || {
    anyhow!(
      "This Periphery pins Core's key inline in its config ('core_public_keys'), which a Core key rotation can't update. Either move the pin to a file, which rotations update: write Core's current public key (Komodo Settings page) to <root_directory>/keys/core.pub and remove 'core_public_keys' (or set it to 'file:<path>' of another file), then restart Periphery. Or keep it inline: disable this Server in Komodo for the rotation, and once Core has its new key, put that key in 'core_public_keys', restart Periphery and enable the Server again"
    )
  };
  let Some(previous) = previous else {
    return match files.as_slice() {
      [file] => Ok(file.clone()),
      [] => Err(in_config()),
      _ => Err(anyhow!(
        "Core didn't send the key it replaces (Core before v2.4), and this Periphery pins Core keys in several files ({files:?}): upgrade Core, or add the new key to the file of this Core"
      )),
    };
  };
  if let Some(file) = files.iter().find(|file| {
    pinned_at(file).is_some_and(|pinned| pinned == *previous)
  }) {
    return Ok(file.clone());
  }
  let pinned_inline = spec
    .iter()
    .filter(|entry| {
      mogh_pki::key_spec_path(entry).is_ok_and(|path| path.is_none())
    })
    .any(|entry| {
      HybridPublicKey::parse(PkiKind::Mutual, entry)
        .is_ok_and(|pinned| pinned.public_key == *previous)
    });
  if pinned_inline {
    return Err(in_config());
  }
  files.into_iter().find(|file| !file.exists()).ok_or_else(|| {
    anyhow!(
      "None of the Core public key files of this Periphery holds the key of the Core rotating it, so it can't tell which one to update: write Core's current public key (Komodo Settings page) to the file of this Core and restart Periphery, or disable this Server in Komodo for the rotation, and once Core has its new key, put that key in the file of this Core, restart Periphery and enable the Server again"
    )
  })
}

/// Where the pin file `path` (or the file of recorded ML-DSA-65 keys)
/// is written: `path` itself while nothing is there, else the file it
/// resolves to, absolute and with every symlink followed (mogh_pki's
/// rule for key files). A pin is written through a temporary file
/// renamed over the path, which over a symlink (eg. from the config
/// directory into a volume) would replace the link with a file of its
/// own and leave the previous Core key where the link points: a
/// Periphery set up again with the link would trust the previous key.
/// A link to a file which doesn't exist is an error.
pub fn resolve_pin_path(path: &Path) -> anyhow::Result<PathBuf> {
  match std::fs::symlink_metadata(path) {
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      Ok(path.to_path_buf())
    }
    Err(e) => Err(e).with_context(|| {
      format!("Failed to read the pin file {path:?}")
    }),
    Ok(_) => std::fs::canonicalize(path).with_context(|| {
      format!(
        "Failed to resolve the pin file {path:?}: a symlink must point to an existing file"
      )
    }),
  }
}

/// Whether nothing is at `path`: the only state of a Core public key
/// file which says that no Core is pinned yet. A file which is there
/// and can't be read, or holds no key, is a pin which is damaged, and
/// a symlink (the file, or a directory above it) to what doesn't
/// exist one whose volume isn't mounted.
pub fn is_missing(path: &Path) -> bool {
  std::fs::symlink_metadata(path)
    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    && path
      .parent()
      .is_none_or(|parent| parent.is_dir() || is_missing(parent))
}

#[cfg(test)]
pub(crate) mod tests {
  use komodo_client::entities::config::periphery::PeripheryConfig;
  use mogh_pki::EncodedKeyPair;

  use super::*;
  use crate::test_dir::test_dir;

  pub fn key() -> SpkiPublicKey {
    EncodedKeyPair::generate(PkiKind::Mutual).unwrap().public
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
    let dir = test_dir("rotation_pin");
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
  }

  /// The Core keys a Periphery accepts with the pin files of `spec`
  /// (as a start, or [crate::keys::CorePublicKeys::refresh], reads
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

  /// D-K12: Periphery's Core keys through a two phase Core key
  /// rotation. Prepared, the current and the next key are accepted,
  /// so a Core (re)starting on either logs in, also after a Periphery
  /// restart (the keys are read from the files). Committed, only the
  /// new one; aborted, only the current one. Repeating a step changes
  /// nothing, and nothing is committed which wasn't prepared.
  #[test]
  fn a_core_key_rotation_prepares_then_commits_or_aborts() {
    let dir = test_dir("core_rotation_phases");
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
  }

  /// D-K12: a Periphery the commit didn't reach (eg. not connected
  /// then) still accepts the Core's new key, and the Core's next
  /// rotation, naming that key as the one it replaces, finishes the
  /// missed commit first.
  #[test]
  fn a_missed_commit_is_finished_by_the_next_rotation() {
    let dir = test_dir("core_rotation_missed");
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
  }

  /// D-K12: a Periphery trusting two Cores: a rotation prepares,
  /// commits and aborts beside the pin of the Core rotating, never
  /// the other one. An inline pin can't be prepared (the rotation is
  /// aborted, the key added in the config by hand).
  #[test]
  fn a_core_key_rotation_touches_the_rotating_core_only() {
    let dir = test_dir("core_rotation_two_cores");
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
