//! Ending users' login sessions (the login tokens of the UI and
//! `km`). A session issued before the user's
//! [UserSessions::valid_after] is refused, except the
//! [UserSessions::kept] one.
//!
//! - A password or 2FA change through the auth api ends the user's
//!   other sessions, and keeps the one which made it, so the UI isn't
//!   logged out while it shows eg. the new recovery codes.
//! - `EndUserSessions` ends all of a user's sessions (log out
//!   everywhere), the user's own or, for an admin, another user's.
//! - The `km` password and 2FA resets end all of the user's sessions.
//!
//! Api keys are separate credentials, none of this ends them.
//!
//! [UserSessions::valid_after]: komodo_client::entities::user::UserSessions::valid_after
//! [UserSessions::kept]: komodo_client::entities::user::UserSessions::kept

use std::{cell::RefCell, fmt};

use axum::{
  extract::Request,
  middleware::Next,
  response::{IntoResponse as _, Response},
};
use database::{bson::Document, end_sessions_set};
use komodo_client::entities::user::User;
use mogh_error::{AddStatusCodeError as _, StatusCode};
use sha2::{Digest as _, Sha256};

/// The login session a request authenticated with:
/// its login token's issue time and hash.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
  /// When the login token was issued, unix seconds.
  pub issued_at: u64,
  /// The SHA-256 (hex) of the login token.
  pub hash: String,
}

impl Session {
  pub fn new(jwt: &str, issued_at: u64) -> Session {
    let hash = Sha256::digest(jwt.as_bytes())
      .iter()
      .map(|byte| format!("{byte:02x}"))
      .collect();
    Session { issued_at, hash }
  }
}

/// Refuses (401, [SessionEnded]) a login session which the user's
/// sessions ended. `None` (an api key) is never refused here.
pub fn check(
  user: &User,
  session: Option<&Session>,
) -> mogh_error::Result<()> {
  let Some(session) = session else {
    return Ok(());
  };
  let valid_after =
    u64::try_from(user.sessions.valid_after).unwrap_or_default();
  let kept = !user.sessions.kept.is_empty()
    && session.hash == user.sessions.kept;
  if session.issued_at >= valid_after || kept {
    return Ok(());
  }
  Err(SessionEnded::error())
}

/// The refusal of a login session which the user's sessions ended.
/// Not counted against the auth rate limit, like
/// [OutOfSync][super::workload_access::OutOfSync]: the token is one
/// Core issued, just ended, and after a log out everywhere every open
/// tab and device of the user (often behind one ip) is refused at
/// once, which would lock everyone sharing the ip out for a while.
#[derive(Debug, Clone, Copy)]
pub struct SessionEnded;

impl fmt::Display for SessionEnded {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str("The session has ended. Log in again.")
  }
}

impl std::error::Error for SessionEnded {}

impl SessionEnded {
  fn error() -> mogh_error::Error {
    anyhow::Error::from(SessionEnded)
      .status_code(StatusCode::UNAUTHORIZED)
  }

  /// Whether `e` is this refusal. Request authentication lets it
  /// through as a request extension instead of failing
  /// ([answer_session_ended]), and the websocket login answers it
  /// after the auth rate limit.
  pub fn is(e: &mogh_error::Error) -> bool {
    e.error.downcast_ref::<SessionEnded>().is_some()
  }
}

/// Middleware inside `authenticate_request` (see
/// [crate::auth::authenticated]): answers (401) the requests of an
/// ended login session, which authentication let through with this
/// extension (and without the [User] extension the handlers need)
/// rather than as a failure, see [SessionEnded].
pub async fn answer_session_ended(
  req: Request,
  next: Next,
) -> Response {
  if req.extensions().get::<SessionEnded>().is_some() {
    return SessionEnded::error().into_response();
  }
  next.run(req).await
}

