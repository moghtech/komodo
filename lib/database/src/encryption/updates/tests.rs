use std::sync::Mutex;

use mogh_encryption::Key;
use mungos::mongodb::error::{
  CommandError, WriteConcernError, WriteError,
};

use crate::bson;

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

/// What a rotation's pass picks: the values under `kids`.
fn under(kids: &[KeyId]) -> Picked<'_> {
  Picked {
    kids,
    in_place: None,
  }
}

/// What the startup pass of a Core whose current key is `current`
/// picks: the texts in their own places, and the values under `kids`.
fn startup(current: u8, kids: &[KeyId]) -> Picked<'_> {
  Picked {
    kids,
    in_place: Some(kid(current)),
  }
}

/// Every count of a write: of its statement, and the rest.
fn counts(write: &DocumentWrite) -> UpdatesRewrap {
  let mut counts = write.left.clone();
  if let Some(statement) = &write.statement {
    counts.add(&statement.counts);
  }
  counts
}

fn statement(write: &DocumentWrite) -> &TextsWrite {
  write.statement.as_ref().expect("a statement")
}

/// The paths a write sets.
fn set_paths(write: &DocumentWrite) -> Vec<&str> {
  statement(write).set.keys().map(String::as_str).collect()
}

fn size(doc: &Document) -> usize {
  bson::to_vec(doc).unwrap().len()
}

/// Build output of about `bytes`: every line its own, as a build
/// numbers its steps.
fn output(bytes: usize) -> String {
  let mut output = String::with_capacity(bytes + 64);
  let mut line = 0;
  while output.len() < bytes {
    line += 1;
    output.push_str(&format!(
      "#{line} [builder {line}/9] RUN cargo build --release\n"
    ));
  }
  output
}

const MIB: usize = 1024 * 1024;

/// An Update as stored before 2.4: every text in plaintext, in its
/// own place.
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

/// The texts of [plain_update], as they read.
const PLAIN_TEXTS: [&str; 5] = [
  "environment = \"\"",
  "environment = \"DB=hunter2\"",
  "docker run --env DB=hunter2",
  "container-id",
  "",
];

/// The value at `path` (`logs.<index>.<key>`, a top level key, or a
/// key of a document), which is added to a document without it.
fn set_at(doc: &mut Document, path: &str, value: impl Into<Bson>) {
  let (parents, last) = match path.rsplit_once('.') {
    Some((parents, last)) => (Some(parents), last),
    None => (None, path),
  };
  let Some(parents) = parents else {
    doc.insert(last, value);
    return;
  };
  let mut parts = parents.split('.');
  let mut parent = doc.get_mut(parts.next().unwrap()).unwrap();
  for part in parts {
    parent = match parent {
      Bson::Array(items) => {
        items.get_mut(part.parse::<usize>().unwrap()).unwrap()
      }
      Bson::Document(doc) => doc.get_mut(part).unwrap(),
      other => panic!("{path}: {other:?}"),
    };
  }
  match parent {
    Bson::Document(doc) => {
      doc.insert(last, value);
    }
    Bson::Array(items) => {
      items[last.parse::<usize>().unwrap()] = value.into();
    }
    other => panic!("{path}: {other:?}"),
  }
}

/// The set of a statement applied to an Update.
fn apply(doc: &mut Document, set: &Document) {
  for (path, value) in set {
    set_at(doc, path, value.clone());
  }
}

/// The Update with the write's statement applied, as the database
/// applies it: its pins must hold.
fn written(doc: &Document, write: &DocumentWrite) -> Document {
  let mut doc = doc.clone();
  if let Some(statement) = &write.statement {
    assert!(
      filter_matches(&statement.filter, &doc),
      "{:?}",
      statement.filter.keys().collect::<Vec<_>>()
    );
    apply(&mut doc, &statement.set);
  }
  doc
}

/// The Update as Core writes it: its texts taken from their places
/// and sealed together under `keys`' current key.
fn sealed_update(doc: &Document, keys: &EncryptionKeys) -> Document {
  let id = doc.get_object_id("_id").unwrap().to_hex();
  let mut all = UpdateTexts::default();
  let mut stored = doc.clone();
  for InPlace {
    place, path, text, ..
  } in texts(doc)
  {
    *all.at(place) = text.to_string();
    set_at(&mut stored, &path, "");
  }
  stored.remove("prev_toml");
  stored.remove("current_toml");
  let sealed = seal_texts(keys, &all, &id).unwrap();
  stored.insert(SEALED, sealed_document(sealed));
  stored
}

/// An Update as a development build of 2.4 stored it: each text
/// sealed on its own under `keys`' current key, and a log pushed in
/// plaintext (the startup cleanup).
fn one_by_one(id: ObjectId, keys: &EncryptionKeys) -> Document {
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
      { "stage": "Komodo shutdown", "command": "", "stdout": "", "stderr": "shutdown" },
    ],
  }
}

/// The texts of [one_by_one], as they read.
const ONE_BY_ONE_TEXTS: [&str; 8] = [
  "environment = \"\"",
  "environment = \"DB=hunter2\"",
  "docker run --env DB=hunter2",
  "container-id",
  "",
  "",
  "",
  "shutdown",
];

/// The texts of the Update as Core reads them, in order (the tomls,
/// then each log's three): the ones sealed together, and any stored
/// in its own place from there (opened when it is sealed on its own).
fn read(doc: &Document, keys: &EncryptionKeys) -> Vec<String> {
  let id = doc.get_object_id("_id").unwrap().to_hex();
  let mut all = match stored_sealed(doc.get(SEALED)) {
    Stored::Sealed(sealed) => open_texts(keys, &sealed, &id).unwrap(),
    Stored::Absent => UpdateTexts::default(),
    Stored::Malformed => panic!("malformed sealed texts"),
  };
  for InPlace {
    place, field, text, ..
  } in texts(doc)
  {
    if !text.is_empty() {
      *all.at(place) =
        keys.open(text, &field.aad(&id)).unwrap().to_string();
    }
  }
  let logs = doc.get_array("logs").map(Vec::len).unwrap_or_default();
  let mut flat =
    vec![all.prev_toml.clone(), all.current_toml.clone()];
  for log in 0..logs {
    for text in 0..3 {
      flat.push(
        all
          .logs
          .get(log)
          .map(|log| log[text].clone())
          .unwrap_or_default(),
      );
    }
  }
  flat
}

