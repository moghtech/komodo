use std::{fmt, str::FromStr, sync::Arc};

use anyhow::{Context as _, anyhow};
use hmac::{Hmac, KeyInit as _, Mac as _};
use mogh_encryption::{
  BASE64URL, Cipher, EncryptedData, EnvelopeEncryptedData, Key, aead,
};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Marks a stored value as sealed by [EncryptionKeys::seal].
/// Values without it are plaintext: written before encryption
/// was enabled, or not secret. The version leaves room for
/// another stored form later. Defined on the client, whose
/// deserializers leave a sealed value as it is.
pub const SEALED_PREFIX: &str =
  komodo_client::entities::ENCRYPTED_VALUE_PREFIX;

/// Stands in for a secret in api responses. Same as the
/// `mogh_auth` redaction, so `empty_or_redacted` treats a
/// returned value as unchanged.
pub const REDACTED: &str = "##############";

/// Both envelope layers use XChaCha20-Poly1305: its 192 bit
/// nonce makes random nonces safe at any volume.
const CIPHER: Cipher = Cipher::XChaCha20Poly1305;

/// The nonce of [CIPHER], and the tag it adds to what it encrypts.
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;

/// The length of the key layer of a value sealed as bytes
/// ([SealedBytes::key]): its nonce, and the 32 byte data key with its
/// tag.
pub const KEY_LAYER_LEN: usize = NONCE_LEN + Key::LEN + TAG_LEN;

/// The shortest data layer of a value sealed as bytes
/// ([SealedBytes::data]): its nonce, and the tag of empty data.
pub const MIN_DATA_LAYER_LEN: usize = NONCE_LEN + TAG_LEN;

/// A value sealed as bytes ([EncryptionKeys::seal_bytes]): the same
/// envelope as the text form (`enc:v1:<key id>:<envelope>`), with each
/// layer as the bytes of its nonce followed by its ciphertext. For a
/// stored form which holds binary data, where base64 (a third more,
/// which a database's block compression doesn't take back) is not
/// needed: the texts of an Update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedBytes {
  /// The key the value is sealed under.
  pub kid: KeyId,
  /// The key layer ([KEY_LAYER_LEN] bytes): the data key, wrapped
  /// under the key with the id. Random per seal, and again per rewrap,
  /// so it tells a value from any written in its place.
  pub key: Vec<u8>,
  /// The data layer: the data under the data key.
  pub data: Vec<u8>,
}

/// The HMAC message deriving a [KeyId]. Versioned, so the
/// derivation can change without colliding with old ids.
const KEY_ID_CONTEXT: &[u8] = b"komodo-encryption-key-id-v1";

/// Identifies an encryption key without revealing it. Stored with
/// every sealed value, so opening picks the right key directly
/// and a value under a key which is not configured is named
/// rather than failing authentication. Text form: 16 lowercase
/// hex characters.
#[derive(
  Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug,
)]
pub struct KeyId([u8; 8]);

impl fmt::Display for KeyId {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&hex::encode(self.0))
  }
}

impl FromStr for KeyId {
  type Err = anyhow::Error;

  /// Only the canonical lowercase form, so a key has one text
  /// form and a stored value one reading.
  fn from_str(s: &str) -> anyhow::Result<KeyId> {
    let canonical = s.len() == 16
      && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !canonical {
      return Err(anyhow!("Invalid key id"));
    }
    let mut id = [0u8; 8];
    hex::decode_to_slice(s, &mut id).context("Invalid key id")?;
    Ok(KeyId(id))
  }
}

/// The first 8 bytes of HMAC-SHA256 keyed by the key over a fixed
/// context. A one way function of the key: the id can be logged
/// and stored, and one key always gets the same id.
pub fn key_id(key: &Key) -> KeyId {
  let mut mac = <Hmac<Sha256>>::new_from_slice(key.as_bytes())
    .expect("HMAC accepts keys of any length");
  mac.update(KEY_ID_CONTEXT);
  let digest = mac.finalize().into_bytes();
  let mut id = [0u8; 8];
  id.copy_from_slice(&digest[..8]);
  KeyId(id)
}

/// A key with its [KeyId], computed once. Cloning shares the key
/// (keys are not `Clone`, so the process holds one buffer to wipe
/// per key).
#[derive(Debug, Clone)]
pub struct NamedKey {
  pub id: KeyId,
  key: Arc<Key>,
}

impl NamedKey {
  pub fn new(key: Key) -> NamedKey {
    NamedKey {
      id: key_id(&key),
      key: Arc::new(key),
    }
  }
}