tokio::task_local! {
  /// For a request to the auth api: `Some` once it authenticated as
  /// a management request (`/auth/manage`), holding the hash of its
  /// login session (`None` for an api key).
  static MANAGE_REQUEST: RefCell<Option<Option<String>>>;
}

/// Middleware on the auth router, giving each request a slot for
/// [set_manage_request].
pub async fn layer(req: Request, next: Next) -> Response {
  MANAGE_REQUEST
    .scope(RefCell::new(None), next.run(req))
    .await
}

/// Marks the current auth api request as an authenticated
/// management request, made with the login `session`.
pub fn set_manage_request(session: Option<&Session>) {
  let _ = MANAGE_REQUEST.try_with(|request| {
    *request.borrow_mut() =
      Some(session.map(|session| session.hash.clone()));
  });
}

/// For a stored credential change (password, 2FA): the `$set` fields
/// ending the user's other login sessions, keeping the one making the
/// change. Only in an authenticated management request: the login
/// flows store credentials too (a passkey login updates the stored
/// passkey's counter), which ends nothing.
pub fn end_other_sessions() -> Option<Document> {
  MANAGE_REQUEST
    .try_with(|request| request.borrow().clone())
    .ok()
    .flatten()
    .map(|keep| end_sessions_set(keep.as_deref()))
}

/// Merges [end_other_sessions] into the `$set` of a user update.
pub fn with_end_other_sessions(mut update: Document) -> Document {
  if let Some(end_sessions) = end_other_sessions() {
    match update.get_document_mut("$set") {
      Ok(set) => set.extend(end_sessions),
      Err(_) => {
        update.insert("$set", end_sessions);
      }
    }
  }
  update
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::user::UserSessions;

  use super::*;

  fn user(valid_after: i64, kept: &str) -> User {
    User {
      sessions: UserSessions {
        valid_after,
        kept: kept.to_string(),
      },
      ..Default::default()
    }
  }

  #[test]
  fn sessions_before_the_cutoff_end_except_the_kept_one() {
    let old = Session::new("old-token", 100);
    let current = Session::new("current-token", 150);
    let new = Session::new("new-token", 200);
    // No cutoff yet.
    assert!(check(&user(0, ""), Some(&old)).is_ok());
    // Everything before 200 ended, issued at 200 or later is valid.
    let all_ended = user(200, "");
    for session in [&old, &current] {
      let e = check(&all_ended, Some(session)).unwrap_err();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED);
      // Answered without counting against the auth rate limit.
      assert!(SessionEnded::is(&e));
    }
    assert!(check(&all_ended, Some(&new)).is_ok());
    // The session which changed the password stays.
    let kept = user(200, &current.hash);
    assert!(check(&kept, Some(&current)).is_ok());
    assert!(check(&kept, Some(&old)).is_err());
    // Api keys aren't sessions.
    assert!(check(&all_ended, None).is_ok());
  }

  #[test]
  fn session_hashes_are_sha256_hex() {
    let session = Session::new("abc", 1);
    assert_eq!(
      session.hash,
      "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
  }

  #[tokio::test]
  async fn only_management_requests_end_other_sessions() {
    // Outside the auth api (eg. a login flow), nothing ends.
    assert!(end_other_sessions().is_none());
    MANAGE_REQUEST
      .scope(RefCell::new(None), async {
        // A login flow request: not marked.
        assert!(end_other_sessions().is_none());
        let session = Session::new("current-token", 1);
        set_manage_request(Some(&session));
        let set = end_other_sessions().unwrap();
        assert_eq!(
          set.get_str("sessions.kept").unwrap(),
          session.hash
        );
        assert!(set.get_i64("sessions.valid_after").unwrap() > 0);
        let update = with_end_other_sessions(
          database::bson::doc! { "$set": { "totp.secret": "" } },
        );
        let set = update.get_document("$set").unwrap();
        assert!(set.contains_key("totp.secret"));
        assert!(set.contains_key("sessions.kept"));
      })
      .await;
  }
}
