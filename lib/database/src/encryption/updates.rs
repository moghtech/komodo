//! The texts of the Updates
//! ([UPDATE_SEALED](super::fields::UPDATE_SEALED)): how they are
//! stored (the `texts` module: sealed together at `sealed` of the
//! Update's document), and the passes which bring the stored Updates
//! into that form under the current key. Core seals the texts where
//! it writes an Update ([seal_texts]), and no sweep reads them (the
//! collection grows without bound). The passes here go over the
//! stored ones in batches:
//!
//! - [rewrap_updates]: a key rotation must not leave an Update
//!   unreadable, so the sealed texts of every Update which are under
//!   one of the given previous keys are rewrapped (their key layer:
//!   the data is kept as it is).
//! - [seal_updates]: that, and every text stored in its own place is
//!   sealed with the others of its Update: the Updates written before
//!   2.4 (also the ones a restored backup brings back), and a log
//!   pushed without sealing. Core runs it in the background on every
//!   start.
//!
//! The Updates are found by what they hold: the key id of their
//! sealed texts (`sealed.kid`), and a text in its own place (one
//! which isn't empty: a text there is plaintext, whatever it reads
//! like), in batches in `_id` order (a scan on the server side, no
//! index, never a load of the collection). What a pass wrote no
//! longer matches, so a pass which was interrupted goes on where it
//! stopped when it runs again, and nothing is stored to say which
//! Updates are done: a pass with nothing to do is one scan which
//! finds nothing. Sealed texts which don't open (tampered, bound to
//! another Update, or in another form) are counted and left as they
//! are.
//!
//! An Update is written in one compare-and-swap statement which pins
//! what the pass read: the texts it takes from their places by their
//! heads ([pin]), the sealed texts by their key layer (random per
//! write). The statement holds the texts once, sealed (compressed, so
//! no longer than they were): under the size MongoDB accepts for one
//! command. An Update the database refuses to write all the same is
//! counted, named in the log and left as it is, and the pass goes on
//! with the next one ([UpdatesRewrap::refused]).

use std::{collections::BTreeMap, fmt, future::Future};

use anyhow::Context as _;
use futures_util::TryStreamExt as _;
use mungos::mongodb::{
  Collection,
  error::{Error as MongoError, ErrorKind, WriteFailure},
  options::FindOptions,
};
use tracing::warn;

use crate::bson::{Bson, Document, doc, oid::ObjectId};

use super::{
  fields::UPDATE_SEALED,
  format::{EncryptionKeys, KeyId},
  pin::pin,
};

mod texts;

pub use texts::{
  CURRENT_TOML, INLINE_TEXT_BYTES, LOG_TEXTS, LOGS, PREV_TOML, Place,
  SEALED, SEALED_KEY, SEALED_KID, SEALED_SUBTYPE, SEALED_VERSION,
  Stored, StoredSealed, UpdateTexts, open_stored_async, open_texts,
  seal_texts, sealed_binary, sealed_document, sealed_overhead,
  stored_sealed, work_on_texts,
};

/// The conditions an Update meets one of when it holds a text in its
/// own place: a string there which isn't empty (a comparison matches
/// values of its operand's type only, so no missing or null one).
fn in_place_conditions() -> Vec<Document> {
  [PREV_TOML, CURRENT_TOML]
    .into_iter()
    .map(String::from)
    .chain(LOG_TEXTS.into_iter().map(|key| format!("{LOGS}.{key}")))
    .map(|path| {
      let mut condition = Document::new();
      condition.insert(path, doc! { "$gt": "" });
      condition
    })
    .collect()
}

/// Matches an Update which meets one of `conditions`; none when
/// there are none.
fn any_of(conditions: Vec<Document>) -> Document {
  if conditions.is_empty() {
    return doc! { "_id": { "$in": [] } };
  }
  doc! { "$or": conditions }
}

fn kid_strings(kids: &[KeyId]) -> Vec<String> {
  kids.iter().map(KeyId::to_string).collect()
}

/// What a pass picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Picked<'a> {
  /// The sealed texts under one of these keys (the previous ones).
  pub kids: &'a [KeyId],
  /// Every text in its own place.
  pub in_place: bool,
}