/// Whether every text of the Update is stored sealed together under
/// the key with the id: none is left in its own place.
fn sealed_under_key(doc: &Document, kid: KeyId) -> bool {
  texts(doc).iter().all(|in_place| in_place.text.is_empty())
    && matches!(
      stored_sealed(doc.get(SEALED)),
      Stored::Sealed(sealed) if sealed.kid == kid
    )
}

fn sealed_key(doc: &Document) -> Vec<u8> {
  match stored_sealed(doc.get(SEALED)) {
    Stored::Sealed(sealed) => sealed.key.to_vec(),
    other => panic!("{other:?}"),
  }
}

fn sealed_data(doc: &Document) -> Vec<u8> {
  match stored_sealed(doc.get(SEALED)) {
    Stored::Sealed(sealed) => sealed.data.to_vec(),
    other => panic!("{other:?}"),
  }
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

/// The regex of the texts the startup pass takes from their places
/// matches what [is_plain] tells, and the texts sealed on their own
/// under the current key or a picked one.
#[test]
fn the_pattern_of_the_texts_in_place_matches_them() {
  // No char of the prefix needs escaping in the pattern.
  assert!(
    SEALED_PREFIX
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || c == ':')
  );
  let (a, b, c) = (kid(1), kid(2), kid(3));
  let current = startup(1, &[]).text_pattern().unwrap();
  assert_eq!(
    current,
    format!(
      "^(?:enc:v1:(?:{a}):|[^e]|e(?:[^n]|$)|en(?:[^c]|$)|enc(?:[^:]|$)|enc:(?:[^v]|$)|enc:v(?:[^1]|$)|enc:v1(?:[^:]|$))"
    )
  );
  let with_previous = startup(1, &[b]).text_pattern().unwrap();
  // A rotation's pass: only the texts under its keys; none without.
  assert_eq!(
    under(&[b]).text_pattern().unwrap(),
    format!("^enc:v1:(?:{b}):")
  );
  assert_eq!(under(&[]).text_pattern(), None);
  let regex = |pattern: &str| regex::Regex::new(pattern).unwrap();
  let (current, with_previous) =
    (regex(&current), regex(&with_previous));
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
    format!("enc:v1:{c}:x:y:z:w"),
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
    assert_eq!(
      current.is_match(&text),
      is_plain(&text) || picked_kid(&text, &[a]).is_some(),
      "{text:?}"
    );
    assert_eq!(
      with_previous.is_match(&text),
      is_plain(&text) || picked_kid(&text, &[a, b]).is_some(),
      "{text:?}"
    );
  }
  assert!(is_plain("enc:v1"));
  assert!(!is_plain("enc:v1:"));
  assert!(!is_plain(""));
}

/// What each pass picks of the forms an Update is stored in, and the
/// filter it asks the database with.
#[test]
fn passes_pick_by_what_an_update_holds() {
  let (a, b) = (keys(1, &[]), keys(2, &[1]));
  let id = ObjectId::new();
  let plain = plain_update(id);
  let under_a = sealed_update(&plain, &a);
  let under_b = sealed_update(&plain, &b);
  let texts_a = one_by_one(id, &a);
  let mut texts_b = one_by_one(id, &b);
  texts_b.get_array_mut("logs").unwrap().truncate(1);
  let none = doc! {
    "_id": id,
    "logs": [{ "stage": "Pull", "command": "", "stdout": "", "stderr": "" }],
  };
  let previous = [kid(1)];
  let rotation = under(&previous);
  let start = startup(2, &previous);
  // (the Update, picked by the rotation's pass, by the startup's)
  for (doc, by_rotation, by_start) in [
    (&plain, false, true),
    (&under_a, true, true),
    (&under_b, false, false),
    (&texts_a, true, true),
    (&texts_b, false, true),
    (&none, false, false),
  ] {
    assert_eq!(rotation.picks(doc), by_rotation, "{doc}");
    assert_eq!(start.picks(doc), by_start, "{doc}");
  }
  // A startup pass without previous keys: the texts in place which
  // the current key reads. Not the ones under another key, but the
  // plaintext log next to them.
  assert!(!startup(2, &[]).picks(&under_a));
  assert!(startup(2, &[]).picks(&plain));
  assert!(startup(2, &[]).picks(&texts_a));
  let mut only_texts_a = texts_a.clone();
  only_texts_a.get_array_mut("logs").unwrap().truncate(1);
  assert!(!startup(2, &[]).picks(&only_texts_a));

  // The filters: the key id of the sealed texts, and each text.
  let filter = rotation.filter();
  let conditions = filter.get_array("$or").unwrap();
  assert_eq!(conditions.len(), 6);
  assert_eq!(
    conditions[0],
    Bson::Document(
      doc! { "sealed.kid": { "$in": [kid(1).to_string()] } }
    )
  );
  assert_eq!(
    conditions[3],
    Bson::Document(doc! {
      "logs.command": { "$regex": format!("^enc:v1:(?:{}):", kid(1)) },
    })
  );
  let filter = startup(2, &[]).filter();
  assert_eq!(filter.get_array("$or").unwrap().len(), 5);
  // Nothing picked: a filter which matches nothing.
  assert!(under(&[]).is_nothing());
  assert_eq!(under(&[]).filter(), doc! { "_id": { "$in": [] } });
  assert!(!under(&[]).picks(&under_a));

  // The Updates which need a key other than the given ones.
  let outside = sealed_outside_filter(&[kid(2)]);
  let conditions = outside.get_array("$or").unwrap();
  assert_eq!(conditions.len(), 6);
  assert_eq!(
    conditions[5],
    Bson::Document(doc! {
      "sealed.kid": {
        "$regex": "^[0-9a-f]{16}$",
        "$nin": [kid(2).to_string()],
      },
    })
  );
}