/// The configured keys: `current` seals, `current` and every key
/// in `previous` open. The previous keys are the keys being
/// rotated away from (`last_encryption_key`, and the key a runtime
/// rotation kept at `<key file>.old`): values under them are
/// rewrapped under `current`, and they are kept until none remain.
/// Cloning shares the keys ([NamedKey]), eg. for work handed to
/// another thread.
#[derive(Debug, Clone)]
pub struct EncryptionKeys {
  current: NamedKey,
  /// Distinct ids, none of them the current id.
  previous: Vec<NamedKey>,
}

impl EncryptionKeys {
  /// Previous keys identical to `current`, or to an earlier
  /// previous key, are dropped: there is nothing to rotate from.
  pub fn new(current: Key, previous: Vec<Key>) -> EncryptionKeys {
    let current = NamedKey::new(current);
    let mut kept = Vec::<NamedKey>::with_capacity(previous.len());
    for key in previous {
      let key = NamedKey::new(key);
      if key.id != current.id && kept.iter().all(|k| k.id != key.id) {
        kept.push(key);
      }
    }
    EncryptionKeys {
      current,
      previous: kept,
    }
  }

  /// The key set after a rotation to `new`: `new` seals, and the
  /// current key becomes the first previous key, so every value
  /// which opened before still opens.
  pub fn rotated_to(&self, new: Key) -> EncryptionKeys {
    let current = NamedKey::new(new);
    let previous = std::iter::once(&self.current)
      .chain(&self.previous)
      .filter(|key| key.id != current.id)
      .cloned()
      .collect();
    EncryptionKeys { current, previous }
  }

  pub fn current_id(&self) -> KeyId {
    self.current.id
  }

  /// The ids of the previous keys, in the order given.
  pub fn previous_ids(&self) -> Vec<KeyId> {
    self.previous.iter().map(|key| key.id).collect()
  }

  /// Whether `kid` is the current key or a previous one, ie.
  /// whether values under it can be opened.
  pub fn knows(&self, kid: KeyId) -> bool {
    self.key(kid).is_some()
  }

  fn key(&self, id: KeyId) -> Option<&Key> {
    if id == self.current.id {
      return Some(&*self.current.key);
    }
    self.previous_key(id)
  }

  fn previous_key(&self, id: KeyId) -> Option<&Key> {
    self
      .previous
      .iter()
      .find(|key| key.id == id)
      .map(|key| &*key.key)
  }

  /// Envelope encrypt `plaintext` under the current key, bound to
  /// `aad` (see [FieldId::aad](super::FieldId::aad)) so the value
  /// can't be moved to another field or document.
  ///
  /// Empty stays empty: an unset secret needs no encryption, and
  /// callers check emptiness without keys. A value which already
  /// carries [SEALED_PREFIX] is refused, as sealing it would
  /// double encrypt (and a plaintext secret can't take that form,
  /// or it would read back as sealed).
  pub fn seal(
    &self,
    plaintext: &str,
    aad: &str,
  ) -> anyhow::Result<String> {
    if is_sealed(plaintext) {
      return Err(anyhow!(
        "value looks like an already encrypted value"
      ));
    }
    self.seal_any(plaintext, aad)
  }

  /// [seal] without the refusal: a plaintext which carries
  /// [SEALED_PREFIX] is sealed like any other, and opens back to
  /// that text. For values Core takes as they are from elsewhere,
  /// eg. a file read from a repo or a host, which can hold anything:
  /// such a value which merely looks sealed must not be stored as
  /// it is, where it would read as sealed (under a key id it
  /// names). Unlike [seal], nothing stops a value Core sealed itself
  /// from being sealed again: check it first ([verify]).
  ///
  /// [verify]: EncryptionKeys::verify
  pub fn seal_any(
    &self,
    plaintext: &str,
    aad: &str,
  ) -> anyhow::Result<String> {
    if plaintext.is_empty() {
      return Ok(String::new());
    }
    let envelope = aead::envelope_encrypt(
      plaintext.as_bytes(),
      &self.current.key,
      &aad,
      CIPHER,
    )
    .context("Failed to encrypt value")?;
    Ok(sealed_text(self.current.id, &envelope))
  }

