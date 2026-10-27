//! Refuses a signed request's exact signature the second time
//! Core sees it.
//!
//! A request signature (mogh_auth's signed requests: a user's
//! signing key) covers the host, method, path and query, timestamp,
//! nonce and body, and Core refuses one whose `X-API-TIMESTAMP` is
//! further than `signed_request_timestamp_tolerance_ms` from its
//! clock. Within that window the same request could still be sent
//! again by whoever captured it. Each signature is unique (a client
//! signs every request, and every retry, with a new random nonce)
//! and has one accepted form (the auth server verifies an Ed25519
//! signature strictly: a canonical one, in canonical base64, so
//! nobody can turn it into another which verifies), so one seen
//! before is a replay: 401.
//!
//! The auth server checks the timestamp once, when the headers
//! arrive (within the tolerance of it), and reads the body after
//! (the time a large body takes doesn't count against the
//! tolerance), within its `signed_request_body_timeout`, which Core
//! sets to [MAX_SIGNED_BODY_WAIT_MS] (408 once that passes, while
//! the body is read). So the whole request is bounded by its own
//! timestamp: its body is in within the tolerance plus
//! [MAX_SIGNED_BODY_WAIT_MS] of it, a signature checked later than
//! that is refused all the same (401), and a signature is
//! remembered until past it (plus [EVICTION_SLACK_MS]). A replay
//! whose headers arrive in time but whose body is held back until
//! the original's entry would have expired is refused either way.
//!
//! Only signatures which verified, of signers which authenticated,
//! are remembered (a forged one can't fill the cache or block a
//! real one). Per Core instance and in memory: right after a
//! restart a replay can land where the signature wasn't seen, TLS
//! stays the primary protection.
//!
//! The check is the auth server's `accept_signed_request` hook
//! ([KomodoAuthImpl](super::KomodoAuthImpl)'s), which each of its
//! middlewares (the request apis', the auth management api's, the
//! supporter api's) and the websockets' signed upgrade call once for
//! every signed request, once the signer authenticated (after its
//! database lookups), right before the request is handled. The auth
//! server hands it the signature it verified: a signed request whose
//! signature headers can't be read back is refused (401) before,
//! never taken for one with nothing to check.

use std::{
  collections::HashMap,
  sync::{LazyLock, Mutex},
  time::{SystemTime, UNIX_EPOCH},
};

use anyhow::anyhow;
use mogh_error::{AddStatusCodeError as _, StatusCode};
use sha2::{Digest as _, Sha256};

use crate::config::core_config;

/// The largest `signed_request_timestamp_tolerance_ms` Core starts
/// with: the tolerance is the replay window of a captured request
/// (per instance, see the module docs) as much as the clock skew
/// allowed.
pub const MAX_TIMESTAMP_TOLERANCE_MS: u64 = 60_000;

/// How long past the timestamp tolerance a signed request's body
/// may still be arriving: the auth server's
/// `signed_request_body_timeout` (counted from the headers, which
/// arrive within the tolerance of `X-API-TIMESTAMP`), so the whole
/// request is in within `signed_request_timestamp_tolerance_ms` +
/// this of its timestamp ([check_fresh]). 30 seconds carries the
/// largest signed body Core reads (the auth server's 2 MB default)
/// over a link of ~70 KB/s, and keeps the remembered signatures to
/// half a minute's worth.
pub const MAX_SIGNED_BODY_WAIT_MS: u64 = 30_000;

/// Beyond the window ([window_ms]), so a signature is forgotten
/// only once a request carrying it can't be accepted any more.
const EVICTION_SLACK_MS: i64 = 1_000;

/// Past this many remembered signatures, expired ones are pruned
/// (at most once a second).
const PRUNE_ABOVE: usize = 1_024;

struct Seen {
  /// sha256 of the signature → when it may be forgotten (unix ms).
  signatures: HashMap<[u8; 32], i64>,
  last_prune: i64,
}

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(|| {
  Mutex::new(Seen {
    signatures: HashMap::new(),
    last_prune: 0,
  })
});

fn now_ms() -> i64 {
  SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|now| now.as_millis() as i64)
    .unwrap_or_default()
}

/// How long after its timestamp a signed request may still be
/// accepted (ms): the tolerance plus [MAX_SIGNED_BODY_WAIT_MS].
fn window_ms(tolerance_ms: u64) -> i64 {
  i64::try_from(tolerance_ms.saturating_add(MAX_SIGNED_BODY_WAIT_MS))
    .unwrap_or(i64::MAX)
}

/// [window_ms] for Core's configured tolerance.
fn configured_window_ms() -> i64 {
  window_ms(core_config().signed_request_timestamp_tolerance_ms)
}

fn replayed() -> mogh_error::Error {
  anyhow!("Invalid client credentials")
    .status_code(StatusCode::UNAUTHORIZED)
}

/// A request which verified, checked later after its timestamp
/// than any is accepted (its body took too long). It is the time
/// which is refused, not the key: said as the auth server says it
/// of a timestamp outside its tolerance, so a client signs anew
/// rather than take its key for one Core doesn't know.
fn expired(off_ms: i64) -> mogh_error::Error {
  anyhow!(
    "{}: the request completed {off_ms}ms after its X-API-TIMESTAMP",
    mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
  )
  .status_code(StatusCode::UNAUTHORIZED)
}