/// A rotation's pass on an Update of 2.4: the key layer of its sealed
/// texts is written under the current key, the data stays.
#[test]
fn a_rotation_rewraps_the_sealed_texts() {
  let old = keys(1, &[]);
  let keys = keys(2, &[1]);
  let id = ObjectId::new();
  let doc = sealed_update(&plain_update(id), &old);
  assert!(sealed_under_key(&doc, kid(1)));

  let write = document_write(&doc, under(&[kid(1)]), &keys).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      rewrapped: BTreeMap::from([(kid(1), 1)]),
      ..Default::default()
    }
  );
  // Pinned by the key layer read; the key id and layer are written.
  let statement = statement(&write);
  assert_eq!(
    statement.filter,
    doc! { "sealed.key": sealed_binary(sealed_key(&doc)) }
  );
  assert_eq!(set_paths(&write), ["sealed.kid", "sealed.key"]);
  assert!(size(&statement.filter) + size(&statement.set) < 300);
  let stored = written(&doc, &write);
  assert!(sealed_under_key(&stored, kid(2)));
  assert_eq!(sealed_data(&stored), sealed_data(&doc));
  assert_ne!(sealed_key(&stored), sealed_key(&doc));
  // Reads under the new key alone, and is done.
  assert_eq!(read(&stored, &self::keys(2, &[])), PLAIN_TEXTS);
  assert!(!under(&[kid(1)]).picks(&stored));
  assert!(
    document_write(&stored, under(&[kid(1)]), &keys)
      .unwrap()
      .is_empty()
  );

  // Under another key than the picked ones: untouched.
  let write = document_write(&doc, under(&[kid(3)]), &keys).unwrap();
  assert!(write.is_empty());
  assert_eq!(counts(&write), UpdatesRewrap::default());

  // Sealed texts bound to another Update fail to open, ones in
  // another form are malformed: counted, and left.
  let mut moved = doc.clone();
  moved.insert("_id", ObjectId::new());
  let write =
    document_write(&moved, under(&[kid(1)]), &keys).unwrap();
  assert!(write.is_empty());
  assert_eq!(write.left.failed, BTreeMap::from([(kid(1), 1)]));
  let mut later = doc.clone();
  set_at(&mut later, "sealed.v", 2);
  let write =
    document_write(&later, under(&[kid(1)]), &keys).unwrap();
  assert!(write.is_empty());
  assert_eq!(write.left.malformed, 1);
}

/// The startup pass on an Update written before 2.4: its texts are
/// taken from their places and sealed together, bound to the Update.
#[test]
fn a_pass_seals_the_plaintext_texts() {
  let keys = keys(2, &[1]);
  let id = ObjectId::new();
  let doc = plain_update(id);
  assert!(startup(2, &[]).picks(&doc));
  assert!(!under(&[kid(1)]).picks(&doc));

  let write = document_write(&doc, startup(2, &[]), &keys).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      sealed: 4,
      ..Default::default()
    }
  );
  assert_eq!(
    set_paths(&write),
    [
      "prev_toml",
      "current_toml",
      "logs.0.command",
      "logs.0.stdout",
      "sealed"
    ]
  );
  // The filter pins the stored plaintext, and that nothing is sealed
  // yet.
  let statement = statement(&write);
  assert_eq!(
    statement.filter,
    doc! {
      "sealed": Bson::Null,
      "prev_toml": "environment = \"\"",
      "current_toml": "environment = \"DB=hunter2\"",
      "logs.0.command": "docker run --env DB=hunter2",
      "logs.0.stdout": "container-id",
    }
  );
  let stored = written(&doc, &write);
  assert!(sealed_under_key(&stored, kid(2)));
  // None of the texts is left in the document.
  let raw = bson::to_vec(&stored).unwrap();
  for text in ["hunter2", "environment", "docker run", "container-id"]
  {
    assert!(
      !raw.windows(text.len()).any(|w| w == text.as_bytes()),
      "{text}"
    );
  }
  // The rest is as it was.
  assert_eq!(
    stored.get_str("operation").unwrap(),
    "UpdateDeployment"
  );
  let log =
    stored.get_array("logs").unwrap()[0].as_document().unwrap();
  assert_eq!(log.get_str("stage").unwrap(), "Docker Run");
  assert!(log.get_bool("success").unwrap());
  assert_eq!(read(&stored, &keys), PLAIN_TEXTS);
  // Done: no pass picks it again.
  assert!(!startup(2, &[kid(1)]).picks(&stored));
  // The texts sealed for one Update don't open on another.
  let mut other = stored.clone();
  other.insert("_id", ObjectId::new());
  let Stored::Sealed(sealed) = stored_sealed(other.get(SEALED))
  else {
    panic!("not sealed");
  };
  let other = other.get_object_id("_id").unwrap().to_hex();
  assert!(open_texts(&keys, &sealed, &other).is_err());

  // A rotation's pass leaves plaintext alone.
  let write = document_write(&doc, under(&[kid(1)]), &keys).unwrap();
  assert!(write.is_empty());
  assert_eq!(counts(&write), UpdatesRewrap::default());

  // Texts which carry the prefix without being values of the keys
  // (output can be any text) are no plaintext to the pass, and stay:
  // the others are sealed around them.
  let mut chance = plain_update(id);
  chance.insert("prev_toml", "enc:v1:not a sealed value");
  chance.insert(
    "current_toml",
    format!("enc:v1:{}:AAAA:AAAA:AAAA:AAAA", kid(9)),
  );
  let write =
    document_write(&chance, startup(2, &[]), &keys).unwrap();
  assert_eq!(counts(&write).sealed, 2);
  assert_eq!(
    set_paths(&write),
    ["logs.0.command", "logs.0.stdout", "sealed"]
  );
  let stored = written(&chance, &write);
  assert_eq!(
    stored.get_str("prev_toml").unwrap(),
    "enc:v1:not a sealed value"
  );
  assert!(!startup(2, &[]).picks(&stored));
}

