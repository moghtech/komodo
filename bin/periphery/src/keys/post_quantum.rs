use std::{
  path::{Path, PathBuf},
  sync::Arc,
};

use anyhow::Context;
use arc_swap::ArcSwap;
use komodo_client::entities::config::periphery::PeripheryConfig;
use mogh_pki::{
  PkiKind, SpkiPublicKey,
  pq::{HybridPublicKey, PqFingerprint},
};

use super::pins::{is_missing, resolve_pin_path};

/// The ML-DSA-65 key pinned for a Core key ([PostQuantumPins]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostQuantumPin {
  /// The fingerprint of the ML-DSA-65 public key.
  pub fingerprint: PqFingerprint,
  /// Where the operator gave it with the Core key
  /// (`<public key>.<fingerprint>`). `None` for one this Periphery
  /// recorded, when Core proved it.
  pub given: Option<GivenIn>,
}

/// Where the operator gave a Core key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GivenIn {
  /// In 'core_public_keys' itself.
  Config,
  /// In this pin file.
  File(PathBuf),
}

/// As an error names the place to change it.
impl std::fmt::Display for GivenIn {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      GivenIn::Config => {
        f.write_str("'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS)")
      }
      GivenIn::File(path) => {
        write!(f, "{path:?} on the Periphery host")
      }
    }
  }
}

/// Where a Periphery keeps the ML-DSA-65 keys it recorded for Core
/// keys ([PostQuantumPins]): `keys/core.pq` in its root directory,
/// beside the default Core public key pin.
pub fn post_quantum_pins_path(config: &PeripheryConfig) -> PathBuf {
  config.root_directory.join("keys/core.pq")
}

/// The ML-DSA-65 keys pinned for Core keys, each by its fingerprint.
///
/// A Core public key (X25519) is pinned as before v2.4: in
/// 'core_public_keys', or in a pin file which the first Core to
/// connect, or a Core key rotation, writes. A Core from v2.4 on also
/// proves an ML-DSA-65 key in its login. The first time a pinned
/// Core does, that key is recorded here, and from then on this Core
/// has to prove both: whoever computes its X25519 private key from
/// the public key some day doesn't log in as Core.
///
/// The recorded keys are kept in a file of their own, a line each
/// (`<public key>.<fingerprint>`), so the pin files stay what a
/// Periphery before v2.4 reads. A key given with its fingerprint by
/// the operator (in 'core_public_keys' or in a pin file) is pinned
/// with it from the start, and wins over a recorded one.
///
/// To accept a Core which no longer has the ML-DSA-65 key recorded
/// for its key (its key file replaced by one without, or Core back
/// on a version before v2.4): remove its line from the file and
/// restart Periphery.
pub struct PostQuantumPins {
  path: PathBuf,
  /// Given by the operator with the key, and where.
  given: ArcSwap<Vec<(HybridPublicKey, GivenIn)>>,
  /// Recorded by this Periphery.
  recorded: std::sync::Mutex<RecordedPins>,
}

#[derive(Default)]
struct RecordedPins {
  /// The keys which count: what the file holds, and what couldn't
  /// be written to it (kept until Periphery restarts).
  pins: Vec<HybridPublicKey>,
  /// What the file held when it was last read or written. Other
  /// than `pins` while a write failed: what the file holds on top
  /// of this the next time it is read was put there by somebody
  /// else.
  file: Vec<HybridPublicKey>,
}

impl RecordedPins {
  /// Whether the file is behind what is recorded (a write failed).
  fn unwritten(&self) -> bool {
    self.pins.len() != self.file.len()
      || self.pins.iter().any(|pin| !self.file.contains(pin))
  }
}

impl PostQuantumPins {
  /// The keys recorded in the file at `path`. An error when the
  /// file is there and can't be read ([read_post_quantum_pins]).
  pub fn new(path: PathBuf) -> anyhow::Result<PostQuantumPins> {
    let pins = read_post_quantum_pins(&path)?;
    Ok(PostQuantumPins {
      recorded: std::sync::Mutex::new(RecordedPins {
        file: pins.clone(),
        pins,
      }),
      path,
      given: Default::default(),
    })
  }

  /// The file the recorded keys are kept in.
  pub fn path(&self) -> &Path {
    &self.path
  }

  fn recorded(&self) -> std::sync::MutexGuard<'_, RecordedPins> {
    self.recorded.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The ML-DSA-65 key pinned for the Core key `public_key`.
  pub fn pinned(
    &self,
    public_key: &SpkiPublicKey,
  ) -> Option<PostQuantumPin> {
    let of_key = |pin: &HybridPublicKey, given: Option<&GivenIn>| {
      if pin.public_key != *public_key {
        return None;
      }
      Some(PostQuantumPin {
        fingerprint: pin.post_quantum.clone()?,
        given: given.cloned(),
      })
    };
    self
      .given
      .load()
      .iter()
      .find_map(|(pin, given_in)| of_key(pin, Some(given_in)))
      .or_else(|| {
        self
          .recorded()
          .pins
          .iter()
          .find_map(|pin| of_key(pin, None))
      })
  }

