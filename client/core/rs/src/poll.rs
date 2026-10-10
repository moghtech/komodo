//! Polling an [Update] until it is complete.

use std::time::{Duration, Instant};

use anyhow::anyhow;
use bson::{doc, oid::ObjectId};
use reqwest::StatusCode;

use crate::{
  KomodoClient,
  api::read::{GetUpdate, ListUpdates},
  entities::update::{Update, UpdateListItem, UpdateStatus},
};

/// How long [KomodoClient::poll_update_until_complete] waits for an
/// Update to complete. Longer than executions take: it only keeps a
/// caller from waiting forever on an Update which never completes.
/// [KomodoClient::poll_update_until_complete_with_timeout] takes
/// another.
pub const DEFAULT_POLL_TIMEOUT: Duration =
  Duration::from_secs(24 * 60 * 60);

/// The wait before polling an Update still in progress again, doubled
/// after each such poll up to [MAX_POLL_INTERVAL]: a quick execution
/// is noticed quickly, and a long one costs Core one request every few
/// seconds (each api key request costs it a bcrypt verify).
const MIN_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// The most Updates one `ListUpdates` request asks for: Core answers
/// with at most 100 per page.
const UPDATES_PER_REQUEST: usize = 100;
/// The delay before retrying a failed poll, doubled after each
/// failure up to [MAX_RETRY_DELAY].
const MIN_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(15);
/// Polls failing for this long in a row (eg. Core is down) give up.
/// Long enough to ride out a restart of Core, which also completes
/// the Updates of the executions it was running.
const MAX_FAILING: Duration = Duration::from_secs(5 * 60);
/// How long a poll may take: less than the client's own request
/// timeout ([crate::DEFAULT_REQUEST_TIMEOUT]), so a stalled poll is
/// given up and retried sooner, and a custom reqwest client
/// ([KomodoClient::set_reqwest]) without a timeout can't hang it.
#[cfg(not(feature = "blocking"))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

