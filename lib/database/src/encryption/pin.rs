//! The conditions with which the passes over the stored values (the
//! field sweep, the passes over the Update texts) pin a value as they
//! read it in a write's compare-and-swap filter, so that a concurrent
//! writer wins.
//!
//! A filter which holds the value read in full doubles the write:
//! the value read in the filter and the new one in the `$set` go to
//! the server in one statement. MongoDB refuses an update command
//! over 16 MiB + 16 KiB (4.4 and 7.0 count the whole command: a 12
//! MiB log in the filter next to its 15 MiB sealed form is refused
//! with `BSONObjectTooLarge`), so a value of some megabytes could
//! never be sealed or rewrapped. A pin stays small whatever the
//! value: a short text is compared whole, a longer one by its head
//! ([pin]).

use crate::bson::{Bson, Document, doc};

/// The longest stored text a pin compares whole, and the longest
/// head it compares of a longer one ([pin]).
pub const PIN_BYTES: usize = 256;

/// The condition a compare-and-swap filter puts on a text as it was
/// read: the text itself when it is at most [PIN_BYTES] long, else a
/// regex anchored on its head (its first [PIN_BYTES] bytes or fewer,
/// see [pin_head]).
///
/// A head tells the value read from any value a concurrent writer can
/// store in its place:
///
/// - A sealed value (`enc:v1:<key id>:<key nonce>:<wrapped data
///   key>:<nonce>:<data>`) starts with what is random per seal: the
///   key nonce (24 bytes as 32 base64url chars) begins at byte 24, the
///   wrapped data key and the data nonce follow, so the random part
///   starts within the first 60 bytes and runs past byte 150, inside
///   the head. A writer which seals anew draws a new data key and new
///   nonces, and a rewrap (another pass, a rotation) a new key nonce:
///   either changes the head.
/// - A plaintext value is never changed in place: Komodo writes the
///   encrypted fields and the Update texts sealed (the stored
///   plaintext comes from before v2.4, or a database write), and the
///   only plaintext an Update gets is a log appended by the startup
///   cleanup, at a path of its own. So a concurrent writer replaces
///   the plaintext value of a field with a sealed one, which starts
///   with [SEALED_PREFIX](super::SEALED_PREFIX) unlike any plaintext
///   value the sweep picks, and a text in its own place of an Update
///   with an empty one (it seals the texts together, at `sealed`),
///   unlike any text the passes pick. (A plaintext value starting
///   with a NUL has an empty head, and its pin matches any string: no
///   writer changes it either.)
pub fn pin(stored: &str) -> Bson {
  if stored.len() <= PIN_BYTES {
    return Bson::String(stored.to_string());
  }
  Bson::Document(doc! {
    "$regex": format!("^{}", escape_regex(pin_head(stored))),
  })
}

/// The head a [pin] compares of a longer text: its first
/// [PIN_BYTES] bytes, cut back to a char boundary, and before its
/// first NUL (a BSON regex pattern is a C string, which can't hold
/// one).
pub fn pin_head(text: &str) -> &str {
  let mut end = text.len().min(PIN_BYTES);
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  let head = &text[..end];
  match head.find('\0') {
    Some(nul) => &head[..nul],
    None => head,
  }
}

/// The text as a regex matching it literally: a backslash before
/// every ASCII char which isn't alphanumeric, which makes any of them
/// a literal in the regex engines of MongoDB (PCRE) and of the
/// compatible backends (also a line break or a space; no regex
/// options are passed). Other chars are literals as they are.
fn escape_regex(text: &str) -> String {
  let mut escaped = String::with_capacity(text.len() * 2);
  for c in text.chars() {
    if c.is_ascii() && !c.is_ascii_alphanumeric() {
      escaped.push('\\');
    }
    escaped.push(c);
  }
  escaped
}

/// Adds to `filter` the conditions which pin `value` (at `path`) as
/// it was read, each small whatever the size of `value`: a text by
/// [pin]; an array of documents by its length, and each element's
/// fields at `<path>.<index>.<key>` the same way (a Resource Sync's
/// pending view, the files cached on an info); a document by its
/// fields; anything else (numbers, small arrays of strings, ...) by
/// equality. A document whose key holds a `.` or starts with `$`
/// (which a path can't name) is compared whole.
pub fn pin_into(filter: &mut Document, path: &str, value: &Bson) {
  match value {
    Bson::String(text) => {
      filter.insert(path, pin(text));
    }
    Bson::Array(items)
      if !items.is_empty()
        && items
          .iter()
          .all(|item| matches!(item, Bson::Document(_))) =>
    {
      filter.insert(path, doc! { "$size": items.len() as i64 });
      for (index, item) in items.iter().enumerate() {
        pin_into(filter, &format!("{path}.{index}"), item);
      }
    }
    Bson::Document(fields)
      if !fields.is_empty()
        && fields
          .keys()
          .all(|key| !key.contains('.') && !key.starts_with('$')) =>
    {
      for (key, value) in fields {
        pin_into(filter, &format!("{path}.{key}"), value);
      }
    }
    value => {
      filter.insert(path, value.clone());
    }
  }
}

