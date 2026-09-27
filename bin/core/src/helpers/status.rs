//! HTTP statuses for errors from code returning `anyhow::Result`,
//! where no status code can be attached: authorization refusals
//! (`403`, [forbidden]), malformed requests (`400`, [bad_request])
//! and lookups of what the request names which found nothing
//! (`404`, [not_found]). The read / write / execute /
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
/// carrying [BadRequest], else `404` for one carrying [NotFound],
/// unless it was given another status than the default `500`
/// already.
pub fn marked_status(mut e: mogh_error::Error) -> mogh_error::Error {
  if e.status != StatusCode::INTERNAL_SERVER_ERROR {
    return e;
  }
  if e.error.downcast_ref::<Forbidden>().is_some() {
    e.status = StatusCode::FORBIDDEN;
  } else if e.error.downcast_ref::<BadRequest>().is_some() {
    e.status = StatusCode::BAD_REQUEST;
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
