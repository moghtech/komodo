//! Moves the sealed texts of the Updates
//! ([UPDATE_FIELDS](super::fields::UPDATE_FIELDS))
//! to the current key. Core seals them where it writes them and never
//! sweeps them (the collection grows without bound), but a key
//! rotation must not leave an Update unreadable: [rewrap_updates]
//! rewraps every text sealed under one of the given previous keys.
//!
//! The Updates are found by what the sealed form carries: the key
//! id after the prefix (`enc:v1:<key id>:`), matched by a regex on
//! each text (a scan on the server side, no index, never a load of
//! the collection), in batches in `_id` order. A rewrapped text no
//! longer matches, so a pass which was interrupted goes on where it
//! stopped when it runs again. A text which doesn't open (tampered,
//! bound to another Update, or malformed) is counted and left as it
//! is. Plaintext texts (Updates written before 2.4) are not touched.

use std::{collections::BTreeMap, future::Future};

use anyhow::Context as _;
use futures_util::TryStreamExt as _;
use mungos::mongodb::{Collection, options::FindOptions};

use crate::bson::{Bson, Document, doc, oid::ObjectId};

use super::{
  fields::{
    FieldId, UPDATE_CURRENT_TOML, UPDATE_LOG_COMMAND,
    UPDATE_LOG_STDERR, UPDATE_LOG_STDOUT, UPDATE_PREV_TOML,
  },
  format::{
    Classified, EncryptionKeys, KeyId, SEALED_PREFIX, classify,
  },
};

/// The text fields of a log, by their key in the log document.
const LOG_FIELDS: [(FieldId, &str); 3] = [
  (UPDATE_LOG_COMMAND, "command"),
  (UPDATE_LOG_STDOUT, "stdout"),
  (UPDATE_LOG_STDERR, "stderr"),
];

/// The regex of a text sealed under one of `kids`.
fn sealed_under_pattern(kids: &[KeyId]) -> String {
  let kids = kids
    .iter()
    .map(KeyId::to_string)
    .collect::<Vec<_>>()
    .join("|");
  format!("^{SEALED_PREFIX}(?:{kids}):")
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

/// Matches an Update with a text sealed under one of `kids` (what a
/// pass picks, see [picks]).
pub fn sealed_under_filter(kids: &[KeyId]) -> Document {
  any_text_matches(&sealed_under_pattern(kids))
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
/// the prefix the filters match ([sealed_under_filter]): also a
/// malformed value which carries it.
fn picked_kid(text: &str, kids: &[KeyId]) -> Option<KeyId> {
  let rest = text.strip_prefix(SEALED_PREFIX)?;
  let (kid, _) = rest.split_once(':')?;
  let kid = kid.parse().ok()?;
  kids.contains(&kid).then_some(kid)
}

/// Whether a pass from `kids` picks the (raw) Update: it has a text
/// sealed under one of them. The same as [sealed_under_filter].
pub fn picks(doc: &Document, kids: &[KeyId]) -> bool {
  texts(doc)
    .iter()
    .any(|(_, _, text)| picked_kid(text, kids).is_some())
}

/// What a pass did to the Updates. Counts are of texts, by the key
/// id they were sealed under; never any text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdatesRewrap {
  /// Updates picked (with a text under one of the keys).
  pub documents: u64,
  /// Texts rewrapped under the current key.
  pub rewrapped: BTreeMap<KeyId, u64>,
  /// Texts which failed to open under the key their id names
  /// (tampered, or bound to another Update). Left as they are.
  pub failed: BTreeMap<KeyId, u64>,
  /// Texts which carry a key's prefix but don't parse. Left as
  /// they are.
  pub malformed: u64,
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
  }
}

/// The write rewrapping one Update: the compare-and-swap filter on
/// the stored values of the texts it changes, and their new values.
#[derive(Debug, Clone, PartialEq)]
pub struct TextsWrite {
  pub filter: Document,
  pub set: Document,
}

