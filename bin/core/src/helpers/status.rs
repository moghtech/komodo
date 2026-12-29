//! HTTP statuses for errors from code returning `anyhow::Result`,
//! where no status code can be attached: authorization refusals
//! (`403`, [forbidden]), malformed requests (`400`, [bad_request]),
//! conflicts with the current state (`409`, [conflict]) and lookups
//! of what the request names which found nothing (`404`,
//! [not_found]). The read / write / execute /
//! terminal APIs answer an error carrying one of these markers
//! anywhere in its chain with that status rather than `500`
//! ([marked_status]). Where the status can be attached directly,
//! use `.status_code(..)` instead.

use std::{fmt, str::FromStr as _};

use database::mungos::mongodb::bson::oid::ObjectId;
use mogh_error::StatusCode;

/// An authorization refusal, eg. an admin only check.
#[derive(Debug)]
pub struct Forbidden(String);

impl fmt::Display for Forbidden {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for Forbidden {}

/// An error with `message`, answered with `403`.
pub fn forbidden(message: impl Into<String>) -> anyhow::Error {
  anyhow::Error::new(Forbidden(message.into()))
}

/// A conflict with the current state, which a retry later may not
/// have: the resource is busy (eg. while it deploys), or a name is
/// taken.
#[derive(Debug)]
pub struct Conflict(String);

impl fmt::Display for Conflict {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for Conflict {}

/// An error with `message`, answered with `409`.
pub fn conflict(message: impl Into<String>) -> anyhow::Error {
  anyhow::Error::new(Conflict(message.into()))
}

/// Whether the database refused a write for a unique index (E11000),
/// eg. a name taken meanwhile: the write error of a single write,
/// those of an insert of several, or a command error (the form some
/// backends report it in).
pub fn is_duplicate_key(
  e: &database::mungos::mongodb::error::Error,
) -> bool {
  use database::mungos::mongodb::error::{ErrorKind, WriteFailure};
  const DUPLICATE_KEY: i32 = 11000;
  match e.kind.as_ref() {
    ErrorKind::Write(WriteFailure::WriteError(e)) => {
      e.code == DUPLICATE_KEY
    }
    ErrorKind::InsertMany(e) => e
      .write_errors
      .iter()
      .flatten()
      .any(|e| e.code == DUPLICATE_KEY),
    ErrorKind::Command(e) => e.code == DUPLICATE_KEY,
    _ => false,
  }
}

/// A write refused for a taken unique key ([is_duplicate_key]),
/// anywhere in the error's chain: a [Conflict] (`409`) saying what is
/// `taken` (eg. "Tag 'prod' already exists"). The unique indexes are
/// what keeps names unique, also against a create racing another, and
/// their error is no server failure: it quotes the backend's index
/// and key (`E11000 duplicate key error collection: ...`), which a
/// client can't tell from an outage. Any other error is passed on.
pub fn conflict_on_duplicate(
  e: impl Into<anyhow::Error>,
  taken: impl FnOnce() -> String,
) -> anyhow::Error {
  let e = e.into();
  if is_duplicate_key_error(&e) {
    conflict(taken())
  } else {
    e
  }
}

/// Whether a database error ([is_duplicate_key]) anywhere in the
/// chain of `e` is a write refused for a unique index.
pub fn is_duplicate_key_error(e: &anyhow::Error) -> bool {
  e.chain().any(|cause| {
    cause
      .downcast_ref::<database::mungos::mongodb::error::Error>()
      .is_some_and(is_duplicate_key)
  })
}

/// A malformed request, eg. an id which is no ObjectId.
#[derive(Debug)]
pub struct BadRequest(String);

impl fmt::Display for BadRequest {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for BadRequest {}

/// An error with `message`, answered with `400`.
pub fn bad_request(message: impl Into<String>) -> anyhow::Error {
  anyhow::Error::new(BadRequest(message.into()))
}

/// Parses an id the request names, where only an ObjectId is
/// accepted (eg. an Update's id). Anything else can't name anything:
/// a [BadRequest] (`400`), before any query.
pub fn request_object_id(id: &str) -> anyhow::Result<ObjectId> {
  ObjectId::from_str(id).map_err(|_| {
    bad_request(format!("Invalid id '{id}': not an ObjectId"))
  })
}

/// Nothing matches what the request names (by id or name), eg. a
/// resource, user or variable. Only for what the request names,
/// directly or in a config it submits: not for a lookup which
/// finds the database inconsistent, which stays `500`.
#[derive(Debug)]
pub struct NotFound(String);

impl fmt::Display for NotFound {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for NotFound {}

/// An error with `message`, answered with `404`.
pub fn not_found(message: impl Into<String>) -> anyhow::Error {
  anyhow::Error::new(NotFound(message.into()))
}

/// Like `anyhow::Context` on an `Option`, for a lookup of what the
/// request names: `None` becomes a [NotFound] error (`404`).
pub trait NotFoundContext<T> {
  fn not_found_context(
    self,
    message: impl Into<String>,
  ) -> anyhow::Result<T>;