/// Whether a stored value (`None`: missing) meets a condition of
/// [pin] / [pin_into] the way the database matches it, for the stores
/// the tests stand in with. Knows the conditions those make: a value
/// (equality, `null` also matching a missing value), an anchored
/// regex of an escaped head, `$size`.
#[cfg(test)]
pub fn pin_matches(condition: &Bson, stored: Option<&Bson>) -> bool {
  match condition {
    Bson::Document(condition) if condition.contains_key("$regex") => {
      let Some(Bson::String(stored)) = stored else {
        return false;
      };
      let pattern = condition.get_str("$regex").unwrap();
      let head = pattern.strip_prefix('^').unwrap();
      let mut literal = String::new();
      let mut chars = head.chars();
      while let Some(c) = chars.next() {
        if c == '\\' {
          literal.push(chars.next().unwrap());
        } else {
          assert!(
            !c.is_ascii() || c.is_ascii_alphanumeric(),
            "unescaped {c:?} in {pattern:?}"
          );
          literal.push(c);
        }
      }
      stored.starts_with(&literal)
    }
    Bson::Document(condition) if condition.contains_key("$size") => {
      let Some(Bson::Array(items)) = stored else {
        return false;
      };
      condition.get_i64("$size").unwrap() == items.len() as i64
    }
    Bson::Null => matches!(stored, None | Some(Bson::Null)),
    condition => stored == Some(condition),
  }
}

/// The value at a dotted path (array elements by index), for the
/// stores of the tests.
#[cfg(test)]
pub fn value_at<'a>(
  doc: &'a Document,
  path: &str,
) -> Option<&'a Bson> {
  let mut parts = path.split('.');
  let mut value = doc.get(parts.next()?)?;
  for part in parts {
    value = match value {
      Bson::Array(items) => items.get(part.parse::<usize>().ok()?)?,
      Bson::Document(doc) => doc.get(part)?,
      _ => return None,
    };
  }
  Some(value)
}

