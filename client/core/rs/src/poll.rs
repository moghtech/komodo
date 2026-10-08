//! Polling an [Update] until it is complete.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use reqwest::StatusCode;

use crate::{
  KomodoClient,
  api::read::GetUpdate,
  entities::update::{Update, UpdateStatus},
};

/// How long [KomodoClient::poll_update_until_complete] waits for an
/// Update to complete. Longer than executions take: it only keeps a
/// caller from waiting forever on an Update which never completes.
/// [KomodoClient::poll_update_until_complete_with_timeout] takes
/// another.
pub const DEFAULT_POLL_TIMEOUT: Duration =
  Duration::from_secs(24 * 60 * 60);

/// The time between polls of an Update in progress.
const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// The delay before retrying a failed poll, doubled after each
/// failure up to [MAX_RETRY_DELAY].
const MIN_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15);
/// Polls failing for this long in a row (eg. Core is down) give up.
/// Long enough to ride out a restart of Core, which also completes
/// the Updates of the executions it was running.
const MAX_FAILING: Duration = Duration::from_secs(5 * 60);
/// How long a poll may take, as the default async reqwest client
/// has no timeout: a stalled connection would hang the poll.
#[cfg(not(feature = "blocking"))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

impl KomodoClient {
  /// Poll an [Update] (returned by the `execute` calls) until its
  /// [UpdateStatus] is `Complete`, and then return it.
  ///
  /// A failed poll which may succeed later (Core, or a proxy in front
  /// of it, unreachable, restarting, or answering 5xx / 408 / 429) is
  /// retried with backoff, for up to 5 minutes in a row. Any other
  /// failed poll (eg. a 4xx) returns the error at once. Gives up
  /// after [DEFAULT_POLL_TIMEOUT], see
  /// [Self::poll_update_until_complete_with_timeout] for another.
  #[cfg(not(feature = "blocking"))]
  pub async fn poll_update_until_complete(
    &self,
    update_id: impl Into<String>,
  ) -> anyhow::Result<Update> {
    self
      .poll_update_until_complete_with_timeout(
        update_id,
        DEFAULT_POLL_TIMEOUT,
      )
      .await
  }

  /// [Self::poll_update_until_complete], giving up with an error
  /// when the Update isn't complete after `timeout`. The execution
  /// keeps running on Core.
  #[cfg(not(feature = "blocking"))]
  pub async fn poll_update_until_complete_with_timeout(
    &self,
    update_id: impl Into<String>,
    timeout: Duration,
  ) -> anyhow::Result<Update> {
    let mut poll =
      UpdatePoll::new(update_id.into(), timeout, Instant::now());
    loop {
      let request_timeout = poll.request_timeout(Instant::now());
      let res = tokio::time::timeout(
        request_timeout,
        self.read(GetUpdate {
          id: poll.update_id.clone(),
        }),
      )
      .await
      .unwrap_or_else(|_| Err(PollTimedOut(request_timeout).into()));
      match poll.step(res, Instant::now()) {
        PollStep::Complete(update) => return Ok(*update),
        PollStep::Again(delay) => tokio::time::sleep(delay).await,
        PollStep::Fail(e) => return Err(e),
      }
    }
  }

  /// Poll an [Update] (returned by the `execute` calls) until its
  /// [UpdateStatus] is `Complete`, and then return it.
  ///
  /// A failed poll which may succeed later (Core, or a proxy in front
  /// of it, unreachable, restarting, or answering 5xx / 408 / 429) is
  /// retried with backoff, for up to 5 minutes in a row. Any other
  /// failed poll (eg. a 4xx) returns the error at once. Gives up
  /// after [DEFAULT_POLL_TIMEOUT], see
  /// [Self::poll_update_until_complete_with_timeout] for another.
  #[cfg(feature = "blocking")]
  pub fn poll_update_until_complete(
    &self,
    update_id: impl Into<String>,
  ) -> anyhow::Result<Update> {
    self.poll_update_until_complete_with_timeout(
      update_id,
      DEFAULT_POLL_TIMEOUT,
    )
  }

