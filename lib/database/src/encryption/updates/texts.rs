//! The stored form of the texts of an Update: all of them sealed
//! together, at `sealed` of the Update's document.
//!
//! An Update holds up to two tomls and three texts per log, most of
//! them short (a command, a line of output). Sealed one by one as the
//! other fields are (`enc:v1:<key id>:<envelope>`), each carries an
//! envelope of its own (about 190 bytes) and its ciphertext as base64,
//! which no block compression of the database reduces: the Updates
//! took about five times the space they took in plaintext. So the
//! texts of one Update are stored as one value:
//!
//! 1. Framed in order ([UpdateTexts]): the tomls, then each log's
//!    command, stdout and stderr.
//! 2. Compressed (raw DEFLATE), unless that makes them longer.
//! 3. Sealed in one envelope under the current key, bound to the
//!    Update's id ([UPDATE_SEALED]).
//! 4. Stored as binary ([sealed_document], of the subtype
//!    [SEALED_SUBTYPE]), next to the Update's other fields, which stay
//!    as they are (also each log's stage, success and times: queries
//!    match on them):
//!
//! ```text
//! sealed: {
//!   v: 1,
//!   kid: "<key id>",
//!   key: <the key layer: nonce, wrapped data key>,
//!   data: <the data layer: nonce, sealed texts>,
//! }
//! ```
//!
//! The texts' own places (`prev_toml`, `current_toml`, each log's
//! `command`, `stdout` and `stderr`) are left empty. A text which is
//! stored in its place all the same (an Update written before 2.4, a
//! log pushed without sealing) is plaintext: it reads from there as it
//! is, and the pass of a start seals it with the others
//! ([super::seal_updates]).
//!
//! Compressing before sealing makes the length of `data` depend on how
//! much the texts repeat, besides how long they are. That tells
//! something only to who can both choose a part of the texts and read
//! the stored length back, again and again: Core returns the length to
//! no one (a non admin's ListUpdates query can't name `sealed`), and
//! the database's own compression of the plaintext stored before 2.4
//! told the same.

use std::{
  io::{Read as _, Write as _},
  sync::Arc,
};

use anyhow::{Context as _, anyhow};
use flate2::{
  Compression, read::DeflateDecoder, write::DeflateEncoder,
};
use zeroize::{Zeroize as _, Zeroizing};

use crate::bson::{Binary, Bson, Document, doc, spec::BinarySubtype};

use super::super::{
  fields::UPDATE_SEALED,
  format::{
    EncryptionKeys, KEY_LAYER_LEN, KeyId, MIN_DATA_LAYER_LEN,
    SealedBytes,
  },
};

/// The key of an Update's document which holds its sealed texts.
pub const SEALED: &str = UPDATE_SEALED.path;

/// The path of the key id of an Update's sealed texts.
pub const SEALED_KID: &str = "sealed.kid";

/// The path of the key layer of an Update's sealed texts. Random per
/// write (a seal draws a new data key, a rewrap a new nonce), so it
/// pins the sealed texts as read in a compare-and-swap filter, small
/// whatever their size.
pub const SEALED_KEY: &str = "sealed.key";

/// The version of the stored form (`sealed.v`): this layout of the
/// document, of the frame, and XChaCha20-Poly1305 for both layers.
pub const SEALED_VERSION: i64 = 1;

/// The BSON binary subtype of the layers of an Update's sealed texts:
/// the first of the user defined ones. Not the generic subtype (0),
/// which the JSON form of a document writes as an array of numbers
/// and reads back as one: a database backup (JSON lines) would
/// restore the layers as arrays, which no longer open. Any other
/// subtype is written as base64 with its subtype, and reads back as
/// the binary it was.
pub const SEALED_SUBTYPE: BinarySubtype =
  BinarySubtype::UserDefined(0x80);

/// The bytes of a layer as they are stored ([SEALED_SUBTYPE]).
pub fn sealed_binary(bytes: Vec<u8>) -> Binary {
  Binary {
    subtype: SEALED_SUBTYPE,
    bytes,
  }
}

/// The keys of an Update's document which are the places of its
/// tomls.
pub const PREV_TOML: &str = "prev_toml";
pub const CURRENT_TOML: &str = "current_toml";

/// The key of an Update's document which holds its logs.
pub const LOGS: &str = "logs";

/// The keys of the texts of a log, in the order they are framed.
pub const LOG_TEXTS: [&str; 3] = ["command", "stdout", "stderr"];

/// The texts are sealed as they are.
const STORED: u8 = 0;
/// The texts are sealed compressed: their length, then raw DEFLATE.
const DEFLATE: u8 = 1;

/// The DEFLATE level: about a quarter of the size of logs and tomls at
/// over 100 MB/s. Higher levels gain a percent for a third more time.
const DEFLATE_LEVEL: u32 = 6;

/// The most the texts of an Update open to. An Update is at most 16
/// MiB with its texts in plaintext; this only keeps a value which
/// claims more from being allocated.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// An upper bound of how much longer an Update is stored with its
/// `texts` places sealed together than serialized with them in place:
/// the length of each in the frame, the envelope, and the `sealed`
/// document around it. (Compression is only kept when it shortens
/// the texts, so it adds nothing.)
pub const fn sealed_overhead(texts: usize) -> usize {
  5 * texts + 256
}

/// The place of a text of an Update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
  PrevToml,
  CurrentToml,
  /// Of the log at the index, the text at the index of [LOG_TEXTS].
  Log(usize, usize),
}