/// The texts a development build of 2.4 sealed one by one are sealed
/// together: by the startup pass (also the ones under the current
/// key), and by a rotation's pass the ones under the keys it rotates
/// from.
#[test]
fn texts_sealed_one_by_one_are_sealed_together() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let id = ObjectId::new();
  let doc = one_by_one(id, &a);
  let before = size(&doc);

  // The startup pass under the same key: nothing rotates.
  let write = document_write(&doc, startup(1, &[]), &a).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      packed: 4,
      sealed: 1,
      ..Default::default()
    }
  );
  // Each text is pinned as stored (the sealed ones whole: short).
  assert_eq!(
    statement(&write).filter.get_str("logs.0.stdout").unwrap(),
    doc.get_array("logs").unwrap()[0]
      .as_document()
      .unwrap()
      .get_str("stdout")
      .unwrap()
  );
  let stored = written(&doc, &write);
  assert!(sealed_under_key(&stored, kid(1)));
  assert_eq!(read(&stored, &a), ONE_BY_ONE_TEXTS);
  // Five envelopes and their base64 gone: a fraction of the size.
  assert!(size(&stored) * 2 < before, "{} {before}", size(&stored));
  assert!(!startup(1, &[]).picks(&stored));

  // A rotation's pass: the texts under the previous key are sealed
  // together under the current one, the plaintext log stays in its
  // place.
  let write = document_write(&doc, under(&[kid(1)]), &b).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      rewrapped: BTreeMap::from([(kid(1), 4)]),
      ..Default::default()
    }
  );
  assert!(!set_paths(&write).contains(&"logs.1.stderr"));
  let rotated = written(&doc, &write);
  assert!(!under(&[kid(1)]).picks(&rotated));
  let only_b = keys(2, &[]);
  assert_eq!(read(&rotated, &only_b), ONE_BY_ONE_TEXTS);
  assert_eq!(
    rotated.get_array("logs").unwrap()[1]
      .as_document()
      .unwrap()
      .get_str("stderr")
      .unwrap(),
    "shutdown"
  );
  // The next start takes the log in: sealed again with the others,
  // pinned by the key layer of the sealed texts.
  let write = document_write(&rotated, startup(2, &[]), &b).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      sealed: 1,
      ..Default::default()
    }
  );
  assert_eq!(
    statement(&write).filter,
    doc! {
      "sealed.key": sealed_binary(sealed_key(&rotated)),
      "logs.1.stderr": "shutdown",
    }
  );
  let stored = written(&rotated, &write);
  assert!(sealed_under_key(&stored, kid(2)));
  assert_eq!(read(&stored, &only_b), ONE_BY_ONE_TEXTS);

  // In one pass after a restart with the previous key: everything.
  let write =
    document_write(&doc, startup(2, &[kid(1)]), &b).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      rewrapped: BTreeMap::from([(kid(1), 4)]),
      sealed: 1,
      ..Default::default()
    }
  );
  assert!(sealed_under_key(&written(&doc, &write), kid(2)));

  // A text bound to another Update fails, a malformed one is counted,
  // both are left in their places; the others are sealed together.
  let mut broken = doc.clone();
  let other = a
    .seal("x", &UPDATE_PREV_TOML.aad(&ObjectId::new().to_hex()))
    .unwrap();
  broken.insert("prev_toml", &other);
  broken.insert("current_toml", format!("enc:v1:{}:nope", kid(1)));
  let write = document_write(&broken, under(&[kid(1)]), &b).unwrap();
  let counted = counts(&write);
  assert_eq!(counted.failed, BTreeMap::from([(kid(1), 1)]));
  assert_eq!(counted.malformed, 1);
  assert_eq!(counted.rewrapped, BTreeMap::from([(kid(1), 2)]));
  assert_eq!(
    set_paths(&write),
    ["logs.0.command", "logs.0.stdout", "sealed"]
  );
  let stored = written(&broken, &write);
  assert_eq!(stored.get_str("prev_toml").unwrap(), other);
}

/// A log pushed in plaintext onto an Update of 2.4 (the startup
/// cleanup) is sealed with the texts the Update holds: under the
/// current key, also when those were under a previous one.
#[test]
fn a_pushed_log_is_sealed_with_the_others() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let id = ObjectId::new();
  let mut doc = sealed_update(&plain_update(id), &a);
  doc
    .get_array_mut("logs")
    .unwrap()
    .push(Bson::Document(doc! {
      "stage": "Komodo shutdown",
      "command": "",
      "stdout": "",
      "stderr": "shutdown",
      "success": false,
    }));
  let mut expected = PLAIN_TEXTS.to_vec();
  expected.extend(["", "", "shutdown"]);
  assert_eq!(read(&doc, &a), expected);

  let write = document_write(&doc, startup(1, &[]), &a).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      sealed: 1,
      ..Default::default()
    }
  );
  assert_eq!(set_paths(&write), ["logs.1.stderr", "sealed"]);
  let stored = written(&doc, &write);
  assert!(sealed_under_key(&stored, kid(1)));
  assert_eq!(read(&stored, &a), expected);

  // After a rotation: the sealed texts move to the current key with
  // the log (counted once), in the one statement.
  let write =
    document_write(&doc, startup(2, &[kid(1)]), &b).unwrap();
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      rewrapped: BTreeMap::from([(kid(1), 1)]),
      sealed: 1,
      ..Default::default()
    }
  );
  let stored = written(&doc, &write);
  assert!(sealed_under_key(&stored, kid(2)));
  assert_eq!(read(&stored, &keys(2, &[])), expected);

  // Sealed texts which don't open (here: no key for them) can't be
  // sealed again with the log: counted, and all is left as it is.
  let only_b = keys(2, &[]);
  let write = document_write(&doc, startup(2, &[]), &only_b).unwrap();
  assert!(write.is_empty());
  assert_eq!(
    counts(&write),
    UpdatesRewrap {
      failed: BTreeMap::from([(kid(1), 1)]),
      ..Default::default()
    }
  );
  // The same for sealed texts in a form this version doesn't know.
  let mut later = doc.clone();
  set_at(&mut later, "sealed.v", 2);
  let write = document_write(&later, startup(1, &[]), &a).unwrap();
  assert!(write.is_empty());
  assert_eq!(write.left.malformed, 1);
}

/// The limits of the strictest server Komodo supports: MongoDB 4.4
/// and 7.0 refuse an update command (all of it) over 16 MiB + 16
/// KiB, and any server a document over 16 MiB.
const MAX_COMMAND: usize = 16 * MIB + 16 * 1024;
const MAX_DOCUMENT: usize = 16 * MIB;

/// An Update of megabytes written before 2.4 is sealed in one
/// statement far under the limits, which leaves it smaller than it
/// was: nothing is cut from it.
#[test]
fn a_large_update_is_sealed_whole() {
  let keys = keys(2, &[]);
  let id = ObjectId::new();
  let mut doc = plain_update(id);
  let toml = "key = \"value\"\n".repeat(3 * MIB / 14);
  let big = output(12 * MIB + MIB / 2);
  doc.insert("prev_toml", &toml);
  set_at(&mut doc, "logs.0.stdout", &big);
  let before = size(&doc);
  assert!(before > 15 * MIB && before < MAX_DOCUMENT, "{before}");

  let write = document_write(&doc, startup(2, &[]), &keys).unwrap();
  assert_eq!(counts(&write).sealed, 4);
  let statement = statement(&write);
  // The output is pinned by its head, not whole.
  let pinned = statement.filter.get("logs.0.stdout").unwrap();
  assert_eq!(pinned, &pin(&big));
  assert!(pinned.as_document().unwrap().contains_key("$regex"));
  let command = size(&statement.filter) + size(&statement.set);
  assert!(command < 4 * MIB, "{command}");
  let stored = written(&doc, &write);
  assert!(size(&stored) < before / 4, "{}", size(&stored));
  let texts = read(&stored, &keys);
  assert_eq!(texts[0], toml);
  assert_eq!(texts[3], big);
}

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