  /// The plaintext of a stored value. Values without
  /// [SEALED_PREFIX] pass through as they are (written before
  /// encryption, or not secret). Sealed values open under the
  /// current or a previous key, whichever their id names.
  pub fn open(
    &self,
    stored: &str,
    aad: &str,
  ) -> anyhow::Result<Zeroizing<String>> {
    match parse(stored)? {
      Stored::Empty => Ok(Zeroizing::new(String::new())),
      Stored::Plain => Ok(Zeroizing::new(stored.to_string())),
      Stored::Sealed(kid, envelope) => {
        self.open_sealed(kid, &envelope, aad)
      }
    }
  }

  /// Move a value sealed under a previous key to the current key.
  /// Only the data key layer is re-encrypted: the data layer is
  /// kept byte for byte. It is still authenticated (then
  /// discarded), so a value which could not be opened is never
  /// relabelled as current. A value already under the current key
  /// comes back unchanged; anything else is an error.
  pub fn rewrap(
    &self,
    stored: &str,
    aad: &str,
  ) -> anyhow::Result<String> {
    let Stored::Sealed(kid, envelope) = parse(stored)? else {
      return Err(anyhow!("Value is not encrypted"));
    };
    if kid == self.current.id {
      return Ok(stored.to_string());
    }
    let previous =
      self.previous_key(kid).ok_or_else(|| unknown_key(kid))?;
    let envelope = aead::envelope_rewrap(
      &envelope,
      previous,
      &self.current.key,
      &aad,
      CIPHER,
    )
    .with_context(|| auth_failed(kid))?;
    Ok(sealed_text(self.current.id, &envelope))
  }

  /// Check a sealed value opens under the configured keys (both
  /// layers authenticate, and the plaintext is UTF-8), without
  /// handing out the plaintext. Values which are not sealed are
  /// an error: there is nothing to verify.
  pub fn verify(
    &self,
    stored: &str,
    aad: &str,
  ) -> anyhow::Result<()> {
    let Stored::Sealed(kid, envelope) = parse(stored)? else {
      return Err(anyhow!("Value is not encrypted"));
    };
    self.open_sealed(kid, &envelope, aad).map(|_| ())
  }

  fn open_sealed(
    &self,
    kid: KeyId,
    envelope: &EnvelopeEncryptedData,
    aad: &str,
  ) -> anyhow::Result<Zeroizing<String>> {
    let key = self.key(kid).ok_or_else(|| unknown_key(kid))?;
    // Wiped on drop, like the decrypted bytes, and checked as
    // UTF-8 in place (the error holds no plaintext).
    aead::envelope_decrypt_string(envelope, key, &aad)
      .with_context(|| auth_failed(kid))
  }

  /// [seal_any] for bytes, into the binary form ([SealedBytes]):
  /// `data` envelope encrypted under the current key, bound to `aad`.
  /// Also empty data (it is the caller's to leave it out).
  ///
  /// [seal_any]: EncryptionKeys::seal_any
  pub fn seal_bytes(
    &self,
    data: &[u8],
    aad: &str,
  ) -> anyhow::Result<SealedBytes> {
    let envelope =
      aead::envelope_encrypt(data, &self.current.key, &aad, CIPHER)
        .context("Failed to encrypt value")?;
    Ok(SealedBytes {
      kid: self.current.id,
      key: layer_bytes(&envelope.key)?,
      data: layer_bytes(&envelope.data)?,
    })
  }

  /// The data of a value sealed as bytes (the `key` and `data` of a
  /// [SealedBytes], under the key with the id `kid`): opens under the
  /// current or a previous key, whichever the id names.
  pub fn open_bytes(
    &self,
    kid: KeyId,
    key: &[u8],
    data: &[u8],
    aad: &str,
  ) -> anyhow::Result<Zeroizing<Vec<u8>>> {
    let master = self.key(kid).ok_or_else(|| unknown_key(kid))?;
    let envelope = envelope_of_bytes(key, data)?;
    aead::envelope_decrypt(&envelope, master, &aad)
      .with_context(|| auth_failed(kid))
  }

  /// [rewrap] for a value sealed as bytes under a previous key: its
  /// key layer under the current key, to store with the current key's
  /// id. The data layer is kept as it is, and still authenticated. A
  /// value already under the current key gives its key layer back.
  ///
  /// [rewrap]: EncryptionKeys::rewrap
  pub fn rewrap_bytes(
    &self,
    kid: KeyId,
    key: &[u8],
    data: &[u8],
    aad: &str,
  ) -> anyhow::Result<Vec<u8>> {
    if kid == self.current.id {
      return Ok(key.to_vec());
    }
    let previous =
      self.previous_key(kid).ok_or_else(|| unknown_key(kid))?;
    let envelope = envelope_of_bytes(key, data)?;
    let envelope = aead::envelope_rewrap(
      &envelope,
      previous,
      &self.current.key,
      &aad,
      CIPHER,
    )
    .with_context(|| auth_failed(kid))?;
    layer_bytes(&envelope.key)
  }
}