  /// [Self::poll_update_until_complete], giving up with an error
  /// when the Update isn't complete after `timeout`. The execution
  /// keeps running on Core.
  #[cfg(feature = "blocking")]
  pub fn poll_update_until_complete_with_timeout(
    &self,
    update_id: impl Into<String>,
    timeout: Duration,
  ) -> anyhow::Result<Update> {
    let mut poll =
      UpdatePoll::new(update_id.into(), timeout, Instant::now());
    loop {
      // The default blocking reqwest client times requests out.
      let res = self.read(GetUpdate {
        id: poll.update_id.clone(),
      });
      match poll.step(res, Instant::now()) {
        PollStep::Complete(update) => return Ok(*update),
        PollStep::Again(delay) => std::thread::sleep(delay),
        PollStep::Fail(e) => return Err(e),
      }
    }
  }
}

/// Decides after each poll whether to return,
/// poll again (and when), or give up.
struct UpdatePoll {
  update_id: String,
  timeout: Duration,
  deadline: Instant,
  /// Since when polls fail, and the delay before the next retry.
  failing: Option<(Instant, Duration)>,
}

#[derive(Debug)]
enum PollStep {
  Complete(Box<Update>),
  Again(Duration),
  Fail(anyhow::Error),
}

impl UpdatePoll {
  fn new(
    update_id: String,
    timeout: Duration,
    now: Instant,
  ) -> UpdatePoll {
    UpdatePoll {
      update_id,
      timeout,
      deadline: now + timeout,
      failing: None,
    }
  }

  /// How long the next poll may take: not (much) past the deadline.
  #[cfg(not(feature = "blocking"))]
  fn request_timeout(&self, now: Instant) -> Duration {
    REQUEST_TIMEOUT
      .min(self.deadline.saturating_duration_since(now))
      // The last poll, at the deadline, still gets an answer.
      .max(Duration::from_secs(1))
  }

  fn step(
    &mut self,
    res: anyhow::Result<Update>,
    now: Instant,
  ) -> PollStep {
    let (delay, error) = match res {
      Ok(update) if update.status == UpdateStatus::Complete => {
        return PollStep::Complete(Box::new(update));
      }
      Ok(_) => {
        self.failing = None;
        (POLL_INTERVAL, None)
      }
      Err(e) if !is_transient(&e) => return PollStep::Fail(e),
      Err(e) => {
        let (since, delay) = match self.failing {
          Some((since, delay)) => {
            (since, (delay * 2).min(MAX_RETRY_DELAY))
          }
          None => (now, MIN_RETRY_DELAY),
        };
        if now.duration_since(since) >= MAX_FAILING {
          return PollStep::Fail(e.context(format!(
            "Failed to poll Update {} for {MAX_FAILING:?}, stopped polling. The execution may still be running.",
            self.update_id
          )));
        }
        self.failing = Some((since, delay));
        (delay, Some(e))
      }
    };
    if now >= self.deadline {
      let message = format!(
        "Update {} did not complete within {:?}, stopped polling. The execution may still be running.",
        self.update_id, self.timeout
      );
      return PollStep::Fail(match error {
        Some(e) => e.context(message),
        None => anyhow!(message),
      });
    }
    let delay = delay.min(self.deadline - now);
    if let Some(e) = error {
      tracing::warn!(
        "Failed to poll Update {}, retrying in {delay:?} | {e:#}",
        self.update_id
      );
    }
    PollStep::Again(delay)
  }
}

/// A poll which got no answer within the time it was given.
#[derive(Debug)]
struct PollTimedOut(Duration);

impl std::fmt::Display for PollTimedOut {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "Got no answer from Komodo Core within {:?}", self.0)
  }
}

impl std::error::Error for PollTimedOut {}