/// The texts of an Update, by their places. Wiped when dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateTexts {
  pub prev_toml: String,
  pub current_toml: String,
  /// Of each log, in order: its command, stdout and stderr
  /// ([LOG_TEXTS]).
  pub logs: Vec<[String; 3]>,
}

impl Drop for UpdateTexts {
  fn drop(&mut self) {
    self.prev_toml.zeroize();
    self.current_toml.zeroize();
    for text in self.logs.iter_mut().flatten() {
      text.zeroize();
    }
  }
}

impl UpdateTexts {
  /// Whether every text is empty: there is nothing to seal.
  pub fn is_empty(&self) -> bool {
    self.prev_toml.is_empty()
      && self.current_toml.is_empty()
      && self.logs.iter().flatten().all(String::is_empty)
  }

  /// How many places the texts have, empty or not.
  pub fn places(&self) -> usize {
    2 + 3 * self.logs.len()
  }

  /// The text at `place`, of a log which is added when the texts
  /// don't reach it.
  pub fn at(&mut self, place: Place) -> &mut String {
    match place {
      Place::PrevToml => &mut self.prev_toml,
      Place::CurrentToml => &mut self.current_toml,
      Place::Log(log, text) => {
        if self.logs.len() <= log {
          self.logs.resize_with(log + 1, Default::default);
        }
        &mut self.logs[log][text]
      }
    }
  }

  /// The texts as one frame: the number of logs, then each text as
  /// its length and its bytes (the tomls, then each log's three).
  /// Numbers are LEB128. The logs after the last one with a text are
  /// left out.
  fn frame(&self) -> Zeroizing<Vec<u8>> {
    let logs = self
      .logs
      .iter()
      .rposition(|log| log.iter().any(|text| !text.is_empty()))
      .map_or(0, |last| last + 1);
    let logs = &self.logs[..logs];
    let texts = || {
      [&self.prev_toml, &self.current_toml]
        .into_iter()
        .chain(logs.iter().flatten())
    };
    let len = varint_len(logs.len())
      + texts()
        .map(|text| varint_len(text.len()) + text.len())
        .sum::<usize>();
    // Sized up front: growing would leave copies behind, not wiped.
    let mut frame = Zeroizing::new(Vec::with_capacity(len));
    put_varint(&mut frame, logs.len());
    for text in texts() {
      put_varint(&mut frame, text.len());
      frame.extend_from_slice(text.as_bytes());
    }
    frame
  }

  /// The texts of a [frame](UpdateTexts::frame).
  fn from_frame(frame: &[u8]) -> anyhow::Result<UpdateTexts> {
    let mut reader = FrameReader { rest: frame };
    let logs = reader.varint()?;
    // Each log takes at least the lengths of its three texts.
    if logs > reader.rest.len() / 3 {
      return Err(malformed());
    }
    let mut texts = UpdateTexts::default();
    texts.prev_toml = reader.text()?;
    texts.current_toml = reader.text()?;
    texts.logs.reserve_exact(logs);
    for _ in 0..logs {
      let log = [reader.text()?, reader.text()?, reader.text()?];
      texts.logs.push(log);
    }
    if !reader.rest.is_empty() {
      return Err(malformed());
    }
    Ok(texts)
  }
}

/// The error of sealed texts which opened, but don't hold what
/// [seal_texts] seals. Never quotes them.
fn malformed() -> anyhow::Error {
  anyhow!("The sealed texts of the Update are malformed")
}

/// How many bytes [put_varint] writes for `value`.
fn varint_len(value: usize) -> usize {
  let bits = usize::BITS - value.max(1).leading_zeros();
  bits.div_ceil(7) as usize
}

/// `value` as LEB128: 7 bits per byte from the lowest, the high bit
/// set on all but the last.
fn put_varint(out: &mut Vec<u8>, mut value: usize) {
  while value >= 0x80 {
    out.push(value as u8 | 0x80);
    value >>= 7;
  }
  out.push(value as u8);
}

struct FrameReader<'a> {
  rest: &'a [u8],
}

impl FrameReader<'_> {
  /// The next number ([put_varint]), of at most 63 bits.
  fn varint(&mut self) -> anyhow::Result<usize> {
    let mut value = 0u64;
    for shift in (0..63).step_by(7) {
      let (&byte, rest) =
        self.rest.split_first().ok_or_else(malformed)?;
      self.rest = rest;
      value |= u64::from(byte & 0x7f) << shift;
      if byte & 0x80 == 0 {
        return usize::try_from(value).map_err(|_| malformed());
      }
    }
    Err(malformed())
  }

  /// The next text: its length, then as many bytes of UTF-8.
  fn text(&mut self) -> anyhow::Result<String> {
    let len = self.varint()?;
    if len > self.rest.len() {
      return Err(malformed());
    }
    let (text, rest) = self.rest.split_at(len);
    self.rest = rest;
    // Checked in place: the error holds none of the text.
    let text = std::str::from_utf8(text).map_err(|_| malformed())?;
    Ok(text.to_owned())
  }
}

/// The frame as it is sealed: compressed ([DEFLATE], with the frame's
/// length first), or as it is ([STORED]) when that is no longer (short
/// texts, or ones which don't compress).
fn pack(frame: &[u8]) -> anyhow::Result<Zeroizing<Vec<u8>>> {
  let mut packed = Vec::with_capacity(frame.len() / 3 + 32);
  packed.push(DEFLATE);
  put_varint(&mut packed, frame.len());
  let mut encoder =
    DeflateEncoder::new(packed, Compression::new(DEFLATE_LEVEL));
  let packed = encoder
    .write_all(frame)
    .and_then(|()| encoder.finish())
    .map(Zeroizing::new)
    .context("Failed to compress the texts of an Update")?;
  if packed.len() <= frame.len() {
    return Ok(packed);
  }
  let mut stored =
    Zeroizing::new(Vec::with_capacity(frame.len() + 1));
  stored.push(STORED);
  stored.extend_from_slice(frame);
  Ok(stored)
}