/// The fake refuses what MongoDB 4.4 / 7.0 refuse: a statement over
/// the command limit (a 12 MiB output whole in the filter next to a
/// value of its size), and a write leaving the Update over 16 MiB. A
/// head pin applies or loses as the database's regex does.
#[tokio::test]
async fn the_fake_store_refuses_what_mongodb_refuses() {
  let id = ObjectId::new();
  let big = output(12 * MIB);
  let fake =
    Fake::new(vec![doc! { "_id": id, "logs": [{ "stdout": &big }] }]);
  let other = "s".repeat(15 * MIB);
  let outcome = fake
    .write(
      id,
      doc! { "logs.0.stdout": &big },
      doc! { "logs.0.stdout": &other },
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
  let mut changed = big.clone().into_bytes();
  changed[PIN_BYTES - 1] = b'x';
  let changed = String::from_utf8(changed).unwrap();
  let outcome = fake
    .write(
      id,
      doc! { "logs.0.stdout": pin(&changed) },
      doc! { "logs.0.stdout": "done" },
    )
    .await
    .unwrap();
  assert_eq!(outcome, WriteOutcome::Lost);
  // A key the Update doesn't have yet is added.
  let outcome = fake
    .write(
      id,
      doc! { "logs.0.stdout": pin(&big), "sealed": Bson::Null },
      doc! { "logs.0.stdout": "", "sealed": { "v": 1 } },
    )
    .await
    .unwrap();
  assert_eq!(outcome, WriteOutcome::Applied);
  assert_eq!(
    fake.get(id).unwrap(),
    doc! { "_id": id, "logs": [{ "stdout": "" }], "sealed": { "v": 1 } }
  );
  // Which is there from then on.
  let outcome = fake
    .write(id, doc! { "sealed": Bson::Null }, doc! { "sealed.v": 2 })
    .await
    .unwrap();
  assert_eq!(outcome, WriteOutcome::Lost);
}

/// The 15.5 MiB Update of before 2.4 through the store: sealed whole
/// in a statement the server accepts, and never stored larger than it
/// was.
#[tokio::test]
async fn a_large_update_is_sealed_through_the_store() {
  let keys = keys(2, &[]);
  let id = ObjectId::new();
  let mut doc = plain_update(id);
  let toml = "key = \"value\"\n".repeat(3 * MIB / 14);
  let big = output(12 * MIB + MIB / 2);
  doc.insert("prev_toml", &toml);
  set_at(&mut doc, "logs.0.stdout", &big);
  let before = size(&doc);
  let fake = Fake::new(vec![doc]);
  let report =
    seal_updates(&fake, &keys, &[], 4, |_| {}).await.unwrap();
  assert_eq!(report.refused, 0);
  assert_eq!(report.sealed, 4);
  assert!(*fake.largest.lock().unwrap() < before);
  let stored = fake.get(id).unwrap();
  assert!(sealed_under_key(&stored, kid(2)));
  let texts = read(&stored, &keys);
  assert_eq!(texts[0], toml);
  assert_eq!(texts[3], big);
  assert!(!startup(2, &[]).picks(&stored));

  // And rewrapped by a rotation: megabytes of sealed texts in a
  // statement of a few hundred bytes.
  let rotated = self::keys(3, &[2]);
  let write =
    document_write(&stored, under(&[kid(2)]), &rotated).unwrap();
  let statement = statement(&write);
  assert!(size(&statement.filter) + size(&statement.set) < 300);
  let report = rewrap_updates(&fake, &rotated, &[kid(2)], 4, |_| {})
    .await
    .unwrap();
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(2), 1)]));
  let stored = fake.get(id).unwrap();
  assert_eq!(read(&stored, &self::keys(3, &[]))[3], big);
}

/// The key layer tells the sealed texts read from what a writer
/// stores in their place: it differs per seal, and a rewrap draws a
/// new one, even back under the same key.
#[test]
fn key_layers_differ_per_write() {
  let a = keys(1, &[2]);
  let b = keys(2, &[1]);
  let id = ObjectId::new();
  let plain = plain_update(id);
  let first = sealed_update(&plain, &a);
  let second = sealed_update(&plain, &a);
  assert_ne!(sealed_key(&first), sealed_key(&second));
  let to_b = written(
    &first,
    &document_write(&first, under(&[kid(1)]), &b).unwrap(),
  );
  let back = written(
    &to_b,
    &document_write(&to_b, under(&[kid(2)]), &a).unwrap(),
  );
  assert!(sealed_under_key(&back, kid(1)));
  assert_eq!(sealed_data(&back), sealed_data(&first));
  assert_ne!(sealed_key(&back), sealed_key(&first));
  assert_eq!(read(&back, &keys(1, &[])), PLAIN_TEXTS);
}