impl KomodoClient {
  /// Poll an [Update] (returned by the `execute` calls) until its
  /// [UpdateStatus] is `Complete`, and then return it. Polls again
  /// after a second, then backs off to every 5 seconds while the
  /// Update is in progress. For the Updates of a batch execution,
  /// [Self::poll_updates_until_complete] polls them together.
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
    let update_id = update_id.into();
    let mut poll = UpdatePoll::new(
      format!("Update {update_id}"),
      timeout,
      Instant::now(),
    );
    loop {
      let request_timeout = poll.request_timeout(Instant::now());
      let res = tokio::time::timeout(
        request_timeout,
        self.read(GetUpdate {
          id: update_id.clone(),
        }),
      )
      .await
      .unwrap_or_else(|_| Err(PollTimedOut(request_timeout).into()))
      .map(complete);
      match poll.step(res, Instant::now()) {
        PollStep::Complete(update) => return Ok(update),
        PollStep::Again(delay) => tokio::time::sleep(delay).await,
        PollStep::Fail(e) => return Err(e),
      }
    }
  }

  /// Polls several Updates (eg. the ones of a batch execution) until
  /// each is complete, with one `ListUpdates` request a poll for all
  /// of them rather than a `GetUpdate` each: every request costs Core
  /// an api key check. Polls back off and retry like
  /// [Self::poll_update_until_complete_with_timeout].
  ///
  /// `on_update` gets each Update once it is complete (in the order
  /// they complete), or an error for one which the client can't read
  /// (eg. not found). The call fails when the polls do, or when not
  /// every Update is complete after `timeout`: the ones not given to
  /// `on_update` by then may still be running.
  #[cfg(not(feature = "blocking"))]
  pub async fn poll_updates_until_complete(
    &self,
    update_ids: &[String],
    timeout: Duration,
    mut on_update: impl FnMut(&str, anyhow::Result<UpdateListItem>),
  ) -> anyhow::Result<()> {
    let mut pending = update_object_ids(update_ids)?;
    let mut poll = UpdatePoll::new(
      format!("{} Updates", pending.len()),
      timeout,
      Instant::now(),
    );
    while !pending.is_empty() {
      let request_timeout = poll.request_timeout(Instant::now());
      let res = tokio::time::timeout(
        request_timeout,
        self.list_updates_by_id(&pending),
      )
      .await
      .unwrap_or_else(|_| Err(PollTimedOut(request_timeout).into()))
      .map(|updates| {
        report_complete(&mut pending, updates, &mut on_update)
      });
      match poll.step(res, Instant::now()) {
        PollStep::Complete(()) => return Ok(()),
        PollStep::Again(delay) => tokio::time::sleep(delay).await,
        PollStep::Fail(e) => return Err(e),
      }
    }
    Ok(())
  }

  /// The Updates with these ids which the client can read.
  #[cfg(not(feature = "blocking"))]
  async fn list_updates_by_id(
    &self,
    ids: &[ObjectId],
  ) -> anyhow::Result<Vec<UpdateListItem>> {
    let mut updates = Vec::new();
    for ids in ids.chunks(UPDATES_PER_REQUEST) {
      let res = self
        .read(ListUpdates {
          query: Some(doc! { "_id": { "$in": ids } }),
          page: 0,
        })
        .await?;
      updates.extend(res.updates);
    }
    Ok(updates)
  }

  /// Poll an [Update] (returned by the `execute` calls) until its
  /// [UpdateStatus] is `Complete`, and then return it. Polls again
  /// after a second, then backs off to every 5 seconds while the
  /// Update is in progress. For the Updates of a batch execution,
  /// [Self::poll_updates_until_complete] polls them together.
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
    let update_id = update_id.into();
    let mut poll = UpdatePoll::new(
      format!("Update {update_id}"),
      timeout,
      Instant::now(),
    );
    loop {
      // The client's requests time out
      // ([crate::DEFAULT_REQUEST_TIMEOUT]).
      let res = self
        .read(GetUpdate {
          id: update_id.clone(),
        })
        .map(complete);
      match poll.step(res, Instant::now()) {
        PollStep::Complete(update) => return Ok(update),
        PollStep::Again(delay) => std::thread::sleep(delay),
        PollStep::Fail(e) => return Err(e),
      }
    }
  }

  /// See the async [Self::poll_updates_until_complete].
  #[cfg(feature = "blocking")]
  pub fn poll_updates_until_complete(
    &self,
    update_ids: &[String],
    timeout: Duration,
    mut on_update: impl FnMut(&str, anyhow::Result<UpdateListItem>),
  ) -> anyhow::Result<()> {
    let mut pending = update_object_ids(update_ids)?;
    let mut poll = UpdatePoll::new(
      format!("{} Updates", pending.len()),
      timeout,
      Instant::now(),
    );
    while !pending.is_empty() {
      let res = self.list_updates_by_id(&pending).map(|updates| {
        report_complete(&mut pending, updates, &mut on_update)
      });
      match poll.step(res, Instant::now()) {
        PollStep::Complete(()) => return Ok(()),
        PollStep::Again(delay) => std::thread::sleep(delay),
        PollStep::Fail(e) => return Err(e),
      }
    }
    Ok(())
  }

  /// See the async [Self::list_updates_by_id].
  #[cfg(feature = "blocking")]
  fn list_updates_by_id(
    &self,
    ids: &[ObjectId],
  ) -> anyhow::Result<Vec<UpdateListItem>> {
    let mut updates = Vec::new();
    for ids in ids.chunks(UPDATES_PER_REQUEST) {
      let res = self.read(ListUpdates {
        query: Some(doc! { "_id": { "$in": ids } }),
        page: 0,
      })?;
      updates.extend(res.updates);
    }
    Ok(updates)
  }
}

/// The Update when it is complete.
fn complete(update: Update) -> Option<Update> {
  (update.status == UpdateStatus::Complete).then_some(update)
}

fn update_object_ids(
  ids: &[String],
) -> anyhow::Result<Vec<ObjectId>> {
  ids
    .iter()
    .map(|id| {
      ObjectId::parse_str(id)
        .map_err(|_| anyhow!("'{id}' is not an Update id"))
    })
    .collect()
}

/// Gives the complete Updates among `updates` to `on_update`, and an
/// error for each pending one Core didn't answer with (one the client
/// can't read: it would never show up). Removes both from `pending`.
/// `Some` when none is left.
fn report_complete(
  pending: &mut Vec<ObjectId>,
  updates: Vec<UpdateListItem>,
  on_update: &mut impl FnMut(&str, anyhow::Result<UpdateListItem>),
) -> Option<()> {
  pending.retain(|id| {
    let id = id.to_hex();
    match updates.iter().find(|update| update.id == id) {
      Some(update) if update.status == UpdateStatus::Complete => {
        on_update(&id, Ok(update.clone()));
        false
      }
      Some(_) => true,
      None => {
        on_update(
          &id,
          Err(anyhow!(
            "Update {id} is not found among the Updates this client can read"
          )),
        );
        false
      }
    }
  });
  pending.is_empty().then_some(())
}