impl Picked<'_> {
  /// Whether the pass picks nothing at all.
  fn is_nothing(&self) -> bool {
    self.kids.is_empty() && !self.in_place
  }

  /// Matches an Update the pass picks (see [Picked::picks]).
  pub fn filter(&self) -> Document {
    let mut conditions = Vec::new();
    if !self.kids.is_empty() {
      conditions
        .push(doc! { SEALED_KID: { "$in": kid_strings(self.kids) } });
    }
    if self.in_place {
      conditions.extend(in_place_conditions());
    }
    any_of(conditions)
  }

  /// Whether the pass picks the (raw) Update: its sealed texts are
  /// under a picked key, or it holds a text in its own place and the
  /// pass picks those. The same as [Picked::filter].
  pub fn picks(&self, doc: &Document) -> bool {
    sealed_kid(doc).is_some_and(|kid| self.kids.contains(&kid))
      || (self.in_place && !in_place(doc).is_empty())
  }
}

/// Matches an Update whose sealed texts are under a well formed key
/// id which is none of `kids`: whether the Updates need a key other
/// than those.
pub fn sealed_outside_filter(kids: &[KeyId]) -> Document {
  doc! {
    SEALED_KID: {
      "$regex": "^[0-9a-f]{16}$",
      "$nin": kid_strings(kids),
    },
  }
}

/// The key id the sealed texts of a (raw) Update name, by the value
/// the filters match (`sealed.kid`): also of a malformed value.
fn sealed_kid(doc: &Document) -> Option<KeyId> {
  doc
    .get_document(SEALED)
    .ok()?
    .get_str("kid")
    .ok()?
    .parse()
    .ok()
}

/// A text a (raw) Update holds in its own place: in plaintext, as
/// nothing stores a text there another way.
struct InPlace<'a> {
  place: Place,
  /// Its path for an update (`logs.<index>.<key>` within the logs).
  path: String,
  text: &'a str,
}

/// The texts a (raw) Update holds in their own places: the strings
/// there which aren't empty (the places of the texts sealed together
/// are).
fn in_place(doc: &Document) -> Vec<InPlace<'_>> {
  let mut texts = Vec::new();
  for (place, key) in [
    (Place::PrevToml, PREV_TOML),
    (Place::CurrentToml, CURRENT_TOML),
  ] {
    if let Ok(text) = doc.get_str(key)
      && !text.is_empty()
    {
      texts.push(InPlace {
        place,
        path: key.to_string(),
        text,
      });
    }
  }
  if let Ok(logs) = doc.get_array(LOGS) {
    for (index, log) in logs.iter().enumerate() {
      let Bson::Document(log) = log else {
        continue;
      };
      for (at, key) in LOG_TEXTS.into_iter().enumerate() {
        if let Ok(text) = log.get_str(key)
          && !text.is_empty()
        {
          texts.push(InPlace {
            place: Place::Log(index, at),
            path: format!("{LOGS}.{index}.{key}"),
            text,
          });
        }
      }
    }
  }
  texts
}

// =================
// = SIZE
// =================

/// MongoDB (and the compatible backends) refuse documents over
/// 16 MiB. This leaves room for the rest of the write command.
pub const MAX_UPDATE_BYTES: usize = 15 * 1024 * 1024;

/// How many bytes to keep ([shorten_middle]) of the largest output of
/// an Update, `len` bytes long, when the Update is `excess` bytes
/// over [MAX_UPDATE_BYTES]: a bit more than the excess is cut, for
/// the note left in its place. `None` when nothing worth cutting is
/// left.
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

/// How many Updates the database refused to write a report names
/// ([UpdatesRewrap::refused_updates]).
const REFUSED_IDS: usize = 16;

/// What a pass did to the Updates; never any text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatesRewrap {
  /// Updates picked (their sealed texts under one of the keys, or a
  /// text in its own place).
  pub documents: u64,
  /// Updates whose sealed texts were brought under the current key,
  /// by the id of the key they were under: their key layer rewrapped,
  /// or sealed anew with texts taken from their places.
  pub rewrapped: BTreeMap<KeyId, u64>,
  /// Updates whose sealed texts failed to open under the key their id
  /// names (tampered, or bound to another Update). Left as they are.
  pub failed: BTreeMap<KeyId, u64>,
  /// Updates whose sealed texts are in a form which doesn't parse (eg.
  /// a later version's). Left as they are.
  pub malformed: u64,
  /// Texts taken from their own places and sealed with the others of
  /// their Update ([seal_updates]).
  pub sealed: u64,
  /// Updates the database refused to write (its answer about the
  /// document, eg. a limit of a compatible backend, see
  /// [WriteOutcome::Refused]): left as they are, and the pass went on
  /// with the next Update.
  pub refused: u64,
  /// Of those, the Updates left with their sealed texts under a
  /// previous key, which still need that key.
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
/// answer's message, which can quote the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedUpdate {
  pub id: ObjectId,
  pub code: i32,
  pub code_name: String,
  /// Whether it was left with its sealed texts under a previous key.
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