  /// Takes the keys given by the operator as they are now, and what
  /// the file holds now ([Self::take_file]). A file which can't be
  /// read is logged: what was recorded stays.
  pub fn reload(&self, given: Vec<(HybridPublicKey, GivenIn)>) {
    self.given.store(Arc::new(given));
    if let Err(e) = self.take_file(&mut self.recorded()) {
      error!(
        "{e:#} | The post-quantum keys recorded before stay pinned"
      );
    }
  }

  /// Takes what the file holds now. Lines are added to it while
  /// Periphery runs (the install script adds the keys it is given),
  /// and count like the ones Periphery wrote: what changed in the
  /// file since it was last read or written goes before what is
  /// recorded. The rest stays as recorded, also what couldn't be
  /// written. An error when the file can't be read, which changes
  /// nothing.
  fn take_file(
    &self,
    recorded: &mut RecordedPins,
  ) -> anyhow::Result<()> {
    let file = read_post_quantum_pins(&self.path)?;
    for line in &file {
      if recorded.file.contains(line) {
        continue;
      }
      // Added to the file, or changed in it.
      match recorded
        .pins
        .iter_mut()
        .find(|pin| pin.public_key == line.public_key)
      {
        Some(pin) => *pin = line.clone(),
        None => recorded.pins.push(line.clone()),
      }
    }
    // Removed from the file.
    let RecordedPins { pins, file: before } = recorded;
    for line in before.iter() {
      if !file.iter().any(|now| now.public_key == line.public_key) {
        pins.retain(|pin| pin != line);
      }
    }
    recorded.file = file;
    Ok(())
  }

  /// Records the ML-DSA-65 key of `key` for its public key, unless
  /// one is recorded for it already: see [Self::write]. A file which
  /// can't be written is logged, and the key stays pinned in memory
  /// until Periphery restarts.
  pub fn record(
    &self,
    key: &HybridPublicKey,
  ) -> anyhow::Result<bool> {
    self.write(key, false, false)
  }

  /// Records the ML-DSA-65 key of `key` for its public key, in place
  /// of one recorded for it before: see [Self::write]. A file which
  /// can't be written is logged, and the key stays pinned in memory
  /// until Periphery restarts.
  pub fn replace(
    &self,
    key: &HybridPublicKey,
  ) -> anyhow::Result<bool> {
    self.write(key, true, false)
  }

  /// Records the ML-DSA-65 key of `key` for its public key
  /// ([Self::write]; in place of one recorded for it before when
  /// `replace`), for a key which is not to be accepted before its
  /// ML-DSA-65 key is in the file: an error when the file can't be
  /// written, and nothing is recorded then.
  pub fn pin_in_file(
    &self,
    key: &HybridPublicKey,
    replace: bool,
  ) -> anyhow::Result<()> {
    self.write(key, replace, true).map(|_| ())
  }

  /// Records the ML-DSA-65 key of `key` for its public key, on what
  /// the file holds now ([Self::take_file]). Whether it changed what
  /// is recorded: a key without one records nothing and leaves what
  /// is recorded, and so does a key which has another one recorded,
  /// unless `replace`.
  ///
  /// An error when the file can't be read: nothing is recorded,
  /// what the file holds for the key being unknown (also for a key
  /// without an ML-DSA-65 key). A file which can't be written keeps
  /// the key pinned in memory, with a warning, unless `in_file`:
  /// then what was recorded stays as it was, and the error says
  /// that the file doesn't hold what is recorded for the key.
  fn write(
    &self,
    key: &HybridPublicKey,
    replace: bool,
    in_file: bool,
  ) -> anyhow::Result<bool> {
    let mut recorded = self.recorded();
    self.take_file(&mut recorded)?;
    if !key.is_post_quantum() {
      return Ok(false);
    }
    let before = recorded.pins.clone();
    let changed = match recorded
      .pins
      .iter_mut()
      .find(|pin| pin.public_key == key.public_key)
    {
      Some(pin) if *pin == *key => false,
      Some(_) if !replace => false,
      Some(pin) => {
        *pin = key.clone();
        true
      }
      None => {
        recorded.pins.push(key.clone());
        true
      }
    };
    // Also what an earlier write left behind.
    if !recorded.unwritten() {
      return Ok(changed);
    }
    let Err(e) = self.persist(&mut recorded) else {
      return Ok(changed);
    };
    let in_the_file = recorded
      .pins
      .iter()
      .find(|pin| pin.public_key == key.public_key)
      .is_some_and(|pin| recorded.file.contains(pin));
    if in_file && !in_the_file {
      recorded.pins = before;
      return Err(e.context(format!(
        "Failed to write the post-quantum key of the Core public key {} to {:?}, and the key isn't accepted without it there",
        key.public_key, self.path
      )));
    }
    warn!(
      "Failed to write the post-quantum keys pinned for Core to {:?}: they stay pinned until Periphery restarts | {e:#}",
      self.path
    );
    Ok(changed)
  }

