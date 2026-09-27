use std::{fmt, str::FromStr, sync::Arc};

use anyhow::{Context as _, anyhow};
use hmac::{Hmac, KeyInit as _, Mac as _};
use mogh_encryption::{
  BASE64URL, Cipher, EnvelopeEncryptedData, Key, aead,
};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Marks a stored value as sealed by [EncryptionKeys::seal].
/// Values without it are plaintext: written before encryption
/// was enabled, or not secret. The version leaves room for
/// another stored form later.
pub const SEALED_PREFIX: &str = "enc:v1:";

/// Stands in for a secret in api responses. Same as the
/// `mogh_auth` redaction, so `empty_or_redacted` treats a
/// returned value as unchanged.
pub const REDACTED: &str = "##############";

/// Both envelope layers use XChaCha20-Poly1305: its 192 bit
/// nonce makes random nonces safe at any volume.
const CIPHER: Cipher = Cipher::XChaCha20Poly1305;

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

/// Decode a configured key: base64url or standard base64
/// (`openssl rand -base64 32`), padded or not, surrounding
/// whitespace ignored. Must decode to exactly 32 bytes.
/// Errors never include the input.
pub fn decode_key(encoded: &str) -> anyhow::Result<Key> {
  let encoded = encoded.trim().trim_end_matches('=');
  if encoded.is_empty() {
    return Err(anyhow!("Encryption key is empty"));
  }
  // Sized up front: a reallocation would leave an unwiped copy.
  let mut normalized =
    Zeroizing::new(String::with_capacity(encoded.len() + 3));
  normalized.extend(encoded.chars().map(|c| match c {
    '+' => '-',
    '/' => '_',
    c => c,
  }));
  while !normalized.len().is_multiple_of(4) {
    normalized.push('=');
  }
  let decoded =
    Zeroizing::new(BASE64URL.decode(normalized.as_bytes()).map_err(
      |_| anyhow!("Encryption key is not valid base64 / base64url"),
    )?);
  Key::from_slice(&decoded).ok_or_else(|| {
    anyhow!(
      "Encryption key must decode to {} bytes, got {}. Generate one with `openssl rand -base64 32`",
      Key::LEN,
      decoded.len()
    )
  })
}

/// The base64url (padded) text form of a key, which
/// [decode_key] reads back. Wiped on drop.
pub fn encode_key(key: &Key) -> Zeroizing<String> {
  key.to_base64url()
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
#[derive(Debug)]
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
    if plaintext.is_empty() {
      return Ok(String::new());
    }
    if is_sealed(plaintext) {
      return Err(anyhow!(
        "value looks like an already encrypted value"
      ));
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
    let data_key = aead::decrypt(&envelope.key, previous, &aad)
      .with_context(|| auth_failed(kid))?;
    let data_key = Key::from_slice(&data_key).with_context(|| {
      format!("{} | data key is not 32 bytes", auth_failed(kid))
    })?;
    aead::decrypt(&envelope.data, &data_key, &aad)
      .with_context(|| auth_failed(kid))?;
    let key = aead::encrypt(
      data_key.as_bytes(),
      &self.current.key,
      &aad,
      CIPHER,
    )
    .context("Failed to encrypt data key")?;
    let envelope = EnvelopeEncryptedData {
      key,
      data: envelope.data,
    };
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
    let bytes = aead::envelope_decrypt(envelope, key, &aad)
      .with_context(|| auth_failed(kid))?;
    // Checked in place: `String::from_utf8` would hand the bytes
    // to an error value which is never wiped.
    let text = std::str::from_utf8(&bytes)
      .map_err(|_| anyhow!("Decrypted value is not valid UTF-8"))?;
    Ok(Zeroizing::new(text.to_string()))
  }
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
  fn decode_key_accepts_the_common_encodings() {
    let original = key(0xfb);
    let url_padded = encode_key(&original);
    assert!(url_padded.ends_with('='));
    let url_unpadded = url_padded.trim_end_matches('=').to_string();
    let standard = url_padded.replace('-', "+").replace('_', "/");
    assert!(standard.contains('+') || standard.contains('/'));
    for encoded in [
      url_padded.to_string(),
      url_unpadded.clone(),
      standard.clone(),
      standard.trim_end_matches('=').to_string(),
      format!("  {}\n", *url_padded),
      format!("\t{url_unpadded} "),
    ] {
      assert_eq!(
        decode_key(&encoded).unwrap(),
        original,
        "{encoded}"
      );
    }
  }

  #[test]
  fn decode_key_errors_do_not_include_input() {
    let short = BASE64URL.encode(&[0x5au8; 31]);
    let long = BASE64URL.encode(&[0x5au8; 33]);
    for input in [short.as_str(), long.as_str(), "not base64 !!", ""]
    {
      let err = format!("{:#}", decode_key(input).unwrap_err());
      if !input.is_empty() {
        assert!(!err.contains(input), "{err}");
      }
      assert!(!err.contains("Wlpa"), "{err}");
    }
    let err = decode_key(&short).unwrap_err().to_string();
    assert!(err.contains("got 31"), "{err}");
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