/// Whether a failed poll may succeed when sent again: no answer
/// (Core unreachable, a dropped connection), or Core (or a proxy in
/// front of it) failing or busy rather than refusing the request.
fn is_transient(e: &anyhow::Error) -> bool {
  if e.is::<PollTimedOut>() {
    return true;
  }
  // The request never got an answer, or the body was cut off.
  // Only one which couldn't be built won't succeed later.
  if let Some(e) = e.downcast_ref::<reqwest::Error>() {
    return !e.is_builder() && !e.is_redirect();
  }
  // The client adds the status of every answer to its errors.
  e.downcast_ref::<StatusCode>().is_some_and(|status| {
    status.is_server_error()
      || *status == StatusCode::TOO_MANY_REQUESTS
      || *status == StatusCode::REQUEST_TIMEOUT
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn in_progress() -> anyhow::Result<Update> {
    Ok(Update {
      status: UpdateStatus::InProgress,
      ..Default::default()
    })
  }

  fn complete() -> anyhow::Result<Update> {
    Ok(Update {
      status: UpdateStatus::Complete,
      success: true,
      ..Default::default()
    })
  }

  /// An error answer, as the client gives it.
  fn status(status: StatusCode) -> anyhow::Result<Update> {
    Err(anyhow!("answer body").context(status))
  }

  fn again(step: PollStep) -> Duration {
    match step {
      PollStep::Again(delay) => delay,
      step => panic!("expected to poll again, got {step:?}"),
    }
  }

  fn fail(step: PollStep) -> String {
    match step {
      PollStep::Fail(e) => format!("{e:#}"),
      step => panic!("expected to fail, got {step:?}"),
    }
  }

  #[test]
  fn polls_until_complete() {
    let start = Instant::now();
    let mut poll = UpdatePoll::new(
      String::from("id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    );
    assert_eq!(again(poll.step(in_progress(), start)), POLL_INTERVAL);
    assert!(matches!(
      poll.step(complete(), start),
      PollStep::Complete(update) if update.success
    ));
  }

  #[test]
  fn transient_failures_are_retried_with_backoff() {
    let start = Instant::now();
    let mut poll = UpdatePoll::new(
      String::from("id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    );
    let delays = [
      StatusCode::BAD_GATEWAY,
      StatusCode::SERVICE_UNAVAILABLE,
      StatusCode::TOO_MANY_REQUESTS,
      StatusCode::INTERNAL_SERVER_ERROR,
      StatusCode::GATEWAY_TIMEOUT,
      StatusCode::BAD_GATEWAY,
    ]
    .map(|code| again(poll.step(status(code), start)).as_secs());
    assert_eq!(delays, [1, 2, 4, 8, 15, 15]);
    // An answer ends the backoff.
    assert_eq!(again(poll.step(in_progress(), start)), POLL_INTERVAL);
    assert_eq!(
      again(poll.step(status(StatusCode::BAD_GATEWAY), start)),
      MIN_RETRY_DELAY
    );
    let timed_out = Err(PollTimedOut(Duration::from_secs(30)).into());
    assert_eq!(again(poll.step(timed_out, start)).as_secs(), 2);
  }

  #[test]
  fn refused_polls_fail_at_once() {
    let start = Instant::now();
    for code in [
      StatusCode::BAD_REQUEST,
      StatusCode::UNAUTHORIZED,
      StatusCode::FORBIDDEN,
      StatusCode::NOT_FOUND,
    ] {
      let mut poll = UpdatePoll::new(
        String::from("id"),
        DEFAULT_POLL_TIMEOUT,
        start,
      );
      assert!(
        fail(poll.step(status(code), start)).contains(code.as_str())
      );
    }
    // An error without an answer status, eg. a body which
    // doesn't parse, isn't retried either.
    let mut poll = UpdatePoll::new(
      String::from("id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    );
    fail(poll.step(Err(anyhow!("invalid json")), start));
  }

  #[test]
  fn polls_failing_too_long_give_up() {
    let start = Instant::now();
    let mut poll = UpdatePoll::new(
      String::from("id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    );
    again(poll.step(status(StatusCode::BAD_GATEWAY), start));
    again(poll.step(
      status(StatusCode::BAD_GATEWAY),
      start + MAX_FAILING - Duration::from_secs(1),
    ));
    let e = fail(
      poll.step(status(StatusCode::BAD_GATEWAY), start + MAX_FAILING),
    );
    assert!(e.contains("Failed to poll Update id"), "{e}");
    assert!(e.contains("502"), "{e}");
  }

  #[test]
  fn gives_up_at_the_deadline() {
    let start = Instant::now();
    let timeout = Duration::from_secs(10);
    let mut poll =
      UpdatePoll::new(String::from("id"), timeout, start);
    // The wait never goes past the deadline.
    let near_deadline = start + timeout - Duration::from_millis(100);
    assert_eq!(
      again(poll.step(in_progress(), near_deadline)),
      Duration::from_millis(100)
    );
    let e = fail(poll.step(in_progress(), start + timeout));
    assert!(e.contains("did not complete within 10s"), "{e}");
    // Complete at the deadline still counts.
    assert!(matches!(
      poll.step(complete(), start + timeout),
      PollStep::Complete(_)
    ));
  }

  #[cfg(not(feature = "blocking"))]
  #[test]
  fn requests_end_by_the_deadline() {
    let start = Instant::now();
    let timeout = Duration::from_secs(10);
    let poll = UpdatePoll::new(String::from("id"), timeout, start);
    assert_eq!(poll.request_timeout(start), timeout);
    let poll = UpdatePoll::new(
      String::from("id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    );
    assert_eq!(poll.request_timeout(start), REQUEST_TIMEOUT);
    // The last poll, at the deadline, still gets some time.
    assert_eq!(
      poll.request_timeout(start + DEFAULT_POLL_TIMEOUT),
      Duration::from_secs(1)
    );
  }

  /// Reads one http request (headers and body).
  #[cfg(not(feature = "blocking"))]
  async fn read_request(socket: &mut tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt;
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
      let read = socket.read(&mut chunk).await.unwrap();
      if read == 0 {
        return;
      }
      request.extend_from_slice(&chunk[..read]);
      let Some(end) =
        request.windows(4).position(|window| window == b"\r\n\r\n")
      else {
        continue;
      };
      let headers =
        String::from_utf8_lossy(&request[..end]).to_lowercase();
      let body_len = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(|len| len.trim().parse::<usize>().unwrap())
        .unwrap_or_default();
      if request.len() >= end + 4 + body_len {
        return;
      }
    }
  }

  /// A proxy in front of Core answering one poll with 502
  /// doesn't end the poll.
  #[cfg(not(feature = "blocking"))]
  #[tokio::test]
  async fn retries_a_failed_poll_until_complete() {
    use tokio::io::AsyncWriteExt;
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address =
      format!("http://{}", listener.local_addr().unwrap());
    let answers = [
      (502, String::from("<html>Bad Gateway</html>")),
      (200, serde_json::to_string(&in_progress().unwrap()).unwrap()),
      (200, serde_json::to_string(&complete().unwrap()).unwrap()),
    ];
    let server = tokio::spawn(async move {
      for (status, body) in answers {
        let (mut socket, _) = listener.accept().await.unwrap();
        read_request(&mut socket).await;
        let answer = format!(
          "HTTP/1.1 {status} Status\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
          body.len()
        );
        socket.write_all(answer.as_bytes()).await.unwrap();
      }
    });
    let update = KomodoClient::new(address, "key", "secret")
      .poll_update_until_complete_with_timeout(
        "id",
        Duration::from_secs(30),
      )
      .await
      .unwrap();
    assert!(update.success);
    server.await.unwrap();
  }

  #[tokio::test]
  async fn transport_errors_are_transient() {
    // Nothing listens on port 1.
    let refused = reqwest::Client::new()
      .get("http://127.0.0.1:1")
      .send()
      .await
      .map(|_| ())
      .map_err(|e| {
        anyhow::Error::from(e).context("failed to reach Komodo API")
      })
      .unwrap_err();
    assert!(is_transient(&refused), "{refused:#}");
    let invalid = reqwest::Client::new()
      .get("not a url")
      .send()
      .await
      .map(|_| ())
      .map_err(anyhow::Error::from)
      .unwrap_err();
    assert!(!is_transient(&invalid), "{invalid:#}");
  }
}