/// Decides after each poll whether to return,
/// poll again (and when), or give up.
struct UpdatePoll {
  /// What is polled, eg. "Update <id>", for the errors.
  label: String,
  timeout: Duration,
  deadline: Instant,
  /// The wait before the next poll while in progress.
  interval: Duration,
  /// Since when polls fail, and the delay before the next retry.
  failing: Option<(Instant, Duration)>,
}

#[derive(Debug)]
enum PollStep<T> {
  Complete(T),
  Again(Duration),
  Fail(anyhow::Error),
}

impl UpdatePoll {
  fn new(
    label: String,
    timeout: Duration,
    now: Instant,
  ) -> UpdatePoll {
    UpdatePoll {
      label,
      timeout,
      deadline: now + timeout,
      interval: MIN_POLL_INTERVAL,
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

  /// `res`: the poll's answer, `Some` once complete.
  fn step<T>(
    &mut self,
    res: anyhow::Result<Option<T>>,
    now: Instant,
  ) -> PollStep<T> {
    let (delay, error) = match res {
      Ok(Some(complete)) => {
        return PollStep::Complete(complete);
      }
      Ok(None) => {
        self.failing = None;
        let delay = self.interval;
        self.interval = (self.interval * 2).min(MAX_POLL_INTERVAL);
        (delay, None)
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
            "Failed to poll {} for {MAX_FAILING:?}, stopped polling. The execution may still be running.",
            self.label
          )));
        }
        self.failing = Some((since, delay));
        (delay, Some(e))
      }
    };
    if now >= self.deadline {
      let message = format!(
        "{} did not complete within {:?}, stopped polling. The execution may still be running.",
        self.label, self.timeout
      );
      return PollStep::Fail(match error {
        Some(e) => e.context(message),
        None => anyhow!(message),
      });
    }
    let delay = delay.min(self.deadline - now);
    if let Some(e) = error {
      tracing::warn!(
        "Failed to poll {}, retrying in {delay:?} | {e:#}",
        self.label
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

  fn in_progress_update() -> Update {
    Update {
      status: UpdateStatus::InProgress,
      ..Default::default()
    }
  }

  fn completed_update() -> Update {
    Update {
      status: UpdateStatus::Complete,
      success: true,
      ..Default::default()
    }
  }

  fn in_progress() -> anyhow::Result<Option<Update>> {
    Ok(complete(in_progress_update()))
  }

  fn completed() -> anyhow::Result<Option<Update>> {
    Ok(complete(completed_update()))
  }

  /// An error answer, as the client gives it.
  fn status(status: StatusCode) -> anyhow::Result<Option<Update>> {
    Err(anyhow!("answer body").context(status))
  }

  fn again<T: std::fmt::Debug>(step: PollStep<T>) -> Duration {
    match step {
      PollStep::Again(delay) => delay,
      step => panic!("expected to poll again, got {step:?}"),
    }
  }

  fn fail<T: std::fmt::Debug>(step: PollStep<T>) -> String {
    match step {
      PollStep::Fail(e) => format!("{e:#}"),
      step => panic!("expected to fail, got {step:?}"),
    }
  }

  fn new_poll(start: Instant) -> UpdatePoll {
    UpdatePoll::new(
      String::from("Update id"),
      DEFAULT_POLL_TIMEOUT,
      start,
    )
  }

  /// The wait between polls grows while the Update is in progress
  /// (it was 500 ms throughout).
  #[test]
  fn polls_until_complete_backing_off() {
    let start = Instant::now();
    let mut poll = new_poll(start);
    let delays = [(); 5]
      .map(|_| again(poll.step(in_progress(), start)).as_secs());
    assert_eq!(delays, [1, 2, 4, 5, 5]);
    assert!(matches!(
      poll.step(completed(), start),
      PollStep::Complete(update) if update.success
    ));
  }

  #[test]
  fn transient_failures_are_retried_with_backoff() {
    let start = Instant::now();
    let mut poll = new_poll(start);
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
    assert_eq!(
      again(poll.step(in_progress(), start)),
      MIN_POLL_INTERVAL
    );
    assert_eq!(
      again(poll.step(status(StatusCode::BAD_GATEWAY), start)),
      MIN_RETRY_DELAY
    );
    let timed_out: anyhow::Result<Option<Update>> =
      Err(PollTimedOut(Duration::from_secs(30)).into());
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
      let mut poll = new_poll(start);
      assert!(
        fail(poll.step(status(code), start)).contains(code.as_str())
      );
    }
    // An error without an answer status, eg. a body which
    // doesn't parse, isn't retried either.
    let mut poll = new_poll(start);
    fail(poll.step::<Update>(Err(anyhow!("invalid json")), start));
  }

  #[test]
  fn polls_failing_too_long_give_up() {
    let start = Instant::now();
    let mut poll = new_poll(start);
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
      UpdatePoll::new(String::from("Update id"), timeout, start);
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
      poll.step(completed(), start + timeout),
      PollStep::Complete(_)
    ));
  }

  #[cfg(not(feature = "blocking"))]
  #[test]
  fn requests_end_by_the_deadline() {
    let start = Instant::now();
    let timeout = Duration::from_secs(10);
    let poll =
      UpdatePoll::new(String::from("Update id"), timeout, start);
    assert_eq!(poll.request_timeout(start), timeout);
    let poll = new_poll(start);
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
      (200, serde_json::to_string(&in_progress_update()).unwrap()),
      (200, serde_json::to_string(&completed_update()).unwrap()),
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

  fn list_item(
    id: &ObjectId,
    status: UpdateStatus,
  ) -> UpdateListItem {
    UpdateListItem {
      id: id.to_hex(),
      operation: Default::default(),
      start_ts: 0,
      success: status == UpdateStatus::Complete,
      username: String::new(),
      operator: String::new(),
      target: Default::default(),
      status,
      no_op: false,
      version: Default::default(),
      other_data: String::new(),
    }
  }

  #[test]
  fn batches_report_each_update_once() {
    let [a, b, c] = [(); 3].map(|_| ObjectId::new());
    let mut pending = vec![a, b, c];
    let mut reported = Vec::new();
    let mut on_update =
      |id: &str, res: anyhow::Result<UpdateListItem>| {
        reported.push((id.to_string(), res.is_ok()));
      };
    // `c` isn't readable: it would never show up.
    let done = report_complete(
      &mut pending,
      vec![
        list_item(&a, UpdateStatus::Complete),
        list_item(&b, UpdateStatus::InProgress),
      ],
      &mut on_update,
    );
    assert!(done.is_none());
    assert_eq!(pending, [b]);
    let done = report_complete(
      &mut pending,
      vec![list_item(&b, UpdateStatus::Complete)],
      &mut on_update,
    );
    assert!(done.is_some());
    assert_eq!(
      reported,
      [(a.to_hex(), true), (c.to_hex(), false), (b.to_hex(), true)]
    );
    assert!(update_object_ids(&[String::from("not-an-id")]).is_err());
  }

  /// A batch is followed with one `ListUpdates` a poll, not
  /// a `GetUpdate` each.
  #[cfg(not(feature = "blocking"))]
  #[tokio::test]
  async fn batches_are_polled_together() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let [a, b] = [(); 2].map(|_| ObjectId::new());
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address =
      format!("http://{}", listener.local_addr().unwrap());
    let answers = [
      vec![
        list_item(&a, UpdateStatus::Complete),
        list_item(&b, UpdateStatus::InProgress),
      ],
      vec![list_item(&b, UpdateStatus::Complete)],
    ];
    let server = tokio::spawn(async move {
      let mut requests = Vec::new();
      for updates in answers {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0u8; 8192];
        let read = socket.read(&mut request).await.unwrap();
        requests.push(
          String::from_utf8_lossy(&request[..read]).into_owned(),
        );
        let body = serde_json::json!({
          "updates": updates,
          "next_page": null
        })
        .to_string();
        let answer = format!(
          "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
          body.len()
        );
        socket.write_all(answer.as_bytes()).await.unwrap();
      }
      requests
    });
    let mut reported = Vec::new();
    KomodoClient::new(address, "key", "secret")
      .poll_updates_until_complete(
        &[a.to_hex(), b.to_hex()],
        Duration::from_secs(30),
        |id, res| {
          reported.push((id.to_string(), res.unwrap().success))
        },
      )
      .await
      .unwrap();
    assert_eq!(reported, [(a.to_hex(), true), (b.to_hex(), true)]);
    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
      requests
        .iter()
        .all(|request| request.contains("ListUpdates")
          && request.contains("$oid")),
      "{requests:?}"
    );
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