/// Whether `doc` meets every condition of a compare-and-swap
/// `filter` made of pins, for the stores of the tests.
#[cfg(test)]
pub fn filter_matches(filter: &Document, doc: &Document) -> bool {
  filter.iter().all(|(path, condition)| {
    pin_matches(condition, value_at(doc, path))
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn short_texts_are_pinned_whole() {
    for text in ["", "x", "enc:v1:abc", &"a".repeat(PIN_BYTES)] {
      assert_eq!(pin(text), Bson::String(text.to_string()));
    }
    // A NUL in a short text is no matter: it is compared as a value.
    assert_eq!(pin("a\0b"), Bson::String(String::from("a\0b")));
  }

  fn pattern(pin: &Bson) -> &str {
    pin.as_document().unwrap().get_str("$regex").unwrap()
  }

  #[test]
  fn long_texts_are_pinned_by_their_head() {
    let text = "a".repeat(PIN_BYTES + 1);
    let pinned = pin(&text);
    assert_eq!(
      pattern(&pinned),
      format!("^{}", "a".repeat(PIN_BYTES))
    );
    assert!(pin_matches(&pinned, Some(&Bson::String(text.clone()))));
    // Another tail: the head is all a pin compares.
    let other = format!("{}b", "a".repeat(PIN_BYTES));
    assert!(pin_matches(&pinned, Some(&Bson::String(other))));
    let mut changed = text.clone().into_bytes();
    changed[PIN_BYTES - 1] = b'b';
    let changed = String::from_utf8(changed).unwrap();
    assert!(!pin_matches(&pinned, Some(&Bson::String(changed))));
    assert!(!pin_matches(&pinned, None));
    assert!(!pin_matches(&pinned, Some(&Bson::Int32(1))));
  }

  /// Regex metacharacters, a line break, a space, a backslash: each
  /// escaped, so the head matches itself only.
  #[test]
  fn heads_are_escaped() {
    let head = "^$.*+?()[]{}|\\/-:# \t\n\r<>=!'\"`~@%&,;_end";
    let text = format!("{head}{}", "x".repeat(PIN_BYTES));
    let pinned = pin(&text);
    let pattern = pattern(&pinned);
    let mut escaped = String::from("^");
    for c in head.chars() {
      if !c.is_ascii_alphanumeric() {
        escaped.push('\\');
      }
      escaped.push(c);
    }
    assert!(pattern.starts_with(&escaped), "{pattern:?}");
    assert!(pin_matches(&pinned, Some(&Bson::String(text.clone()))));
    // The pattern read as a regex, not literally, would match these.
    for other in [
      text.replacen('.', "x", 1),
      text.replacen('\n', " ", 1),
      text.replacen("\\", "/", 1),
    ] {
      assert!(!pin_matches(&pinned, Some(&Bson::String(other))));
    }
  }

  /// A char across the cut is left out whole; a NUL ends the head.
  #[test]
  fn heads_end_at_a_char_boundary_and_before_a_nul() {
    // 'é' is two bytes, placed across byte PIN_BYTES.
    let text =
      format!("{}é{}", "a".repeat(PIN_BYTES - 1), "z".repeat(10));
    assert_eq!(pin_head(&text), "a".repeat(PIN_BYTES - 1));
    let pinned = pin(&text);
    assert!(pin_matches(&pinned, Some(&Bson::String(text.clone()))));
    // Non-ASCII within the head is kept as it is (not escaped).
    let text = format!("ünïcödé {}", "z".repeat(PIN_BYTES));
    assert!(pattern(&pin(&text)).starts_with("^ünïcödé\\ "));
    assert!(pin_matches(
      &pin(&text),
      Some(&Bson::String(text.clone()))
    ));
    // A NUL ends the head.
    let text = format!("ab\0cd{}", "z".repeat(PIN_BYTES));
    assert_eq!(pin_head(&text), "ab");
    assert_eq!(pattern(&pin(&text)), "^ab");
    // At the start: the head is empty, the pin matches any string.
    let text = format!("\0{}", "z".repeat(PIN_BYTES));
    assert_eq!(pin_head(&text), "");
    assert_eq!(pattern(&pin(&text)), "^");
    assert!(pin_matches(
      &pin(&text),
      Some(&Bson::String(text.clone()))
    ));
    assert!(!pattern(&pin(&text)).contains('\0'));
  }

  /// An array of documents (eg. the files cached on an info) is
  /// pinned by its length and its elements' fields, each small.
  #[test]
  fn arrays_of_documents_are_pinned_by_their_parts() {
    let big = "c".repeat(64 * PIN_BYTES);
    let value = Bson::Array(vec![
      Bson::Document(
        doc! { "path": "compose.yaml", "contents": &big },
      ),
      Bson::Document(doc! {
        "target": { "type": "Stack", "id": "abc" },
        "data": { "type": "Update", "data": { "proposed": &big, "current": "short" } },
      }),
      Bson::Document(doc! { "odd.key": &big }),
    ]);
    let mut filter = doc! { "_id": 1 };
    pin_into(&mut filter, "info.files", &value);
    assert_eq!(
      filter.keys().collect::<Vec<_>>(),
      [
        "_id",
        "info.files",
        "info.files.0.path",
        "info.files.0.contents",
        "info.files.1.target.type",
        "info.files.1.target.id",
        "info.files.1.data.type",
        "info.files.1.data.data.proposed",
        "info.files.1.data.data.current",
        "info.files.2",
      ]
    );
    // Only the element which can't be named by a path is compared
    // whole: the filter is far smaller than the value.
    let size =
      |doc: &Document| crate::bson::to_vec(doc).unwrap().len();
    assert!(
      size(&filter) < size(&doc! { "value": value.clone() }) / 2
    );
    let doc = doc! { "_id": 1, "info": { "files": value.clone() } };
    assert!(filter_matches(&filter, &doc));
    // A changed text, a changed length, a changed small field.
    let mut changed = doc.clone();
    changed.get_document_mut("info").unwrap().insert(
      "files",
      Bson::Array(vec![value.as_array().unwrap()[0].clone()]),
    );
    assert!(!filter_matches(&filter, &changed));
    let mut changed = value.as_array().unwrap().clone();
    changed[0] =
      Bson::Document(doc! { "path": "other.yaml", "contents": &big });
    let changed = doc! { "_id": 1, "info": { "files": changed } };
    assert!(!filter_matches(&filter, &changed));
    // A string, a value of another kind, an empty array.
    let mut filter = Document::new();
    pin_into(&mut filter, "a", &Bson::String(big.clone()));
    pin_into(&mut filter, "b", &Bson::Int64(3));
    pin_into(&mut filter, "c", &Bson::Array(Vec::new()));
    pin_into(
      &mut filter,
      "d",
      &Bson::Array(vec![Bson::String(String::from("x"))]),
    );
    assert!(filter.get_document("a").unwrap().contains_key("$regex"));
    assert_eq!(filter.get_i64("b").unwrap(), 3);
    assert_eq!(filter.get_array("c").unwrap().len(), 0);
    assert_eq!(filter.get_array("d").unwrap().len(), 1);
  }
}