/// What a pass does to one (raw) Update: each text sealed under one
/// of `kids` rewrapped under the current key, bound to the same
/// field and Update; a text which fails to open or is malformed
/// counted and left. The counts are of this Update; `None` when
/// there is nothing to write.
pub fn rewrap_document(
  doc: &Document,
  kids: &[KeyId],
  keys: &EncryptionKeys,
) -> (Option<TextsWrite>, UpdatesRewrap) {
  let mut counts = UpdatesRewrap::default();
  let Ok(id) = doc.get_object_id("_id") else {
    return (None, counts);
  };
  let id = id.to_hex();
  let mut filter = Document::new();
  let mut set = Document::new();
  for (field, path, text) in texts(doc) {
    let Some(kid) = picked_kid(text, kids) else {
      continue;
    };
    if classify(text) == Classified::Malformed {
      counts.malformed += 1;
      continue;
    }
    match keys.rewrap(text, &field.aad(&id)) {
      Ok(rewrapped) => {
        *counts.rewrapped.entry(kid).or_default() += 1;
        filter.insert(path.clone(), text);
        set.insert(path, rewrapped);
      }
      Err(_) => *counts.failed.entry(kid).or_default() += 1,
    }
  }
  let write = (!set.is_empty()).then_some(TextsWrite { filter, set });
  (write, counts)
}

/// Where a pass reads and writes the Updates: the collection, or a
/// fake in the tests.
pub trait UpdateStore: Sync {
  /// Up to `limit` Updates picked by `kids` ([sealed_under_filter]),
  /// in `_id` order, after `after`.
  fn picked_batch(
    &self,
    kids: &[KeyId],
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

/// The texts read of an Update by a pass.
fn projection() -> Document {
  doc! { "_id": 1, "prev_toml": 1, "current_toml": 1, "logs": 1 }
}

impl UpdateStore for Collection<Document> {
  async fn picked_batch(
    &self,
    kids: &[KeyId],
    after: Option<ObjectId>,
    limit: usize,
  ) -> anyhow::Result<Vec<Document>> {
    let mut filter = sealed_under_filter(kids);
    if let Some(after) = after {
      filter.insert("_id", doc! { "$gt": after });
    }
    self
      .find(filter)
      .with_options(
        FindOptions::builder()
          .sort(doc! { "_id": 1 })
          .limit(limit as i64)
          .projection(projection())
          .build(),
      )
      .await
      .context("Failed to query the Updates to re-encrypt")?
      .try_collect()
      .await
      .context("Failed to read the Updates to re-encrypt")
  }

  async fn read(
    &self,
    id: ObjectId,
  ) -> anyhow::Result<Option<Document>> {
    self
      .find_one(doc! { "_id": id })
      .projection(projection())
      .await
      .context("Failed to read an Update to re-encrypt")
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
      .context("Failed to write a re-encrypted Update")?;
    Ok(result.matched_count > 0)
  }
}

/// How often one Update is read again and rewritten when another
/// writer changed it in between.
const RETRIES: usize = 3;

/// Rewraps every Update text sealed under one of `kids` (the ones
/// `keys` holds, but the current) under the current key, `batch`
/// Updates at a time ([rewrap_document]), calling `progress` with the
/// counts so far after each batch. Stops at the first error of the
/// store: run again, it goes on where it stopped (what it rewrapped
/// is no longer picked).
pub async fn rewrap_updates<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  kids: &[KeyId],
  batch: usize,
  mut progress: impl FnMut(&UpdatesRewrap),
) -> anyhow::Result<UpdatesRewrap> {
  let kids = kids
    .iter()
    .copied()
    .filter(|kid| *kid != keys.current_id() && keys.knows(*kid))
    .collect::<Vec<_>>();
  let mut report = UpdatesRewrap::default();
  if kids.is_empty() {
    return Ok(report);
  }
  let batch = batch.max(1);
  let mut after = None;
  loop {
    let docs = store.picked_batch(&kids, after, batch).await?;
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
      rewrap_one(store, keys, &kids, id, doc, &mut report).await?;
    }
    progress(&report);
    if read < batch {
      return Ok(report);
    }
  }
}

async fn rewrap_one<S: UpdateStore>(
  store: &S,
  keys: &EncryptionKeys,
  kids: &[KeyId],
  id: ObjectId,
  mut doc: Document,
  report: &mut UpdatesRewrap,
) -> anyhow::Result<()> {
  for attempt in 0..=RETRIES {
    let (write, counts) = rewrap_document(&doc, kids, keys);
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
      kids: &[KeyId],
      after: Option<ObjectId>,
      limit: usize,
    ) -> anyhow::Result<Vec<Document>> {
      let mut docs = self
        .docs
        .lock()
        .unwrap()
        .iter()
        .filter(|doc| picks(doc, kids))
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
    // Written before 2.4: plaintext, never touched.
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
        .find(sealed_under_filter(kids))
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
}