  fn with_not_found_context<M: Into<String>>(
    self,
    message: impl FnOnce() -> M,
  ) -> anyhow::Result<T>;
}

impl<T> NotFoundContext<T> for Option<T> {
  fn not_found_context(
    self,
    message: impl Into<String>,
  ) -> anyhow::Result<T> {
    self.ok_or_else(|| not_found(message))
  }

  fn with_not_found_context<M: Into<String>>(
    self,
    message: impl FnOnce() -> M,
  ) -> anyhow::Result<T> {
    self.ok_or_else(|| not_found(message()))
  }
}

/// The error without its [NotFound] marker, same messages: for a
/// lookup of an id Core stored (eg. a Stack's linked Repo) rather
/// than one the request names. What it finds missing is Core's data
/// being inconsistent, which stays `500`.
pub fn unmark_not_found(e: anyhow::Error) -> anyhow::Error {
  // Rebuilding the chain would drop the other markers too, which
  // take precedence over NotFound anyway.
  if e.downcast_ref::<NotFound>().is_none()
    || e.downcast_ref::<Forbidden>().is_some()
    || e.downcast_ref::<BadRequest>().is_some()
    || e.downcast_ref::<Conflict>().is_some()
  {
    return e;
  }
  let mut messages =
    e.chain().map(ToString::to_string).collect::<Vec<_>>();
  let mut error =
    anyhow::Error::msg(messages.pop().unwrap_or_default());
  while let Some(message) = messages.pop() {
    error = error.context(message);
  }
  error
}

/// `403` for an error carrying [Forbidden], else `400` for one
/// carrying [BadRequest], else `409` for one carrying [Conflict],
/// else `404` for one carrying [NotFound], unless it was given
/// another status than the default `500` already.
pub fn marked_status(mut e: mogh_error::Error) -> mogh_error::Error {
  if e.status != StatusCode::INTERNAL_SERVER_ERROR {
    return e;
  }
  if e.error.downcast_ref::<Forbidden>().is_some() {
    e.status = StatusCode::FORBIDDEN;
  } else if e.error.downcast_ref::<BadRequest>().is_some() {
    e.status = StatusCode::BAD_REQUEST;
  } else if e.error.downcast_ref::<Conflict>().is_some() {
    e.status = StatusCode::CONFLICT;
  } else if e.error.downcast_ref::<NotFound>().is_some() {
    e.status = StatusCode::NOT_FOUND;
  }
  e
}

#[cfg(test)]
mod tests {
  use anyhow::Context as _;
  use mogh_error::AddStatusCodeError as _;

  use super::*;

  #[test]
  fn forbidden_anywhere_in_the_chain_is_403() {
    let deep: anyhow::Result<()> = Err(forbidden("admin only"));
    let e = deep
      .context("Failed to validate config")
      .context("Failed to update Procedure")
      .unwrap_err();
    let e = marked_status(e.into());
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    // The message stays as it was.
    assert_eq!(
      format!("{:#}", e.error),
      "Failed to update Procedure: Failed to validate config: admin only"
    );
  }