/// The frame [pack] packed.
fn unpack(packed: &[u8]) -> anyhow::Result<Zeroizing<Vec<u8>>> {
  let (&codec, packed) =
    packed.split_first().ok_or_else(malformed)?;
  match codec {
    STORED => Ok(Zeroizing::new(packed.to_vec())),
    DEFLATE => {
      let mut reader = FrameReader { rest: packed };
      let len = reader.varint()?;
      if len > MAX_FRAME_BYTES {
        return Err(malformed());
      }
      let mut frame = Zeroizing::new(Vec::with_capacity(len));
      // One byte more than claimed is read, to tell a longer frame.
      DeflateDecoder::new(reader.rest)
        .take(len as u64 + 1)
        .read_to_end(&mut frame)
        .map_err(|_| malformed())?;
      if frame.len() != len {
        return Err(malformed());
      }
      Ok(frame)
    }
    _ => Err(anyhow!(
      "The sealed texts of the Update are packed in a way this version doesn't know ({codec})"
    )),
  }
}

/// Up to how many bytes of an Update's texts are sealed or opened on
/// the thread which asks for it ([work_on_texts]). DEFLATE takes about
/// a millisecond per 100 KB of text, so this holds a thread of the
/// async runtime for a sixth of a millisecond at most, and the texts
/// of most Updates (a command, a few lines of output) are far shorter.
/// The output of a build or a script can be megabytes, a tenth of a
/// second and more of work, which would stall every other task
/// scheduled on that thread meanwhile: it goes to the blocking pool.
pub const INLINE_TEXT_BYTES: usize = 16 * 1024;

/// Runs `work`, which seals or opens `bytes` bytes of the texts of an
/// Update, on this thread when they are at most [INLINE_TEXT_BYTES],
/// else on tokio's blocking pool. `None`: how many isn't known before
/// the work is done (sealed texts opened to be sealed again with
/// others: only their frame tells how long they are), so it goes to
/// the blocking pool too.
pub async fn work_on_texts<T: Send + 'static>(
  bytes: Option<usize>,
  work: impl FnOnce() -> T + Send + 'static,
) -> anyhow::Result<T> {
  if bytes.is_some_and(|bytes| bytes <= INLINE_TEXT_BYTES) {
    return Ok(work());
  }
  tokio::task::spawn_blocking(work)
    .await
    .context("Failed to seal or open the texts of an Update")
}

/// Seals the texts of the Update with the id (the hex of its `_id`)
/// together under the current key, bound to the Update. Store the
/// result at [SEALED] ([sealed_document]), and the texts' own places
/// empty. Not for texts which are all empty ([UpdateTexts::is_empty]):
/// such an Update stores nothing there.
pub fn seal_texts(
  keys: &EncryptionKeys,
  texts: &UpdateTexts,
  id: &str,
) -> anyhow::Result<SealedBytes> {
  let packed = pack(&texts.frame())?;
  keys
    .seal_bytes(&packed, &UPDATE_SEALED.aad(id))
    .context("Failed to encrypt the texts of an Update")
}

/// The texts [seal_texts] sealed for the Update with the id, opened
/// under the current or a previous key.
pub fn open_texts(
  keys: &EncryptionKeys,
  sealed: &StoredSealed<'_>,
  id: &str,
) -> anyhow::Result<UpdateTexts> {
  open_packed(keys, sealed, id)?.unpack()
}

/// [open_texts] in two steps: the texts decrypted, still packed. How
/// long they are unpacked ([PackedTexts::frame_len]) only shows once
/// they are decrypted (how well they compressed), and tells how much
/// work unpacking them is before it is done.
fn open_packed(
  keys: &EncryptionKeys,
  sealed: &StoredSealed<'_>,
  id: &str,
) -> anyhow::Result<PackedTexts> {
  keys
    .open_bytes(
      sealed.kid,
      sealed.key,
      sealed.data,
      &UPDATE_SEALED.aad(id),
    )
    .map(PackedTexts)
}

/// The texts of an Update decrypted, still packed ([pack]). Wiped when
/// dropped.
struct PackedTexts(Zeroizing<Vec<u8>>);

impl PackedTexts {
  /// How long the frame of the texts is once unpacked: what
  /// [PackedTexts::unpack] inflates and reads. As the packing claims it
  /// (unpacking checks it), and 0 for packing which doesn't parse,
  /// which unpacking refuses at once.
  fn frame_len(&self) -> usize {
    match self.0.split_first() {
      Some((&DEFLATE, rest)) => {
        FrameReader { rest }.varint().unwrap_or_default()
      }
      Some((_, rest)) => rest.len(),
      None => 0,
    }
  }

  /// The texts.
  fn unpack(self) -> anyhow::Result<UpdateTexts> {
    UpdateTexts::from_frame(&unpack(&self.0)?)
  }
}

/// The error of sealed texts this version can't read: another `v`
/// ([Stored::Malformed]).
fn unknown_form() -> anyhow::Error {
  anyhow!(
    "The texts sealed at '{SEALED}' are in a form this version doesn't know"
  )
}