  /// Drops what is recorded for the Core key `public_key`, on what
  /// the file holds now ([Self::take_file]). A file which can't be
  /// read is logged, and nothing is dropped.
  pub fn forget(&self, public_key: &SpkiPublicKey) {
    let mut recorded = self.recorded();
    if let Err(e) = self.take_file(&mut recorded) {
      warn!(
        "Failed to drop the post-quantum key recorded for the Core public key {public_key}, which is no longer accepted | {e:#}"
      );
      return;
    }
    recorded.pins.retain(|pin| pin.public_key != *public_key);
    if recorded.unwritten()
      && let Err(e) = self.persist(&mut recorded)
    {
      warn!(
        "Failed to write the post-quantum keys pinned for Core to {:?}: the one of {public_key} is dropped until Periphery restarts | {e:#}",
        self.path
      );
    }
  }

  /// Writes the recorded keys to the file. When it fails, they stay
  /// as they are in memory, and the file as it was.
  fn persist(
    &self,
    recorded: &mut RecordedPins,
  ) -> anyhow::Result<()> {
    write_post_quantum_pins(&self.path, &recorded.pins)?;
    recorded.file = recorded.pins.clone();
    Ok(())
  }
}

/// A fingerprint no post-quantum key has (32 zero bytes): what a
/// Core key is pinned to by a line whose fingerprint doesn't read
/// ([read_post_quantum_pins]).
fn unprovable_fingerprint() -> PqFingerprint {
  PqFingerprint::parse("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
    .expect("32 zero bytes in base64")
}

/// The ML-DSA-65 keys recorded in the file at `path`
/// ([parse_post_quantum_pins]). No file ([is_missing]) is none
/// recorded. A file which is there and can't be read is an error: the
/// Cores it pins a key for would be accepted without.
fn read_post_quantum_pins(
  path: &Path,
) -> anyhow::Result<Vec<HybridPublicKey>> {
  // Looked at first: a file which is created in between is read.
  let missing = is_missing(path);
  match std::fs::read_to_string(path) {
    Ok(contents) => Ok(parse_post_quantum_pins(path, &contents)),
    Err(e)
      if missing && e.kind() == std::io::ErrorKind::NotFound =>
    {
      Ok(Vec::new())
    }
    Err(e) => Err(e).with_context(|| {
      format!(
        "Failed to read the post-quantum keys pinned for Core at {path:?}. Fix the file (its permissions, the file a symlink points to, or its contents: text, a <public key>.<fingerprint> on each line), or remove it, and Periphery pins the post-quantum key each Core proves next"
      )
    }),
  }
}

/// The ML-DSA-65 keys recorded in the `contents` of the file at
/// `path`: a `<public key>.<fingerprint>` on each line, of which the
/// first one of a public key counts.
///
/// A line which starts with a public key, followed by something
/// which is no fingerprint, keeps that key pinned: to a fingerprint
/// no key has ([unprovable_fingerprint]), so no Core logs in with it
/// until the line is corrected. Left out, the next Core to prove
/// that public key would have any post-quantum key pinned. The other
/// lines which pin nothing are left out, with a warning: a public
/// key alone, and what starts with no public key.
fn parse_post_quantum_pins(
  path: &Path,
  contents: &str,
) -> Vec<HybridPublicKey> {
  let mut pins = Vec::<HybridPublicKey>::new();
  for line in contents.lines().map(str::trim) {
    if line.is_empty() || line.starts_with('#') {
      continue;
    }
    let pin = match HybridPublicKey::parse(PkiKind::Mutual, line) {
      Ok(pin) => pin,
      Err(e) => match leading_public_key(line) {
        Some(public_key) => HybridPublicKey {
          public_key,
          post_quantum: Some(unprovable_fingerprint()),
        },
        None => {
          warn!(
            "Ignoring a line of {path:?} which is no key | {e:#}"
          );
          continue;
        }
      },
    };
    if !pin.is_post_quantum()
      || pins.iter().any(|p| p.public_key == pin.public_key)
    {
      warn!(
        "Ignoring a line of {path:?} which pins no post-quantum key, or one for a key an earlier line has: {line}"
      );
      continue;
    }
    if pin.post_quantum == Some(unprovable_fingerprint()) {
      error!(
        "The line `{line}` of {path:?} pins a Core public key to no post-quantum key a Core can prove: what follows the public key is no fingerprint (or the one no key has). No Core logs in with this public key until the line is corrected (<public key>.<fingerprint>, as the Komodo Settings page shows Core's key) or removed, and Periphery restarted"
      );
    }
    pins.push(pin);
  }
  pins
}

/// The Core public key a line of the file of recorded ML-DSA-65
/// keys starts with: its leading base64 characters, when they are
/// one.
fn leading_public_key(line: &str) -> Option<SpkiPublicKey> {
  let end = line
    .find(|c: char| !c.is_ascii_alphanumeric() && !"+/=".contains(c))
    .unwrap_or(line.len());
  SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, &line[..end]).ok()
}

