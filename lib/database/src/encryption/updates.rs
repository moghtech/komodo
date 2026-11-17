//! Brings the texts of the Updates
//! ([UPDATE_FIELDS](super::fields::UPDATE_FIELDS))
//! under the current key. Core seals them where it writes them and
//! no sweep reads them (the collection grows without bound). The
//! passes here go over the stored ones in batches:
//!
//! - [rewrap_updates]: a key rotation must not leave an Update
//!   unreadable, so every text sealed under one of the given previous
//!   keys is rewrapped.
//! - [seal_updates]: that, and every plaintext text is sealed: the
//!   Updates written before 2.4 (also the ones a restored backup
//!   brings back), and a log pushed without sealing. Core runs it in
//!   the background on every start.
//!
//! The Updates are found by what their texts carry: the key id after
//! the prefix (`enc:v1:<key id>:`), or no prefix at all, matched by a
//! regex on each text (a scan on the server side, no index, never a
//! load of the collection), in batches in `_id` order. A text which
//! was rewrapped or sealed no longer matches, so a pass which was
//! interrupted goes on where it stopped when it runs again, and
//! nothing is stored to say which Updates are done: a pass with
//! nothing to do is one scan which finds nothing. A text which
//! doesn't open (tampered, bound to another Update, or malformed) is
//! counted and left as it is, like one which carries the prefix by
//! chance.
//!
//! An Update is written in compare-and-swap statements which pin its
//! texts as read by their heads ([pin]) and each stay under the size
//! MongoDB accepts for one command ([document_write]). An Update the
//! database refuses to write all the same is counted, named in the
//! log and left as it is, and the pass goes on with the next one
//! ([UpdatesRewrap::refused]).

use std::{borrow::Cow, collections::BTreeMap, fmt, future::Future};

use anyhow::Context as _;
use futures_util::TryStreamExt as _;
use mungos::mongodb::{
  Collection,
  error::{Error as MongoError, ErrorKind, WriteFailure},
  options::FindOptions,
};
use tracing::warn;

use crate::bson::{self, Bson, Document, doc, oid::ObjectId};

use super::{
  fields::{
    FieldId, UPDATE_CURRENT_TOML, UPDATE_LOG_COMMAND,
    UPDATE_LOG_STDERR, UPDATE_LOG_STDOUT, UPDATE_PREV_TOML,
  },
  format::{
    Classified, EncryptionKeys, KeyId, SEALED_PREFIX, classify,
    is_sealed,
  },
  pin::pin,
};

/// The text fields of a log, by their key in the log document.
const LOG_FIELDS: [(FieldId, &str); 3] = [
  (UPDATE_LOG_COMMAND, "command"),
  (UPDATE_LOG_STDOUT, "stdout"),
  (UPDATE_LOG_STDERR, "stderr"),
];

/// The regex (after its `^`) of a text sealed under one of `kids`.
fn sealed_under(kids: &[KeyId]) -> String {
  let kids = kids
    .iter()
    .map(KeyId::to_string)
    .collect::<Vec<_>>()
    .join("|");
  format!("{SEALED_PREFIX}(?:{kids}):")
}

/// The regex of a text sealed under one of `kids`.
fn sealed_under_pattern(kids: &[KeyId]) -> String {
  format!("^{}", sealed_under(kids))
}

/// Whether a text is plaintext: not empty, and without the sealed
/// prefix (what [classify] calls plain). Such a text is read as it
/// is stored.
fn is_plain(text: &str) -> bool {
  !text.is_empty() && !is_sealed(text)
}

/// The regexes (after the `^`) which together match the plaintext
/// texts ([is_plain]), one for each char of the sealed prefix: the
/// text follows the prefix up to that char, and then goes on with
/// another char or (but for the first, which an empty text would
/// match) ends. Like [sealed_outside_pattern], only literals and
/// character classes, which any backend's regex matches the same.
fn plain_alternatives() -> Vec<String> {
  SEALED_PREFIX
    .char_indices()
    .map(|(index, c)| {
      let before = &SEALED_PREFIX[..index];
      if index == 0 {
        format!("[^{c}]")
      } else {
        format!("{before}(?:[^{c}]|$)")
      }
    })
    .collect()
}

/// The regex of a text sealed under a well formed key id which is
/// none of `kids`. Only positive character classes (no lookahead), so
/// any backend's regex matches it the same: each key id is 16 hex
/// chars, and one which isn't in `kids` leaves their common prefixes
/// at some char.
fn sealed_outside_pattern(kids: &[KeyId]) -> String {
  const HEX: &str = "0123456789abcdef";
  let mut kids =
    kids.iter().map(KeyId::to_string).collect::<Vec<_>>();
  kids.sort();
  kids.dedup();
  if kids.is_empty() {
    return format!("^{SEALED_PREFIX}[0-9a-f]{{16}}:");
  }
  let mut alternatives = Vec::new();
  // Each prefix shared by some kids, with the chars after it which
  // continue none of them.
  let mut prefixes = vec![String::new()];
  while let Some(prefix) = prefixes.pop() {
    let depth = prefix.len();
    if depth == 16 {
      continue;
    }
    let next = kids
      .iter()
      .filter(|kid| kid.starts_with(&prefix))
      .map(|kid| kid.as_bytes()[depth] as char)
      .collect::<std::collections::BTreeSet<_>>();
    let others = HEX
      .chars()
      .filter(|c| !next.contains(c))
      .collect::<String>();
    if !others.is_empty() {
      alternatives.push(format!(
        "{prefix}[{others}][0-9a-f]{{{}}}",
        15 - depth
      ));
    }
    prefixes.extend(next.into_iter().map(|c| format!("{prefix}{c}")));
  }
  alternatives.sort();
  format!("^{SEALED_PREFIX}(?:{}):", alternatives.join("|"))
}

/// Matches an Update with any text matching `pattern`.
fn any_text_matches(pattern: &str) -> Document {
  doc! { "$or": [
    { UPDATE_PREV_TOML.path: { "$regex": pattern } },
    { UPDATE_CURRENT_TOML.path: { "$regex": pattern } },
    { UPDATE_LOG_COMMAND.path: { "$regex": pattern } },
    { UPDATE_LOG_STDOUT.path: { "$regex": pattern } },
    { UPDATE_LOG_STDERR.path: { "$regex": pattern } },
  ] }
}

/// The texts a pass picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picked<'a> {
  /// The texts sealed under one of these keys.
  pub kids: &'a [KeyId],
  /// The plaintext texts: not empty, and without the sealed prefix.
  pub plain: bool,
}

impl Picked<'_> {
  /// Whether the pass picks no text at all.
  fn is_nothing(&self) -> bool {
    self.kids.is_empty() && !self.plain
  }

  /// The regex of a picked text.
  fn pattern(&self) -> String {
    if !self.plain {
      return sealed_under_pattern(self.kids);
    }
    let mut alternatives = plain_alternatives();
    if !self.kids.is_empty() {
      alternatives.insert(0, sealed_under(self.kids));
    }
    format!("^(?:{})", alternatives.join("|"))
  }

  /// Matches an Update with a picked text (see [Picked::picks]).
  pub fn filter(&self) -> Document {
    any_text_matches(&self.pattern())
  }

  /// Whether the pass picks the (raw) Update: it has a picked text.
  /// The same as [Picked::filter].
  pub fn picks(&self, doc: &Document) -> bool {
    texts(doc).iter().any(|(_, _, text)| {
      picked_kid(text, self.kids).is_some()
        || (self.plain && is_plain(text))
    })
  }
}

/// Matches an Update with a text sealed under any key but `kids`:
/// whether the Updates need a key other than those.
pub fn sealed_outside_filter(kids: &[KeyId]) -> Document {
  any_text_matches(&sealed_outside_pattern(kids))
}

/// The texts of a (raw) Update, each with its field and its path
/// for an update (`logs.<index>.<field>` within the logs).
fn texts(doc: &Document) -> Vec<(FieldId, String, &str)> {
  let mut texts = Vec::new();
  for field in [UPDATE_PREV_TOML, UPDATE_CURRENT_TOML] {
    if let Ok(text) = doc.get_str(field.path) {
      texts.push((field, field.path.to_string(), text));
    }
  }
  if let Ok(logs) = doc.get_array("logs") {
    for (index, log) in logs.iter().enumerate() {
      let Bson::Document(log) = log else {
        continue;
      };
      for (field, key) in LOG_FIELDS {
        if let Ok(text) = log.get_str(key) {
          texts.push((field, format!("logs.{index}.{key}"), text));
        }
      }
    }
  }
  texts
}

/// The key id a text is sealed under, when it is one of `kids`, by
/// the prefix the filter matches ([Picked::filter]): also a
/// malformed value which carries it.
fn picked_kid(text: &str, kids: &[KeyId]) -> Option<KeyId> {
  let rest = text.strip_prefix(SEALED_PREFIX)?;
  let (kid, _) = rest.split_once(':')?;
  let kid = kid.parse().ok()?;
  kids.contains(&kid).then_some(kid)
}

// =================
// = SIZE
// =================

/// MongoDB (and the compatible backends) refuse documents over
/// 16 MiB. This leaves room for the rest of the write command.
pub const MAX_UPDATE_BYTES: usize = 15 * 1024 * 1024;

/// An upper bound of the length of a text of `len` bytes once
/// sealed: base64 (4 / 3) of the text and its tag, and the envelope
/// around it (the prefix and key id, the nonces and the sealed data
/// key, about 200 bytes).
pub fn sealed_len(len: usize) -> usize {
  if len == 0 {
    return 0;
  }
  (len + 16).div_ceil(3) * 4 + 224
}

/// How many bytes to keep ([shorten_middle]) of the largest output of
/// an Update, `len` bytes long, when the Update is `excess` bytes
/// over [MAX_UPDATE_BYTES] with its texts sealed: a bit more than the
/// excess is cut, for the note left in its place (each byte cut
/// shortens the sealed text by 4 / 3). `None` when nothing worth
/// cutting is left.
pub fn shortened_len(len: usize, excess: usize) -> Option<usize> {
  if len <= 64 * 1024 {
    return None;
  }
  Some(len.saturating_sub(excess + 4096).max(32 * 1024))
}

/// Keeps about `keep` bytes of `output`, half from its start and
/// half from its end, noting how much was removed in between.
pub fn shorten_middle(output: &mut String, keep: usize) {
  let mut head_end = (keep / 2).min(output.len());
  while !output.is_char_boundary(head_end) {
    head_end -= 1;
  }
  let mut tail_start =
    output.len().saturating_sub(keep / 2).max(head_end);
  while !output.is_char_boundary(tail_start) {
    tail_start += 1;
  }
  let removed = tail_start - head_end;
  if removed == 0 {
    return;
  }
  *output = format!(
    "{}\n\n... {removed} bytes of output removed: too large to store ...\n\n{}",
    &output[..head_end],
    &output[tail_start..]
  );
}

// =================
// = PASS
// =================

/// How many Updates left in plaintext for their size a report names
/// ([UpdatesRewrap::too_large_ids]).
const TOO_LARGE_IDS: usize = 16;

/// How many Updates the database refused to write a report names
/// ([UpdatesRewrap::refused_updates]).
const REFUSED_IDS: usize = 16;