/// The marker the text form of a layer carries before its
/// ciphertext: `$<cipher>$`.
fn cipher_marker() -> String {
  format!("${CIPHER}$")
}

/// A layer of an envelope as bytes: its nonce, then its ciphertext
/// (with the tag).
fn layer_bytes(layer: &EncryptedData) -> anyhow::Result<Vec<u8>> {
  // Only what this module seals: the one cipher.
  let ciphertext = layer
    .data
    .strip_prefix(&cipher_marker())
    .context("Encrypted value is not marked with its cipher")?;
  let mut bytes = BASE64URL
    .decode(layer.nonce.as_bytes())
    .context("Encrypted value has an invalid nonce")?;
  if bytes.len() != NONCE_LEN {
    return Err(anyhow!("Encrypted value has an invalid nonce"));
  }
  let ciphertext = BASE64URL
    .decode(ciphertext.as_bytes())
    .context("Encrypted value has invalid data")?;
  bytes.extend_from_slice(&ciphertext);
  Ok(bytes)
}

/// The layer [layer_bytes] made the bytes of.
fn layer_of_bytes(bytes: &[u8]) -> anyhow::Result<EncryptedData> {
  if bytes.len() < MIN_DATA_LAYER_LEN {
    return Err(anyhow!("Encrypted value is malformed"));
  }
  let (nonce, ciphertext) = bytes.split_at(NONCE_LEN);
  Ok(EncryptedData {
    nonce: BASE64URL.encode(nonce),
    data: format!(
      "{}{}",
      cipher_marker(),
      BASE64URL.encode(ciphertext)
    ),
  })
}

/// The envelope of a value sealed as bytes.
fn envelope_of_bytes(
  key: &[u8],
  data: &[u8],
) -> anyhow::Result<EnvelopeEncryptedData> {
  if key.len() != KEY_LAYER_LEN {
    return Err(anyhow!("Encrypted value is malformed"));
  }
  Ok(EnvelopeEncryptedData {
    key: layer_of_bytes(key)?,
    data: layer_of_bytes(data)?,
  })
}

/// What a stored value is, read without keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Classified {
  /// Unset.
  Empty,
  /// No [SEALED_PREFIX]: plaintext.
  Plain,
  /// Sealed under the key with this id.
  Sealed(KeyId),
  /// Carries [SEALED_PREFIX] but doesn't parse. Never opened or
  /// overwritten, as it is not known what it held.
  Malformed,
}

/// Read what a stored value is without keys, eg. to find which
/// key ids the database needs before opening anything.
pub fn classify(stored: &str) -> Classified {
  match parse(stored) {
    Ok(Stored::Empty) => Classified::Empty,
    Ok(Stored::Plain) => Classified::Plain,
    Ok(Stored::Sealed(kid, _)) => Classified::Sealed(kid),
    Err(_) => Classified::Malformed,
  }
}

/// Whether the value carries [SEALED_PREFIX] (well formed or not).
pub fn is_sealed(stored: &str) -> bool {
  stored.starts_with(SEALED_PREFIX)
}

enum Stored {
  Empty,
  Plain,
  Sealed(KeyId, EnvelopeEncryptedData),
}

/// `enc:v1:<key id>:<key nonce>:<key data>:<nonce>:<data>`
fn parse(stored: &str) -> anyhow::Result<Stored> {
  if stored.is_empty() {
    return Ok(Stored::Empty);
  }
  let Some(rest) = stored.strip_prefix(SEALED_PREFIX) else {
    return Ok(Stored::Plain);
  };
  // The inner errors add nothing: the value itself is not echoed.
  let malformed = || anyhow!("Encrypted value is malformed");
  let (kid, envelope) = rest.split_once(':').ok_or_else(malformed)?;
  let kid = kid.parse().map_err(|_| malformed())?;
  let envelope = envelope.parse().map_err(|_| malformed())?;
  Ok(Stored::Sealed(kid, envelope))
}

fn sealed_text(
  kid: KeyId,
  envelope: &EnvelopeEncryptedData,
) -> String {
  format!("{SEALED_PREFIX}{kid}:{envelope}")
}