/// Writes `pins` to the file at `path`, a line each, as the pin files
/// are written: where the path points ([resolve_pin_path]), through a
/// new file renamed over the one there. Only a file which can't be
/// replaced (eg. a mounted one) is written in place.
fn write_post_quantum_pins(
  path: &Path,
  pins: &[HybridPublicKey],
) -> anyhow::Result<()> {
  let mut contents = String::from(POST_QUANTUM_PINS_HEADER);
  for pin in pins {
    contents.push_str(&pin.to_string());
    contents.push('\n');
  }
  mogh_secret_file::write(resolve_pin_path(path)?, contents)
    .with_context(|| format!("Failed to write {path:?}"))
}

/// What the file of recorded ML-DSA-65 keys starts with.
const POST_QUANTUM_PINS_HEADER: &str = "# The post-quantum (ML-DSA-65) keys this Periphery pinned for the Core public keys it trusts,\n# as <public key>.<fingerprint>: a Core has to prove the one of its key when it logs in.\n# Written by Periphery. Remove a line to accept that Core without (then restart Periphery).\n";

#[cfg(test)]
mod tests {
  use mogh_pki::EncodedKeyPair;

  use crate::{
    keys::{CoreKeyVerdict, CorePublicKeys, tests::*},
    test_dir::test_dir,
  };

  use super::*;