/// What a pass did to the Updates. Counts are of texts (the sealed
/// ones by the key id they were sealed under); never any text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatesRewrap {
  /// Updates picked (with a text under one of the keys, or a
  /// plaintext one).
  pub documents: u64,
  /// Texts rewrapped under the current key.
  pub rewrapped: BTreeMap<KeyId, u64>,
  /// Texts which failed to open under the key their id names
  /// (tampered, or bound to another Update). Left as they are.
  pub failed: BTreeMap<KeyId, u64>,
  /// Texts which carry a key's prefix but don't parse. Left as
  /// they are.
  pub malformed: u64,
  /// Plaintext texts sealed under the current key ([seal_updates]).
  pub sealed: u64,
  /// Of the sealed texts, the outputs shortened first
  /// ([shorten_middle]): their Update was too large to store with
  /// its texts sealed.
  pub shortened: u64,
  /// Updates whose plaintext texts were left as they are: too large
  /// to store sealed, with no output long enough to shorten.
  pub too_large: u64,
  /// The first of those Updates, to name in the log.
  pub too_large_ids: Vec<ObjectId>,
  /// Updates the database refused to write (its answer about the
  /// document, eg. a limit of a compatible backend, see
  /// [WriteOutcome::Refused]): the texts not written yet are left as
  /// they are, and the pass went on with the next Update.
  pub refused: u64,
  /// Of those, the Updates left with texts under a previous key,
  /// which still need that key.
  pub refused_holding_previous: u64,
  /// The first of the refused Updates, to name in the log.
  pub refused_updates: Vec<RefusedUpdate>,
  /// Updates rewritten by another writer between the read and the
  /// write, more often than retried. The writer sealed its texts
  /// under its own key, so a later pass picks any left behind.
  pub conflicts: u64,
}

/// An Update the database refused to write ([UpdatesRewrap::refused]),
/// named by its id and the code of the database's answer: never the
/// answer's message, which can quote the write (and so the texts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedUpdate {
  pub id: ObjectId,
  pub code: i32,
  pub code_name: String,
  /// Whether it was left with texts under a previous key.
  pub holds_previous: bool,
}

impl fmt::Display for RefusedUpdate {
  /// `<id> (<code name> <code>)`
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{} ({} {})", self.id, self.code_name, self.code)
  }
}

impl UpdatesRewrap {
  pub fn rewrapped_total(&self) -> u64 {
    self.rewrapped.values().sum()
  }

  pub fn failed_total(&self) -> u64 {
    self.failed.values().sum()
  }

  /// `<key id>: <count>, ...`.
  pub fn describe(counts: &BTreeMap<KeyId, u64>) -> String {
    counts
      .iter()
      .map(|(kid, count)| format!("{kid}: {count}"))
      .collect::<Vec<_>>()
      .join(", ")
  }

  /// The refused Updates ([UpdatesRewrap::refused_updates]) as
  /// `<id> (<code name> <code>), ...`, and how many more there are.
  pub fn describe_refused(&self) -> String {
    let mut text = self
      .refused_updates
      .iter()
      .map(RefusedUpdate::to_string)
      .collect::<Vec<_>>()
      .join(", ");
    let unnamed = self
      .refused
      .saturating_sub(self.refused_updates.len() as u64);
    if unnamed > 0 {
      text.push_str(&format!(", and {unnamed} more"));
    }
    text
  }

  fn add(&mut self, other: &UpdatesRewrap) {
    for (kid, count) in &other.rewrapped {
      *self.rewrapped.entry(*kid).or_default() += count;
    }
    for (kid, count) in &other.failed {
      *self.failed.entry(*kid).or_default() += count;
    }
    self.malformed += other.malformed;
    self.sealed += other.sealed;
    self.shortened += other.shortened;
    self.too_large += other.too_large;
    let room = TOO_LARGE_IDS.saturating_sub(self.too_large_ids.len());
    self
      .too_large_ids
      .extend(other.too_large_ids.iter().take(room));
    self.refused += other.refused;
    self.refused_holding_previous += other.refused_holding_previous;
    let room = REFUSED_IDS.saturating_sub(self.refused_updates.len());
    self
      .refused_updates
      .extend(other.refused_updates.iter().take(room).cloned());
  }

  /// Counts the Update the database refused, and names it while
  /// there is room.
  fn refuse(&mut self, refused: RefusedUpdate) {
    self.refused += 1;
    if refused.holds_previous {
      self.refused_holding_previous += 1;
    }
    if self.refused_updates.len() < REFUSED_IDS {
      self.refused_updates.push(refused);
    }
  }
}

/// One statement of a pass's write to an Update: the compare-and-swap
/// filter pinning the texts it changes as they were read ([pin]),
/// their new values, and what it counts once applied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextsWrite {
  pub filter: Document,
  pub set: Document,
  pub counts: UpdatesRewrap,
}

/// What a pass writes to one Update ([document_write]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentWrite {
  /// The statements, in the order they must be applied (see
  /// [document_write]).
  pub statements: Vec<TextsWrite>,
  /// What the pass counts of the Update besides the texts it writes:
  /// texts which fail to open or are malformed, an Update left too
  /// large to store sealed.
  pub left: UpdatesRewrap,
}

impl DocumentWrite {
  /// Whether there is nothing to write.
  pub fn is_empty(&self) -> bool {
    self.statements.is_empty()
  }
}

/// A text of an Update which a pass changes.
struct Change<'a> {
  field: FieldId,
  path: String,
  /// The text as stored.
  stored: &'a str,
  to: To<'a>,
}

enum To<'a> {
  /// Rewrapped under the current key from the key with the id: the
  /// value to store.
  Rewrapped(KeyId, String),
  /// Plaintext to seal: as stored, or shortened for the Update to
  /// fit ([fit_sealed]).
  Sealed(Cow<'a, str>),
}

impl Change<'_> {
  /// The length of the text as it is written.
  fn new_len(&self) -> usize {
    match &self.to {
      To::Rewrapped(_, value) => value.len(),
      To::Sealed(text) => sealed_len(text.len()),
    }
  }
}

/// Shortens the largest plaintext outputs among `changes`
/// ([shorten_middle]) until the Update `doc` fits [MAX_UPDATE_BYTES]
/// with the changes applied, by the rule Core fits an Update it
/// writes ([shortened_len]): an Update of megabytes of plain output
/// is about 4 / 3 of that sealed. Whether it fits: not when no output
/// long enough to shorten is left.
fn fit_sealed(
  doc: &Document,
  changes: &mut [Change<'_>],
) -> anyhow::Result<bool> {
  let stored = bson::to_vec(doc)
    .context("Failed to measure an Update to encrypt")?
    .len();
  // The Update as stored, with each changed text at its new length.
  let mut size =
    changes.iter().fold(stored as i64, |size, change| {
      size + change.new_len() as i64 - change.stored.len() as i64
    });
  loop {
    let Ok(excess) = usize::try_from(size - MAX_UPDATE_BYTES as i64)
    else {
      return Ok(true);
    };
    if excess == 0 {
      return Ok(true);
    }
    let largest = changes
      .iter_mut()
      .filter(|change| {
        [UPDATE_LOG_STDOUT, UPDATE_LOG_STDERR].contains(&change.field)
      })
      .filter_map(|change| match &mut change.to {
        To::Sealed(text) => Some(text),
        To::Rewrapped(..) => None,
      })
      .max_by_key(|text| text.len());
    let Some(largest) = largest else {
      return Ok(false);
    };
    let len = largest.len();
    let Some(keep) = shortened_len(len, excess) else {
      return Ok(false);
    };
    let mut output = std::mem::take(largest).into_owned();
    shorten_middle(&mut output, keep);
    if output.len() >= len {
      return Ok(false);
    }
    size -= (sealed_len(len) - sealed_len(output.len())) as i64;
    *largest = Cow::Owned(output);
  }
}

/// What a pass does to one (raw) Update: each text sealed under one
/// of the picked keys rewrapped under the current key, and each
/// plaintext text (when the pass picks those) sealed under it, bound
/// to its field and the Update. A text which fails to open or is
/// malformed is counted and left. Plaintext outputs are shortened
/// first when the Update would be too large to store
/// ([shortened_len]); when it is too large anyway its plaintext texts
/// are counted and left. The new texts are written in the statements
/// of `statements`, each pinning its texts as stored ([pin]); none
/// when there is nothing to change.
pub fn document_write(
  doc: &Document,
  picked: Picked<'_>,
  keys: &EncryptionKeys,
) -> anyhow::Result<DocumentWrite> {
  let mut left = UpdatesRewrap::default();
  let Ok(id) = doc.get_object_id("_id") else {
    return Ok(DocumentWrite::default());
  };
  let hex = id.to_hex();
  let mut changes = Vec::new();
  let mut plain = false;
  for (field, path, stored) in texts(doc) {
    if let Some(kid) = picked_kid(stored, picked.kids) {
      if classify(stored) == Classified::Malformed {
        left.malformed += 1;
        continue;
      }
      match keys.rewrap(stored, &field.aad(&hex)) {
        Ok(rewrapped) => changes.push(Change {
          field,
          path,
          stored,
          to: To::Rewrapped(kid, rewrapped),
        }),
        Err(_) => *left.failed.entry(kid).or_default() += 1,
      }
    } else if picked.plain && is_plain(stored) {
      plain = true;
      changes.push(Change {
        field,
        path,
        stored,
        to: To::Sealed(Cow::Borrowed(stored)),
      });
    }
  }
  if plain && !fit_sealed(doc, &mut changes)? {
    left.too_large += 1;
    left.too_large_ids.push(id);
    changes.retain(|change| matches!(change.to, To::Rewrapped(..)));
  }
  let mut texts = Vec::with_capacity(changes.len());
  for Change {
    field,
    path,
    stored,
    to,
  } in changes
  {
    let mut counts = UpdatesRewrap::default();
    let value = match to {
      To::Rewrapped(kid, value) => {
        counts.rewrapped.insert(kid, 1);
        value
      }
      To::Sealed(text) => {
        counts.sealed = 1;
        if matches!(text, Cow::Owned(_)) {
          counts.shortened = 1;
        }
        keys
          .seal_any(&text, &field.aad(&hex))
          .context("Failed to encrypt a text of an Update")?
      }
    };
    texts.push(TextWrite {
      pin: pin(stored),
      stored_len: stored.len(),
      path,
      value,
      counts,
    });
  }
  Ok(DocumentWrite {
    statements: statements(texts),
    left,
  })
}

/// The most a statement of [document_write] holds of pins and new
/// values together, unless one text alone is larger.
pub const STATEMENT_BUDGET: usize = 8 * 1024 * 1024;

/// A text of an Update as a pass writes it.
struct TextWrite {
  path: String,
  /// The text as read ([pin]).
  pin: Bson,
  /// The text to store.
  value: String,
  /// The length of the text as read.
  stored_len: usize,
  counts: UpdatesRewrap,
}

impl TextWrite {
  /// About what the text takes of a statement: its new value, its
  /// pin, its path (in the filter and in the `$set`), and the BSON
  /// element headers around them.
  fn size(&self) -> usize {
    let pin = match &self.pin {
      Bson::String(text) => text.len(),
      Bson::Document(pin) => {
        pin.get_str("$regex").map(str::len).unwrap_or_default()
      }
      _ => 0,
    };
    self.value.len() + pin + 2 * self.path.len() + 32
  }

  /// Whether the stored text gets no longer: a rewrap keeps its
  /// length, a seal shortens an output cut enough ([fit_sealed]).
  fn shrinks(&self) -> bool {
    self.value.len() <= self.stored_len
  }
}

/// The statements writing `texts` to an Update, in the order they
/// must be applied.
///
/// Each one fits the size MongoDB accepts for a whole update command,
/// 16 MiB + 16 KiB (4.4 and 7.0 refuse more with
/// `BSONObjectTooLarge`): texts are packed together up to
/// [STATEMENT_BUDGET] (8 MiB), and a text larger than that goes
/// alone. Such a text's new value is at most the size of the Update
/// as stored after the write: at most [MAX_UPDATE_BYTES] (15 MiB)
/// once sealed (Core fits the Updates it writes so, and [fit_sealed]
/// the ones a pass seals), and a rewrap keeps the length of a text
/// which an Update of at most 16 MiB holds. Its pin is at most an
/// escaped head ([pin]: about 520 bytes), its path a few bytes in the
/// filter and in the `$set`; with the command's own fields (`_id`,
/// the collection, the session and cluster time: under 1 KiB) the
/// command stays under the limit.
///
/// The order: first the statements whose texts get no longer
/// ([TextWrite::shrinks]), then those whose texts grow (a seal adds
/// about a third). The stored Update shrinks, then grows, so between
/// two statements it is never larger than before the pass or after
/// it, and both are under 16 MiB (the Update as stored, and as
/// [fit_sealed] fits it). In another order it could overflow on the
/// way: a 12.5 MiB output, shortened to fit, next to a 3 MiB toml
/// which grows by a third makes a 16.5 MiB Update when the toml goes
/// first.
fn statements(texts: Vec<TextWrite>) -> Vec<TextsWrite> {
  let (shrinking, growing): (Vec<_>, Vec<_>) =
    texts.into_iter().partition(TextWrite::shrinks);
  let mut statements = Vec::new();
  for group in [shrinking, growing] {
    let mut statement = TextsWrite::default();
    let mut used = 0;
    for text in group {
      let size = text.size();
      if used > 0 && used + size > STATEMENT_BUDGET {
        statements.push(std::mem::take(&mut statement));
        used = 0;
      }
      used += size;
      statement.filter.insert(text.path.clone(), text.pin);
      statement.set.insert(text.path, text.value);
      statement.counts.add(&text.counts);
    }
    if used > 0 {
      statements.push(statement);
    }
  }
  statements
}

/// What became of a statement of a pass ([UpdateStore::write]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
  /// Applied: the Update held the texts as pinned.
  Applied,
  /// Matched nothing: another writer changed a pinned text, or
  /// deleted the Update, since it was read.
  Lost,
  /// The database refused the write with this error: its answer
  /// about this document (see `document_refusal`), which the pass counts
  /// before it goes on with the next Update.
  Refused { code: i32, code_name: String },
}

