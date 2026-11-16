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

use std::{borrow::Cow, collections::BTreeMap, future::Future};

use anyhow::Context as _;
use futures_util::TryStreamExt as _;
use mungos::mongodb::{Collection, options::FindOptions};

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
  /// Updates rewritten by another writer between the read and the
  /// write, more often than retried. The writer sealed its texts
  /// under its own key, so a later pass picks any left behind.
  pub conflicts: u64,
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
  }
}

/// The write of a pass to one Update: the compare-and-swap filter on
/// the stored values of the texts it changes, and their new values.
#[derive(Debug, Clone, PartialEq)]
pub struct TextsWrite {
  pub filter: Document,
  pub set: Document,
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
  /// Rewrapped under the current key: the value to store.
  Rewrapped(String),
  /// Plaintext to seal: as stored, or shortened for the Update to
  /// fit ([fit_sealed]).
  Sealed(Cow<'a, str>),
}

impl Change<'_> {
  /// The length of the text as it is written.
  fn new_len(&self) -> usize {
    match &self.to {
      To::Rewrapped(value) => value.len(),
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
        To::Rewrapped(_) => None,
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
/// are counted and left. The counts are of this Update; no write
/// when there is nothing to change.
pub fn document_write(
  doc: &Document,
  picked: Picked<'_>,
  keys: &EncryptionKeys,
) -> anyhow::Result<(Option<TextsWrite>, UpdatesRewrap)> {
  let mut counts = UpdatesRewrap::default();
  let Ok(id) = doc.get_object_id("_id") else {
    return Ok((None, counts));
  };
  let hex = id.to_hex();
  let mut changes = Vec::new();
  let mut plain = false;
  for (field, path, stored) in texts(doc) {
    if let Some(kid) = picked_kid(stored, picked.kids) {
      if classify(stored) == Classified::Malformed {
        counts.malformed += 1;
        continue;
      }
      match keys.rewrap(stored, &field.aad(&hex)) {
        Ok(rewrapped) => {
          *counts.rewrapped.entry(kid).or_default() += 1;
          changes.push(Change {
            field,
            path,
            stored,
            to: To::Rewrapped(rewrapped),
          });
        }
        Err(_) => *counts.failed.entry(kid).or_default() += 1,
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
    counts.too_large += 1;
    counts.too_large_ids.push(id);
    changes.retain(|change| matches!(change.to, To::Rewrapped(_)));
  }
  let mut filter = Document::new();
  let mut set = Document::new();
  for Change {
    field,
    path,
    stored,
    to,
  } in changes
  {
    let value = match to {
      To::Rewrapped(value) => value,
      To::Sealed(text) => {
        counts.sealed += 1;
        if matches!(text, Cow::Owned(_)) {
          counts.shortened += 1;
        }
        keys
          .seal_any(&text, &field.aad(&hex))
          .context("Failed to encrypt a text of an Update")?
      }
    };
    filter.insert(path.clone(), stored);
    set.insert(path, value);
  }
  let write = (!set.is_empty()).then_some(TextsWrite { filter, set });
  Ok((write, counts))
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

  /// Applies `write` to the Update, if the filtered texts still hold
  /// the values read. Whether it did.
  fn write(
    &self,
    id: ObjectId,
    write: TextsWrite,
  ) -> impl Future<Output = anyhow::Result<bool>> + Send;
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
    TextsWrite { mut filter, set }: TextsWrite,
  ) -> anyhow::Result<bool> {
    filter.insert("_id", id);
    let result = self
      .update_one(filter, doc! { "$set": set })
      .await
      .context("Failed to write an encrypted Update")?;
    Ok(result.matched_count > 0)
  }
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
/// counts so far after each batch. Stops at the first error of the
/// store: run again, it goes on where it stopped (what it rewrapped
/// is no longer picked).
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

async fn write_one<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  picked: Picked<'_>,
  id: ObjectId,
  mut doc: Document,
  report: &mut UpdatesRewrap,
) -> anyhow::Result<()> {
  for attempt in 0..=RETRIES {
    let (write, counts) = document_write(&doc, picked, keys)?;
    let Some(write) = write else {
      report.add(&counts);
      return Ok(());
    };
    if store.write(id, write).await? {
      report.add(&counts);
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

  use super::*;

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
  ) -> (Option<TextsWrite>, UpdatesRewrap) {
    document_write(doc, under(kids), keys).unwrap()
  }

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

  /// The Update with the write applied, as the database stores it.
  fn written(doc: &Document, write: &TextsWrite) -> Document {
    let mut doc = doc.clone();
    for (path, value) in &write.filter {
      assert_eq!(at(&mut doc, path).map(|v| &*v), Some(value));
    }
    for (path, value) in &write.set {
      *at(&mut doc, path).unwrap() = value.clone();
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

    let (write, counts) = rewrap_document(&doc, &[kid(1)], &keys);
    let write = write.unwrap();
    assert_eq!(counts.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(
      write.set.keys().collect::<Vec<_>>(),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout"
      ]
    );
    // The filter pins the stored values.
    assert_eq!(
      write.filter.get_str("logs.0.stdout").unwrap(),
      doc.get_array("logs").unwrap()[0]
        .as_document()
        .unwrap()
        .get_str("stdout")
        .unwrap()
    );
    for (path, value) in &write.set {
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
    let (write, counts) = rewrap_document(&broken, &[kid(1)], &keys);
    assert_eq!(counts.failed, BTreeMap::from([(kid(1), 1)]));
    assert_eq!(counts.malformed, 1);
    assert_eq!(counts.rewrapped, BTreeMap::from([(kid(1), 2)]));
    let set = write.unwrap().set;
    assert!(!set.contains_key("prev_toml"));
    assert!(!set.contains_key("current_toml"));
    let (write, counts) = rewrap_document(&doc, &[kid(3)], &keys);
    assert!(write.is_none());
    assert_eq!(counts, UpdatesRewrap::default());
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

    let (write, counts) =
      document_write(&doc, plain_and(&[]), &keys).unwrap();
    let write = write.unwrap();
    assert_eq!(
      counts,
      UpdatesRewrap {
        sealed: 4,
        ..Default::default()
      }
    );
    assert_eq!(
      write.set.keys().collect::<Vec<_>>(),
      [
        "prev_toml",
        "current_toml",
        "logs.0.command",
        "logs.0.stdout"
      ]
    );
    // The filter pins the stored plaintext.
    assert_eq!(
      write.filter.get_str("logs.0.command").unwrap(),
      "docker run --env DB=hunter2"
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
    // previous key: one write rewraps and seals, in the order of the
    // texts.
    let mixed = update(id, &super::tests::keys(1, &[]));
    let (write, counts) =
      document_write(&mixed, plain_and(&[kid(1)]), &keys).unwrap();
    let write = write.unwrap();
    assert_eq!(counts.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(counts.sealed, 1);
    assert_eq!(
      write.set.keys().collect::<Vec<_>>(),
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
    let (write, counts) =
      document_write(&mixed, under(&[kid(1)]), &keys).unwrap();
    assert_eq!(counts.sealed, 0);
    assert!(!write.unwrap().set.contains_key("logs.1.stderr"));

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
    let (write, counts) =
      document_write(&current, plain_and(&[kid(1)]), &keys).unwrap();
    assert!(write.is_none());
    assert_eq!(counts, UpdatesRewrap::default());
  }

  /// An Update too large to store with its texts sealed has its
  /// largest plaintext outputs shortened, as Core shortens the ones
  /// it writes. One which no shortening makes fit is left as it is.
  #[test]
  fn an_update_too_large_sealed_is_shortened() {
    let keys = keys(2, &[]);
    let line = "Step 7/12 : RUN cargo build --release\n";
    // 12 MiB of output: 16 MiB sealed.
    let big = line.repeat(12 * 1024 * 1024 / line.len());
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
    assert!(bson::to_vec(&doc).unwrap().len() < MAX_UPDATE_BYTES);
    let (write, counts) =
      document_write(&doc, plain_and(&[]), &keys).unwrap();
    let write = write.unwrap();
    assert_eq!(counts.sealed, 7);
    assert_eq!(counts.shortened, 1);
    assert_eq!(counts.too_large, 0);
    // The filter still pins the whole stored output.
    assert_eq!(write.filter.get_str("logs.1.stdout").unwrap(), big);
    let stored = written(&doc, &write);
    let size = bson::to_vec(&stored).unwrap().len();
    assert!(size <= MAX_UPDATE_BYTES, "{size}");
    // The texts in order: the tomls, the first log's command and
    // outputs, then the build's.
    let opened = opened(&stored, &keys);
    let output = &opened[6];
    // About the megabyte over the limit is cut, the rest is kept.
    assert!(output.len() < big.len());
    assert!(output.len() > 10 * 1024 * 1024, "{}", output.len());
    assert!(output.starts_with(line));
    assert!(output.ends_with(line));
    assert!(
      output.contains("bytes of output removed: too large to store"),
    );
    assert_eq!(opened[5], "docker build .");
    assert_eq!(opened[7], "warning: unused variable");

    // Under the limit sealed: nothing is shortened.
    let mut fits = plain_update(id);
    let half = line.repeat(5 * 1024 * 1024 / line.len());
    fits.insert("prev_toml", &half);
    fits.insert("current_toml", &half);
    let (write, counts) =
      document_write(&fits, plain_and(&[]), &keys).unwrap();
    assert_eq!(counts.shortened, 0);
    let stored = written(&fits, &write.unwrap());
    assert_eq!(super::tests::opened(&stored, &keys)[0], half);

    // Too large in texts which are never shortened (the tomls), and
    // in outputs too short to: left in plaintext, counted with its id.
    let mut tomls = plain_update(id);
    let toml = line.repeat(6 * 1024 * 1024 / line.len());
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
      assert!(bson::to_vec(&doc).unwrap().len() < 16 * 1024 * 1024);
      let (write, counts) =
        document_write(&doc, plain_and(&[]), &keys).unwrap();
      assert!(write.is_none());
      assert_eq!(
        counts,
        UpdatesRewrap {
          too_large: 1,
          too_large_ids: vec![id],
          ..Default::default()
        }
      );
    }
  }

  /// The Updates in memory, failing writes after `fail_after` of
  /// them, and changing one Update under the pass once.
  struct Fake {
    docs: Mutex<Vec<Document>>,
    writes: Mutex<usize>,
    fail_after: Option<usize>,
    /// The id of an Update another writer rewrites (sealed under
    /// the current key) right before the pass's first write to it.
    raced: Mutex<Option<(ObjectId, Document)>>,
  }

  impl Fake {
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
      write: TextsWrite,
    ) -> anyhow::Result<bool> {
      {
        let mut writes = self.writes.lock().unwrap();
        if self.fail_after == Some(*writes) {
          anyhow::bail!("the database went away");
        }
        *writes += 1;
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
      let doc = docs
        .iter_mut()
        .find(|doc| doc.get_object_id("_id").unwrap() == id)
        .unwrap();
      for (path, value) in &write.filter {
        if at(doc, path).map(|v| &*v) != Some(value) {
          return Ok(false);
        }
      }
      for (path, value) in write.set {
        *at(doc, &path).unwrap() = value;
      }
      Ok(true)
    }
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
      docs: Mutex::new(docs),
      writes: Mutex::new(0),
      fail_after: Some(3),
      raced: Mutex::new(raced),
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

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// Updates sealed under key A, a rotation to B rewraps them (the
  /// regex filters pick what [picks] picks), a second rotation to C
  /// (with only B kept as the previous key, A discarded) leaves every
  /// text readable.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn rotations_keep_updates_readable_on_mongodb() {
    let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
      "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
    );
    let db = mungos::mongodb::Client::with_uri_str(&uri)
      .await
      .unwrap()
      .database("komodo_test_update_rewrap");
    db.drop().await.unwrap();
    let updates = db.collection::<Document>("Update");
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
    updates.insert_many(&docs).await.unwrap();

    let stored = async || {
      updates
        .find(Document::new())
        .sort(doc! { "_id": 1 })
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
    };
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
    let all = stored().await;
    for kids in [vec![kid(1)], vec![kid(2)], vec![kid(1), kid(2)]] {
      assert_eq!(
        picked_by_query(&kids).await,
        all.iter().filter(|doc| picks(doc, &kids)).count(),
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
    assert_eq!(report.documents, 5);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 20)]));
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
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(2), 20)]));
    let only_c = keys(3, &[]);
    let after = stored().await;
    for doc in &after[..5] {
      let opened = opened(doc, &only_c);
      assert_eq!(opened[1], "environment = \"DB=hunter2\"");
      assert_eq!(opened[2], "docker run --env DB=hunter2");
    }
    assert_eq!(after[5], plain);
    // Nothing left to do.
    let report =
      rewrap_updates(&updates, &c, &c.previous_ids(), 2, |_| {})
        .await
        .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
    db.drop().await.unwrap();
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
    let toml = "key = \"value\"\n".repeat(6 * 1024 * 1024 / 14);
    too_large.insert("prev_toml", &toml);
    too_large.insert("current_toml", &toml);
    docs.push(too_large.clone());
    let fake = Fake {
      docs: Mutex::new(docs),
      writes: Mutex::new(0),
      fail_after: Some(3),
      raced: Mutex::new(None),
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
    let fresh = Fake {
      docs: Mutex::new(vec![plain_update(ObjectId::new())]),
      writes: Mutex::new(0),
      fail_after: None,
      raced: Mutex::new(None),
    };
    let report =
      seal_updates(&fresh, &only_b, &[], 2, |_| {}).await.unwrap();
    assert_eq!(report.sealed, 4);
    // A rotation's pass without previous keys reads nothing.
    let report = rewrap_updates(&fresh, &only_b, &[], 2, |_| {})
      .await
      .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
  }

  /// A report names only the first Updates left for their size.
  #[test]
  fn a_report_names_the_first_too_large_updates() {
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
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// the filter of the startup pass picks what [Picked::picks] picks,
  /// the pass seals the Updates written before 2.4 (one with
  /// megabytes of output is shortened to fit and stored), every text
  /// reads back, and a second pass finds nothing.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn the_history_is_sealed_on_mongodb() {
    let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
      "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
    );
    let db = mungos::mongodb::Client::with_uri_str(&uri)
      .await
      .unwrap()
      .database("komodo_test_update_history");
    db.drop().await.unwrap();
    let updates = db.collection::<Document>("Update");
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
    let line = "Step 7/12 : RUN cargo build --release\n";
    let big = line.repeat(12 * 1024 * 1024 / line.len());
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
    updates.insert_many(&docs).await.unwrap();

    let stored = async || {
      updates
        .find(Document::new())
        .sort(doc! { "_id": 1 })
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
    };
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
    let all = stored().await;
    for kids in [vec![], vec![kid(1)], vec![kid(1), kid(2)]] {
      let picked = plain_and(&kids);
      let by_code = picked_by_code(&all, picked);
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
    // texts which are plaintext, the large one.
    assert_eq!(report.documents, 5 + 1 + 8 + 1);
    assert_eq!(report.sealed, 5 * 4 + 1 + 8 + 6);
    assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 4)]));
    assert_eq!(report.shortened, 1);
    assert_eq!(report.too_large, 0);
    assert_eq!(report.conflicts, 0);
    assert_eq!(batches, 4);

    // Nothing is in plaintext, and all of it reads back under the
    // current key alone.
    let only_b = keys(2, &[]);
    let after = stored().await;
    assert_eq!(after.len(), all.len());
    for (before, after) in all.iter().zip(&after) {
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
        if id == large && path == "logs.1.stdout" {
          assert!(opened.len() < big.len());
          assert!(opened.contains("bytes of output removed"));
          continue;
        }
        let was = a.open(was, &field.aad(&hex)).unwrap();
        assert_eq!(*opened, *was, "{id} {path}");
      }
    }
    let large_stored = after
      .iter()
      .find(|doc| doc.get_object_id("_id").unwrap() == large)
      .unwrap();
    let size = bson::to_vec(large_stored).unwrap().len();
    assert!(size <= MAX_UPDATE_BYTES, "{size}");

    // Nothing left to do, for either pass.
    assert!(picked_by_query(plain_and(&[kid(1)])).await.is_empty());
    let report =
      seal_updates(&updates, &b, &b.previous_ids(), 4, |_| {})
        .await
        .unwrap();
    assert_eq!(report, UpdatesRewrap::default());
    db.drop().await.unwrap();
  }
}
