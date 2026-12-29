//! Results of the raw bulk `update` command (mungos' `bulk_update`).

use anyhow::anyhow;
use mungos::mongodb::bson::Document;

/// The bulk `update` command returns `ok: 1` even when individual
/// documents failed to write (eg. a duplicate key on a unique index),
/// reporting them in `writeErrors`, and the driver returns such a
/// reply as a success. Surface those as an error: the restore's
/// batches and Core's alert updates.
///
/// A batch the server refused as too large is sent again in halves
/// ([mungos::bulk_update::bulk_update_retry_too_big]), whose results
/// come back under `res1` and `res2`: their errors count too.
pub fn check_bulk_write_result(res: &Document) -> anyhow::Result<()> {
  let mut errors = Vec::new();
  collect_write_errors(res, &mut errors);
  if errors.is_empty() {
    Ok(())
  } else {
    Err(anyhow!(
      "{} document write error(s) | {}",
      errors.len(),
      errors.join(" | ")
    ))
  }
}

fn collect_write_errors(res: &Document, errors: &mut Vec<String>) {
  if let Ok(write_errors) = res.get_array("writeErrors") {
    for error in write_errors {
      if let Some(error) = error.as_document() {
        errors.push(
          error
            .get_str("errmsg")
            .unwrap_or("unknown write error")
            .to_string(),
        );
      }
    }
  }
  if let Ok(error) = res.get_document("writeConcernError") {
    errors.push(
      error
        .get_str("errmsg")
        .unwrap_or("write concern error")
        .to_string(),
    );
  }
  for half in ["res1", "res2"] {
    if let Ok(half) = res.get_document(half) {
      collect_write_errors(half, errors);
    }
  }
}

#[cfg(test)]
mod tests {
  use mungos::mongodb::bson::doc;

  use super::*;

  fn duplicate_key(index: i32, name: &str) -> Document {
    doc! {
      "index": index,
      "code": 11000,
      "errmsg": format!("E11000 duplicate key error dup key: {{ name: \"{name}\" }}"),
    }
  }

  #[test]
  fn write_errors_fail_the_batch() {
    assert!(
      check_bulk_write_result(&doc! { "n": 3, "ok": 1 }).is_ok()
    );
    let e = check_bulk_write_result(&doc! {
      "n": 2,
      "ok": 1,
      "writeErrors": [duplicate_key(1, "a")],
    })
    .unwrap_err();
    assert!(e.to_string().starts_with("1 document write error(s)"));
    assert!(
      check_bulk_write_result(&doc! {
        "ok": 1,
        "writeConcernError": { "code": 64, "errmsg": "waiting for replication timed out" },
      })
      .is_err()
    );
  }

  /// The result of a batch sent again in halves, after the server
  /// refused it as too large.
  #[test]
  fn write_errors_in_split_batches_fail_the_batch() {
    assert!(
      check_bulk_write_result(&doc! {
        "res1": { "n": 500, "ok": 1 },
        "res2": { "n": 500, "ok": 1 },
      })
      .is_ok()
    );
    let e = check_bulk_write_result(&doc! {
      "res1": { "n": 500, "ok": 1 },
      "res2": {
        "n": 498,
        "ok": 1,
        "writeErrors": [duplicate_key(3, "a"), duplicate_key(7, "b")],
      },
    })
    .unwrap_err()
    .to_string();
    assert!(e.starts_with("2 document write error(s)"), "{e}");
    assert!(e.contains("name: \"b\""), "{e}");
    let e = check_bulk_write_result(&doc! {
      "res1": {
        "res1": { "n": 250, "ok": 1, "writeErrors": [duplicate_key(0, "c")] },
        "res2": { "n": 250, "ok": 1 },
      },
      "res2": { "n": 499, "ok": 1, "writeErrors": [duplicate_key(1, "d")] },
    })
    .unwrap_err()
    .to_string();
    assert!(e.starts_with("2 document write error(s)"), "{e}");
  }
}