/// Where a pass reads and writes the Updates: the collection, or a
/// fake in the tests.
pub trait UpdateStore: Sync {
  /// Up to `limit` Updates the pass picks ([Picked::filter]), in
  /// `_id` order, after `after`. Whole, for their size as stored.
  fn picked_batch(
    &self,
    picked: Picked<'_>,
    after: Option<ObjectId>,
    limit: usize,
  ) -> impl Future<Output = anyhow::Result<Vec<Document>>> + Send;

  /// The Update as stored now, to retry a write which lost to
  /// another writer.
  fn read(
    &self,
    id: ObjectId,
  ) -> impl Future<Output = anyhow::Result<Option<Document>>> + Send;

  /// Sets `set` on the Update if it meets `filter` (the pinned texts,
  /// see [TextsWrite]). An error is one which isn't about this
  /// document (the connection, the server's state): it ends the
  /// pass.
  fn write(
    &self,
    id: ObjectId,
    filter: Document,
    set: Document,
  ) -> impl Future<Output = anyhow::Result<WriteOutcome>> + Send;
}

impl UpdateStore for Collection<Document> {
  async fn picked_batch(
    &self,
    picked: Picked<'_>,
    after: Option<ObjectId>,
    limit: usize,
  ) -> anyhow::Result<Vec<Document>> {
    let mut filter = picked.filter();
    if let Some(after) = after {
      filter.insert("_id", doc! { "$gt": after });
    }
    self
      .find(filter)
      .with_options(
        FindOptions::builder()
          .sort(doc! { "_id": 1 })
          .limit(limit as i64)
          .build(),
      )
      .await
      .context("Failed to query the Updates to encrypt")?
      .try_collect()
      .await
      .context("Failed to read the Updates to encrypt")
  }

  async fn read(
    &self,
    id: ObjectId,
  ) -> anyhow::Result<Option<Document>> {
    self
      .find_one(doc! { "_id": id })
      .await
      .context("Failed to read an Update to encrypt")
  }

  async fn write(
    &self,
    id: ObjectId,
    mut filter: Document,
    set: Document,
  ) -> anyhow::Result<WriteOutcome> {
    filter.insert("_id", id);
    match self.update_one(filter, doc! { "$set": set }).await {
      Ok(result) if result.matched_count > 0 => {
        Ok(WriteOutcome::Applied)
      }
      Ok(_) => Ok(WriteOutcome::Lost),
      Err(e) => document_refusal(&e).map(Ok).unwrap_or_else(|| {
        Err(
          anyhow::Error::from(e)
            .context("Failed to write an encrypted Update"),
        )
      }),
    }
  }
}

/// Codes of errors which are about the server's state, not about the
/// document written: the next write would fail the same way, so they
/// end the pass rather than count each Update as refused. A primary
/// stepping down or shutting down (the drivers' "not writable
/// primary" and "node is recovering" codes), authorization, a time
/// limit or a lock wait, a write conflict, an interruption, a network
/// error answered by a router.
const SERVER_STATE_CODES: &[i32] = &[
  6,     // HostUnreachable
  7,     // HostNotFound
  13,    // Unauthorized
  18,    // AuthenticationFailed
  24,    // LockTimeout
  50,    // MaxTimeMSExpired
  89,    // NetworkTimeout
  91,    // ShutdownInProgress
  112,   // WriteConflict
  189,   // PrimarySteppedDown
  262,   // ExceededTimeLimit
  9001,  // SocketException
  10058, // LegacyNotPrimary
  10107, // NotWritablePrimary
  11600, // InterruptedAtShutdown
  11601, // Interrupted
  11602, // InterruptedDueToReplStateChange
  13435, // NotPrimaryNoSecondaryOk
  13436, // NotPrimaryOrSecondary
];

/// Labels the server and the driver put on errors which a later
/// attempt can get past.
const TRANSIENT_LABELS: &[&str] = &[
  "RetryableWriteError",
  "RetryableError",
  "SystemOverloadedError",
  "TransientTransactionError",
];

/// The refusal ([WriteOutcome::Refused]) a write error is, when it is
/// the database's answer about the document written: a command error
/// or a write error (eg. a document or command over a size limit, a
/// validation failure), unless its code or labels say it is about the
/// server's state ([SERVER_STATE_CODES], [TRANSIENT_LABELS]). Anything
/// else (I/O, server selection, the connection pool, a write concern
/// not met, a timeout) is no refusal: it ends the pass, which goes on
/// at its next run.
fn document_refusal(e: &MongoError) -> Option<WriteOutcome> {
  if TRANSIENT_LABELS.iter().any(|label| e.contains_label(label)) {
    return None;
  }
  let (code, code_name) = match e.kind.as_ref() {
    ErrorKind::Command(e) => (e.code, e.code_name.clone()),
    ErrorKind::Write(WriteFailure::WriteError(e)) => {
      (e.code, e.code_name.clone().unwrap_or_default())
    }
    _ => return None,
  };
  (!SERVER_STATE_CODES.contains(&code))
    .then_some(WriteOutcome::Refused { code, code_name })
}

/// How often one Update is read again and rewritten when another
/// writer changed it in between.
const RETRIES: usize = 3;

/// The keys of `kids` a pass rewraps from: the ones `keys` holds,
/// but the current.
fn previous(keys: &EncryptionKeys, kids: &[KeyId]) -> Vec<KeyId> {
  kids
    .iter()
    .copied()
    .filter(|kid| *kid != keys.current_id() && keys.knows(*kid))
    .collect()
}

/// Rewraps every Update text sealed under one of `kids` (the ones
/// `keys` holds, but the current) under the current key, `batch`
/// Updates at a time ([document_write]), calling `progress` with the
/// counts so far after each batch. An Update the database refuses to
/// write is counted ([UpdatesRewrap::refused]) and left. Stops at the
/// first other error of the store: run again, it goes on where it
/// stopped (what it rewrapped is no longer picked).
pub async fn rewrap_updates<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  kids: &[KeyId],
  batch: usize,
  progress: impl FnMut(&UpdatesRewrap),
) -> anyhow::Result<UpdatesRewrap> {
  let kids = previous(keys, kids);
  let picked = Picked {
    kids: &kids,
    plain: false,
  };
  pass(store, keys, picked, batch, progress).await
}

/// [rewrap_updates], and in the same pass every plaintext text of
/// the Updates is sealed under the current key: the texts of Updates
/// written before 2.4, and a log pushed without sealing. An Update
/// too large to store with its texts sealed has its largest outputs
/// shortened, as one Core writes; one which is too large anyway is
/// counted and left as it is. Updates written meanwhile are sealed by
/// their writers, so the pass ends.
pub async fn seal_updates<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  kids: &[KeyId],
  batch: usize,
  progress: impl FnMut(&UpdatesRewrap),
) -> anyhow::Result<UpdatesRewrap> {
  let kids = previous(keys, kids);
  let picked = Picked {
    kids: &kids,
    plain: true,
  };
  pass(store, keys, picked, batch, progress).await
}

async fn pass<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  picked: Picked<'_>,
  batch: usize,
  mut progress: impl FnMut(&UpdatesRewrap),
) -> anyhow::Result<UpdatesRewrap> {
  let mut report = UpdatesRewrap::default();
  if picked.is_nothing() {
    return Ok(report);
  }
  let batch = batch.max(1);
  let mut after = None;
  loop {
    let docs = store.picked_batch(picked, after, batch).await?;
    if docs.is_empty() {
      return Ok(report);
    }
    let read = docs.len();
    for doc in docs {
      let Ok(id) = doc.get_object_id("_id") else {
        continue;
      };
      after = Some(id);
      report.documents += 1;
      write_one(store, keys, picked, id, doc, &mut report).await?;
    }
    progress(&report);
    if read < batch {
      return Ok(report);
    }
  }
}

/// Writes one Update ([document_write]): its statements in order.
/// One which another writer beat reads the Update again and computes
/// what is left: the texts the statements before it wrote are under
/// the current key and plaintext no more, so they are not picked
/// again. One the database refuses ends the Update, counted and named
/// in the log by its id and the error's code only.
async fn write_one<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  picked: Picked<'_>,
  id: ObjectId,
  mut doc: Document,
  report: &mut UpdatesRewrap,
) -> anyhow::Result<()> {
  for attempt in 0..=RETRIES {
    let DocumentWrite { statements, left } =
      document_write(&doc, picked, keys)?;
    let mut statements = statements.into_iter();
    let mut lost = false;
    while let Some(TextsWrite {
      filter,
      set,
      counts,
    }) = statements.next()
    {
      match store.write(id, filter, set).await? {
        WriteOutcome::Applied => report.add(&counts),
        WriteOutcome::Lost => {
          lost = true;
          break;
        }
        WriteOutcome::Refused { code, code_name } => {
          let holds_previous = counts.rewrapped_total() > 0
            || statements.any(|statement| {
              statement.counts.rewrapped_total() > 0
            });
          if report.refused_updates.len() < REFUSED_IDS {
            warn!(
              "Update {id} | the database refused to write its texts ({code_name} {code}): left as they are"
            );
          }
          report.refuse(RefusedUpdate {
            id,
            code,
            code_name,
            holds_previous,
          });
          return Ok(());
        }
      }
    }
    if !lost {
      report.add(&left);
      return Ok(());
    }
    if attempt == RETRIES {
      break;
    }
    // Rewritten meanwhile (eg. a running execution's Update).
    let Some(current) = store.read(id).await? else {
      return Ok(());
    };
    doc = current;
  }
  report.conflicts += 1;
  Ok(())
}