/// [open_texts] of what an Update's document holds at [SEALED]
/// (`value`, see [stored_sealed]): none when nothing is sealed there.
fn open_stored(
  keys: &EncryptionKeys,
  value: Option<&Bson>,
  id: &str,
) -> anyhow::Result<Option<UpdateTexts>> {
  match stored_sealed(value) {
    Stored::Absent => Ok(None),
    Stored::Sealed(sealed) => open_texts(keys, &sealed, id).map(Some),
    Stored::Malformed => Err(unknown_form()),
  }
}

/// [open_stored] for an async caller, with the work on the blocking
/// pool when it is large ([work_on_texts]): sealed texts which are
/// short are decrypted on this thread, and unpacked on it too when
/// they are short unpacked (output which repeats one line is some
/// hundred times longer than its sealed form).
pub async fn open_stored_async(
  keys: Arc<EncryptionKeys>,
  value: Option<Bson>,
  id: String,
) -> anyhow::Result<Option<UpdateTexts>> {
  let packed = match stored_sealed(value.as_ref()) {
    Stored::Absent => return Ok(None),
    Stored::Malformed => return Err(unknown_form()),
    Stored::Sealed(sealed)
      if sealed.data.len() <= INLINE_TEXT_BYTES =>
    {
      open_packed(&keys, &sealed, &id)?
    }
    Stored::Sealed(sealed) => {
      let bytes = sealed.data.len();
      return work_on_texts(Some(bytes), move || {
        open_stored(&keys, value.as_ref(), &id)
      })
      .await?;
    }
  };
  let bytes = packed.frame_len();
  work_on_texts(Some(bytes), move || packed.unpack())
    .await?
    .map(Some)
}

/// The document stored at [SEALED].
pub fn sealed_document(sealed: SealedBytes) -> Document {
  doc! {
    "v": SEALED_VERSION as i32,
    "kid": sealed.kid.to_string(),
    "key": sealed_binary(sealed.key),
    "data": sealed_binary(sealed.data),
  }
}

/// The sealed texts of an Update, as its document holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoredSealed<'a> {
  /// The key they are sealed under.
  pub kid: KeyId,
  /// The key layer ([SealedBytes::key]).
  pub key: &'a [u8],
  /// The data layer ([SealedBytes::data]).
  pub data: &'a [u8],
}

/// What an Update's document holds at [SEALED].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored<'a> {
  /// Nothing: an Update without texts, or with all of them in their
  /// own places (written before 2.4).
  Absent,
  /// Its sealed texts.
  Sealed(StoredSealed<'a>),
  /// Anything else: a form this version doesn't know (another `v`: a
  /// later version wrote it), or a value changed on the database.
  /// Never opened or overwritten, as it is not known what it held.
  Malformed,
}

/// Reads what an Update's document holds at [SEALED] (`value`: what
/// is there), without keys.
pub fn stored_sealed(value: Option<&Bson>) -> Stored<'_> {
  match value {
    None | Some(Bson::Null) => Stored::Absent,
    Some(value) => parse_sealed(value)
      .map(Stored::Sealed)
      .unwrap_or(Stored::Malformed),
  }
}

fn parse_sealed(value: &Bson) -> Option<StoredSealed<'_>> {
  let sealed = value.as_document()?;
  // A number of any width: a backup restores it as it was written,
  // other tools may not.
  let version = match sealed.get("v")? {
    Bson::Int32(version) => i64::from(*version),
    Bson::Int64(version) => *version,
    _ => return None,
  };
  if version != SEALED_VERSION {
    return None;
  }
  let kid = sealed.get_str("kid").ok()?.parse().ok()?;
  let key = binary(sealed.get("key")?)?;
  let data = binary(sealed.get("data")?)?;
  (key.len() == KEY_LAYER_LEN && data.len() >= MIN_DATA_LAYER_LEN)
    .then_some(StoredSealed { kid, key, data })
}