/// A statement loses to a writer which changed what it pins
/// meanwhile: the Update is read again, the writer's texts are kept,
/// and what is left to do is done.
#[tokio::test]
async fn a_statement_loses_to_a_concurrent_write() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let long = "line of output\n".repeat(100);

  // Sealed under the previous key, written anew by its execution
  // under the current one: the rewrap has nothing left to do.
  let id = ObjectId::new();
  let doc = sealed_update(&plain_update(id), &a);
  let mut newer = plain_update(id);
  set_at(&mut newer, "logs.0.stdout", format!("{long}more\n"));
  let newer = sealed_update(&newer, &b);
  let fake = Fake {
    raced: Mutex::new(Some((id, newer.clone()))),
    ..Fake::new(vec![doc])
  };
  let report = rewrap_updates(&fake, &b, &[kid(1)], 2, |_| {})
    .await
    .unwrap();
  assert_eq!(report.documents, 1);
  assert_eq!(report.rewrapped, BTreeMap::new());
  assert_eq!(report.conflicts, 0);
  assert_eq!(fake.get(id).unwrap(), newer);

  // In plaintext, sealed by a writer meanwhile: its places are empty
  // now, which the pins of the plaintext don't match.
  let id = ObjectId::new();
  let mut doc = plain_update(id);
  set_at(&mut doc, "logs.0.stdout", &long);
  let mut newer = doc.clone();
  set_at(&mut newer, "logs.0.stdout", format!("{long}and more\n"));
  let newer = sealed_update(&newer, &b);
  let fake = Fake {
    raced: Mutex::new(Some((id, newer.clone()))),
    ..Fake::new(vec![doc])
  };
  let report = seal_updates(&fake, &b, &[], 2, |_| {}).await.unwrap();
  assert_eq!(report.sealed, 0);
  assert_eq!(report.conflicts, 0);
  assert_eq!(fake.get(id).unwrap(), newer);
  assert_eq!(read(&newer, &b)[3], format!("{long}and more\n"));

  // A pushed log to take in, while a rotation's pass rewrapped the
  // sealed texts: the key layer read is gone, the retry seals the log
  // with the texts as they are now.
  let id = ObjectId::new();
  let mut doc = sealed_update(&plain_update(id), &a);
  doc
    .get_array_mut("logs")
    .unwrap()
    .push(Bson::Document(doc! {
      "stage": "Komodo shutdown",
      "command": "",
      "stdout": "",
      "stderr": "shutdown",
    }));
  let rewrapped = written(
    &doc,
    &document_write(&doc, under(&[kid(1)]), &b).unwrap(),
  );
  assert_ne!(sealed_key(&rewrapped), sealed_key(&doc));
  let fake = Fake {
    raced: Mutex::new(Some((id, rewrapped))),
    ..Fake::new(vec![doc])
  };
  let report =
    seal_updates(&fake, &b, &[kid(1)], 2, |_| {}).await.unwrap();
  assert_eq!(report.sealed, 1);
  // The rewrap was the other writer's.
  assert_eq!(report.rewrapped, BTreeMap::new());
  assert_eq!(report.conflicts, 0);
  let stored = fake.get(id).unwrap();
  assert!(sealed_under_key(&stored, kid(2)));
  assert_eq!(
    read(&stored, &keys(2, &[])).last().unwrap(),
    "shutdown"
  );
}

/// An Update the database refuses to write is counted and named, and
/// the pass goes on with the next ones. One left with values under a
/// previous key is counted as still needing it.
#[tokio::test]
async fn a_refused_update_does_not_stop_the_pass() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let ids = (0..4).map(|_| ObjectId::new()).collect::<Vec<_>>();
  let docs = vec![
    plain_update(ids[0]),
    plain_update(ids[1]),
    sealed_update(&plain_update(ids[2]), &a),
    plain_update(ids[3]),
  ];
  let fake = Fake {
    refuse: Some(ids[1]),
    ..Fake::new(docs.clone())
  };
  let report = seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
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
    assert!(sealed_under_key(&fake.get(id).unwrap(), kid(2)));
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
  assert!(under(&[kid(1)]).picks(&fake.get(ids[2]).unwrap()));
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
/// retried, values which fail to open are counted and left.
#[tokio::test]
async fn the_pass_resumes_after_an_interruption() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let ids = (0..7).map(|_| ObjectId::new()).collect::<Vec<_>>();
  let mut docs = ids
    .iter()
    .map(|id| sealed_update(&plain_update(*id), &a))
    .collect::<Vec<_>>();
  // Already under the current key: never picked.
  docs.push(sealed_update(&plain_update(ObjectId::new()), &b));
  // One whose sealed texts won't open (another Update's).
  let other = sealed_update(&plain_update(ObjectId::new()), &a);
  docs[3].insert(SEALED, other.get(SEALED).unwrap().clone());
  // Rewritten by its execution (under the current key) right
  // before the pass writes it.
  let raced =
    Some((ids[5], sealed_update(&plain_update(ids[5]), &b)));
  let fake = Fake {
    fail_after: Some(3),
    raced: Mutex::new(raced),
    ..Fake::new(docs)
  };
  let mut batches = 0;
  let err = rewrap_updates(&fake, &b, &[kid(1)], 2, |_| batches += 1)
    .await
    .unwrap_err();
  assert!(err.to_string().contains("went away"), "{err:#}");
  // Three Updates done before the failure (the fourth won't open).
  let picked = |fake: &Fake| {
    fake
      .docs
      .lock()
      .unwrap()
      .iter()
      .filter(|doc| under(&[kid(1)]).picks(doc))
      .count()
  };
  assert_eq!(picked(&fake), 4);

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
  // The 3 left, and the one which won't open (picked again).
  assert_eq!(report.documents, 4);
  assert_eq!(seen, [2, 4]);
  // Ids 4 and 6 rewrapped; 5 was rewritten under the current key
  // meanwhile, so its retry had nothing to do.
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 2)]));
  assert_eq!(report.failed, BTreeMap::from([(kid(1), 1)]));
  assert_eq!(report.conflicts, 0);
  let only_b = keys(2, &[]);
  for doc in fake.docs.lock().unwrap().iter() {
    let id = doc.get_object_id("_id").unwrap();
    if id == ids[3] {
      assert!(under(&[kid(1)]).picks(doc));
      continue;
    }
    assert!(sealed_under_key(doc, kid(2)));
    assert_eq!(read(doc, &only_b), PLAIN_TEXTS);
  }

  // Nothing to do: the current key, or no previous keys.
  let report = rewrap_updates(&fake, &b, &[kid(2)], 2, |_| {})
    .await
    .unwrap();
  assert_eq!(report, UpdatesRewrap::default());
}

/// The startup pass: the Updates written before 2.4 and the texts
/// sealed one by one are sealed together, the sealed texts under a
/// previous key rewrapped, in one pass which goes on after an
/// interruption and then finds nothing.
#[tokio::test]
async fn the_startup_pass_seals_the_history() {
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let old = (0..5).map(|_| ObjectId::new()).collect::<Vec<_>>();
  let mut docs =
    old.iter().map(|id| plain_update(*id)).collect::<Vec<_>>();
  // Written by 2.4 before a rotation.
  let rotated = ObjectId::new();
  docs.push(sealed_update(&plain_update(rotated), &a));
  // By a development build before the rotation, text by text, with
  // the plaintext log the startup cleanup pushed.
  let texts_a = ObjectId::new();
  docs.push(one_by_one(texts_a, &a));
  // And after it: under the current key, text by text.
  let texts_b = ObjectId::new();
  docs.push(one_by_one(texts_b, &b));
  // Written under the current key: nothing to do.
  let current = sealed_update(&plain_update(ObjectId::new()), &b);
  docs.push(current.clone());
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
  let report = seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
    .await
    .unwrap();
  // The 2 old Updates left, the rotated one, the two text by text.
  assert_eq!(report.documents, 5);
  assert_eq!(report.sealed, 2 * 4 + 2);
  assert_eq!(report.packed, 4);
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 1 + 4)]));
  assert_eq!(report.conflicts, 0);
  assert_eq!(report.refused, 0);
  let only_b = keys(2, &[]);
  for doc in fake.docs.lock().unwrap().iter() {
    let id = doc.get_object_id("_id").unwrap();
    assert!(sealed_under_key(doc, kid(2)), "{id}");
    let texts = read(doc, &only_b);
    if id == texts_a || id == texts_b {
      assert_eq!(texts, ONE_BY_ONE_TEXTS);
    } else {
      assert_eq!(texts, PLAIN_TEXTS);
    }
  }
  assert_eq!(
    fake.get(current.get_object_id("_id").unwrap()),
    Some(current)
  );

  // Again: nothing is picked.
  let report = seal_updates(&fake, &b, &b.previous_ids(), 2, |_| {})
    .await
    .unwrap();
  assert_eq!(report, UpdatesRewrap::default());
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