  #[test]
  fn not_found_anywhere_in_the_chain_is_404() {
    let deep: anyhow::Result<()> =
      None.not_found_context("Did not find any Build matching b1");
    let e = deep.context("Failed to get Build").unwrap_err();
    let e = marked_status(e.into());
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    assert_eq!(
      format!("{:#}", e.error),
      "Failed to get Build: Did not find any Build matching b1"
    );
    let e = None::<()>
      .with_not_found_context(|| {
        format!("No user found matching '{}'", "x")
      })
      .unwrap_err();
    assert_eq!(marked_status(e.into()).status, StatusCode::NOT_FOUND);
    assert_eq!(Some(1).not_found_context("unused").unwrap(), 1);
  }

  /// A refusal wins: it may be about the thing not found.
  #[test]
  fn forbidden_wins_over_not_found() {
    let e = anyhow::Error::new(NotFound(String::from("x")))
      .context(Forbidden(String::from("admin only")));
    assert_eq!(marked_status(e.into()).status, StatusCode::FORBIDDEN);
  }

  #[test]
  fn unmarked_not_found_is_500_with_the_same_messages() {
    let e = None::<()>
      .with_not_found_context(|| "Did not find any Repo matching r1")
      .context("Failed to get linked Repo")
      .unwrap_err();
    let e = unmark_not_found(e);
    assert!(e.downcast_ref::<NotFound>().is_none());
    assert_eq!(
      e.chain().map(ToString::to_string).collect::<Vec<_>>(),
      [
        "Failed to get linked Repo",
        "Did not find any Repo matching r1"
      ]
    );
    assert_eq!(
      marked_status(e.into()).status,
      StatusCode::INTERNAL_SERVER_ERROR
    );
    // Anything else is left as it is.
    let e = unmark_not_found(forbidden("admin only"));
    assert_eq!(marked_status(e.into()).status, StatusCode::FORBIDDEN);
  }

  #[test]
  fn ids_which_are_no_object_id_are_400() {
    let id = "6ab76b3323c3b491d855ea29";
    assert_eq!(request_object_id(id).unwrap().to_hex(), id);
    let e = request_object_id("not-an-id")
      .context("Failed to get Update")
      .unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      "Failed to get Update: Invalid id 'not-an-id': not an ObjectId"
    );
    assert_eq!(
      marked_status(e.into()).status,
      StatusCode::BAD_REQUEST
    );
    // A malformed request wins over what it didn't find.
    let e = not_found("x").context(BadRequest(String::from("y")));
    assert_eq!(
      marked_status(e.into()).status,
      StatusCode::BAD_REQUEST
    );
  }

  #[test]
  fn conflict_anywhere_in_the_chain_is_409() {
    let e = conflict("Stack busy").context("Failed to update Stack");
    let e = marked_status(e.into());
    assert_eq!(e.status, StatusCode::CONFLICT);
    assert_eq!(
      format!("{:#}", e.error),
      "Failed to update Stack: Stack busy"
    );
    // A refusal wins over it.
    let e = conflict("busy").context(Forbidden(String::from("no")));
    assert_eq!(marked_status(e.into()).status, StatusCode::FORBIDDEN);
    // And it's kept by unmark_not_found.
    let e = unmark_not_found(
      conflict("x").context(NotFound(String::from("y"))),
    );
    assert_eq!(marked_status(e.into()).status, StatusCode::CONFLICT);
  }

