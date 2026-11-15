use anyhow::{Context, anyhow};
use komodo_client::entities::NoData;
use mogh_pki::{PkiKind, RotatableKeyPair, SpkiPublicKey};
use mogh_resolver::Resolve;
use periphery_client::api::keys::{
  AbortCorePublicKeyRotation, BeginPrivateKeyRotation,
  BeginPrivateKeyRotationResponse, CommitCorePublicKeyRotation,
  CommitPrivateKeyRotation, PrepareCorePublicKeyRotation,
  RotateCorePublicKey,
};

use crate::{
  config::periphery_config,
  state::{core_public_keys, periphery_keys, rotation_pin},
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
    info!(
      "Began a key rotation, the next public key: {}",
      response.next_public_key
    );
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
  ) -> anyhow::Result<NoData> {
    commit_rotation(periphery_keys(), &self.public_key)?;
    info!("New Public Key: {}", self.public_key);
    Ok(NoData {})
  }
}

/// [BeginPrivateKeyRotation] of `keys`: the next key pair is written
/// beside the key file (`<key file>.next`, mogh_pki's two phase
/// rotation), or the one a rotation which wasn't committed left there
/// is resumed (its begin's response may not have reached Core). The
/// key file, and the key in use, stay the current ones: a restart
/// before the commit logs in with the key Core has.
fn begin_rotation(
  keys: &RotatableKeyPair,
) -> anyhow::Result<BeginPrivateKeyRotationResponse> {
  if !keys.rotatable() {
    // A key given inline, which can't be rotated: its commit is
    // the key in use, which changes nothing.
    let public_key = keys.load().public.as_str().to_owned();
    return Ok(BeginPrivateKeyRotationResponse {
      next_public_key: public_key.clone(),
      public_key,
    });
  }
  finish_previous_rotation(keys)?;
  let rotation = keys.begin_rotation()?;
  Ok(BeginPrivateKeyRotationResponse {
    public_key: rotation.previous().public.as_str().to_owned(),
    next_public_key: rotation.candidate().public.as_str().to_owned(),
  })
  // Dropped uncommitted, the rotation leaves its next key in place
  // for the commit (or the next begin) to resume.
}

/// [CommitPrivateKeyRotation] of `public_key` for `keys`: switches to
/// the rotation's next key (the live key file is replaced, the key in
/// use from then on), when `public_key` is that key. Committing the
/// key in use is done already (a commit whose response didn't reach
/// Core); any other key is refused, changing nothing.
fn commit_rotation(
  keys: &RotatableKeyPair,
  public_key: &str,
) -> anyhow::Result<()> {
  let public_key =
    SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, public_key)
      .context("Invalid public key to commit")?;
  if keys.load().public != public_key {
    finish_previous_rotation(keys)?;
    let rotation = keys.begin_rotation()?;
    if rotation.candidate().public != public_key {
      return Err(anyhow!(
        "{public_key} is not the next key of this Periphery's key rotation, {}: begin the rotation again",
        rotation.candidate().public
      ));
    }
    rotation.commit()?;
  }
  // The previous key (`<key file>.old`) needs revoking nowhere: Core
  // stored the new key before the commit, and accepts it from here.
  // One which can't be removed now is by the next rotation.
  if let Err(e) = keys.finish_rotation() {
    warn!(
      "Switched to the new key, but failed to remove the previous one | {e:#}"
    );
  }
  Ok(())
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
    let public_key = SpkiPublicKey::from_maybe_pem(
      PkiKind::Mutual,
      &self.public_key,
    )
    .context("Invalid Core public key")?;
    let previous = self
      .previous_public_key
      .as_deref()
      .map(|previous| {
        SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, previous)
          .context("Invalid previous Core public key")
      })
      .transpose()?;

    // Already pinned, eg. a retried rotation.
    if core_public_keys().load().contains(&public_key) {
      return Ok(NoData {});
    }

    let spec = periphery_config()
      .core_public_keys_spec()
      .unwrap_or_default();
    let path = rotation_pin(&spec, previous.as_ref())?;
    core_public_keys().write_pin(&path, &public_key).await?;

    // Core is told if its next login wouldn't be accepted,
    // rather than answered as if it would.
    if !core_public_keys().load().contains(&public_key) {
      return Err(anyhow::anyhow!(
        "Wrote the new Core public key to {path:?}, but it isn't pinned after reloading the Core public keys"
      ));
    }

    Ok(NoData {})
  }
}

//

/// A Core public key a Core key rotation request names.
fn core_key(
  public_key: &str,
  what: &str,
) -> anyhow::Result<SpkiPublicKey> {
  SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, public_key)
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
    let previous = core_key(&self.previous_public_key, "previous")?;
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
    let next = core_key(&self.public_key, "new")?;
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
    let candidate = core_key(&self.public_key, "next")?;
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
  use mogh_pki::EncodedKeyPair;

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
    assert_eq!(begun.public_key, current.as_str());
    assert_ne!(begun.next_public_key, begun.public_key);
    assert_eq!(keys.load().public, current);
    assert_eq!(load(&spec).load().public, current);
    // Begun again (the response didn't arrive): the same next key.
    assert_eq!(
      begin_rotation(&keys).unwrap().next_public_key,
      begun.next_public_key
    );

    // Another key isn't committed.
    let other = key();
    assert!(commit_rotation(&keys, other.as_str()).is_err());
    assert_eq!(keys.load().public, current);

    commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert_eq!(keys.load().public.as_str(), begun.next_public_key);
    assert_eq!(
      load(&spec).load().public.as_str(),
      begun.next_public_key
    );
    assert!(!keys.rotation_pending());
    // Committed again (the response didn't arrive): done already.
    commit_rotation(&keys, &begun.next_public_key).unwrap();
    assert_eq!(keys.load().public.as_str(), begun.next_public_key);

    // The next rotation starts from the new key.
    let next = begin_rotation(&keys).unwrap();
    assert_eq!(next.public_key, begun.next_public_key);
    assert_ne!(next.next_public_key, begun.next_public_key);

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A Periphery restarted between the phases still holds the next
  /// key Core stored, and commits it.
  #[test]
  fn a_restart_between_the_phases_keeps_the_next_key() {
    let (dir, spec) = key_file("restart");
    let begun = begin_rotation(&load(&spec)).unwrap();
    let restarted = load(&spec);
    assert_eq!(restarted.load().public.as_str(), begun.public_key);
    commit_rotation(&restarted, &begun.next_public_key).unwrap();
    assert_eq!(
      load(&spec).load().public.as_str(),
      begun.next_public_key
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
    assert_eq!(begun.public_key, pair.public());
    assert_eq!(begun.next_public_key, pair.public());
    commit_rotation(&keys, pair.public()).unwrap();
    assert!(commit_rotation(&keys, key().as_str()).is_err());
    assert_eq!(keys.load().public.as_str(), pair.public());
  }

  fn key() -> SpkiPublicKey {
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
    assert!(prepare_core_rotation(&inline, &key(), &core_a).is_err());
    assert_eq!(candidate_keys(&inline), []);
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