/// A report names only the first Updates the database refused.
#[test]
fn a_report_names_the_first_updates_refused() {
  let mut report = UpdatesRewrap::default();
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
  // Added to another report: counted, named while there is room.
  let mut total = UpdatesRewrap::default();
  total.add(&report);
  total.add(&report);
  assert_eq!(total.refused, 2 * (REFUSED_IDS as u64 + 3));
  assert_eq!(total.refused_updates.len(), REFUSED_IDS);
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

/// The ids of the Updates `filter` matches on the database, in order.
async fn matched(
  updates: &Collection<Document>,
  filter: Document,
) -> Vec<ObjectId> {
  let mut ids = updates
    .find(filter)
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
}

/// The ids of the Updates the pass picks in code, in order.
fn picked_ids(all: &[Document], picked: Picked<'_>) -> Vec<ObjectId> {
  all
    .iter()
    .filter(|doc| picked.picks(doc))
    .map(|doc| doc.get_object_id("_id").unwrap())
    .collect()
}

/// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
/// Updates sealed under key A (as 2.4 writes them, and text by text as
/// its development builds did), a rotation to B brings them under B
/// (the filters pick what [Picked::picks] picks), a second rotation to
/// C (with only B kept as the previous key, A discarded) leaves every
/// text readable. Also one with megabytes of output, whose rewrap
/// writes a few hundred bytes.
#[tokio::test]
#[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
async fn rotations_keep_updates_readable_on_mongodb() {
  let (db, updates) = live_updates("komodo_test_update_rewrap").await;
  let a = keys(1, &[]);
  let ids = (0..5).map(|_| ObjectId::new()).collect::<Vec<_>>();
  let mut docs = ids
    .iter()
    .map(|id| sealed_update(&plain_update(*id), &a))
    .collect::<Vec<_>>();
  let texts = ObjectId::new();
  docs.push(one_by_one(texts, &a));
  // Written before 2.4: plaintext, which a rotation's pass leaves.
  let plain = doc! {
    "_id": ObjectId::new(),
    "prev_toml": "environment = \"\"",
    "logs": [{ "stage": "Deploy", "command": "docker run", "stdout": "ok", "stderr": "" }],
  };
  docs.push(plain.clone());
  let large = ObjectId::new();
  let big = output(7 * MIB + MIB / 2);
  let mut large_doc = plain_update(large);
  set_at(&mut large_doc, "logs.0.stdout", &big);
  docs.push(sealed_update(&large_doc, &a));
  updates.insert_many(&docs).await.unwrap();

  // The filters pick what the pure picker picks.
  let stored = all(&updates).await;
  for kids in [vec![kid(1)], vec![kid(2)], vec![kid(1), kid(2)]] {
    let picked = under(&kids);
    assert_eq!(
      matched(&updates, picked.filter()).await,
      picked_ids(&stored, picked),
      "{kids:?}"
    );
  }
  assert_eq!(picked_ids(&stored, under(&[kid(1)])).len(), 7);
  assert!(matched(&updates, under(&[]).filter()).await.is_empty());
  assert!(updates_sealed_outside(&updates, &[]).await.unwrap());
  assert!(
    !updates_sealed_outside(&updates, &[kid(1)]).await.unwrap()
  );
  assert!(updates_sealed_outside(&updates, &[kid(2)]).await.unwrap());

  // Rotation A -> B.
  let b = keys(2, &[1]);
  let report =
    rewrap_updates(&updates, &b, &b.previous_ids(), 2, |_| {})
      .await
      .unwrap();
  assert_eq!(report.documents, 7);
  // 6 sealed texts, and the 4 texts sealed one by one.
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 6 + 4)]));
  assert_eq!(report.refused, 0);
  assert!(
    matched(&updates, under(&[kid(1)]).filter())
      .await
      .is_empty()
  );
  assert!(
    !updates_sealed_outside(&updates, &[kid(2)]).await.unwrap()
  );
  // The data of the large one is as it was: only its key layer moved.
  let after = all(&updates).await;
  let find = |docs: &[Document], id: ObjectId| {
    docs
      .iter()
      .find(|doc| doc.get_object_id("_id").unwrap() == id)
      .unwrap()
      .clone()
  };
  assert_eq!(
    sealed_data(&find(&after, large)),
    sealed_data(&find(&stored, large))
  );

  // Rotation B -> C, A gone.
  let c = keys(3, &[2]);
  let report =
    rewrap_updates(&updates, &c, &c.previous_ids(), 2, |_| {})
      .await
      .unwrap();
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(2), 7)]));
  assert_eq!(report.refused, 0);
  let only_c = keys(3, &[]);
  let after = all(&updates).await;
  for id in &ids {
    assert_eq!(read(&find(&after, *id), &only_c), PLAIN_TEXTS);
  }
  assert_eq!(read(&find(&after, texts), &only_c), ONE_BY_ONE_TEXTS);
  assert_eq!(read(&find(&after, large), &only_c)[3], big);
  assert_eq!(
    find(&after, plain.get_object_id("_id").unwrap()),
    plain
  );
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
/// the pass seals the Updates written before 2.4 (one of 15.5 MiB
/// whole, in one statement), the ones sealed text by text and the
/// ones under a previous key, every text reads back, and a second
/// pass finds nothing.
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
  // Sealed under the previous key, text by text under it (with a
  // plaintext log) and under the current one, sealed under the
  // current key, and nothing but empty texts.
  docs.push(sealed_update(&plain_update(ObjectId::new()), &a));
  docs.push(one_by_one(ObjectId::new(), &a));
  docs.push(one_by_one(ObjectId::new(), &b));
  let current = sealed_update(&plain_update(ObjectId::new()), &b);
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
  // 15.5 MiB: a 3 MiB toml and a 12.5 MiB output.
  let large = ObjectId::new();
  let big = output(12 * MIB + MIB / 2);
  let mut doc = plain_update(large);
  doc.insert("prev_toml", "key = \"value\"\n".repeat(3 * MIB / 14));
  set_at(&mut doc, "logs.0.stdout", &big);
  docs.push(doc);
  for doc in docs {
    updates.insert_one(doc).await.unwrap();
  }

  // The filter picks what the pure picker picks.
  let before = all(&updates).await;
  for kids in [vec![], vec![kid(1)], vec![kid(1), kid(3)]] {
    for current in [1, 2] {
      let picked = startup(current, &kids);
      let by_code = picked_ids(&before, picked);
      assert_eq!(
        matched(&updates, picked.filter()).await,
        by_code,
        "{current} {kids:?}"
      );
      assert!(by_code.len() > 5 + 8, "{current} {kids:?}");
    }
  }

  let mut batches = 0;
  let report =
    seal_updates(&updates, &b, &b.previous_ids(), 4, |_| {
      batches += 1
    })
    .await
    .unwrap();
  // 5 of before 2.4, the one sealed under the previous key, the two
  // text by text, the 8 tricky texts which are plaintext, the large
  // one.
  assert_eq!(report.documents, 5 + 1 + 2 + 8 + 1);
  assert_eq!(report.sealed, 5 * 4 + 2 + 8 + 4);
  assert_eq!(report.packed, 4);
  assert_eq!(report.rewrapped, BTreeMap::from([(kid(1), 1 + 4)]));
  assert_eq!(report.refused, 0);
  assert_eq!(report.conflicts, 0);
  assert_eq!(report.failed_total(), 0);
  assert_eq!(batches, 5);

  // Nothing is left in plaintext, and all of it reads back under the
  // current key alone.
  let only_b = keys(2, &[]);
  let after = all(&updates).await;
  assert_eq!(after.len(), before.len());
  for (before, after) in before.iter().zip(&after) {
    let id = after.get_object_id("_id").unwrap();
    for in_place in texts(after) {
      // Left in their places: empty, or the prefix by chance.
      assert!(
        in_place.text.is_empty()
          || (is_sealed(in_place.text)
            && picked_kid(in_place.text, &[kid(1), kid(2)])
              .is_none()),
        "{id} {}",
        in_place.path
      );
    }
    // What the texts read as before (under both keys), they read
    // as now. The ones carrying the prefix by chance don't open
    // either way: compared as stored.
    let chance = texts(before).iter().any(|in_place| {
      is_sealed(in_place.text)
        && picked_kid(in_place.text, &[kid(1), kid(2)]).is_none()
    });
    if chance {
      assert_eq!(after, before, "{id}");
      continue;
    }
    assert_eq!(read(after, &only_b), read(before, &b), "{id}");
    assert!(size(after) <= size(before).max(512), "{id}");
  }
  let find = |id: ObjectId| {
    after
      .iter()
      .find(|doc| doc.get_object_id("_id").unwrap() == id)
      .unwrap()
  };
  // The large one whole, in a quarter of the room.
  assert_eq!(read(find(large), &only_b)[3], big);
  assert!(size(find(large)) < 4 * MIB);
  assert_eq!(find(current.get_object_id("_id").unwrap()), &current);

  // Nothing left to do, for either pass.
  assert!(
    matched(&updates, startup(2, &[kid(1)]).filter())
      .await
      .is_empty()
  );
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

/// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
/// the pins of the sealed texts match as [filter_matches] tells. The
/// key layer by its bytes, also after the statement's own write; that
/// nothing is sealed yet by `null`, for a missing field and a null,
/// and no longer once the texts are sealed.
#[tokio::test]
#[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
async fn sealed_pins_match_on_mongodb() {
  let (db, updates) = live_updates("komodo_test_update_sealed").await;
  let a = keys(1, &[]);
  let b = keys(2, &[1]);
  let id = ObjectId::new();
  let plain = plain_update(id);
  updates.insert_one(&plain).await.unwrap();
  let by_id = doc! { "_id": id };
  let nothing_sealed = doc! { "_id": id, "sealed": Bson::Null };
  assert!(found(&updates, &nothing_sealed).await);
  assert!(filter_matches(&nothing_sealed, &plain));
  updates
    .update_one(
      by_id.clone(),
      doc! { "$set": { "sealed": Bson::Null } },
    )
    .await
    .unwrap();
  assert!(found(&updates, &nothing_sealed).await);

  // The statement of the startup pass, as the store sends it.
  let write = document_write(&plain, startup(1, &[]), &a).unwrap();
  let TextsWrite { filter, set, .. } = statement(&write).clone();
  assert_eq!(
    updates.write(id, filter, set).await.unwrap(),
    WriteOutcome::Applied
  );
  let stored =
    updates.find_one(by_id.clone()).await.unwrap().unwrap();
  assert_eq!(stored, written(&plain, &write));
  assert!(sealed_under_key(&stored, kid(1)));
  assert_eq!(read(&stored, &a), PLAIN_TEXTS);
  assert!(!found(&updates, &nothing_sealed).await);
  assert!(!filter_matches(&nothing_sealed, &stored));
  // Applied twice it loses: the plaintext it pins is gone.
  let TextsWrite { filter, set, .. } = statement(&write).clone();
  assert_eq!(
    updates.write(id, filter, set).await.unwrap(),
    WriteOutcome::Lost
  );

  // A rotation's statement: the key layer read matches once.
  let write = document_write(&stored, under(&[kid(1)]), &b).unwrap();
  let TextsWrite { filter, set, .. } = statement(&write).clone();
  let mut pinned = filter.clone();
  pinned.insert("_id", id);
  assert!(found(&updates, &pinned).await);
  assert_eq!(
    updates
      .write(id, filter.clone(), set.clone())
      .await
      .unwrap(),
    WriteOutcome::Applied
  );
  assert!(!found(&updates, &pinned).await);
  assert_eq!(
    updates.write(id, filter, set).await.unwrap(),
    WriteOutcome::Lost
  );
  let rotated = updates.find_one(by_id).await.unwrap().unwrap();
  assert_eq!(rotated, written(&stored, &write));
  assert_eq!(read(&rotated, &keys(2, &[])), PLAIN_TEXTS);
  db.drop().await.unwrap();
}