/// Whether the Updates hold a text sealed under a key which is none
/// of `kids` ([sealed_outside_filter]): one existence query.
pub async fn updates_sealed_outside(
  updates: &Collection<Document>,
  kids: &[KeyId],
) -> anyhow::Result<bool> {
  let found = updates
    .find_one(sealed_outside_filter(kids))
    .projection(doc! { "_id": 1 })
    .await
    .context("Failed to query the Updates for encrypted texts")?;
  Ok(found.is_some())
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex;

  use mogh_encryption::Key;
  use mungos::mongodb::error::{
    CommandError, WriteConcernError, WriteError,
  };

  use super::{
    super::pin::{PIN_BYTES, filter_matches},
    *,
  };

  fn keys(current: u8, previous: &[u8]) -> EncryptionKeys {
    let key = |byte| Key::from_bytes(&mut [byte; 32]);
    EncryptionKeys::new(
      key(current),
      previous.iter().copied().map(key).collect(),
    )
  }

  fn kid(byte: u8) -> KeyId {
    keys(byte, &[]).current_id()
  }

  /// What a rotation's pass picks: the texts under `kids`.
  fn under(kids: &[KeyId]) -> Picked<'_> {
    Picked { kids, plain: false }
  }

  /// What the startup pass picks: the plaintext texts, and the ones
  /// under `kids`.
  fn plain_and(kids: &[KeyId]) -> Picked<'_> {
    Picked { kids, plain: true }
  }

  fn picks(doc: &Document, kids: &[KeyId]) -> bool {
    under(kids).picks(doc)
  }

  fn rewrap_document(
    doc: &Document,
    kids: &[KeyId],
    keys: &EncryptionKeys,
  ) -> DocumentWrite {
    document_write(doc, under(kids), keys).unwrap()
  }

  /// Every count of a write: of its statements, and the rest.
  fn counts(write: &DocumentWrite) -> UpdatesRewrap {
    let mut counts = write.left.clone();
    for statement in &write.statements {
      counts.add(&statement.counts);
    }
    counts
  }

  /// The paths a write sets, statement after statement.
  fn set_paths(write: &DocumentWrite) -> Vec<&str> {
    write
      .statements
      .iter()
      .flat_map(|statement| statement.set.keys().map(String::as_str))
      .collect()
  }

  /// The pin of the text at `path` in the write's filters.
  fn pin_of<'a>(write: &'a DocumentWrite, path: &str) -> &'a Bson {
    write
      .statements
      .iter()
      .find_map(|statement| statement.filter.get(path))
      .unwrap()
  }

  fn size(doc: &Document) -> usize {
    bson::to_vec(doc).unwrap().len()
  }

  /// Build output of about `bytes`.
  fn output(bytes: usize) -> String {
    let line = "Step 7/12 : RUN cargo build --release\n";
    line.repeat(bytes / line.len())
  }

  const MIB: usize = 1024 * 1024;

  /// An Update as stored before 2.4: every text in plaintext.
  fn plain_update(id: ObjectId) -> Document {
    doc! {
      "_id": id,
      "operation": "UpdateDeployment",
      "prev_toml": "environment = \"\"",
      "current_toml": "environment = \"DB=hunter2\"",
      "logs": [
        {
          "stage": "Docker Run",
          "command": "docker run --env DB=hunter2",
          "stdout": "container-id",
          "stderr": "",
          "success": true,
        },
      ],
    }
  }

  /// Sets the text at `path` (`logs.<index>.<field>` or a top level
  /// field) of an Update.
  fn set_text(doc: &mut Document, path: &str, text: impl Into<Bson>) {
    *at(doc, path).unwrap() = text.into();
  }

  /// The set of a statement applied to an Update.
  fn apply(doc: &mut Document, set: &Document) {
    for (path, value) in set {
      *at(doc, path).unwrap() = value.clone();
    }
  }

  /// The Update with the write's statements applied in order, as the
  /// database applies them: each statement's pins must hold.
  fn written(doc: &Document, write: &DocumentWrite) -> Document {
    let mut doc = doc.clone();
    for statement in &write.statements {
      assert!(
        filter_matches(&statement.filter, &doc),
        "{:?}",
        statement.filter.keys().collect::<Vec<_>>()
      );
      apply(&mut doc, &statement.set);
    }
    doc
  }

  /// An Update with texts sealed under `keys`' current key (all of
  /// them, as Core writes it), and a plaintext log.
  fn update(id: ObjectId, keys: &EncryptionKeys) -> Document {
    let hex = id.to_hex();
    let seal = |field: FieldId, text: &str| {
      keys.seal(text, &field.aad(&hex)).unwrap()
    };
    doc! {
      "_id": id,
      "operation": "UpdateDeployment",
      "prev_toml": seal(UPDATE_PREV_TOML, "environment = \"\""),
      "current_toml": seal(UPDATE_CURRENT_TOML, "environment = \"DB=hunter2\""),
      "logs": [
        {
          "stage": "Docker Run",
          "command": seal(UPDATE_LOG_COMMAND, "docker run --env DB=hunter2"),
          "stdout": seal(UPDATE_LOG_STDOUT, "container-id"),
          "stderr": "",
          "success": true,
        },
        // Pushed in plaintext (the startup cleanup).
        { "stage": "Komodo shutdown", "command": "", "stdout": "", "stderr": "shutdown" },
      ],
    }
  }

  /// `text` sealed as the output at `logs.<index>.stdout` of the
  /// Update with `id`.
  fn sealed_output(
    keys: &EncryptionKeys,
    id: ObjectId,
    text: &str,
  ) -> String {
    keys
      .seal(text, &UPDATE_LOG_STDOUT.aad(&id.to_hex()))
      .unwrap()
  }

  fn opened(doc: &Document, keys: &EncryptionKeys) -> Vec<String> {
    let id = doc.get_object_id("_id").unwrap().to_hex();
    texts(doc)
      .into_iter()
      .map(|(field, _, text)| {
        keys.open(text, &field.aad(&id)).unwrap().to_string()
      })
      .collect()
  }

  #[test]
  fn patterns_pick_by_key_id() {
    let (a, b, c) = (kid(1), kid(2), kid(3));
    let regex = |pattern: &str| regex::Regex::new(pattern).unwrap();
    let under = regex(&sealed_under_pattern(&[a, b]));
    let outside = regex(&sealed_outside_pattern(&[a, b]));
    let anything = regex(&sealed_outside_pattern(&[]));
    for (text, is_under, is_outside) in [
      (format!("enc:v1:{a}:x:y:z:w"), true, false),
      (format!("enc:v1:{b}:x"), true, false),
      (format!("enc:v1:{c}:x:y:z:w"), false, true),
      // A malformed key id, plaintext, a prefix in the middle.
      (String::from("enc:v1:nothex0123456789:x"), false, false),
      (String::from("environment = \"\""), false, false),
      (format!("log: enc:v1:{c}:x"), false, false),
    ] {
      assert_eq!(under.is_match(&text), is_under, "{text}");
      assert_eq!(outside.is_match(&text), is_outside, "{text}");
      assert_eq!(
        anything.is_match(&text),
        is_under || is_outside,
        "{text}"
      );
    }
    // Any other key id than the excluded ones: every one which
    // differs from them at any char.
    let a = a.to_string();
    for i in 0..16 {
      for c in "0123456789abcdef".chars() {
        let mut other = a.clone().into_bytes();
        other[i] = c as u8;
        let other = String::from_utf8(other).unwrap();
        let text = format!("enc:v1:{other}:x");
        let excluded = other == a || other == b.to_string();
        assert_eq!(outside.is_match(&text), !excluded, "{other}");
      }
    }
  }

  #[test]
  fn a_pass_picks_the_texts_under_its_keys() {
    let old = keys(1, &[]);
    let keys = keys(2, &[1]);
    let id = ObjectId::new();
    let doc = update(id, &old);
    assert!(picks(&doc, &[kid(1)]));
    assert!(!picks(&doc, &[kid(3)]));
    // Rewritten under the current key: not picked any more.
    assert!(!picks(&update(id, &keys), &[kid(1)]));

    let write = rewrap_document(&doc, &[kid(1)], &keys);
    assert_eq!(
      counts(&write).rewrapped,
      BTreeMap::from([(kid(1), 4)])
    );
    // Short texts: one statement.
    assert_eq!(write.statements.len(), 1);
    assert_eq!(
      set_paths(&write),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout"
      ]
    );
    // The filter pins the stored values (whole: they are short).
    let statement = &write.statements[0];
    assert_eq!(
      statement.filter.get_str("logs.0.stdout").unwrap(),
      doc.get_array("logs").unwrap()[0]
        .as_document()
        .unwrap()
        .get_str("stdout")
        .unwrap()
    );
    for (path, value) in &statement.set {
      let value = value.as_str().unwrap();
      assert_eq!(
        classify(value),
        Classified::Sealed(kid(2)),
        "{path}"
      );
    }

    // A text bound to another Update fails, a malformed one is
    // counted, both are left; texts under other keys are untouched.
    let mut broken = doc.clone();
    broken.insert(
      "prev_toml",
      old
        .seal("x", &UPDATE_PREV_TOML.aad(&ObjectId::new().to_hex()))
        .unwrap(),
    );
    broken.insert("current_toml", format!("enc:v1:{}:nope", kid(1)));
    let write = rewrap_document(&broken, &[kid(1)], &keys);
    let counted = counts(&write);
    assert_eq!(counted.failed, BTreeMap::from([(kid(1), 1)]));
    assert_eq!(counted.malformed, 1);
    assert_eq!(counted.rewrapped, BTreeMap::from([(kid(1), 2)]));
    assert_eq!(
      set_paths(&write),
      ["logs.0.command", "logs.0.stdout"]
    );
    let write = rewrap_document(&doc, &[kid(3)], &keys);
    assert!(write.is_empty());
    assert_eq!(counts(&write), UpdatesRewrap::default());
  }

  /// The regex of the plaintext texts matches what [is_plain] tells,
  /// and with keys what the pass picks.
  #[test]
  fn the_plain_pattern_matches_the_plaintext_texts() {
    // No char of the prefix needs escaping in the pattern.
    assert!(
      SEALED_PREFIX
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ':')
    );
    let plain = plain_and(&[]).pattern();
    assert_eq!(
      plain,
      "^(?:[^e]|e(?:[^n]|$)|en(?:[^c]|$)|enc(?:[^:]|$)|enc:(?:[^v]|$)|enc:v(?:[^1]|$)|enc:v1(?:[^:]|$))"
    );
    let (a, b) = (kid(1), kid(2));
    let with_keys = plain_and(&[a]).pattern();
    let regex = |pattern: &str| regex::Regex::new(pattern).unwrap();
    let (plain, with_keys) = (regex(&plain), regex(&with_keys));
    let mut texts = vec![
      String::new(),
      String::from("plain"),
      String::from("environment = \"\""),
      String::from("\nenc:v1:after a line break"),
      String::from("\u{e9}nc:v1:"),
      String::from("ENC:V1:"),
      String::from("enc:v2:something"),
      String::from("enc:v1"),
      String::from("enc:v1\n"),
      String::from("e\nnc:v1:"),
      format!("log: enc:v1:{a}:x"),
      // Sealed, or carrying the prefix by chance.
      String::from("enc:v1:"),
      String::from("enc:v1:nothex0123456789:x"),
      String::from("enc:v1:\n"),
      format!("enc:v1:{a}:x:y:z:w"),
      format!("enc:v1:{b}:x:y:z:w"),
    ];
    // Every start of the prefix, alone and going on otherwise.
    for end in 1..SEALED_PREFIX.len() {
      let start = &SEALED_PREFIX[..end];
      texts.push(start.to_string());
      texts.push(format!("{start}\n"));
      texts.push(format!("{start}{start}"));
      texts.push(format!("{start}{}", &SEALED_PREFIX[end..]));
    }
    for text in texts {
      assert_eq!(plain.is_match(&text), is_plain(&text), "{text:?}");
      assert_eq!(
        with_keys.is_match(&text),
        is_plain(&text) || picked_kid(&text, &[a]).is_some(),
        "{text:?}"
      );
    }
    assert!(is_plain("enc:v1"));
    assert!(!is_plain("enc:v1:"));
    assert!(!is_plain(""));
  }

  /// The startup pass on one Update: plaintext texts are sealed bound
  /// to their field and the Update, texts under a previous key are
  /// rewrapped, the rest is left.
  #[test]
  fn a_pass_seals_the_plaintext_texts() {
    let keys = keys(2, &[1]);
    let id = ObjectId::new();
    let doc = plain_update(id);
    assert!(plain_and(&[]).picks(&doc));
    assert!(!picks(&doc, &[kid(1)]));

    let write = document_write(&doc, plain_and(&[]), &keys).unwrap();
    assert_eq!(
      counts(&write),
      UpdatesRewrap {
        sealed: 4,
        ..Default::default()
      }
    );
    assert_eq!(write.statements.len(), 1);
    assert_eq!(
      set_paths(&write),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout"
      ]
    );
    // The filter pins the stored plaintext.
    assert_eq!(
      pin_of(&write, "logs.0.command"),
      &Bson::from("docker run --env DB=hunter2")
    );
    let stored = written(&doc, &write);
    for (_, path, text) in texts(&stored) {
      assert!(
        text.is_empty()
          || classify(text) == Classified::Sealed(kid(2)),
        "{path}"
      );
    }
    assert_eq!(
      opened(&stored, &keys),
      [
        "environment = \"\"",
        "environment = \"DB=hunter2\"",
        "docker run --env DB=hunter2",
        "container-id",
        ""
      ]
    );
    // Done: no pass picks it again.
    assert!(!plain_and(&[kid(1)]).picks(&stored));
    // A text sealed for one Update doesn't open on another.
    let other = ObjectId::new().to_hex();
    assert!(
      keys
        .open(
          stored.get_str("current_toml").unwrap(),
          &UPDATE_CURRENT_TOML.aad(&other)
        )
        .is_err()
    );

    // An Update of 2.4 with a log pushed in plaintext, under the
    // previous key: the rewraps (no longer) in a first statement, the
    // seal (longer) in a second, in the order of the texts.
    let mixed = update(id, &super::tests::keys(1, &[]));
    let write =
      document_write(&mixed, plain_and(&[kid(1)]), &keys).unwrap();
    let counted = counts(&write);
    assert_eq!(counted.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(counted.sealed, 1);
    assert_eq!(write.statements.len(), 2);
    assert_eq!(
      set_paths(&write),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout",
        "logs.1.stderr"
      ]
    );
    let stored = written(&mixed, &write);
    assert_eq!(opened(&stored, &keys).last().unwrap(), "shutdown");
    assert!(!plain_and(&[kid(1)]).picks(&stored));
    // A rotation's pass leaves the plaintext log alone.
    let write =
      document_write(&mixed, under(&[kid(1)]), &keys).unwrap();
    assert_eq!(counts(&write).sealed, 0);
    assert!(!set_paths(&write).contains(&"logs.1.stderr"));

    // Under the current key already, and texts which carry the
    // prefix without being values of these keys: nothing to do.
    let mut current = update(id, &keys);
    current.get_array_mut("logs").unwrap().truncate(1);
    current.insert("prev_toml", "enc:v1:not a sealed value");
    current.insert(
      "current_toml",
      format!("enc:v1:{}:AAAA:AAAA:AAAA:AAAA", kid(9)),
    );
    assert!(!plain_and(&[kid(1)]).picks(&current));
    let write =
      document_write(&current, plain_and(&[kid(1)]), &keys).unwrap();
    assert!(write.is_empty());
    assert_eq!(counts(&write), UpdatesRewrap::default());
  }

  /// An Update too large to store with its texts sealed has its
  /// largest plaintext outputs shortened, as Core shortens the ones
  /// it writes. One which no shortening makes fit is left as it is.
  #[test]
  fn an_update_too_large_sealed_is_shortened() {
    let keys = keys(2, &[]);
    let line = "Step 7/12 : RUN cargo build --release\n";
    // 12 MiB of output: 16 MiB sealed.
    let big = output(12 * MIB);
    let id = ObjectId::new();
    let mut doc = plain_update(id);
    doc
      .get_array_mut("logs")
      .unwrap()
      .push(Bson::Document(doc! {
        "stage": "Docker Build",
        "command": "docker build .",
        "stdout": &big,
        "stderr": "warning: unused variable",
        "success": true,
      }));
    assert!(size(&doc) < MAX_UPDATE_BYTES);
    let write = document_write(&doc, plain_and(&[]), &keys).unwrap();
    let counted = counts(&write);
    assert_eq!(counted.sealed, 7);
    assert_eq!(counted.shortened, 1);
    assert_eq!(counted.too_large, 0);
    // The output is pinned by its head (it was pinned whole before:
    // with its sealed form, a 27 MiB command, which MongoDB 4.4 and
    // 7.0 refuse), and its statement is far under the limit.
    let pin = pin_of(&write, "logs.1.stdout");
    assert_eq!(pin, &super::pin(&big));
    assert!(pin.as_document().unwrap().contains_key("$regex"));
    for statement in &write.statements {
      let command = size(&statement.filter) + size(&statement.set);
      assert!(command < MAX_UPDATE_BYTES + 4096, "{command}");
    }
    let stored = written(&doc, &write);
    let stored_size = size(&stored);
    assert!(stored_size <= MAX_UPDATE_BYTES, "{stored_size}");
    // The texts in order: the tomls, the first log's command and
    // outputs, then the build's.
    let opened = opened(&stored, &keys);
    let output = &opened[6];
    // About the megabyte over the limit is cut, the rest is kept.
    assert!(output.len() < big.len());
    assert!(output.len() > 10 * MIB, "{}", output.len());
    assert!(output.starts_with(line));
    assert!(output.ends_with(line));
    assert!(
      output.contains("bytes of output removed: too large to store"),
    );
    assert_eq!(opened[5], "docker build .");
    assert_eq!(opened[7], "warning: unused variable");

    // Under the limit sealed: nothing is shortened.
    let mut fits = plain_update(id);
    let half = line.repeat(5 * MIB / line.len());
    fits.insert("prev_toml", &half);
    fits.insert("current_toml", &half);
    let write = document_write(&fits, plain_and(&[]), &keys).unwrap();
    assert_eq!(counts(&write).shortened, 0);
    let stored = written(&fits, &write);
    assert_eq!(super::tests::opened(&stored, &keys)[0], half);

    // Too large in texts which are never shortened (the tomls), and
    // in outputs too short to: left in plaintext, counted with its id.
    let mut tomls = plain_update(id);
    let toml = line.repeat(6 * MIB / line.len());
    tomls.insert("prev_toml", &toml);
    tomls.insert("current_toml", &toml);
    let mut many = plain_update(id);
    let small = line.repeat(48 * 1024 / line.len());
    let logs = many.get_array_mut("logs").unwrap();
    for _ in 0..300 {
      logs.push(Bson::Document(doc! {
        "stage": "Run",
        "command": "",
        "stdout": &small,
        "stderr": "",
      }));
    }
    for doc in [tomls, many] {
      assert!(size(&doc) < 16 * MIB);
      let write =
        document_write(&doc, plain_and(&[]), &keys).unwrap();
      assert!(write.is_empty());
      assert_eq!(
        counts(&write),
        UpdatesRewrap {
          too_large: 1,
          too_large_ids: vec![id],
          ..Default::default()
        }
      );
    }
  }

  /// The limits of the strictest server Komodo supports: MongoDB 4.4
  /// and 7.0 refuse an update command (all of it) over 16 MiB + 16
  /// KiB, and any server a document over 16 MiB.
  const MAX_COMMAND: usize = 16 * MIB + 16 * 1024;
  const MAX_DOCUMENT: usize = 16 * MIB;

  /// The Updates in memory, under the limits of the strictest
  /// supported server: a statement over [MAX_COMMAND] (its filter and
  /// `$set`, and 1 KiB for the command's own fields) or one which
  /// would leave an Update over [MAX_DOCUMENT] is refused for that
  /// document. Fails writes after `fail_after` of them, changes one
  /// Update under the pass once (`raced`), refuses another one
  /// (`refuse`), and keeps the largest size an Update was stored at.
  struct Fake {
    docs: Mutex<Vec<Document>>,
    writes: Mutex<usize>,
    fail_after: Option<usize>,
    /// The id of an Update another writer rewrites right before the
    /// pass's first write to it.
    raced: Mutex<Option<(ObjectId, Document)>>,
    /// An Update the store refuses to write (eg. a validation rule).
    refuse: Option<ObjectId>,
    largest: Mutex<usize>,
  }

  impl Fake {
    fn new(docs: Vec<Document>) -> Fake {
      Fake {
        docs: Mutex::new(docs),
        writes: Mutex::new(0),
        fail_after: None,
        raced: Mutex::new(None),
        refuse: None,
        largest: Mutex::new(0),
      }
    }

    fn get(&self, id: ObjectId) -> Option<Document> {
      self
        .docs
        .lock()
        .unwrap()
        .iter()
        .find(|doc| doc.get_object_id("_id").unwrap() == id)
        .cloned()
    }
  }

  /// `logs.<index>.<field>` or a top level field.
  fn at<'a>(
    doc: &'a mut Document,
    path: &str,
  ) -> Option<&'a mut Bson> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut value = doc.get_mut(first)?;
    for part in parts {
      value = match value {
        Bson::Array(items) => {
          items.get_mut(part.parse::<usize>().ok()?)?
        }
        Bson::Document(doc) => doc.get_mut(part)?,
        _ => return None,
      };
    }
    Some(value)
  }

  fn refused(code: i32, code_name: &str) -> WriteOutcome {
    WriteOutcome::Refused {
      code,
      code_name: code_name.to_string(),
    }
  }

  impl UpdateStore for Fake {
    async fn picked_batch(
      &self,
      picked: Picked<'_>,
      after: Option<ObjectId>,
      limit: usize,
    ) -> anyhow::Result<Vec<Document>> {
      let mut docs = self
        .docs
        .lock()
        .unwrap()
        .iter()
        .filter(|doc| picked.picks(doc))
        .filter(|doc| {
          after.is_none_or(|after| {
            doc.get_object_id("_id").unwrap() > after
          })
        })
        .cloned()
        .collect::<Vec<_>>();
      docs.sort_by_key(|doc| doc.get_object_id("_id").unwrap());
      docs.truncate(limit);
      Ok(docs)
    }

    async fn read(
      &self,
      id: ObjectId,
    ) -> anyhow::Result<Option<Document>> {
      Ok(self.get(id))
    }

    async fn write(
      &self,
      id: ObjectId,
      filter: Document,
      set: Document,
    ) -> anyhow::Result<WriteOutcome> {
      {
        let mut writes = self.writes.lock().unwrap();
        if self.fail_after == Some(*writes) {
          anyhow::bail!("the database went away");
        }
        *writes += 1;
      }
      if size(&filter) + size(&set) + 1024 > MAX_COMMAND {
        return Ok(refused(10334, "BSONObjectTooLarge"));
      }
      if self.refuse == Some(id) {
        return Ok(refused(121, "DocumentValidationFailure"));
      }
      if let Some((raced, rewritten)) = self
        .raced
        .lock()
        .unwrap()
        .take_if(|(raced, _)| *raced == id)
      {
        let mut docs = self.docs.lock().unwrap();
        let doc = docs
          .iter_mut()
          .find(|doc| doc.get_object_id("_id").unwrap() == raced)
          .unwrap();
        *doc = rewritten;
      }
      let mut docs = self.docs.lock().unwrap();
      let Some(doc) = docs
        .iter_mut()
        .find(|doc| doc.get_object_id("_id").unwrap() == id)
      else {
        return Ok(WriteOutcome::Lost);
      };
      if !filter_matches(&filter, doc) {
        return Ok(WriteOutcome::Lost);
      }
      let mut new = doc.clone();
      apply(&mut new, &set);
      let new_size = size(&new);
      if new_size > MAX_DOCUMENT {
        return Ok(refused(17419, "Location17419"));
      }
      let mut largest = self.largest.lock().unwrap();
      *largest = (*largest).max(new_size);
      *doc = new;
      Ok(WriteOutcome::Applied)
    }
  }

  /// The fake refuses what MongoDB 4.4 / 7.0 refuse: the statement
  /// the pass made before its writes were split (a 12 MiB output in
  /// the filter next to its sealed form), and a write leaving the
  /// Update over 16 MiB. A head pin applies or loses as the database's
  /// regex does.
  #[tokio::test]
  async fn the_fake_store_refuses_what_mongodb_refuses() {
    let id = ObjectId::new();
    let big = output(12 * MIB);
    let fake = Fake::new(vec![
      doc! { "_id": id, "logs": [{ "stdout": &big }] },
    ]);
    let sealed = "s".repeat(15 * MIB);
    let outcome = fake
      .write(
        id,
        doc! { "logs.0.stdout": &big },
        doc! { "logs.0.stdout": &sealed },
      )
      .await
      .unwrap();
    assert_eq!(outcome, refused(10334, "BSONObjectTooLarge"));
    let outcome = fake
      .write(
        id,
        doc! { "logs.0.stdout": pin(&big) },
        doc! { "logs.0.stdout": "s".repeat(16 * MIB + 1) },
      )
      .await
      .unwrap();
    assert_eq!(outcome, refused(17419, "Location17419"));
    let mut other = big.clone().into_bytes();
    other[PIN_BYTES - 1] = b'x';
    let other = String::from_utf8(other).unwrap();
    let outcome = fake
      .write(
        id,
        doc! { "logs.0.stdout": pin(&other) },
        doc! { "logs.0.stdout": "done" },
      )
      .await
      .unwrap();
    assert_eq!(outcome, WriteOutcome::Lost);
    let outcome = fake
      .write(
        id,
        doc! { "logs.0.stdout": pin(&big) },
        doc! { "logs.0.stdout": "done" },
      )
      .await
      .unwrap();
    assert_eq!(outcome, WriteOutcome::Applied);
    assert_eq!(
      fake.get(id).unwrap(),
      doc! { "_id": id, "logs": [{ "stdout": "done" }] }
    );
  }

  /// The 12 MiB output of before 2.4 through the store: shortened,
  /// sealed in statements the server accepts, the Update under 15 MiB.
  #[tokio::test]
  async fn a_large_output_is_sealed_through_the_store() {
    let keys = keys(2, &[]);
    let id = ObjectId::new();
    let mut doc = plain_update(id);
    let big = output(12 * MIB);
    set_text(&mut doc, "logs.0.stdout", &big);
    let fake = Fake::new(vec![doc]);
    let report =
      seal_updates(&fake, &keys, &[], 4, |_| {}).await.unwrap();
    assert_eq!(report.refused, 0);
    assert_eq!(report.sealed, 4);
    assert_eq!(report.shortened, 1);
    let stored = fake.get(id).unwrap();
    assert!(size(&stored) <= MAX_UPDATE_BYTES);
    let opened = opened(&stored, &keys);
    assert!(opened[3].contains("bytes of output removed"));
    assert!(!plain_and(&[]).picks(&stored));
  }

  /// A 12.5 MiB output, shortened to fit, next to a 3 MiB toml which
  /// grows by a third: the output's statement goes first, so the
  /// Update shrinks, then grows, and is never larger than before or
  /// after the pass. The toml first would make it 16.5 MiB on the way.
  #[tokio::test]
  async fn statements_shrink_the_update_first() {
    let keys = keys(2, &[]);
    let id = ObjectId::new();
    let mut doc = plain_update(id);
    let toml = "key = \"value\"\n".repeat(3 * MIB / 14);
    doc.insert("prev_toml", &toml);
    set_text(&mut doc, "logs.0.stdout", output(12 * MIB + MIB / 2));
    let before = size(&doc);
    assert!(before > 15 * MIB && before < MAX_DOCUMENT, "{before}");

    let write = document_write(&doc, plain_and(&[]), &keys).unwrap();
    assert_eq!(counts(&write).shortened, 1);
    assert_eq!(write.statements.len(), 2);
    assert_eq!(
      write.statements[0].set.keys().collect::<Vec<_>>(),
      ["logs.0.stdout"]
    );
    assert!(write.statements[1].set.contains_key("prev_toml"));
    let after = size(&written(&doc, &write));
    assert!(after <= MAX_UPDATE_BYTES, "{after}");
    let mut stored = doc.clone();
    for statement in &write.statements {
      apply(&mut stored, &statement.set);
      assert!(size(&stored) <= before.max(after));
    }
    // In the other order the Update is over 16 MiB after the first.
    let mut reversed = doc.clone();
    apply(&mut reversed, &write.statements[1].set);
    assert!(size(&reversed) > MAX_DOCUMENT, "{}", size(&reversed));

    // Through the store, which refuses an Update over 16 MiB.
    let fake = Fake::new(vec![doc]);
    let report =
      seal_updates(&fake, &keys, &[], 4, |_| {}).await.unwrap();
    assert_eq!(report.refused, 0);
    assert_eq!(report.sealed, 4);
    assert!(*fake.largest.lock().unwrap() <= before.max(after));
    let stored = fake.get(id).unwrap();
    assert_eq!(opened(&stored, &keys)[0], toml);
  }

  /// Texts are packed into statements up to the budget: four outputs
  /// of 3 MiB sealed under the previous key go two by two, with the
  /// short texts in the first statement.
  #[test]
  fn statements_pack_texts_up_to_the_budget() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let id = ObjectId::new();
    let mut doc = update(id, &a);
    let text = output(9 * MIB / 4);
    let logs = doc.get_array_mut("logs").unwrap();
    for _ in 0..4 {
      logs.push(Bson::Document(doc! {
        "stage": "Run",
        "command": "",
        "stdout": sealed_output(&a, id, &text),
        "stderr": "",
      }));
    }
    let write = rewrap_document(&doc, &[kid(1)], &b);
    assert_eq!(
      counts(&write).rewrapped,
      BTreeMap::from([(kid(1), 8)])
    );
    assert_eq!(write.statements.len(), 2);
    assert_eq!(
      write.statements[0].set.keys().collect::<Vec<_>>(),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout",
        "logs.2.stdout",
        "logs.3.stdout"
      ]
    );
    for statement in &write.statements {
      let command = size(&statement.filter) + size(&statement.set);
      assert!(command <= STATEMENT_BUDGET + 1024, "{command}");
    }
    let stored = written(&doc, &write);
    assert!(!picks(&stored, &[kid(1)]));
    assert_eq!(opened(&stored, &keys(2, &[]))[9], text);
  }

  /// A 2.4 Update with 7.5 MiB of output (10 MiB sealed) is rewrapped:
  /// with the output whole in the filter the statement was a 20 MiB
  /// command.
  #[tokio::test]
  async fn a_large_sealed_text_is_rewrapped() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let id = ObjectId::new();
    let mut doc = update(id, &a);
    let big = output(7 * MIB + MIB / 2);
    set_text(&mut doc, "logs.0.stdout", sealed_output(&a, id, &big));
    let write = rewrap_document(&doc, &[kid(1)], &b);
    assert!(
      pin_of(&write, "logs.0.stdout")
        .as_document()
        .unwrap()
        .contains_key("$regex")
    );
    let fake = Fake::new(vec![doc]);
    let report = rewrap_updates(&fake, &b, &[kid(1)], 2, |_| {})
      .await
      .unwrap();
    assert_eq!(report.refused, 0);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 4)]));
    let stored = fake.get(id).unwrap();
    assert_eq!(opened(&stored, &keys(2, &[]))[3], big);
  }

  /// A head pin tells the text read from what a writer stores in its
  /// place: two seals of one text differ in their heads, and so do a
  /// value and its rewrap (a new key nonce), even under one key.
  #[test]
  fn sealed_heads_differ_per_seal() {
    let a = keys(1, &[2]);
    let b = keys(2, &[1]);
    let aad = UPDATE_LOG_STDOUT.aad(&ObjectId::new().to_hex());
    let text = output(64 * 1024);
    let first = a.seal(&text, &aad).unwrap();
    let second = a.seal(&text, &aad).unwrap();
    let rewrapped = a.rewrap(&b.rewrap(&first, &aad).unwrap(), &aad);
    let rewrapped = rewrapped.unwrap();
    assert_eq!(classify(&rewrapped), Classified::Sealed(kid(1)));
    for other in [&second, &rewrapped] {
      assert!(first.len() > PIN_BYTES);
      assert!(!super::super::pin::pin_matches(
        &pin(&first),
        Some(&Bson::from(other.as_str()))
      ));
    }
    assert!(super::super::pin::pin_matches(
      &pin(&first),
      Some(&Bson::from(first.as_str()))
    ));
  }

  /// A statement pinning a long text by its head loses to a writer
  /// which stored another value there meanwhile: a text sealed anew,
  /// or a plaintext text which the writer sealed. The Update is read
  /// again, the writer's text kept, the others written.
  #[tokio::test]
  async fn a_head_pin_loses_to_a_concurrent_write() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let long = "line of output\n".repeat(100);

    // Under the previous key, sealed anew under the current one.
    let id = ObjectId::new();
    let mut doc = update(id, &a);
    set_text(&mut doc, "logs.0.stdout", sealed_output(&a, id, &long));
    let mut resealed = doc.clone();
    let newer = sealed_output(&b, id, &format!("{long}more\n"));
    set_text(&mut resealed, "logs.0.stdout", &newer);
    let fake = Fake {
      raced: Mutex::new(Some((id, resealed))),
      ..Fake::new(vec![doc])
    };
    let report = rewrap_updates(&fake, &b, &[kid(1)], 2, |_| {})
      .await
      .unwrap();
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 3)]));
    assert_eq!(report.conflicts, 0);
    let stored = fake.get(id).unwrap();
    assert_eq!(
      stored.get_array("logs").unwrap()[0]
        .as_document()
        .unwrap()
        .get_str("stdout")
        .unwrap(),
      newer
    );
    assert!(!picks(&stored, &[kid(1)]));

    // In plaintext, sealed by its writer.
    let id = ObjectId::new();
    let mut doc = plain_update(id);
    set_text(&mut doc, "logs.0.stdout", &long);
    let mut sealed = doc.clone();
    let newer = sealed_output(&b, id, &format!("{long}and more\n"));
    set_text(&mut sealed, "logs.0.stdout", &newer);
    let fake = Fake {
      raced: Mutex::new(Some((id, sealed))),
      ..Fake::new(vec![doc])
    };
    let report =
      seal_updates(&fake, &b, &[], 2, |_| {}).await.unwrap();
    assert_eq!(report.sealed, 3);
    assert_eq!(report.conflicts, 0);
    let stored = fake.get(id).unwrap();
    assert_eq!(opened(&stored, &b)[3], format!("{long}and more\n"));
    assert!(!plain_and(&[]).picks(&stored));
  }

  /// An Update the database refuses to write is counted and named, and
  /// the pass goes on with the next ones. One left with texts under a
  /// previous key is counted as still needing it.
  #[tokio::test]
  async fn a_refused_update_does_not_stop_the_pass() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let ids = (0..4).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let docs = vec![
      plain_update(ids[0]),
      plain_update(ids[1]),
      update(ids[2], &a),
      plain_update(ids[3]),
    ];
    let fake = Fake {
      refuse: Some(ids[1]),
      ..Fake::new(docs.clone())
    };
    let report =
      seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report.documents, 4);
    assert_eq!(report.refused, 1);
    assert_eq!(report.refused_holding_previous, 0);
    assert_eq!(
      report.refused_updates,
      [RefusedUpdate {
        id: ids[1],
        code: 121,
        code_name: String::from("DocumentValidationFailure"),
        holds_previous: false,
      }]
    );
    assert_eq!(
      report.describe_refused(),
      format!("{} (DocumentValidationFailure 121)", ids[1])
    );
    // The Updates after it are written; it is as it was.
    for id in [ids[0], ids[2], ids[3]] {
      assert!(!plain_and(&[kid(1)]).picks(&fake.get(id).unwrap()));
    }
    assert_eq!(fake.get(ids[1]).unwrap(), docs[1]);

    // Under the previous key: it still needs that key.
    let fake = Fake {
      refuse: Some(ids[2]),
      ..Fake::new(docs.clone())
    };
    let report =
      rewrap_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report.refused, 1);
    assert_eq!(report.refused_holding_previous, 1);
    assert!(report.refused_updates[0].holds_previous);
    assert!(picks(&fake.get(ids[2]).unwrap(), &[kid(1)]));
  }

  /// The database's answers about the document written are refusals
  /// the pass counts; errors about the server or the connection end
  /// the pass. A refusal carries the code only, never the message.
  #[test]
  fn document_refusal_tells_the_document_from_the_server() {
    let command = |code: i32, name: &str| {
      MongoError::from(ErrorKind::Command(
        bson::from_document::<CommandError>(doc! {
          "code": code,
          "codeName": name,
          "errmsg": "BSONObj size: 27956089 is invalid",
        })
        .unwrap(),
      ))
    };
    assert_eq!(
      document_refusal(&command(10334, "BSONObjectTooLarge")),
      Some(refused(10334, "BSONObjectTooLarge"))
    );
    let write_error = MongoError::from(ErrorKind::Write(
      WriteFailure::WriteError(
        bson::from_document::<WriteError>(doc! {
          "code": 17419,
          "errmsg": "Resulting document after update is larger than 16777216",
        })
        .unwrap(),
      ),
    ));
    assert_eq!(
      document_refusal(&write_error),
      Some(refused(17419, ""))
    );
    for code in [10107, 91, 11602, 50, 13] {
      assert_eq!(document_refusal(&command(code, "Other")), None);
    }
    let concern = MongoError::from(ErrorKind::Write(
      WriteFailure::WriteConcernError(
        bson::from_document::<WriteConcernError>(doc! {
          "code": 64,
          "codeName": "WriteConcernFailed",
          "errmsg": "waiting for replication timed out",
        })
        .unwrap(),
      ),
    ));
    assert_eq!(document_refusal(&concern), None);
    let io = MongoError::from(std::io::ErrorKind::ConnectionReset);
    assert_eq!(document_refusal(&io), None);
  }

  /// The batch loop: every Update under the previous key ends under
  /// the current one, a pass interrupted by an error goes on where it
  /// stopped when run again, a write which loses to another writer is
  /// retried, texts which fail to open are counted and left.
  #[tokio::test]
  async fn the_pass_resumes_after_an_interruption() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let ids = (0..7).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let mut docs =
      ids.iter().map(|id| update(*id, &a)).collect::<Vec<_>>();
    // Already under the current key: never picked.
    docs.push(update(ObjectId::new(), &b));
    // One text which won't open.
    docs[3].insert(
      "prev_toml",
      a.seal("x", &UPDATE_PREV_TOML.aad(&ObjectId::new().to_hex()))
        .unwrap(),
    );
    // Rewritten by its execution (under the current key) right
    // before the pass writes it.
    let raced = Some((ids[5], update(ids[5], &b)));
    let fake = Fake {
      fail_after: Some(3),
      raced: Mutex::new(raced),
      ..Fake::new(docs)
    };
    let mut batches = 0;
    let err =
      rewrap_updates(&fake, &b, &[kid(1)], 2, |_| batches += 1)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("went away"), "{err:#}");
    // Three Updates done before the failure.
    let picked = fake
      .docs
      .lock()
      .unwrap()
      .iter()
      .filter(|doc| picks(doc, &[kid(1)]))
      .count();
    assert_eq!(picked, 4);

    // Run again: goes on with what is left.
    let fake = Fake {
      fail_after: None,
      writes: Mutex::new(0),
      ..fake
    };
    let mut seen = Vec::new();
    let report = rewrap_updates(&fake, &b, &[kid(1)], 2, |report| {
      seen.push(report.documents)
    })
    .await
    .unwrap();
    // The 3 left, and the one whose text won't open (picked again).
    assert_eq!(report.documents, 4);
    assert_eq!(seen, [2, 4]);
    // Ids 3 (one text failed), 4, 6 rewrapped; 5 was rewritten under
    // the current key meanwhile, so its retry had nothing to do.
    assert_eq!(
      report.rewrapped,
      BTreeMap::from([(kid(1), 3 + 4 + 4)])
    );
    assert_eq!(report.failed, BTreeMap::from([(kid(1), 1)]));
    assert_eq!(report.conflicts, 0);
    for doc in fake.docs.lock().unwrap().iter() {
      let id = doc.get_object_id("_id").unwrap();
      if id == ids[3] {
        assert!(picks(doc, &[kid(1)]));
        continue;
      }
      assert!(!picks(doc, &[kid(1)]));
      let opened = opened(doc, &b);
      assert_eq!(opened[1], "environment = \"DB=hunter2\"");
      assert_eq!(opened.last().unwrap(), "shutdown");
    }

    // Nothing to do: the current key, or no previous keys.
    let report = rewrap_updates(&fake, &b, &[kid(2)], 2, |_| {})
      .await
      .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
  }

  /// The startup pass: the Updates written before 2.4 are sealed,
  /// the ones under a previous key rewrapped, in one pass which goes
  /// on after an interruption and then finds nothing.
  #[tokio::test]
  async fn the_startup_pass_seals_the_history() {
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let old = (0..5).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let mut docs =
      old.iter().map(|id| plain_update(*id)).collect::<Vec<_>>();
    // Written by 2.4 before a rotation, with the plaintext log the
    // startup cleanup pushed.
    let rotated = ObjectId::new();
    docs.push(update(rotated, &a));
    // Written under the current key, nothing in plaintext.
    let mut current = update(ObjectId::new(), &b);
    current.get_array_mut("logs").unwrap().truncate(1);
    docs.push(current.clone());
    // Too large to store sealed, in tomls: left as it is.
    let large = ObjectId::new();
    let mut too_large = plain_update(large);
    let toml = "key = \"value\"\n".repeat(6 * MIB / 14);
    too_large.insert("prev_toml", &toml);
    too_large.insert("current_toml", &toml);
    docs.push(too_large.clone());
    let fake = Fake {
      fail_after: Some(3),
      ..Fake::new(docs)
    };
    let err = seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
      .await
      .unwrap_err();
    assert!(err.to_string().contains("went away"), "{err:#}");

    let fake = Fake {
      fail_after: None,
      writes: Mutex::new(0),
      ..fake
    };
    let report =
      seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    // The 2 old Updates left, the rotated and the too large one.
    assert_eq!(report.documents, 4);
    assert_eq!(report.sealed, 2 * 4 + 1);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(report.too_large, 1);
    assert_eq!(report.too_large_ids, [large]);
    assert_eq!(report.conflicts, 0);
    assert_eq!(report.refused, 0);
    let only_b = keys(2, &[]);
    for doc in fake.docs.lock().unwrap().iter() {
      let id = doc.get_object_id("_id").unwrap();
      if id == large {
        assert_eq!(doc, &too_large);
        continue;
      }
      for (_, path, text) in texts(doc) {
        assert!(
          text.is_empty()
            || classify(text) == Classified::Sealed(kid(2)),
          "{id} {path}"
        );
      }
      let opened = opened(doc, &only_b);
      assert_eq!(opened[1], "environment = \"DB=hunter2\"");
      assert_eq!(opened[2], "docker run --env DB=hunter2");
    }
    assert_eq!(
      fake.get(current.get_object_id("_id").unwrap()),
      Some(current)
    );

    // Again: only the too large Update is picked, and left.
    let report =
      seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(
      report,
      UpdatesRewrap {
        documents: 1,
        too_large: 1,
        too_large_ids: vec![large],
        ..Default::default()
      }
    );
    // Without previous keys the pass still seals the plaintext.
    let fresh = Fake::new(vec![plain_update(ObjectId::new())]);
    let report =
      seal_updates(&fresh, &only_b, &[], 2, |_| {}).await.unwrap();
    assert_eq!(report.sealed, 4);
    // A rotation's pass without previous keys reads nothing.
    let report = rewrap_updates(&fresh, &only_b, &[], 2, |_| {})
      .await
      .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
  }

  /// A report names only the first Updates left for their size, and
  /// the first the database refused.
  #[test]
  fn a_report_names_the_first_updates_left() {
    let mut report = UpdatesRewrap::default();
    for _ in 0..TOO_LARGE_IDS + 4 {
      report.add(&UpdatesRewrap {
        too_large: 1,
        too_large_ids: vec![ObjectId::new()],
        ..Default::default()
      });
    }
    assert_eq!(report.too_large, TOO_LARGE_IDS as u64 + 4);
    assert_eq!(report.too_large_ids.len(), TOO_LARGE_IDS);
    for index in 0..REFUSED_IDS + 3 {
      report.refuse(RefusedUpdate {
        id: ObjectId::new(),
        code: 10334,
        code_name: String::from("BSONObjectTooLarge"),
        holds_previous: index % 2 == 0,
      });
    }
    assert_eq!(report.refused, REFUSED_IDS as u64 + 3);
    assert_eq!(
      report.refused_holding_previous,
      (REFUSED_IDS as u64 + 3).div_ceil(2)
    );
    assert_eq!(report.refused_updates.len(), REFUSED_IDS);
    let named = report.describe_refused();
    assert!(named.ends_with(", and 3 more"), "{named}");
    assert!(named.contains("(BSONObjectTooLarge 10334)"), "{named}");
  }

  /// The throwaway MongoDB at `KOMODO_TEST_MONGO_URI`, a database of
  /// its own dropped first.
  async fn live_updates(
    name: &str,
  ) -> (mungos::mongodb::Database, Collection<Document>) {
    let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
      "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
    );
    let db = mungos::mongodb::Client::with_uri_str(&uri)
      .await
      .unwrap()
      .database(name);
    db.drop().await.unwrap();
    let updates = db.collection::<Document>("Update");
    (db, updates)
  }

  async fn all(updates: &Collection<Document>) -> Vec<Document> {
    updates
      .find(Document::new())
      .sort(doc! { "_id": 1 })
      .await
      .unwrap()
      .try_collect::<Vec<_>>()
      .await
      .unwrap()
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// Updates sealed under key A, a rotation to B rewraps them (the
  /// regex filters pick what [picks] picks), a second rotation to C
  /// (with only B kept as the previous key, A discarded) leaves every
  /// text readable. Also one with 7.5 MiB of output (10 MiB sealed),
  /// which the server refused to rewrap while the statement held the
  /// whole text.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn rotations_keep_updates_readable_on_mongodb() {
    let (db, updates) =
      live_updates("komodo_test_update_rewrap").await;
    let a = keys(1, &[]);
    let ids = (0..5).map(|_| ObjectId::new()).collect::<Vec<_>>();
    let mut docs =
      ids.iter().map(|id| update(*id, &a)).collect::<Vec<_>>();
    // Written before 2.4: plaintext, which a rotation's pass leaves.
    let plain = doc! {
      "_id": ObjectId::new(),
      "prev_toml": "environment = \"\"",
      "logs": [{ "stage": "Deploy", "command": "docker run", "stdout": "ok", "stderr": "" }],
    };
    docs.push(plain.clone());
    let large = ObjectId::new();
    let big = output(7 * MIB + MIB / 2);
    let mut large_doc = update(large, &a);
    set_text(
      &mut large_doc,
      "logs.0.stdout",
      sealed_output(&a, large, &big),
    );
    docs.push(large_doc);
    updates.insert_many(&docs).await.unwrap();

    let picked_by_query = async |kids: &[KeyId]| {
      updates
        .find(under(kids).filter())
        .await
        .unwrap()
        .try_collect::<Vec<Document>>()
        .await
        .unwrap()
        .len()
    };
    // The regex filter picks what the pure picker picks.
    let stored = all(&updates).await;
    for kids in [vec![kid(1)], vec![kid(2)], vec![kid(1), kid(2)]] {
      assert_eq!(
        picked_by_query(&kids).await,
        stored.iter().filter(|doc| picks(doc, &kids)).count(),
        "{kids:?}"
      );
    }
    assert!(updates_sealed_outside(&updates, &[]).await.unwrap());
    assert!(
      !updates_sealed_outside(&updates, &[kid(1)]).await.unwrap()
    );
    assert!(
      updates_sealed_outside(&updates, &[kid(2)]).await.unwrap()
    );

    // Rotation A -> B.
    let b = keys(2, &[1]);
    let report =
      rewrap_updates(&updates, &b, &b.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report.documents, 6);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 24)]));
    assert_eq!(report.refused, 0);
    assert_eq!(picked_by_query(&[kid(1)]).await, 0);
    assert!(
      !updates_sealed_outside(&updates, &[kid(2)]).await.unwrap()
    );

    // Rotation B -> C, A gone.
    let c = keys(3, &[2]);
    let report =
      rewrap_updates(&updates, &c, &c.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(2), 24)]));
    assert_eq!(report.refused, 0);
    let only_c = keys(3, &[]);
    let after = all(&updates).await;
    for doc in after[..5].iter().chain([&after[6]]) {
      let opened = opened(doc, &only_c);
      assert_eq!(opened[1], "environment = \"DB=hunter2\"");
      assert_eq!(opened[2], "docker run --env DB=hunter2");
    }
    assert_eq!(after[5], plain);
    assert_eq!(opened(&after[6], &only_c)[3], big);
    // Nothing left to do.
    let report =
      rewrap_updates(&updates, &c, &c.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
    db.drop().await.unwrap();
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// the filter of the startup pass picks what [Picked::picks] picks,
  /// the pass seals the Updates written before 2.4 (one with
  /// megabytes of output is shortened to fit and stored, another of
  /// 15.5 MiB is written shrinking first), every text reads back, and
  /// a second pass finds nothing.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn the_history_is_sealed_on_mongodb() {
    let (db, updates) =
      live_updates("komodo_test_update_history").await;
    let a = keys(1, &[]);
    let b = keys(2, &[1]);
    let mut docs = (0..5)
      .map(|_| plain_update(ObjectId::new()))
      .collect::<Vec<_>>();
    // Under the previous key with a plaintext log, under the current
    // key, and nothing but empty texts.
    docs.push(update(ObjectId::new(), &a));
    let mut current = update(ObjectId::new(), &b);
    current.get_array_mut("logs").unwrap().truncate(1);
    docs.push(current.clone());
    docs.push(doc! {
      "_id": ObjectId::new(),
      "prev_toml": "",
      "current_toml": "",
      "logs": [{ "stage": "Pull", "command": "", "stdout": "", "stderr": "" }],
    });
    docs.push(doc! { "_id": ObjectId::new(), "logs": [] });
    // One text each, at every place a text can be: the ones the
    // patterns must tell apart.
    let tricky = [
      "e",
      "enc:v1",
      "enc:v1\n",
      "\nenc:v1:x",
      "\u{e9}nc:v1:x",
      "ENC:V1:x",
      "enc:v2:x",
      "enc:v1:",
      "enc:v1:nothex0123456789:x",
      "multi\nline\noutput",
    ];
    for (index, text) in tricky.iter().enumerate() {
      let place =
        ["prev_toml", "current_toml", "command", "stdout", "stderr"]
          [index % 5];
      let mut doc = doc! {
        "_id": ObjectId::new(),
        "prev_toml": "",
        "current_toml": "",
        "logs": [
          { "stage": "A", "command": "", "stdout": "", "stderr": "" },
          { "stage": "B", "command": "", "stdout": "", "stderr": "" },
        ],
      };
      match place {
        "prev_toml" | "current_toml" => {
          doc.insert(place, *text);
        }
        place => {
          let log = doc.get_array_mut("logs").unwrap()[1]
            .as_document_mut()
            .unwrap();
          log.insert(place, *text);
        }
      }
      docs.push(doc);
    }
    // 12 MiB of output: 16 MiB sealed, shortened to fit.
    let big = output(12 * MIB);
    let large = ObjectId::new();
    let mut doc = plain_update(large);
    doc
      .get_array_mut("logs")
      .unwrap()
      .push(Bson::Document(doc! {
        "stage": "Docker Build",
        "command": "docker build .",
        "stdout": &big,
        "stderr": "",
      }));
    docs.push(doc);
    // 15.5 MiB: a 3 MiB toml and a 12.5 MiB output, which must be
    // shortened before the toml grows.
    let order = ObjectId::new();
    let mut doc = plain_update(order);
    doc.insert("prev_toml", "key = \"value\"\n".repeat(3 * MIB / 14));
    set_text(&mut doc, "logs.0.stdout", output(12 * MIB + MIB / 2));
    docs.push(doc);
    for doc in docs {
      updates.insert_one(doc).await.unwrap();
    }

    let picked_by_query = async |picked: Picked<'_>| {
      let mut ids = updates
        .find(picked.filter())
        .await
        .unwrap()
        .try_collect::<Vec<Document>>()
        .await
        .unwrap()
        .iter()
        .map(|doc| doc.get_object_id("_id").unwrap())
        .collect::<Vec<_>>();
      ids.sort();
      ids
    };
    let picked_by_code = |all: &[Document], picked: Picked<'_>| {
      all
        .iter()
        .filter(|doc| picked.picks(doc))
        .map(|doc| doc.get_object_id("_id").unwrap())
        .collect::<Vec<_>>()
    };
    // The regex filter picks what the pure picker picks.
    let before = all(&updates).await;
    for kids in [vec![], vec![kid(1)], vec![kid(1), kid(2)]] {
      let picked = plain_and(&kids);
      let by_code = picked_by_code(&before, picked);
      assert_eq!(picked_by_query(picked).await, by_code, "{kids:?}");
      assert!(by_code.len() > 5 + 8, "{kids:?}");
    }

    let mut batches = 0;
    let report =
      seal_updates(&updates, &b, &b.previous_ids(), 4, |_| {
        batches += 1
      })
      .await
      .unwrap();
    // 5 of before 2.4, the one under the previous key, the 8 tricky
    // texts which are plaintext, the two large ones.
    assert_eq!(report.documents, 5 + 1 + 8 + 2);
    assert_eq!(report.sealed, 5 * 4 + 1 + 8 + 6 + 4);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(report.shortened, 2);
    assert_eq!(report.too_large, 0);
    assert_eq!(report.refused, 0);
    assert_eq!(report.conflicts, 0);
    assert_eq!(batches, 4);

    // Nothing is in plaintext, and all of it reads back under the
    // current key alone.
    let only_b = keys(2, &[]);
    let after = all(&updates).await;
    assert_eq!(after.len(), before.len());
    let shortened =
      [(large, "logs.1.stdout"), (order, "logs.0.stdout")];
    for (before, after) in before.iter().zip(&after) {
      let id = after.get_object_id("_id").unwrap();
      let hex = id.to_hex();
      for ((field, path, was), (_, _, is)) in
        texts(before).into_iter().zip(texts(after))
      {
        if is_sealed(was) && picked_kid(was, &[kid(1)]).is_none() {
          // Under the current key, or the prefix by chance: as it was.
          assert_eq!(is, was, "{id} {path}");
          continue;
        }
        assert!(
          is.is_empty() || classify(is) == Classified::Sealed(kid(2)),
          "{id} {path}"
        );
        let opened = only_b.open(is, &field.aad(&hex)).unwrap();
        if shortened.contains(&(id, path.as_str())) {
          assert!(opened.len() < was.len());
          assert!(opened.contains("bytes of output removed"));
          continue;
        }
        let was = a.open(was, &field.aad(&hex)).unwrap();
        assert_eq!(*opened, *was, "{id} {path}");
      }
      assert!(size(after) <= MAX_DOCUMENT, "{id}");
    }
    for id in [large, order] {
      let stored = after
        .iter()
        .find(|doc| doc.get_object_id("_id").unwrap() == id)
        .unwrap();
      let size = size(stored);
      assert!(size <= MAX_UPDATE_BYTES, "{size}");
    }

    // Nothing left to do, for either pass.
    assert!(picked_by_query(plain_and(&[kid(1)])).await.is_empty());
    let report =
      seal_updates(&updates, &b, &b.previous_ids(), 4, |_| {})
        .await
        .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
    db.drop().await.unwrap();
  }

  /// Whether the collection holds a document matching `filter`.
  async fn found(
    updates: &Collection<Document>,
    filter: &Document,
  ) -> bool {
    updates.count_documents(filter.clone()).await.unwrap() == 1
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// a head pin matches the stored text, and not one changed within
  /// the head, as [filter_matches] tells: the escaping holds in the
  /// server's regex for metacharacters, line breaks, backslashes,
  /// non-ASCII text (also across the cut), and a NUL (which ends the
  /// head; at the start the head is empty and matches any string).
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn pins_match_on_mongodb() {
    let (db, updates) = live_updates("komodo_test_update_pins").await;
    let filler = "z".repeat(PIN_BYTES);
    let sealed = keys(1, &[])
      .seal(&output(4096), &UPDATE_PREV_TOML.aad("x"))
      .unwrap();
    let texts = [
      format!("^$.*+?()[]{{}}|\\/-:# \t<>=!'\"`~@%&,;_{filler}"),
      format!("first line\nsecond\r\nthird{filler}"),
      format!("\\Q.*\\E (?i)ABC \\d+ \\1 {filler}"),
      format!("{}é{filler}", "a".repeat(PIN_BYTES - 1)),
      format!("ünïcödé 日本語 ✓ {filler}"),
      format!("ab\0cd{filler}"),
      format!("\0{filler}"),
      sealed,
    ];
    for (index, text) in texts.iter().enumerate() {
      assert!(text.len() > PIN_BYTES);
      let id = index as i64;
      updates
        .insert_one(doc! { "_id": id, "prev_toml": text })
        .await
        .unwrap();
      let filter = doc! { "_id": id, "prev_toml": pin(text) };
      assert!(found(&updates, &filter).await, "{index}");
      assert!(filter_matches(
        &filter,
        &doc! { "_id": id, "prev_toml": text }
      ));
      // Changed at the second char (within the head, unless empty).
      let mut changed = text.chars().collect::<Vec<_>>();
      changed[1] = if changed[1] == 'X' { 'Y' } else { 'X' };
      let changed = changed.into_iter().collect::<String>();
      updates
        .update_one(
          doc! { "_id": id },
          doc! { "$set": { "prev_toml": &changed } },
        )
        .await
        .unwrap();
      let matches = found(&updates, &filter).await;
      assert_eq!(
        matches,
        filter_matches(
          &filter,
          &doc! { "_id": id, "prev_toml": &changed }
        ),
        "{index}"
      );
      assert_eq!(matches, text.starts_with('\0'), "{index}");
    }
    db.drop().await.unwrap();
  }
}