/// Remembers the verified `signature` (signed at `timestamp`, unix
/// ms), 401 if it was seen already, or if its request completed
/// longer than the tolerance plus [MAX_SIGNED_BODY_WAIT_MS] after
/// `timestamp` (the auth server checked the timestamp before the
/// body arrived, not now).
pub fn check_fresh(
  signature: &str,
  timestamp: i64,
) -> mogh_error::Result<()> {
  check_fresh_at(
    signature,
    timestamp,
    now_ms(),
    configured_window_ms(),
  )
}

fn check_fresh_at(
  signature: &str,
  timestamp: i64,
  now: i64,
  window_ms: i64,
) -> mogh_error::Result<()> {
  // A signature verified with this timestamp (it is signed), so a
  // request carrying it is only ever accepted up to the window:
  // one remembered until past it can't come back unnoticed.
  if now.saturating_sub(timestamp) > window_ms {
    return Err(expired(now.saturating_sub(timestamp)));
  }
  let digest: [u8; 32] = Sha256::digest(signature.trim()).into();
  let forget_at = timestamp
    .saturating_add(window_ms)
    .saturating_add(EVICTION_SLACK_MS);
  let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
  if seen.signatures.len() > PRUNE_ABOVE
    && now - seen.last_prune >= 1_000
  {
    seen.signatures.retain(|_, forget_at| *forget_at > now);
    seen.last_prune = now;
  }
  match seen.signatures.get(&digest) {
    Some(previous) if *previous > now => Err(replayed()),
    _ => {
      seen.signatures.insert(digest, forget_at);
      Ok(())
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The window of the default 1 s tolerance.
  const WINDOW: i64 = 1_000 + MAX_SIGNED_BODY_WAIT_MS as i64;

  /// A signature is accepted once, refused again while a request
  /// carrying it could still be accepted, and forgotten after.
  #[test]
  fn signatures_are_accepted_once() {
    let now = 1_758_800_000_000;
    let signature = format!("replay-test-{}", uuid::Uuid::new_v4());
    check_fresh_at(&signature, now, now, WINDOW).unwrap();
    let err =
      check_fresh_at(&signature, now, now + 500, WINDOW).unwrap_err();
    assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    // Still remembered up to the window plus the slack.
    assert!(
      check_fresh_at(&signature, now, now + WINDOW, WINDOW).is_err()
    );
    // Past the window: refused for its age, whether remembered or
    // not.
    assert!(
      check_fresh_at(&signature, now, now + WINDOW + 1, WINDOW)
        .is_err()
    );
    // Another signature is its own.
    let other = format!("replay-test-{}", uuid::Uuid::new_v4());
    check_fresh_at(&other, now, now, WINDOW).unwrap();
  }

  /// The bypass: the auth server checks the timestamp when the
  /// headers arrive, the replay check runs once the body did. A
  /// replay whose headers came in time but whose body was held back
  /// past the tolerance plus a second is still refused.
  #[test]
  fn replays_with_a_late_body_are_refused() {
    let timestamp = 1_758_800_000_000;
    let signature = format!("replay-test-{}", uuid::Uuid::new_v4());
    check_fresh_at(&signature, timestamp, timestamp + 5, WINDOW)
      .unwrap();
    for late in [2_001, 3_000, 10_000, WINDOW] {
      let err = check_fresh_at(
        &signature,
        timestamp,
        timestamp + late,
        WINDOW,
      )
      .unwrap_err();
      assert_eq!(err.status, StatusCode::UNAUTHORIZED, "{late}");
    }
  }

  /// A signature first checked later than the window after its
  /// timestamp (its body arrived that late) is refused, and not
  /// remembered in place of anything.
  #[test]
  fn signatures_older_than_the_window_are_refused() {
    let timestamp = 1_758_800_000_000;
    let signature = format!("replay-test-{}", uuid::Uuid::new_v4());
    let err = check_fresh_at(
      &signature,
      timestamp,
      timestamp + WINDOW + 1,
      WINDOW,
    )
    .unwrap_err();
    assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    assert!(
      err.error.to_string().starts_with(
        mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
      ),
      "{:#}",
      err.error
    );
    // A legitimately slow body, within the window: accepted once.
    let slow = format!("replay-test-{}", uuid::Uuid::new_v4());
    check_fresh_at(&slow, timestamp, timestamp + WINDOW, WINDOW)
      .unwrap();
    assert!(
      check_fresh_at(&slow, timestamp, timestamp + WINDOW, WINDOW)
        .is_err()
    );
  }

  /// A timestamp from the future (a client clock ahead, within the
  /// tolerance) is remembered from it, not from now.
  #[test]
  fn future_timestamps_are_remembered_long_enough() {
    let now = 1_758_800_000_000;
    let signature = format!("replay-test-{}", uuid::Uuid::new_v4());
    check_fresh_at(&signature, now + 900, now, WINDOW).unwrap();
    assert!(
      check_fresh_at(
        &signature,
        now + 900,
        now + 900 + WINDOW,
        WINDOW
      )
      .is_err()
    );
  }

  /// A verified request always carries its signature: the auth
  /// server refuses (401) one whose signature headers can't be read
  /// back, rather than hand the hook nothing to check.
  #[test]
  fn missing_signatures_fail_closed() {
    use mogh_auth_server::{
      RequestAuthentication, middleware::accepted_signature,
    };
    let signed =
      RequestAuthentication::PublicKey(String::from("key"));
    let err =
      accepted_signature(&signed, &axum::http::HeaderMap::new())
        .err()
        .unwrap();
    assert_eq!(err.status, StatusCode::UNAUTHORIZED);
  }
}