  /// A taken unique key is a 409 naming what is taken, in each form
  /// the driver reports it, under a context too. Not the index error.
  #[test]
  fn duplicate_keys_are_409() {
    use database::mungos::mongodb::error::{
      CommandError, Error, ErrorKind, InsertManyError, WriteError,
      WriteFailure,
    };
    let errmsg = "E11000 duplicate key error collection: komodo.Tag index: name_1 dup key: { name: \"prod\" }";
    let json = |code: i32| serde_json::json!({ "code": code, "codeName": "", "errmsg": errmsg });
    let write = |code| {
      Error::from(ErrorKind::Write(WriteFailure::WriteError(
        serde_json::from_value::<WriteError>(json(code)).unwrap(),
      )))
    };
    let command = |code| {
      Error::from(ErrorKind::Command(
        serde_json::from_value::<CommandError>(json(code)).unwrap(),
      ))
    };
    let insert_many = |code| {
      Error::from(ErrorKind::InsertMany(
        serde_json::from_value::<InsertManyError>(
          serde_json::json!({
            "writeErrors": [json(code)],
          }),
        )
        .unwrap(),
      ))
    };
    let taken = || String::from("Tag 'prod' already exists");
    for e in [write(11000), command(11000), insert_many(11000)] {
      assert!(is_duplicate_key(&e));
      let e = conflict_on_duplicate(e, taken)
        .context("Failed to create tag");
      assert_eq!(
        format!("{e:#}"),
        "Failed to create tag: Tag 'prod' already exists"
      );
      assert_eq!(
        marked_status(e.into()).status,
        StatusCode::CONFLICT
      );
    }
    // Under a context (eg. mungos' by id helpers).
    let e = anyhow::Error::from(write(11000)).context("update_one");
    assert_eq!(
      marked_status(conflict_on_duplicate(e, taken).into()).status,
      StatusCode::CONFLICT
    );
    // Any other error is left as it is.
    for e in [write(121), command(13), insert_many(2)] {
      assert!(!is_duplicate_key(&e));
      let e = conflict_on_duplicate(e, taken);
      assert!(e.to_string().contains("E11000"), "{e}");
      assert_eq!(
        marked_status(e.into()).status,
        StatusCode::INTERNAL_SERVER_ERROR
      );
    }
  }

  /// [duplicate_keys_are_409] with the errors a real MongoDB gives:
  /// an insert, an insert of several, and a rename through mungos' by
  /// id helper (the driver error under its context).
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn duplicate_keys_are_409_on_mongodb() {
    use database::mungos::{
      by_id::update_one_by_id, mongodb::bson::doc,
    };
    use komodo_client::entities::tag::Tag;
    let db =
      crate::helpers::index_use::live_database("duplicate_keys")
        .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let tag = |name: &str| Tag {
      id: String::new(),
      name: name.to_string(),
      owner: String::new(),
      color: Default::default(),
    };
    let status = |e: anyhow::Error| {
      marked_status(
        conflict_on_duplicate(e, || String::from("taken")).into(),
      )
      .status
    };
    client.tags.insert_one(tag("prod")).await.unwrap();
    let e = client.tags.insert_one(tag("prod")).await.unwrap_err();
    assert!(is_duplicate_key(&e), "{e:?}");
    assert_eq!(status(e.into()), StatusCode::CONFLICT);
    let e = client
      .tags
      .insert_many([tag("new"), tag("prod")])
      .await
      .unwrap_err();
    assert!(is_duplicate_key(&e), "{e:?}");
    let dev = client
      .tags
      .insert_one(tag("dev"))
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap()
      .to_hex();
    let e = update_one_by_id(
      &client.tags,
      &dev,
      doc! { "$set": { "name": "prod" } },
      None,
    )
    .await
    .unwrap_err();
    assert_eq!(status(e), StatusCode::CONFLICT);
    db.drop().await.unwrap();
  }

  #[test]
  fn other_errors_keep_their_status() {
    let e = marked_status(anyhow::anyhow!("database down").into());
    assert_eq!(e.status, StatusCode::INTERNAL_SERVER_ERROR);
    let e = marked_status(
      forbidden("admin only").status_code(StatusCode::BAD_REQUEST),
    );
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
    let e = marked_status(
      not_found("x").status_code(StatusCode::UNAUTHORIZED),
    );
    assert_eq!(e.status, StatusCode::UNAUTHORIZED);
  }
}