fn binary(value: &Bson) -> Option<&[u8]> {
  match value {
    Bson::Binary(Binary { subtype, bytes })
      if *subtype == SEALED_SUBTYPE =>
    {
      Some(bytes)
    }
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use mogh_encryption::Key;

  use crate::bson::{self, oid::ObjectId};

  use super::*;

  fn keys(current: u8, previous: &[u8]) -> EncryptionKeys {
    let key = |byte| Key::from_bytes(&mut [byte; 32]);
    EncryptionKeys::new(
      key(current),
      previous.iter().copied().map(key).collect(),
    )
  }

  fn texts(
    prev_toml: &str,
    current_toml: &str,
    logs: &[[&str; 3]],
  ) -> UpdateTexts {
    let mut texts = UpdateTexts::default();
    texts.prev_toml = prev_toml.to_string();
    texts.current_toml = current_toml.to_string();
    texts.logs =
      logs.iter().map(|log| log.map(str::to_string)).collect();
    texts
  }

  /// A config change and its deploy.
  fn deploy() -> UpdateTexts {
    texts(
      "[[deployment]]\nname = \"api\"\n[deployment.config]\nenvironment = \"\"\n",
      "[[deployment]]\nname = \"api\"\n[deployment.config]\nenvironment = \"DB=hunter2\"\n",
      &[
        ["", "{ \"environment\": \"DB=hunter2\" }", ""],
        [
          "docker run -d --name api --env DB=\"hunter2\" api:1",
          "container-id",
          "warning: é",
        ],
      ],
    )
  }

  /// Text which repeats nothing: `len` chars drawn from 90, other
  /// ones for another `seed`.
  fn noise(seed: u64, len: usize) -> String {
    let mut state = 0x9e3779b97f4a7c15u64 ^ (seed << 32 | seed);
    (0..len)
      .map(|_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        char::from(b'!' + (state % 90) as u8)
      })
      .collect()
  }

  fn stored(document: &Document) -> StoredSealed<'_> {
    match stored_sealed(document.get(SEALED)) {
      Stored::Sealed(sealed) => sealed,
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn varints_round_trip() {
    for value in [
      0usize,
      1,
      127,
      128,
      300,
      16_383,
      16_384,
      (1 << 21) - 1,
      1 << 21,
      15 * 1024 * 1024,
      u32::MAX as usize,
      (1 << 62) + 5,
    ] {
      let mut bytes = Vec::new();
      put_varint(&mut bytes, value);
      assert_eq!(bytes.len(), varint_len(value), "{value}");
      let mut reader = FrameReader { rest: &bytes };
      assert_eq!(reader.varint().unwrap(), value);
      assert!(reader.rest.is_empty());
    }
    assert_eq!(varint_len(0), 1);
    assert_eq!(varint_len(127), 1);
    assert_eq!(varint_len(128), 2);
    // Cut short, and one which never ends.
    for bytes in [&[][..], &[0x80], &[0xff; 10]] {
      assert!(FrameReader { rest: bytes }.varint().is_err());
    }
  }

  #[test]
  fn frames_round_trip() {
    let cases = [
      UpdateTexts::default(),
      deploy(),
      texts("only the first toml", "", &[]),
      texts("", "", &[["", "", "stderr of the first log"]]),
      // Empty logs between ones with texts keep their places.
      texts("", "", &[["", "", ""], ["", "out", ""]]),
      texts("", "", &[["enc:v1:looks sealed", "\0", "é ✓ 日本語"]]),
    ];
    for texts in cases {
      let frame = texts.frame();
      assert_eq!(UpdateTexts::from_frame(&frame).unwrap(), texts);
    }
    // The frame of nothing: no logs, two empty tomls.
    assert_eq!(*UpdateTexts::default().frame(), [0, 0, 0]);
    assert_eq!(
      *texts("ab", "", &[["c", "", ""]]).frame(),
      [1, 2, b'a', b'b', 0, 1, b'c', 0, 0]
    );
  }

  /// The logs after the last one with a text take no room, and read
  /// back as missing: their places are empty in the document anyway.
  #[test]
  fn trailing_logs_without_texts_are_left_out() {
    let with_tail =
      texts("", "", &[["a", "", ""], ["", "", ""], ["", "", ""]]);
    let frame = with_tail.frame();
    assert_eq!(*frame, *texts("", "", &[["a", "", ""]]).frame());
    let read = UpdateTexts::from_frame(&frame).unwrap();
    assert_eq!(read.logs.len(), 1);
    assert_eq!(with_tail.places(), 11);
    assert!(texts("", "", &[["", "", ""]]).is_empty());
    assert!(!with_tail.is_empty());
  }

  #[test]
  fn places_address_the_texts() {
    let mut texts = UpdateTexts::default();
    *texts.at(Place::CurrentToml) = String::from("toml");
    *texts.at(Place::Log(2, 1)) = String::from("stdout");
    assert_eq!(texts.current_toml, "toml");
    assert_eq!(texts.logs.len(), 3);
    assert_eq!(
      texts.logs[2],
      [String::new(), String::from("stdout"), String::new()]
    );
    *texts.at(Place::Log(0, 2)) = String::from("stderr");
    assert_eq!(texts.logs.len(), 3);
    assert_eq!(texts.logs[0][2], "stderr");
    assert_eq!(LOG_TEXTS[1], "stdout");
  }

  #[test]
  fn malformed_frames_are_errors() {
    let frame = deploy().frame();
    // Cut anywhere, or with more after it.
    for end in 0..frame.len() {
      assert!(
        UpdateTexts::from_frame(&frame[..end]).is_err(),
        "{end}"
      );
    }
    let mut longer = frame.to_vec();
    longer.push(0);
    assert!(UpdateTexts::from_frame(&longer).is_err());
    // More logs than the frame could hold, a text longer than what
    // is left, and bytes which are no UTF-8.
    assert!(
      UpdateTexts::from_frame(&[0xff, 0xff, 0x03, 0, 0]).is_err()
    );
    assert!(UpdateTexts::from_frame(&[0, 5, b'a', 0]).is_err());
    assert!(UpdateTexts::from_frame(&[0, 1, 0xff, 0]).is_err());
    let err = UpdateTexts::from_frame(&[0, 2, b'h', b'i'])
      .unwrap_err()
      .to_string();
    assert!(!err.contains("hi"), "{err}");
  }

  #[test]
  fn texts_which_compress_are_packed_compressed() {
    let log = "Step 7/12 : RUN cargo build --release\n".repeat(2000);
    let frame =
      texts("", "", &[["docker build .", &log, ""]]).frame();
    let packed = pack(&frame).unwrap();
    assert_eq!(packed[0], DEFLATE);
    assert!(packed.len() < frame.len() / 50, "{}", packed.len());
    assert_eq!(*unpack(&packed).unwrap(), *frame);

    // The tomls of a config change differ in a line: sealed together
    // they take little more than one of them.
    let toml = (0..200)
      .map(|i| {
        format!("key_{i} = \"{}\"\n", noise(i, 12 + i as usize % 7))
      })
      .collect::<String>();
    let changed = toml.replacen("key_100", "key_changed", 1);
    let one = pack(&texts(&toml, "", &[]).frame()).unwrap().len();
    let both =
      pack(&texts(&toml, &changed, &[]).frame()).unwrap().len();
    assert!(one > toml.len() / 2, "{one}");
    assert!(both < one + one / 10, "{one} {both}");
  }

  /// Short texts (most Updates: a command and a line of output) are
  /// no shorter compressed, and are sealed as they are. Whatever the
  /// texts, packing adds a byte at most.
  #[test]
  fn texts_which_do_not_compress_are_packed_as_they_are() {
    for texts in [
      texts("", "", &[["", "ok", ""]]),
      texts("", "", &[["git pull", "Already up to date.", ""]]),
      texts("", "", &[["", &noise(1, 48), ""]]),
      UpdateTexts::default(),
    ] {
      let frame = texts.frame();
      let packed = pack(&frame).unwrap();
      assert_eq!(packed[0], STORED);
      assert_eq!(packed.len(), frame.len() + 1);
      assert_eq!(*unpack(&packed).unwrap(), *frame);
    }
    for len in [0, 1, 7, 64, 300, 4096, 70_000] {
      let frame =
        texts("", "", &[["", &noise(len as u64, len), ""]]).frame();
      let packed = pack(&frame).unwrap();
      assert!(packed.len() <= frame.len() + 1, "{len}");
      assert_eq!(*unpack(&packed).unwrap(), *frame);
    }
  }

  #[test]
  fn malformed_packs_are_errors() {
    let log = "a line of output\n".repeat(500);
    let frame = texts("", "", &[["", &log, ""]]).frame();
    let packed = pack(&frame).unwrap();
    assert_eq!(packed[0], DEFLATE);
    assert!(unpack(&[]).is_err());
    // Cut short: the frame is shorter than it claims.
    assert!(unpack(&packed[..packed.len() - 4]).is_err());
    // A frame longer than it claims (the length one less).
    let mut reader = FrameReader { rest: &packed[1..] };
    let len = reader.varint().unwrap();
    let mut shorter = vec![DEFLATE];
    put_varint(&mut shorter, len - 1);
    shorter.extend_from_slice(reader.rest);
    assert!(unpack(&shorter).is_err());
    // A length over the limit is refused before anything is read.
    let mut huge = vec![DEFLATE];
    put_varint(&mut huge, MAX_FRAME_BYTES + 1);
    huge.extend_from_slice(reader.rest);
    assert!(unpack(&huge).is_err());
    // Another way of packing (a later version's).
    let err = unpack(&[7, 1, 2, 3]).unwrap_err().to_string();
    assert!(err.contains("doesn't know (7)"), "{err}");
  }

  #[test]
  fn texts_seal_and_open_bound_to_their_update() {
    let keys = keys(1, &[]);
    let id = ObjectId::new().to_hex();
    let texts = deploy();
    let sealed = seal_texts(&keys, &texts, &id).unwrap();
    assert_eq!(sealed.kid, keys.current_id());
    assert_eq!(sealed.key.len(), KEY_LAYER_LEN);
    let document = doc! { SEALED: sealed_document(sealed.clone()) };
    // None of the texts in the stored form.
    let raw = bson::to_vec(&document).unwrap();
    for text in ["hunter2", "deployment", "docker", "environment"] {
      assert!(!raw.windows(text.len()).any(|w| w == text.as_bytes()));
    }
    let stored = stored(&document);
    assert_eq!(stored.kid, sealed.kid);
    assert_eq!(stored.key, sealed.key);
    assert_eq!(stored.data, sealed.data);
    assert_eq!(open_texts(&keys, &stored, &id).unwrap(), texts);
    // Random per seal: the key layer tells two writes apart.
    let again = seal_texts(&keys, &texts, &id).unwrap();
    assert_ne!(again.key, sealed.key);
    assert_ne!(again.data, sealed.data);

    // Another Update, another key, a changed byte: no texts.
    let other = ObjectId::new().to_hex();
    assert!(open_texts(&keys, &stored, &other).is_err());
    let err = open_texts(&self::keys(2, &[]), &stored, &id)
      .unwrap_err()
      .to_string();
    assert!(err.contains("unknown key id"), "{err}");
    let mut tampered = sealed.data.clone();
    *tampered.last_mut().unwrap() ^= 1;
    let tampered = StoredSealed {
      data: &tampered,
      ..stored
    };
    assert!(open_texts(&keys, &tampered, &id).is_err());
    // A previous key opens what it sealed.
    assert_eq!(
      open_texts(&self::keys(2, &[1]), &stored, &id).unwrap(),
      texts
    );
  }

  /// One envelope for all the texts of an Update, compressed and in
  /// binary: a fraction of the texts sealed one by one.
  #[test]
  fn sealed_texts_are_smaller_than_texts_sealed_one_by_one() {
    let keys = keys(1, &[]);
    let id = ObjectId::new().to_hex();
    let log = "Step 7/12 : RUN cargo build --release\n".repeat(200);
    let texts = texts(
      "",
      "",
      &[
        ["git pull", "Already up to date.", ""],
        ["docker compose pull", "", " Container api  Pulled\n"],
        ["docker compose up -d", "", &log],
      ],
    );
    let one_by_one = [&texts.prev_toml, &texts.current_toml]
      .into_iter()
      .chain(texts.logs.iter().flatten())
      .map(|text| keys.seal_any(text, "aad").unwrap().len())
      .sum::<usize>();
    let sealed = seal_texts(&keys, &texts, &id).unwrap();
    let together =
      bson::to_vec(&sealed_document(sealed)).unwrap().len();
    assert!(together * 10 < one_by_one, "{together} {one_by_one}");
  }

  /// [sealed_overhead] bounds what sealing adds to an Update, also
  /// when nothing compresses.
  #[test]
  fn the_overhead_of_sealing_is_bounded() {
    let keys = keys(1, &[]);
    let id = ObjectId::new();
    let cases = [
      texts("", "", &[["", "ok", ""]]),
      deploy(),
      texts(&noise(1, 300), &noise(2, 70_000), &[]),
      {
        let logs = (0..400usize)
          .map(|i| {
            let seed = i as u64;
            [
              noise(seed, i % 5),
              noise(seed, 1 + i % 300),
              noise(seed, i % 2),
            ]
          })
          .collect::<Vec<_>>();
        let mut texts = UpdateTexts::default();
        texts.logs = logs;
        texts
      },
    ];
    for texts in cases {
      let logs = |texts: &UpdateTexts| {
        texts
          .logs
          .iter()
          .map(|log| {
            doc! {
              "stage": "Run",
              "command": &log[0],
              "stdout": &log[1],
              "stderr": &log[2],
              "success": true,
            }
          })
          .collect::<Vec<_>>()
      };
      let plain = doc! {
        "_id": id,
        "prev_toml": &texts.prev_toml,
        "current_toml": &texts.current_toml,
        "logs": logs(&texts),
      };
      let mut emptied = UpdateTexts::default();
      emptied.logs = vec![Default::default(); texts.logs.len()];
      let sealed = seal_texts(&keys, &texts, &id.to_hex()).unwrap();
      let stored = doc! {
        "_id": id,
        "prev_toml": "",
        "current_toml": "",
        "logs": logs(&emptied),
        SEALED: sealed_document(sealed),
      };
      let plain = bson::to_vec(&plain).unwrap().len();
      let stored = bson::to_vec(&stored).unwrap().len();
      assert!(
        stored <= plain + sealed_overhead(texts.places()),
        "{stored} {plain}"
      );
    }
  }

  #[test]
  fn the_stored_form_is_read_without_keys() {
    let keys = keys(1, &[]);
    let sealed =
      seal_texts(&keys, &deploy(), &ObjectId::new().to_hex())
        .unwrap();
    let document = sealed_document(sealed.clone());
    assert_eq!(
      document.keys().collect::<Vec<_>>(),
      ["v", "kid", "key", "data"]
    );
    assert_eq!(document.get_i32("v").unwrap(), 1);
    assert_eq!(
      document.get_str("kid").unwrap(),
      keys.current_id().to_string()
    );
    assert_eq!(SEALED, "sealed");
    assert!(
      SEALED_KID.starts_with(SEALED)
        && SEALED_KEY.starts_with(SEALED)
    );

    assert_eq!(stored_sealed(None), Stored::Absent);
    assert_eq!(stored_sealed(Some(&Bson::Null)), Stored::Absent);
    let value = Bson::Document(document.clone());
    assert!(matches!(stored_sealed(Some(&value)), Stored::Sealed(_)));
    // The version as a wider number reads the same.
    let mut wide = document.clone();
    wide.insert("v", 1i64);
    let wide = Bson::Document(wide);
    assert!(matches!(stored_sealed(Some(&wide)), Stored::Sealed(_)));

    let changed = |change: &dyn Fn(&mut Document)| {
      let mut document = document.clone();
      change(&mut document);
      Bson::Document(document)
    };
    let malformed = [
      Bson::from("enc:v1:text"),
      Bson::Document(Document::new()),
      // A later version's form.
      changed(&|d| {
        d.insert("v", 2);
      }),
      changed(&|d| {
        d.insert("v", "1");
      }),
      changed(&|d| {
        d.remove("v");
      }),
      changed(&|d| {
        d.insert("kid", "ABCDEF0123456789");
      }),
      changed(&|d| {
        d.insert("kid", "abc");
      }),
      changed(&|d| {
        d.remove("key");
      }),
      changed(&|d| {
        d.insert("key", sealed_binary(vec![0; KEY_LAYER_LEN - 1]));
      }),
      changed(&|d| {
        d.insert("key", "text");
      }),
      changed(&|d| {
        d.insert(
          "data",
          sealed_binary(vec![0; MIN_DATA_LAYER_LEN - 1]),
        );
      }),
      // Binary of another subtype, and what a restore made of the
      // generic one: an array of numbers.
      changed(&|d| {
        d.insert(
          "data",
          Binary {
            subtype: BinarySubtype::Generic,
            bytes: sealed.data.clone(),
          },
        );
      }),
      changed(&|d| {
        let numbers = sealed
          .key
          .iter()
          .map(|byte| Bson::Int32(i32::from(*byte)))
          .collect::<Vec<_>>();
        d.insert("key", numbers);
      }),
    ];
    for value in &malformed {
      assert_eq!(stored_sealed(Some(value)), Stored::Malformed);
    }
  }

  /// A database backup writes each document as a line of JSON, and a
  /// restore reads the line back: the sealed texts come back as the
  /// binary they were (their subtype is not the generic one, which
  /// comes back as an array of numbers), and open.
  #[test]
  fn sealed_texts_survive_a_backup_and_restore() {
    let keys = keys(1, &[]);
    let id = ObjectId::new();
    let texts = deploy();
    let sealed = seal_texts(&keys, &texts, &id.to_hex()).unwrap();
    let update = doc! {
      "_id": id,
      "operation": "Deploy",
      "start_ts": 1_700_000_000_000i64,
      "logs": [{ "stage": "Deploy", "command": "", "stdout": "", "stderr": "", "success": true }],
      SEALED: sealed_document(sealed),
    };
    // As `utils::backup` writes it (the raw document of the cursor),
    // and as `utils::restore` reads it.
    let raw = bson::RawDocumentBuf::from_document(&update).unwrap();
    let line = serde_json::to_string(&raw).unwrap();
    assert!(line.contains(r#""$binary":{"base64":""#), "{line}");
    assert!(line.contains(r#""subType":"80""#), "{line}");
    let restored = serde_json::from_str::<Document>(&line).unwrap();
    assert_eq!(restored, update);
    let stored = stored(&restored);
    assert_eq!(
      open_texts(&keys, &stored, &id.to_hex()).unwrap(),
      texts
    );
    // The same through the document itself (`km database copy` moves
    // documents as they are; other tools may print them).
    let line = serde_json::to_string(&update).unwrap();
    let restored = serde_json::from_str::<Document>(&line).unwrap();
    assert_eq!(restored, update);

    // What the generic subtype would come back as.
    let generic = doc! {
      "key": Binary { subtype: BinarySubtype::Generic, bytes: vec![1, 2, 3] },
    };
    let line = serde_json::to_string(&generic).unwrap();
    assert_eq!(line, r#"{"key":[1,2,3]}"#);
  }

  /// Output repeating one line: a short sealed form, a long frame.
  fn repeated_output() -> UpdateTexts {
    let line = "Step 7/12 : RUN cargo build --release\n";
    texts("", "", &[["make", &line.repeat(20_000), ""]])
  }

  /// Work on at most [INLINE_TEXT_BYTES] of texts runs on the thread
  /// which asks for it; on more, or on an amount not known before, on
  /// the blocking pool, which leaves the threads of the async runtime
  /// to their other tasks. (A test's runtime is its own thread.)
  #[tokio::test]
  async fn large_work_on_texts_goes_to_the_blocking_pool() {
    let here = std::thread::current().id();
    let ran_on = async |bytes| {
      work_on_texts(bytes, || std::thread::current().id())
        .await
        .unwrap()
    };
    assert_eq!(ran_on(Some(0)).await, here);
    assert_eq!(ran_on(Some(INLINE_TEXT_BYTES)).await, here);
    assert_ne!(ran_on(Some(INLINE_TEXT_BYTES + 1)).await, here);
    assert_ne!(ran_on(None).await, here);
  }

  /// Decrypted, the texts tell how long they are unpacked before they
  /// are unpacked: also when that is far longer than their sealed
  /// form, which the length of the sealed form can't tell.
  #[test]
  fn packed_texts_tell_how_long_they_unpack() {
    let keys = keys(1, &[]);
    let id = ObjectId::new().to_hex();
    for texts in [
      deploy(),
      repeated_output(),
      texts("", "", &[["", &noise(1, 70_000), ""]]),
      UpdateTexts::default(),
    ] {
      let sealed = seal_texts(&keys, &texts, &id).unwrap();
      let document = doc! { SEALED: sealed_document(sealed) };
      let packed =
        open_packed(&keys, &stored(&document), &id).unwrap();
      assert_eq!(packed.frame_len(), texts.frame().len());
      assert_eq!(packed.unpack().unwrap(), texts);
    }
    let repeated = repeated_output();
    let sealed = seal_texts(&keys, &repeated, &id).unwrap();
    assert!(sealed.data.len() <= INLINE_TEXT_BYTES);
    assert!(repeated.frame().len() > 20 * INLINE_TEXT_BYTES);
    // Packing which doesn't parse claims no length (or the rest of an
    // unknown packing's), and unpacking refuses it.
    for (bytes, len) in [
      (vec![], 0),
      (vec![DEFLATE], 0),
      (vec![DEFLATE, 0xff], 0),
      (vec![7, 1, 2], 2),
    ] {
      let packed = PackedTexts(Zeroizing::new(bytes));
      assert_eq!(packed.frame_len(), len);
      assert!(packed.unpack().is_err());
    }
  }

  /// Sealed texts open the same whichever way: the async one hands the
  /// work on long ones to the blocking pool, nothing else. Long sealed
  /// texts, and short sealed texts which are long unpacked.
  #[tokio::test]
  async fn stored_texts_open_alike_on_the_blocking_pool() {
    let keys = keys(1, &[]);
    let shared = Arc::new(keys.clone());
    let id = ObjectId::new().to_hex();
    let other = ObjectId::new().to_hex();
    for texts in [
      deploy(),
      repeated_output(),
      texts(&noise(2, 40_000), "", &[["", &noise(3, 70_000), ""]]),
    ] {
      let sealed = seal_texts(&keys, &texts, &id).unwrap();
      let value = Bson::Document(sealed_document(sealed));
      assert_eq!(
        open_stored(&keys, Some(&value), &id).unwrap().as_ref(),
        Some(&texts)
      );
      let opened = open_stored_async(
        shared.clone(),
        Some(value.clone()),
        id.clone(),
      )
      .await
      .unwrap();
      assert_eq!(opened, Some(texts));
      // Bound to their Update, either way.
      assert!(
        open_stored_async(shared.clone(), Some(value), other.clone())
          .await
          .is_err()
      );
    }
    // Nothing sealed, and a later version's form.
    assert_eq!(
      open_stored_async(shared.clone(), None, id.clone())
        .await
        .unwrap(),
      None
    );
    let sealed = seal_texts(&keys, &deploy(), &id).unwrap();
    let mut later = sealed_document(sealed);
    later.insert("v", 2);
    let err = open_stored_async(shared, Some(later.into()), id)
      .await
      .unwrap_err()
      .to_string();
    assert!(err.contains("doesn't know"), "{err}");
  }
}