  /// The file of recorded post-quantum keys: a line per Core key,
  /// read again as written. Keys which can't be written stay pinned
  /// in memory, and are written once they can be.
  #[test]
  fn recorded_post_quantum_keys_are_kept_in_their_file() {
    let root = test_dir("pins_file");
    let (first, second) = (core_keys(), core_keys());
    let path = root.join("keys/core.pq");

    let pins = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(pins.pinned(&first.public), None);
    // A key without a post-quantum key records nothing.
    assert!(!pins.record(&classical(&first)).unwrap());
    assert!(!pins.replace(&classical(&first)).unwrap());
    assert!(!path.exists());

    assert!(pins.record(&proved(&first)).unwrap());
    assert!(pins.record(&proved(&second)).unwrap());
    // Recorded once: only a replace changes it.
    let other = with_another_post_quantum_key(&first);
    assert!(!pins.record(&other).unwrap());
    assert_eq!(
      recorded_lines(&path),
      [proved(&first).to_string(), proved(&second).to_string()]
    );
    assert!(
      std::fs::read_to_string(&path).unwrap().starts_with("# ")
    );
    // No temporary file is left beside it.
    assert_eq!(
      std::fs::read_dir(root.join("keys")).unwrap().count(),
      1
    );
    assert!(pins.replace(&other).unwrap());
    assert!(!pins.replace(&other).unwrap());
    assert_eq!(
      recorded_lines(&path),
      [other.to_string(), proved(&second).to_string()]
    );

    // Read again by the next start.
    let restarted = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(
      restarted.pinned(&first.public).unwrap().fingerprint,
      other.post_quantum.clone().unwrap()
    );
    assert_eq!(
      restarted.pinned(&second.public).unwrap().fingerprint,
      fingerprint(&second)
    );

    // Forgotten: the line goes.
    restarted.forget(&first.public);
    assert_eq!(recorded_lines(&path), [proved(&second).to_string()]);
    restarted.forget(&second.public);
    assert!(recorded_lines(&path).is_empty());
    restarted.forget(&second.public);

    // A file which can't be written: the keys stay pinned in memory,
    // also through a reload.
    if writes_anywhere() {
      return;
    }
    let blocked = root.join("blocked/core.pq");
    std::fs::create_dir(root.join("blocked")).unwrap();
    set_writable(&blocked, false);
    let unwritable = PostQuantumPins::new(blocked.clone()).unwrap();
    assert!(unwritable.record(&proved(&first)).unwrap());
    assert!(!blocked.exists());
    assert_eq!(
      unwritable.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    unwritable.reload(Vec::new());
    assert_eq!(
      unwritable.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    // Given by the operator: wins over the recorded one.
    unwritable.reload(vec![(other.clone(), GivenIn::Config)]);
    assert_eq!(
      unwritable.pinned(&first.public),
      Some(PostQuantumPin {
        fingerprint: other.post_quantum.clone().unwrap(),
        given: Some(GivenIn::Config)
      })
    );
    // Written with the next key, once the file can be.
    set_writable(&blocked, true);
    assert!(unwritable.record(&proved(&second)).unwrap());
    assert_eq!(
      recorded_lines(&blocked),
      [proved(&first).to_string(), proved(&second).to_string()]
    );
  }

  /// A file of recorded post-quantum keys edited by hand. The first
  /// line of a key counts, a key alone pins nothing, and what starts
  /// with no key is left out. A key followed by something which is
  /// no fingerprint stays pinned, to a fingerprint no Core proves:
  /// left out, the next Core to prove that key would have any
  /// post-quantum key pinned.
  #[tokio::test]
  async fn a_recorded_key_whose_fingerprint_does_not_read_stays_pinned()
   {
    let root = test_dir("pins_edited");
    let path = root.join("keys/core.pq");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let (first, alone, elsewhere) =
      (core_keys(), core_keys(), core_keys());
    // The same fingerprint with other trailing bits: no canonical
    // base64, which mogh_pki reads no fingerprint from.
    let other_spelling = |keys: &EncodedKeyPair| {
      const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      let fingerprint = fingerprint(keys).to_string();
      let last = fingerprint.as_bytes()[42] as char;
      let next =
        ALPHABET.as_bytes()[ALPHABET.find(last).unwrap() + 1] as char;
      format!("{}{next}=", &fingerprint[..42])
    };
    // What follows a key in place of its fingerprint.
    let unread: Vec<(EncodedKeyPair, String)> = [
      String::from(".short"),
      String::from("."),
      String::from(".47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="),
      String::from(" {fingerprint}"),
      String::from(":{fingerprint}"),
      String::from(".{fingerprint} # core"),
      String::from(".{fingerprint}.{fingerprint}"),
      String::from(".{other_spelling}"),
    ]
    .into_iter()
    .map(|behind| {
      let keys = core_keys();
      let behind = behind
        .replace("{fingerprint}", fingerprint(&keys).as_str())
        .replace("{other_spelling}", &other_spelling(&keys));
      (keys, behind)
    })
    .collect();
    let unprovable = PostQuantumPin {
      fingerprint: unprovable_fingerprint(),
      given: None,
    };

    let mut contents = format!(
      "# a comment\n\n  {}  \n{}\nnot a key\nnot a key.{}\n{}\n",
      proved(&first),
      with_another_post_quantum_key(&first),
      fingerprint(&elsewhere),
      alone.public,
    );
    for (keys, behind) in &unread {
      // A line which reads, further down, changes nothing.
      contents.push_str(&format!(
        "{}{behind}\n{}\n",
        keys.public,
        proved(keys)
      ));
    }
    std::fs::write(&path, &contents).unwrap();

    let edited = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(
      edited.pinned(&first.public).unwrap().fingerprint,
      fingerprint(&first)
    );
    assert_eq!(edited.pinned(&alone.public), None);
    assert_eq!(edited.pinned(&elsewhere.public), None);
    for (keys, behind) in &unread {
      assert_eq!(
        edited.pinned(&keys.public),
        Some(unprovable.clone()),
        "{behind}"
      );
    }

    // The Core of such a key is refused, whatever it proves.
    let config = || PeripheryConfig {
      core_public_keys: Some(
        unread
          .iter()
          .map(|(keys, _)| keys.public.to_string())
          .chain([alone.public.to_string()])
          .collect(),
      ),
      ..outbound(&root)
    };
    let keys = started(config());
    let refused = CoreKeyVerdict::PostQuantumRequired {
      pinned: unprovable.clone(),
    };
    for (core, _) in &unread {
      for proved in [
        proved(core),
        classical(core),
        with_another_post_quantum_key(core),
      ] {
        assert_eq!(keys.check(&proved).await, refused);
      }
    }
    // Nothing was written for it.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);

    // Written again with another key's pin, the keys stay pinned to
    // what no Core proves, also after a restart.
    assert_eq!(
      keys.check(&proved(&alone)).await,
      CoreKeyVerdict::Accepted
    );
    let lines = recorded_lines(&path);
    assert_eq!(lines.len(), unread.len() + 2);
    assert_eq!(lines[0], proved(&first).to_string());
    assert_eq!(lines[lines.len() - 1], proved(&alone).to_string());
    let restarted = started(config());
    for (core, _) in &unread {
      assert!(lines.contains(&format!(
        "{}.{}",
        core.public, unprovable.fingerprint
      )));
      assert_eq!(restarted.check(&proved(core)).await, refused);
    }
  }

  /// The lines of the file of recorded post-quantum keys in the
  /// spellings a hand edit leaves: which read as the pin, which
  /// keep the key pinned to a fingerprint no Core proves, and which
  /// pin nothing. The install script (`scripts/setup-periphery.py`)
  /// reads the file the same way before it adds a line.
  #[test]
  fn each_spelling_of_a_recorded_line_reads_one_way() {
    let keys = core_keys();
    let key = keys.public.to_string();
    let fp = fingerprint(&keys).to_string();
    // The same bytes with a bit set which the last character before
    // the padding doesn't use: no canonical base64.
    let respelled = |text: &str| {
      const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
      let last = text.as_bytes()[text.len() - 2] as char;
      let next =
        ALPHABET.as_bytes()[ALPHABET.find(last).unwrap() + 1] as char;
      format!("{}{next}=", &text[..text.len() - 2])
    };
    // `{K}` the key, `{F}` its fingerprint; `'` respelled, `-`
    // without its end.
    let spelled = |line: &str| {
      line
        .replace("{K'}", &respelled(&key))
        .replace("{F'}", &respelled(&fp))
        .replace("{K-}", &key[..key.len() - 4])
        .replace("{F-}", &fp[..fp.len() - 1])
        .replace("{K}", &key)
        .replace("{F}", &fp)
    };
    // The fingerprint the line pins the key to, if it pins it.
    let read = |line: &str| {
      let line = spelled(line);
      let pins = parse_post_quantum_pins(
        Path::new("core.pq"),
        &format!("# recorded\n{line}\n"),
      );
      assert!(pins.len() <= 1, "{line:?}");
      pins.first().map(|pin| {
        assert_eq!(pin.public_key, keys.public, "{line:?}");
        pin.post_quantum.clone().unwrap().to_string()
      })
    };

    for pin in [
      "{K}.{F}",
      "  {K}.{F}  ",
      "{K}.{F}\r",
      "\t{K}.{F}\t",
      "{K} .{F}",
      "{K}\t.{F}",
      "\u{a0}{K}.{F}\u{2028}",
    ] {
      assert_eq!(read(pin).as_deref(), Some(fp.as_str()), "{pin:?}");
    }

    for nothing in [
      "{K}",
      "  {K}  ",
      "junk",
      "not a pin",
      ".{F}",
      "{F}",
      "# {K}.junk",
      "{K'}.{F}",
      "{K'}",
      "{K'} junk",
      "x{K}.{F}",
      "{K}=.{F}",
      "{K-}.{F}",
      "-----BEGIN PUBLIC KEY-----{K}-----END PUBLIC KEY-----.{F}",
    ] {
      assert_eq!(read(nothing), None, "{nothing:?}");
    }

    let unprovable = unprovable_fingerprint().to_string();
    for unread in [
      "{K}.",
      "{K}.short",
      "{K}.AAAA",
      "{K}.47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
      "{K}.{F}.{F}",
      "{K}.{F}.",
      "{K} {F}",
      "{K}:{F}",
      "{K},{F}",
      "{K}.{F} # comment",
      "{K}. {F}",
      "{K}.{F'}",
      "{K}.{F-}",
      "{K}.{F}x",
      "{K}.{F}=",
      "{K} junk",
      "{K}\tjunk",
      "{K}.not base64!!",
      "{K}.{K}",
      "{K}-",
      "{K}é",
    ] {
      assert_eq!(
        read(unread).as_deref(),
        Some(unprovable.as_str()),
        "{unread:?}"
      );
    }
  }

  /// A file of recorded post-quantum keys which is there and can't
  /// be read stops the start, with an error naming the file: the
  /// Cores it pins a key for would be accepted without. No file is
  /// nothing recorded.
  #[test]
  fn an_unreadable_file_of_recorded_keys_stops_the_start() {
    let root = test_dir("pins_unreadable");
    let path = root.join("keys/core.pq");
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(outbound(&root)));
    let error = || {
      let e = CorePublicKeys::try_new(config)
        .err()
        .expect("the Core public keys loaded");
      let e = format!("{e:#}");
      assert!(e.contains(&format!("{path:?}")), "{e}");
      assert_eq!(
        format!(
          "{:#}",
          PostQuantumPins::new(path.clone()).err().unwrap()
        ),
        e
      );
      e
    };

    // No file, and no directory for it.
    assert!(CorePublicKeys::try_new(config).is_ok());
    std::fs::create_dir_all(root.join("keys")).unwrap();
    assert!(CorePublicKeys::try_new(config).is_ok());

    // No text.
    std::fs::write(&path, [b'#', 0xff, 0xfe, b'\n']).unwrap();
    assert!(error().contains("UTF-8"));
    // No file.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    error();
    std::fs::remove_dir(&path).unwrap();
    // A link to nothing (eg. a volume which isn't mounted).
    std::os::unix::fs::symlink("../volume/core.pq", &path).unwrap();
    error();
    std::fs::remove_file(&path).unwrap();
    // A file nobody may read (which root reads all the same).
    std::fs::write(&path, "").unwrap();
    {
      use std::os::unix::fs::PermissionsExt as _;
      std::fs::set_permissions(
        &path,
        std::fs::Permissions::from_mode(0o000),
      )
      .unwrap();
    }
    if std::fs::read(&path).is_err() {
      error();
    }
  }

  /// A Core key with no post-quantum key pinned is checked on what
  /// the file of recorded keys holds at its login: lines are added
  /// to it while Periphery runs (by the install script). The line of
  /// the key is its pin, and a key pinned then is written beside
  /// the lines which were added.
  #[tokio::test]
  async fn a_post_quantum_key_is_pinned_on_what_the_file_holds_now() {
    let root = test_dir("pins_read_again");
    let path = root.join("keys/core.pq");
    let (first, added, same, legacy, new, elsewhere) = (
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
    );
    let config = || PeripheryConfig {
      core_public_keys: Some(
        [&first, &added, &same, &legacy, &new]
          .map(|keys| keys.public.to_string())
          .to_vec(),
      ),
      ..outbound(&root)
    };
    let keys = started(config());
    assert_eq!(
      keys.check(&proved(&first)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(recorded_lines(&path), [proved(&first).to_string()]);

    // Added while Periphery runs, for a key whose Core proves none:
    // a Core before v2.4, or somebody with its X25519 key alone.
    let mut contents = std::fs::read_to_string(&path).unwrap();
    let mut add = |lines: &[&HybridPublicKey]| {
      for line in lines {
        contents.push_str(&format!("{line}\n"));
      }
      std::fs::write(&path, &contents).unwrap();
      contents.clone()
    };
    add(&[&proved(&legacy)]);
    assert_eq!(
      keys.check(&classical(&legacy)).await,
      required(&legacy, None)
    );

    // Added for `added`: another post-quantum key than its Core
    // proves. For `same`, its own. And a key which is no Core key of
    // this Periphery.
    let other = with_another_post_quantum_key(&added);
    let contents =
      add(&[&other, &proved(&same), &proved(&elsewhere)]);
    let pinned = CoreKeyVerdict::PostQuantumRequired {
      pinned: PostQuantumPin {
        fingerprint: other.post_quantum.clone().unwrap(),
        given: None,
      },
    };
    assert_eq!(keys.check(&proved(&added)).await, pinned);
    assert_eq!(keys.check(&classical(&added)).await, pinned);
    assert_eq!(keys.check(&other).await, CoreKeyVerdict::Accepted);
    assert_eq!(
      keys.check(&proved(&same)).await,
      CoreKeyVerdict::Accepted
    );
    // Nothing was written for them.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
    let lines = [
      proved(&first),
      proved(&legacy),
      other.clone(),
      proved(&same),
      proved(&elsewhere),
    ]
    .map(|line| line.to_string());
    assert_eq!(recorded_lines(&path), lines);

    // A key pinned now is written beside the lines added.
    assert_eq!(
      keys.check(&proved(&new)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      recorded_lines(&path),
      lines
        .iter()
        .cloned()
        .chain([proved(&new).to_string()])
        .collect::<Vec<_>>()
    );
    // As the next start reads them.
    let restarted = started(config());
    assert_eq!(restarted.check(&proved(&added)).await, pinned);
    assert_eq!(
      restarted.check(&classical(&new)).await,
      required(&new, None)
    );
  }

  /// While the file of recorded post-quantum keys can't be read, a
  /// Core key this Periphery knows no post-quantum key for is not
  /// accepted, and nothing is pinned for it: what the file holds for
  /// it is unknown. A key with one pinned is checked as before.
  #[tokio::test]
  async fn no_post_quantum_key_is_pinned_while_the_file_is_unreadable()
   {
    let root = test_dir("pins_unreadable_login");
    let path = root.join("keys/core.pq");
    let (pinned, unpinned, legacy, given) =
      (core_keys(), core_keys(), core_keys(), core_keys());
    let keys = started(PeripheryConfig {
      core_public_keys: Some(vec![
        pinned.public.to_string(),
        unpinned.public.to_string(),
        legacy.public.to_string(),
        proved(&given).to_string(),
      ]),
      ..outbound(&root)
    });
    assert_eq!(
      keys.check(&proved(&pinned)).await,
      CoreKeyVerdict::Accepted
    );
    let contents = std::fs::read_to_string(&path).unwrap();

    // No text any more.
    std::fs::write(&path, [0xff, 0xfe]).unwrap();
    for core in [proved(&unpinned), classical(&legacy)] {
      let CoreKeyVerdict::PostQuantumPinsUnreadable { error } =
        keys.check(&core).await
      else {
        panic!("{core} got another verdict");
      };
      assert!(error.contains(&format!("{path:?}")), "{error}");
      assert_eq!(keys.pinned_post_quantum(&core.public_key), None);
    }
    assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
    // The keys with a pin this Periphery knows: as before.
    for core in [&pinned, &given] {
      assert_eq!(
        keys.check(&proved(core)).await,
        CoreKeyVerdict::Accepted
      );
      assert!(matches!(
        keys.check(&classical(core)).await,
        CoreKeyVerdict::PostQuantumRequired { .. }
      ));
    }

    // Readable again: the keys are checked, and pinned.
    std::fs::write(&path, &contents).unwrap();
    assert_eq!(
      keys.check(&classical(&legacy)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      keys.check(&proved(&unpinned)).await,
      CoreKeyVerdict::Accepted
    );
    assert_eq!(
      recorded_lines(&path),
      [proved(&pinned).to_string(), proved(&unpinned).to_string()]
    );
  }

  /// What changed in the file of recorded post-quantum keys since
  /// Periphery read or wrote it goes before what is recorded, also
  /// while Periphery has keys it couldn't write. What Periphery
  /// changed and couldn't write stays.
  #[test]
  fn changes_to_the_file_meet_what_could_not_be_written() {
    if writes_anywhere() {
      return;
    }
    let root = test_dir("pins_merge");
    let path = root.join("keys/core.pq");
    let (kept, dropped, replaced, unwritten, added, changed) = (
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
      core_keys(),
    );
    let fingerprint_of =
      |pins: &PostQuantumPins, keys: &EncodedKeyPair| {
        pins.pinned(&keys.public).map(|pin| pin.fingerprint)
      };

    let pins = PostQuantumPins::new(path.clone()).unwrap();
    for keys in [&kept, &dropped, &replaced] {
      assert!(pins.record(&proved(keys)).unwrap());
    }
    let written = std::fs::read_to_string(&path).unwrap();

    // The file can't be written from here on: a key forgotten, one
    // replaced and two recorded stay so in memory.
    set_writable(&path, false);
    let somebody_writes = |contents: String| {
      set_writable(&path, true);
      std::fs::write(&path, contents).unwrap();
      set_writable(&path, false);
    };
    pins.forget(&dropped.public);
    let replacement = with_another_post_quantum_key(&replaced);
    assert!(pins.replace(&replacement).unwrap());
    assert!(pins.record(&proved(&unwritten)).unwrap());
    assert!(pins.record(&proved(&changed)).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

    // Meanwhile the file gets a line for a new key, and one for a
    // key recorded since, with another post-quantum key.
    let other = with_another_post_quantum_key(&changed);
    somebody_writes(format!(
      "{written}{}\n{other}\n",
      proved(&added)
    ));
    pins.reload(Vec::new());
    // The lines of the file which Periphery wrote don't undo what
    // it recorded since.
    assert_eq!(fingerprint_of(&pins, &dropped), None);
    assert_eq!(
      fingerprint_of(&pins, &replaced),
      replacement.post_quantum
    );
    assert_eq!(
      fingerprint_of(&pins, &unwritten),
      Some(fingerprint(&unwritten))
    );
    assert_eq!(
      fingerprint_of(&pins, &kept),
      Some(fingerprint(&kept))
    );
    // The lines it got since count.
    assert_eq!(
      fingerprint_of(&pins, &added),
      Some(fingerprint(&added))
    );
    assert_eq!(fingerprint_of(&pins, &changed), other.post_quantum);

    // A line removed from the file meanwhile is forgotten.
    somebody_writes(format!(
      "{}\n{}\n{other}\n",
      proved(&dropped),
      proved(&replaced)
    ));
    pins.reload(Vec::new());
    assert_eq!(fingerprint_of(&pins, &kept), None);
    assert_eq!(fingerprint_of(&pins, &added), None);
    assert_eq!(fingerprint_of(&pins, &changed), other.post_quantum);
    assert_eq!(
      fingerprint_of(&pins, &replaced),
      replacement.post_quantum
    );

    // Written once the file can be, with the next key recorded.
    set_writable(&path, true);
    assert!(pins.record(&proved(&kept)).unwrap());
    let mut lines = recorded_lines(&path);
    lines.sort();
    let mut expected = [
      replacement.to_string(),
      proved(&unwritten).to_string(),
      other.to_string(),
      proved(&kept).to_string(),
    ];
    expected.sort();
    assert_eq!(lines, expected);
  }

  /// The file of recorded post-quantum keys is written as the pin
  /// files are: where a symlink points (eg. into a volume, where the
  /// keys still are when the link is made again), with the mode it
  /// has. With no key left, it stays too, and holds none.
  #[test]
  fn the_file_of_recorded_keys_is_written_where_it_points() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = test_dir("pins_link");
    let (first, second) = (core_keys(), core_keys());
    let (keys, volume) = (root.join("keys"), root.join("volume"));
    std::fs::create_dir(&keys).unwrap();
    std::fs::create_dir(&volume).unwrap();
    let target = volume.join("core.pq");
    std::fs::write(&target, format!("{}\n", proved(&first))).unwrap();
    std::fs::set_permissions(
      &target,
      std::fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let path = keys.join("core.pq");
    std::os::unix::fs::symlink("../volume/core.pq", &path).unwrap();
    let stays = |pins: &[&EncodedKeyPair]| {
      assert_eq!(
        std::fs::read_link(&path).unwrap(),
        Path::new("../volume/core.pq")
      );
      assert_eq!(
        recorded_lines(&target),
        pins
          .iter()
          .map(|keys| proved(keys).to_string())
          .collect::<Vec<_>>()
      );
      let mode =
        std::fs::metadata(&target).unwrap().permissions().mode();
      assert_eq!(mode & 0o777, 0o640);
      // Nothing is left beside them.
      for directory in [&keys, &volume] {
        assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
      }
    };

    let pins = PostQuantumPins::new(path.clone()).unwrap();
    assert!(pins.record(&proved(&second)).unwrap());
    stays(&[&first, &second]);
    pins.forget(&first.public);
    stays(&[&second]);
    pins.forget(&second.public);
    stays(&[]);
    let restarted = PostQuantumPins::new(path.clone()).unwrap();
    assert_eq!(restarted.pinned(&second.public), None);
  }
}