/// The statement of a pass's write to an Update: the compare-and-swap
/// filter pinning what it changes as it was read (a text in its place
/// by [pin], the sealed texts by their key layer), the new values,
/// and what it counts once applied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextsWrite {
  pub filter: Document,
  pub set: Document,
  pub counts: UpdatesRewrap,
}

/// What a pass does to one Update ([document_write]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DocumentWrite {
  /// The statement which writes it; none when there is nothing to
  /// write.
  pub statement: Option<TextsWrite>,
  /// What the pass counts of the Update besides: sealed texts which
  /// fail to open or are malformed.
  pub left: UpdatesRewrap,
}

impl DocumentWrite {
  /// Whether there is nothing to write.
  pub fn is_empty(&self) -> bool {
    self.statement.is_none()
  }
}

/// What a pass does to one (raw) Update, in one statement:
///
/// - When the pass picks the texts in their own places, each one the
///   Update holds there is taken from its place and sealed with the
///   texts the Update holds sealed already, all together under the
///   current key: the place is left empty.
/// - With no such text, sealed texts under a picked key are rewrapped:
///   their key layer is written under the current key, the data stays.
///
/// Sealed texts which fail to open or are malformed are counted and
/// left, and the texts in their places with them (they can't be
/// sealed with texts which don't open). The statement pins what it
/// replaces as stored; none when there is nothing to change.
pub fn document_write(
  doc: &Document,
  picked: Picked<'_>,
  keys: &EncryptionKeys,
) -> anyhow::Result<DocumentWrite> {
  let mut write = DocumentWrite::default();
  let Ok(id) = doc.get_object_id("_id") else {
    return Ok(write);
  };
  let hex = id.to_hex();
  let current = keys.current_id();
  let taken = if picked.in_place {
    in_place(doc)
  } else {
    Vec::new()
  };

  let sealed = stored_sealed(doc.get(SEALED));
  let mut statement = TextsWrite::default();

  if taken.is_empty() {
    // Nothing to take in: the sealed texts stay, under the current
    // key.
    match sealed {
      Stored::Sealed(sealed)
        if sealed.kid != current
          && picked.kids.contains(&sealed.kid) =>
      {
        let Ok(key) = keys.rewrap_bytes(
          sealed.kid,
          sealed.key,
          sealed.data,
          &UPDATE_SEALED.aad(&hex),
        ) else {
          *write.left.failed.entry(sealed.kid).or_default() += 1;
          return Ok(write);
        };
        statement
          .filter
          .insert(SEALED_KEY, sealed_binary(sealed.key.to_vec()));
        statement.set.insert(SEALED_KID, current.to_string());
        statement.set.insert(SEALED_KEY, sealed_binary(key));
        statement.counts.rewrapped.insert(sealed.kid, 1);
        write.statement = Some(statement);
      }
      Stored::Malformed
        if sealed_kid(doc)
          .is_some_and(|kid| picked.kids.contains(&kid)) =>
      {
        write.left.malformed += 1;
      }
      _ => {}
    }
    return Ok(write);
  }

  // The texts the Update holds sealed, to seal again with the ones
  // taken in.
  let mut texts = match sealed {
    Stored::Absent => {
      // Null matches a missing field too.
      statement.filter.insert(SEALED, Bson::Null);
      UpdateTexts::default()
    }
    Stored::Sealed(sealed) => {
      let Ok(texts) = open_texts(keys, &sealed, &hex) else {
        *write.left.failed.entry(sealed.kid).or_default() += 1;
        return Ok(write);
      };
      statement
        .filter
        .insert(SEALED_KEY, sealed_binary(sealed.key.to_vec()));
      if sealed.kid != current {
        statement.counts.rewrapped.insert(sealed.kid, 1);
      }
      texts
    }
    Stored::Malformed => {
      write.left.malformed += 1;
      return Ok(write);
    }
  };
  for InPlace { place, path, text } in taken {
    statement.counts.sealed += 1;
    *texts.at(place) = text.to_string();
    statement.filter.insert(path.clone(), pin(text));
    statement.set.insert(path, "");
  }
  let sealed = seal_texts(keys, &texts, &hex)?;
  statement.set.insert(SEALED, sealed_document(sealed));
  write.statement = Some(statement);
  Ok(write)
}