fn unknown_key(kid: KeyId) -> anyhow::Error {
  anyhow!(
    "encrypted with unknown key id {kid}; configure it as encryption_key or last_encryption_key"
  )
}

fn auth_failed(kid: KeyId) -> String {
  format!(
    "Failed to decrypt value under key id {kid} (wrong key, wrong associated data, or tampered value)"
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  fn key(byte: u8) -> Key {
    Key::from_bytes(&mut [byte; 32])
  }

  fn keys(current: u8, previous: &[u8]) -> EncryptionKeys {
    EncryptionKeys::new(
      key(current),
      previous.iter().copied().map(key).collect(),
    )
  }

  /// Splits `enc:v1:<kid>:<knonce>:<kdata>:<nonce>:<data>`.
  fn parts(sealed: &str) -> Vec<&str> {
    sealed
      .strip_prefix(SEALED_PREFIX)
      .unwrap()
      .split(':')
      .collect()
  }

  #[test]
  fn key_id_is_deterministic_hex_and_per_key() {
    let a = key_id(&key(1));
    assert_eq!(a, key_id(&key(1)));
    assert_ne!(a, key_id(&key(2)));
    let text = a.to_string();
    assert_eq!(text.len(), 16);
    assert!(
      text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    );
    assert_eq!(text.parse::<KeyId>().unwrap(), a);
    assert!(text.to_uppercase().parse::<KeyId>().is_err());
    assert!("0123".parse::<KeyId>().is_err());
    assert!("zzzzzzzzzzzzzzzz".parse::<KeyId>().is_err());
  }

  /// Computed independently (Python `hmac`), locking the key id
  /// derivation: changing it orphans every stored value.
  #[test]
  fn key_id_known_answer() {
    assert_eq!(key_id(&key(7)).to_string(), "fb5e38308610ed84");
    let mut bytes = [0u8; 32];
    for (i, b) in bytes.iter_mut().enumerate() {
      *b = i as u8;
    }
    let key = Key::from_bytes(&mut bytes);
    assert_eq!(key_id(&key).to_string(), "0ba90de0fa0f6c11");
  }

  #[test]
  fn seal_open_round_trip() {
    let keys = keys(1, &[]);
    let sealed = keys.seal("hunter2", "aad").unwrap();
    assert!(sealed.starts_with(&format!(
      "{SEALED_PREFIX}{}:",
      keys.current_id()
    )));
    assert_eq!(parts(&sealed).len(), 5);
    assert_eq!(
      keys.open(&sealed, "aad").unwrap().as_str(),
      "hunter2"
    );
    keys.verify(&sealed, "aad").unwrap();
    // Fresh randomness per seal.
    assert_ne!(sealed, keys.seal("hunter2", "aad").unwrap());
  }

  #[test]
  fn empty_and_plaintext_pass_through() {
    let keys = keys(1, &[]);
    assert_eq!(keys.seal("", "aad").unwrap(), "");
    assert_eq!(keys.open("", "aad").unwrap().as_str(), "");
    assert_eq!(
      keys.open("legacy plaintext", "aad").unwrap().as_str(),
      "legacy plaintext"
    );
    assert!(keys.verify("legacy plaintext", "aad").is_err());
    assert!(keys.verify("", "aad").is_err());
  }

  #[test]
  fn wrong_aad_or_key_fails() {
    let sealed = keys(1, &[]).seal("secret", "komodo:a:1").unwrap();
    assert!(keys(1, &[]).open(&sealed, "komodo:a:2").is_err());
    assert!(keys(1, &[]).verify(&sealed, "komodo:a:2").is_err());
    // A different key with the sealing key's id can't be built,
    // so swap the id in: authentication must still fail.
    let other = keys(2, &[]);
    let forged = sealed.replacen(
      &keys(1, &[]).current_id().to_string(),
      &other.current_id().to_string(),
      1,
    );
    let err = other.open(&forged, "komodo:a:1").unwrap_err();
    assert!(err.to_string().contains("Failed to decrypt"), "{err}");
  }

  #[test]
  fn previous_key_opens_its_values() {
    let old = keys(1, &[]).seal("secret", "aad").unwrap();
    let rotated = keys(2, &[1]);
    assert_eq!(rotated.previous_ids(), [key_id(&key(1))]);
    assert!(rotated.knows(key_id(&key(1))));
    assert!(rotated.knows(key_id(&key(2))));
    assert!(!rotated.knows(key_id(&key(3))));
    assert_eq!(rotated.open(&old, "aad").unwrap().as_str(), "secret");
    rotated.verify(&old, "aad").unwrap();
    // Without the previous key, the kid is unknown.
    let err = keys(2, &[]).open(&old, "aad").unwrap_err().to_string();
    let kid = key_id(&key(1)).to_string();
    assert!(err.contains(&kid), "{err}");
    assert!(err.contains("unknown key id"), "{err}");
  }

  #[test]
  fn previous_keys_are_distinct_and_never_current() {
    let keys = keys(1, &[1, 2, 3, 2, 1, 3]);
    assert_eq!(keys.current_id(), key_id(&key(1)));
    assert_eq!(
      keys.previous_ids(),
      [key_id(&key(2)), key_id(&key(3))]
    );
    assert!(
      EncryptionKeys::new(key(1), vec![key(1)])
        .previous_ids()
        .is_empty()
    );
  }

  #[test]
  fn several_previous_keys_open_and_rewrap() {
    let under_1 = keys(1, &[]).seal("one", "aad").unwrap();
    let under_2 = keys(2, &[]).seal("two", "aad").unwrap();
    let under_3 = keys(3, &[]).seal("three", "aad").unwrap();
    let rotated = keys(4, &[1, 2, 3]);
    let current = rotated.seal("four", "aad").unwrap();
    for (stored, plain) in [
      (&under_1, "one"),
      (&under_2, "two"),
      (&under_3, "three"),
      (&current, "four"),
    ] {
      assert_eq!(
        rotated.open(stored, "aad").unwrap().as_str(),
        plain
      );
      rotated.verify(stored, "aad").unwrap();
      // Every previous key rewraps to the current one, which
      // opens it alone.
      let rewrapped = rotated.rewrap(stored, "aad").unwrap();
      assert_eq!(
        classify(&rewrapped),
        Classified::Sealed(rotated.current_id())
      );
      assert_eq!(
        keys(4, &[]).open(&rewrapped, "aad").unwrap().as_str(),
        plain
      );
    }
    // A key which is not among them is still unknown.
    let under_5 = keys(5, &[]).seal("five", "aad").unwrap();
    let err = rotated.open(&under_5, "aad").unwrap_err().to_string();
    assert!(err.contains("unknown key id"), "{err}");
    assert!(rotated.rewrap(&under_5, "aad").is_err());
    // A previous key can't open another previous key's values.
    assert!(keys(1, &[2]).open(&under_3, "aad").is_err());
  }

  #[test]
  fn sealing_a_sealed_value_is_refused() {
    let keys = keys(1, &[]);
    let sealed = keys.seal("secret", "aad").unwrap();
    let err = keys.seal(&sealed, "aad").unwrap_err().to_string();
    assert!(err.contains("already encrypted"), "{err}");
    assert!(keys.seal("enc:v1:whatever", "aad").is_err());
  }

  /// A plaintext which only looks sealed (a well formed envelope
  /// under an unknown key id, or under the current id but not made
  /// by it) is sealed under the current key by [seal_any], and opens
  /// back to exactly that text.
  #[test]
  fn seal_any_seals_values_which_look_sealed() {
    let keys = keys(1, &[]);
    assert_eq!(keys.seal_any("", "aad").unwrap(), "");
    let looks_sealed = [
      String::from("enc:v1:0123456789abcdef:AA:AA:AA:AA"),
      format!("{SEALED_PREFIX}{}:AA:AA:AA:AA", keys.current_id()),
      String::from("enc:v1:garbage"),
      String::from("plain"),
    ];
    for plaintext in looks_sealed {
      assert!(keys.verify(&plaintext, "aad").is_err());
      let sealed = keys.seal_any(&plaintext, "aad").unwrap();
      assert_eq!(
        classify(&sealed),
        Classified::Sealed(keys.current_id())
      );
      assert_eq!(
        keys.open(&sealed, "aad").unwrap().as_str(),
        plaintext
      );
      keys.verify(&sealed, "aad").unwrap();
    }
  }

  #[test]
  fn classify_values() {
    let keys = keys(1, &[]);
    let sealed = keys.seal("secret", "aad").unwrap();
    assert_eq!(classify(""), Classified::Empty);
    assert_eq!(classify("plain"), Classified::Plain);
    assert_eq!(classify("enc:v2:something"), Classified::Plain);
    assert_eq!(
      classify(&sealed),
      Classified::Sealed(keys.current_id())
    );
    assert!(is_sealed(&sealed));
    assert!(!is_sealed("plain"));

    let envelope = sealed.splitn(4, ':').nth(3).unwrap();
    let malformed = [
      // Bad kid hex.
      format!("{SEALED_PREFIX}zzzzzzzzzzzzzzzz:{envelope}"),
      format!("{SEALED_PREFIX}ABCDEF0123456789:{envelope}"),
      format!("{SEALED_PREFIX}abc:{envelope}"),
      // Wrong number of parts.
      format!("{SEALED_PREFIX}{}:a:b:c", keys.current_id()),
      format!("{sealed}:extra"),
      format!("{SEALED_PREFIX}{}", keys.current_id()),
      // Prefix and garbage.
      format!("{SEALED_PREFIX}garbage"),
      SEALED_PREFIX.to_string(),
      format!("{SEALED_PREFIX}{}:a b:c:d:e", keys.current_id()),
    ];
    for value in malformed {
      assert_eq!(classify(&value), Classified::Malformed, "{value}");
      assert!(is_sealed(&value));
      let err = keys.open(&value, "aad").unwrap_err().to_string();
      assert!(err.contains("malformed"), "{err}");
    }
  }

  #[test]
  fn rewrap_moves_previous_to_current_keeping_the_data_layer() {
    let old = keys(1, &[]).seal("secret", "aad").unwrap();
    let rotated = keys(2, &[1]);
    let new = rotated.rewrap(&old, "aad").unwrap();
    assert_eq!(
      classify(&new),
      Classified::Sealed(rotated.current_id())
    );
    assert_eq!(rotated.open(&new, "aad").unwrap().as_str(), "secret");
    // Opens under the new key alone.
    assert_eq!(
      keys(2, &[]).open(&new, "aad").unwrap().as_str(),
      "secret"
    );
    // Data layer (nonce, data) byte identical; key layer rewrapped.
    let (old_parts, new_parts) = (parts(&old), parts(&new));
    assert_eq!(old_parts[3..], new_parts[3..]);
    assert_ne!(old_parts[1..3], new_parts[1..3]);
    // Under current: unchanged.
    assert_eq!(rotated.rewrap(&new, "aad").unwrap(), new);
    // Wrong aad: fails, nothing relabelled.
    assert!(rotated.rewrap(&old, "other").is_err());
    // Unknown kid, plaintext and empty: errors.
    let err = keys(3, &[]).rewrap(&old, "aad").unwrap_err();
    assert!(err.to_string().contains("unknown key id"));
    assert!(rotated.rewrap("plain", "aad").is_err());
    assert!(rotated.rewrap("", "aad").is_err());
  }

  #[test]
  fn bytes_seal_and_open() {
    let keys = keys(1, &[]);
    for data in [&b""[..], b"x", &[0u8, 159, 146, 150], &[7u8; 5000]]
    {
      let sealed = keys.seal_bytes(data, "aad").unwrap();
      assert_eq!(sealed.kid, keys.current_id());
      assert_eq!(sealed.key.len(), KEY_LAYER_LEN);
      // No base64: the data layer is its nonce, the data and the tag.
      assert_eq!(sealed.data.len(), MIN_DATA_LAYER_LEN + data.len());
      let opened = keys
        .open_bytes(sealed.kid, &sealed.key, &sealed.data, "aad")
        .unwrap();
      assert_eq!(*opened, data);
      // Fresh randomness per seal, in both layers.
      let again = keys.seal_bytes(data, "aad").unwrap();
      assert_ne!(again.key, sealed.key);
      assert_ne!(again.data, sealed.data);
    }
  }

  /// The binary form is the envelope of the text form: the same
  /// layers, without the base64 and the cipher markers.
  #[test]
  fn bytes_are_the_envelope_of_the_text_form() {
    let keys = keys(1, &[]);
    let sealed = keys.seal_bytes(b"secret", "aad").unwrap();
    let envelope =
      envelope_of_bytes(&sealed.key, &sealed.data).unwrap();
    let text = sealed_text(sealed.kid, &envelope);
    assert_eq!(keys.open(&text, "aad").unwrap().as_str(), "secret");
    assert_eq!(layer_bytes(&envelope.key).unwrap(), sealed.key);
    assert_eq!(layer_bytes(&envelope.data).unwrap(), sealed.data);
    // And back from a value sealed as text.
    let text = keys.seal("other", "aad").unwrap();
    let Stored::Sealed(kid, envelope) = parse(&text).unwrap() else {
      panic!("not sealed");
    };
    let key = layer_bytes(&envelope.key).unwrap();
    let data = layer_bytes(&envelope.data).unwrap();
    assert_eq!(
      *keys.open_bytes(kid, &key, &data, "aad").unwrap(),
      *b"other"
    );
    // A layer of another cipher is not taken for one of this.
    let other = EncryptedData {
      nonce: envelope.data.nonce.clone(),
      data: envelope
        .data
        .data
        .replace("xchacha20poly1305", "aes256gcm"),
    };
    assert!(layer_bytes(&other).is_err());
  }

  #[test]
  fn bytes_fail_under_wrong_aad_key_or_data() {
    let keys = keys(1, &[]);
    let sealed = keys.seal_bytes(b"secret", "komodo:a:1").unwrap();
    let open =
      |keys: &EncryptionKeys, key: &[u8], data: &[u8], aad| {
        keys.open_bytes(sealed.kid, key, data, aad)
      };
    assert!(
      open(&keys, &sealed.key, &sealed.data, "komodo:a:1").is_ok()
    );
    assert!(
      open(&keys, &sealed.key, &sealed.data, "komodo:a:2").is_err()
    );
    // A changed byte in either layer.
    for index in [0, 30, sealed.key.len() - 1] {
      let mut key = sealed.key.clone();
      key[index] ^= 1;
      assert!(open(&keys, &key, &sealed.data, "komodo:a:1").is_err());
    }
    for index in [0, 30, sealed.data.len() - 1] {
      let mut data = sealed.data.clone();
      data[index] ^= 1;
      assert!(open(&keys, &sealed.key, &data, "komodo:a:1").is_err());
    }
    // Layers of the wrong length are malformed, not opened.
    let err =
      open(&keys, &sealed.key[1..], &sealed.data, "komodo:a:1")
        .unwrap_err()
        .to_string();
    assert!(err.contains("malformed"), "{err}");
    assert!(
      open(&keys, &sealed.key, &sealed.data[..39], "komodo:a:1")
        .is_err()
    );
    // A key which is not configured is named.
    let err = open(
      &super::tests::keys(2, &[]),
      &sealed.key,
      &sealed.data,
      "komodo:a:1",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown key id"), "{err}");
    assert!(err.contains(&sealed.kid.to_string()), "{err}");
  }

  #[test]
  fn bytes_rewrap_moves_the_key_layer_only() {
    let old = keys(1, &[]).seal_bytes(b"secret", "aad").unwrap();
    let rotated = keys(2, &[1]);
    // A previous key opens its values.
    assert_eq!(
      *rotated
        .open_bytes(old.kid, &old.key, &old.data, "aad")
        .unwrap(),
      *b"secret"
    );
    let key = rotated
      .rewrap_bytes(old.kid, &old.key, &old.data, "aad")
      .unwrap();
    assert_eq!(key.len(), KEY_LAYER_LEN);
    assert_ne!(key, old.key);
    // The data layer as it is opens under the new key alone.
    let current = rotated.current_id();
    assert_eq!(
      *keys(2, &[])
        .open_bytes(current, &key, &old.data, "aad")
        .unwrap(),
      *b"secret"
    );
    // Under the current key: the key layer comes back as it is.
    assert_eq!(
      rotated
        .rewrap_bytes(current, &key, &old.data, "aad")
        .unwrap(),
      key
    );
    // Wrong aad, a data layer which doesn't open, an unknown key:
    // errors, nothing relabelled.
    assert!(
      rotated
        .rewrap_bytes(old.kid, &old.key, &old.data, "other")
        .is_err()
    );
    let other = keys(1, &[]).seal_bytes(b"other!", "aad").unwrap();
    assert!(
      rotated
        .rewrap_bytes(old.kid, &old.key, &other.data, "aad")
        .is_err()
    );
    let err = keys(3, &[])
      .rewrap_bytes(old.kid, &old.key, &old.data, "aad")
      .unwrap_err();
    assert!(err.to_string().contains("unknown key id"));
  }

  #[test]
  fn rewrap_authenticates_the_data_layer() {
    let old = keys(1, &[]).seal("secret", "aad").unwrap();
    let other = keys(1, &[]).seal("other!", "aad").unwrap();
    // Key layer of `old` with the data layer of `other`.
    let (old_parts, other_parts) = (parts(&old), parts(&other));
    let spliced = format!(
      "{SEALED_PREFIX}{}:{}:{}:{}:{}",
      old_parts[0],
      old_parts[1],
      old_parts[2],
      other_parts[3],
      other_parts[4]
    );
    assert!(keys(2, &[1]).rewrap(&spliced, "aad").is_err());
  }
}