/// What became of the statement of a pass ([UpdateStore::write]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
  /// Applied: the Update held what the statement pins.
  Applied,
  /// Matched nothing: another writer changed a pinned value, or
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

  /// Sets `set` on the Update if it meets `filter` (what the
  /// statement pins, see [TextsWrite]). An error is one which isn't
  /// about this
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

/// Brings the sealed texts of every Update which are under one of
/// `kids` (the ones `keys` holds, but the current) under the current
/// key, `batch` Updates at a time ([document_write]): their key layer
/// is rewrapped. Calls `progress` with the counts so far after each
/// batch. An Update the database refuses to write is counted
/// ([UpdatesRewrap::refused]) and left. Stops at the first other
/// error of the store: run again, it goes on where it stopped (what
/// it wrote is no longer picked).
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
    in_place: false,
  };
  pass(store, keys, picked, batch, progress).await
}

/// [rewrap_updates], and in the same pass every text an Update holds
/// in its own place is sealed with the others of its Update: the
/// texts of Updates written before 2.4, and a log pushed without
/// sealing. Updates written meanwhile are sealed by their writers, so
/// the pass ends.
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
    in_place: true,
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

/// How many bytes of texts [document_write] seals or opens for the
/// (raw) Update, for [work_on_texts]: the texts it takes from their
/// places, or the sealed texts it rewraps (their data layer is
/// decrypted, to authenticate it). `None` when it also opens sealed
/// texts to seal them again with taken ones: how long those are
/// unpacked only shows once they are decrypted.
fn write_work(doc: &Document, picked: Picked<'_>) -> Option<usize> {
  let taken = if picked.in_place {
    in_place(doc).iter().map(|taken| taken.text.len()).sum()
  } else {
    0
  };
  match stored_sealed(doc.get(SEALED)) {
    Stored::Sealed(_) if taken > 0 => None,
    Stored::Sealed(sealed) => Some(sealed.data.len()),
    Stored::Absent | Stored::Malformed => Some(taken),
  }
}

/// [document_write] for the Update, on the blocking pool when it seals
/// or opens much text ([write_work]): the pass runs while Core serves
/// requests, on the threads which serve them, and an Update of before
/// 2.4 can hold megabytes of output to compress.
async fn planned_write(
  doc: Document,
  picked: Picked<'_>,
  keys: &EncryptionKeys,
) -> anyhow::Result<DocumentWrite> {
  let bytes = write_work(&doc, picked);
  let keys = keys.clone();
  let kids = picked.kids.to_vec();
  let in_place = picked.in_place;
  work_on_texts(bytes, move || {
    let picked = Picked {
      kids: &kids,
      in_place,
    };
    document_write(&doc, picked, &keys)
  })
  .await?
}

/// Writes one Update ([document_write]). A statement which another
/// writer beat reads the Update again and computes what is left to
/// do. One the database refuses ends the Update, counted and named in
/// the log by its id and the error's code only.
async fn write_one<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  picked: Picked<'_>,
  id: ObjectId,
  mut doc: Document,
  report: &mut UpdatesRewrap,
) -> anyhow::Result<()> {
  for attempt in 0..=RETRIES {
    let DocumentWrite { statement, left } =
      planned_write(doc, picked, keys).await?;
    let Some(TextsWrite {
      filter,
      set,
      counts,
    }) = statement
    else {
      report.add(&left);
      return Ok(());
    };
    match store.write(id, filter, set).await? {
      WriteOutcome::Applied => {
        report.add(&counts);
        report.add(&left);
        return Ok(());
      }
      WriteOutcome::Refused { code, code_name } => {
        if report.refused_updates.len() < REFUSED_IDS {
          warn!(
            "Update {id} | the database refused to write its texts ({code_name} {code}): left as they are"
          );
        }
        report.refuse(RefusedUpdate {
          id,
          code,
          code_name,
          holds_previous: counts.rewrapped_total() > 0,
        });
        return Ok(());
      }
      // Rewritten meanwhile (eg. a running execution's Update).
      WriteOutcome::Lost => {}
    }
    if attempt == RETRIES {
      break;
    }
    let Some(current) = store.read(id).await? else {
      return Ok(());
    };
    doc = current;
  }
  report.conflicts += 1;
  Ok(())
}

/// Whether an Update holds texts sealed under a key which is none of
/// `kids` ([sealed_outside_filter]): one existence query.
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
mod tests;
