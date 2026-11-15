use std::{
  collections::{HashMap, HashSet},
  sync::{Arc, Mutex, OnceLock},
  time::Duration,
};

use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::doc;
use interpolate::Interpolator;
use komodo_client::entities::{
  alert::{Alert, AlertDataVariant},
  alerter::*,
  komodo_timestamp,
};
use tokio::sync::{mpsc, oneshot};

use crate::{
  config::core_config,
  encryption::{self, ALERTER_ENDPOINT_URL},
  helpers::maintenance::is_in_maintenance,
  resource,
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use self::content::{AlertContent, Markup};

mod content;
mod discord;
mod ntfy;
mod pushover;
mod slack;

#[cfg(test)]
mod render_tests;

/// How long one request to an alert endpoint may take, all told.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long connecting to an alert endpoint may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How much of a failed answer's body is read into the send error.
/// The rest is never read: an endpoint answering an error with an
/// endless body would otherwise have Core buffer all it can download
/// in the request timeout (on every retry), then log it and write it
/// into an Update.
const ERROR_BODY_LIMIT: usize = 4 * 1024;

/// The http client every endpoint type sends with. reqwest sets no
/// timeouts by default: a send to an endpoint which accepts the
/// connection and never answers, or to a firewalled address which
/// drops the SYNs, would otherwise wait forever (or for the OS's TCP
/// timeouts).
///
/// It follows no redirects: webhook endpoints don't redirect, and
/// following them (as GET after a 301 / 302 / 303) would let an
/// endpoint url send Core's requests on to any other address, with
/// the answer read into the error. A redirect answer is a failed send
/// instead, which shows its status.
fn http_client() -> &'static reqwest::Client {
  static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
  CLIENT.get_or_init(|| {
    build_http_client(REQUEST_TIMEOUT, CONNECT_TIMEOUT)
  })
}

fn build_http_client(
  timeout: Duration,
  connect_timeout: Duration,
) -> reqwest::Client {
  reqwest::Client::builder()
    .timeout(timeout)
    .connect_timeout(connect_timeout)
    .redirect(reqwest::redirect::Policy::none())
    .build()
    .unwrap_or_else(|e| {
      // Only fails when the TLS backend can't be set up,
      // which the default client fails on the same way.
      error!(
        "Failed to build the alert http client with timeouts | {e:#}"
      );
      reqwest::Client::new()
    })
}

/// Sends the alerts to every enabled Alerter whose filters they
/// pass. Returns once the sends are queued: each Alerter's queue
/// sends them in the background ([queue_send]), so a slow or failing
/// endpoint never holds up the caller (eg. the monitoring loop, which
/// sends the alerts it opens and resolves on every tick, or a
/// scheduled run, which sends its alert before it starts).
pub async fn send_alerts(alerts: &[Alert]) {
  if alerts.is_empty() {
    return;
  }

  let Ok(alerters) = resource::list_all_resources_skipping_invalid::<
    Alerter,
  >(doc! { "config.enabled": true })
  .await
  .inspect_err(|e| {
    error!(
      "ERROR sending alerts | failed to get alerters from db | {e:#}"
    )
  }) else {
    return;
  };

  let ts = komodo_timestamp();
  // Each Alerter's share of the alerts, after its filters.
  let batches = alerters
    .iter()
    .filter_map(|alerter| {
      let alerts = alerts
        .iter()
        .filter(|alert| skip_reason(alerter, alert, ts).is_none())
        .cloned()
        .collect::<Vec<_>>();
      (!alerts.is_empty()).then_some((alerter, alerts))
    })
    .collect::<Vec<_>>();
  if batches.is_empty() {
    return;
  }

  // The urls may interpolate variables and secrets. Read once for
  // all the Alerters: each read decrypts every secret variable.
  let variables = match get_variables_and_secrets().await {
    Ok(variables) => variables,
    Err(e) => {
      error!(
        "ERROR sending alerts | failed to get variables and secrets | {e:#}"
      );
      return;
    }
  };

  for (alerter, alerts) in batches {
    match Destination::resolve(alerter, &variables) {
      Ok(destination) => {
        let destination = Arc::new(destination);
        for alert in alerts {
          queue_send(destination.clone(), alert, None);
        }
      }
      Err(e) => error!("{e:#}"),
    }
  }
}

/// How many alerts may wait in one Alerter's queue. Beyond that the
/// endpoint can't keep up (or keeps failing), and the newer alerts
/// are dropped, with an error log.
const QUEUE_CAPACITY: usize = 1_000;

/// An alert waiting in its Alerter's queue.
struct QueuedSend {
  destination: Arc<Destination>,
  alert: Alert,
  /// Gets the result, when the caller waits for it.
  result: Option<oneshot::Sender<anyhow::Result<()>>>,
}

type Queues = Mutex<HashMap<String, mpsc::Sender<QueuedSend>>>;

/// The send queue of each Alerter, by id.
fn queues() -> &'static Queues {
  static QUEUES: OnceLock<Queues> = OnceLock::new();
  QUEUES.get_or_init(Default::default)
}

/// Queues the alert on its Alerter's queue. A task per Alerter sends
/// its queue one alert at a time, in order, each with its retries
/// ([send_with_retries]). So a burst of alerts reaches an endpoint
/// paced by its answers, and a rate limited endpoint (429) holds the
/// alerts behind the limited one until its Retry-After, rather than
/// all of them hitting the limit at once and most being dropped.
///
/// The result goes to `result` when given, else a failure is logged.
fn queue_send(
  destination: Arc<Destination>,
  alert: Alert,
  result: Option<oneshot::Sender<anyhow::Result<()>>>,
) {
  let queue = {
    let mut queues = queues().lock().unwrap();
    match queues.get(&destination.alerter_id) {
      Some(queue) if !queue.is_closed() => queue.clone(),
      // None yet, or its task stopped with the runtime it ran on.
      _ => {
        let (queue, sends) = mpsc::channel(QUEUE_CAPACITY);
        tokio::spawn(run_queue(sends));
        queues.insert(destination.alerter_id.clone(), queue.clone());
        queue
      }
    }
  };
  let (
    QueuedSend {
      destination,
      result,
      ..
    },
    e,
  ) = match queue.try_send(QueuedSend {
    destination,
    alert,
    result,
  }) {
    Ok(()) => return,
    Err(mpsc::error::TrySendError::Full(send)) => (
      send,
      anyhow!(
        "{QUEUE_CAPACITY} alerts are already waiting to be sent, dropped this one"
      ),
    ),
    // Only as the runtime shuts down.
    Err(mpsc::error::TrySendError::Closed(send)) => {
      (send, anyhow!("The send queue has stopped"))
    }
  };
  let e = e.context(format!(
    "Failed to send alert to Alerter {}",
    destination.alerter_name
  ));
  match result {
    Some(result) => {
      let _ = result.send(Err(e));
    }
    None => error!("{e:#}"),
  }
}

/// Sends the queued alerts one at a time, until the queue is
/// dropped ([forget_alerter]).
async fn run_queue(mut sends: mpsc::Receiver<QueuedSend>) {
  while let Some(QueuedSend {
    destination,
    alert,
    result,
  }) = sends.recv().await
  {
    let res = send_with_retries(&destination, &alert).await;
    match result {
      // The caller may have stopped waiting.
      Some(result) => {
        if let Err(Err(e)) = result.send(res) {
          error!("{e:#}");
        }
      }
      None => {
        if let Err(e) = res {
          error!("{e:#}");
        }
      }
    }
  }
}

/// Drops the queue of a deleted Alerter. The alerts in it are still
/// sent, then its task ends.
pub fn forget_alerter(alerter_id: &str) {
  queues().lock().unwrap().remove(alerter_id);
}

/// Whether an alert was actually sent to an alerter,
/// or skipped by one of the alerter's filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSendResult {
  Sent,
  Skipped(&'static str),
}

/// Sends `alert` through `alerter`, retrying a failed send which is
/// worth retrying ([is_retryable]) before returning. The alert goes
/// through the Alerter's queue ([queue_send]) like the others, so it
/// waits for the alerts queued before it.
pub async fn send_alert_to_alerter(
  alerter: &Alerter,
  alert: &Alert,
) -> anyhow::Result<AlertSendResult> {
  if let Some(reason) =
    skip_reason(alerter, alert, komodo_timestamp())
  {
    return Ok(AlertSendResult::Skipped(reason));
  }
  let variables = get_variables_and_secrets()
    .await
    .context("Failed to get the variables and secrets")?;
  let destination = Destination::resolve(alerter, &variables)?;
  let (result, sent) = oneshot::channel();
  queue_send(Arc::new(destination), alert.clone(), Some(result));
  sent.await.with_context(|| {
    format!(
      "Failed to send alert to Alerter {} | the send queue stopped",
      alerter.name
    )
  })??;
  Ok(AlertSendResult::Sent)
}

/// How many times a send is attempted, see [send_with_retries].
const SEND_ATTEMPTS: u32 = 3;

/// The longest a send waits for its retry, whatever the endpoint's
/// Retry-After asks.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Sends with up to [SEND_ATTEMPTS] attempts, retrying the failures
/// worth retrying ([is_retryable]) after [retry_delay].
async fn send_with_retries(
  destination: &Destination,
  alert: &Alert,
) -> anyhow::Result<()> {
  let mut attempt = 1;
  loop {
    match destination.send(alert).await {
      Err(e) if attempt < SEND_ATTEMPTS && is_retryable(&e) => {
        let delay = retry_delay(&e, attempt);
        warn!("{e:#} | Retrying in {delay:?}");
        tokio::time::sleep(delay).await;
        attempt += 1;
      }
      res => return res,
    }
  }
}

/// The wait before the attempt after `attempt` failed with `e`: the
/// Retry-After of the response, up to [MAX_RETRY_AFTER], else a
/// growing delay: 2 seconds before the second attempt, 4 before the
/// third.
fn retry_delay(e: &anyhow::Error, attempt: u32) -> Duration {
  e.chain()
    .find_map(|e| e.downcast_ref::<SendStatusError>()?.retry_after)
    .map(|retry_after| retry_after.min(MAX_RETRY_AFTER))
    .unwrap_or(Duration::from_secs(1 << attempt))
}

/// The Retry-After of a response, as (whole or decimal) seconds. The
/// http-date form isn't read: the retry then waits the usual delay.
fn retry_after(
  headers: &reqwest::header::HeaderMap,
) -> Option<Duration> {
  let seconds = headers
    .get(reqwest::header::RETRY_AFTER)?
    .to_str()
    .ok()?
    .trim()
    .parse::<f64>()
    .ok()?;
  Duration::try_from_secs_f64(seconds).ok()
}

/// An alert endpoint answered with a failed status. Kept typed, so
/// the responses worth retrying can be told apart ([is_retryable]),
/// and their Retry-After honored ([retry_delay]).
#[derive(Debug)]
struct SendStatusError {
  status: u16,
  message: String,
  retry_after: Option<Duration>,
}

impl SendStatusError {
  fn error(
    status: impl Into<u16>,
    message: String,
    retry_after: Option<Duration>,
  ) -> anyhow::Error {
    anyhow::Error::new(SendStatusError {
      status: status.into(),
      message,
      retry_after,
    })
  }
}

impl std::fmt::Display for SendStatusError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.message)
  }
}

impl std::error::Error for SendStatusError {}

/// Whether a failed send is worth another attempt: the endpoint
/// was rate limited (429) or failed itself (5xx).
fn is_retryable(e: &anyhow::Error) -> bool {
  e.chain().any(|e| {
    e.downcast_ref::<SendStatusError>().is_some_and(|e| {
      e.status == 429 || (500..600).contains(&e.status)
    })
  })
}

/// Why the Alerter skips the alert, or None when it sends it.
fn skip_reason(
  alerter: &Alerter,
  alert: &Alert,
  ts: i64,
) -> Option<&'static str> {
  let alert_variant: AlertDataVariant = (&alert.data).into();

  // A test alert is sent whatever the Alerter's state and filters,
  // to check the endpoint: an Alerter can be set up and tested
  // before it is enabled, or during a maintenance window.
  if alert_variant == AlertDataVariant::Test {
    return None;
  }

  if !alerter.config.enabled {
    return Some("the Alerter is disabled");
  }

  if is_in_maintenance(&alerter.config.maintenance_windows, ts) {
    return Some("the Alerter is in a maintenance window");
  }

  // Don't send if alert type not configured on the alerter
  if !alerter.config.alert_types.is_empty()
    && !alerter.config.alert_types.contains(&alert_variant)
  {
    return Some(
      "the alert type is not in the Alerter's alert types",
    );
  }

  // Don't send if resource is in the blacklist
  if alerter.config.except_resources.contains(&alert.target) {
    return Some("the target resource is excluded by the Alerter");
  }

  // Don't send if whitelist configured and target is not included
  if !alerter.config.resources.is_empty()
    && !alerter.config.resources.contains(&alert.target)
  {
    return Some(
      "the target resource is not in the Alerter's resources",
    );
  }

  None
}

/// Where an Alerter sends: its endpoint type, and its url decrypted
/// with the variables and secrets interpolated.
struct Destination {
  alerter_id: String,
  alerter_name: String,
  kind: DestinationKind,
  url: EndpointUrl,
}

enum DestinationKind {
  Custom,
  Slack,
  Discord,
  Ntfy { email: Option<String> },
  Pushover,
}

impl Destination {
  fn resolve(
    alerter: &Alerter,
    variables: &VariablesAndSecrets,
  ) -> anyhow::Result<Destination> {
    let resolve = || {
      let (kind, url) = match &alerter.config.endpoint {
        AlerterEndpoint::Custom(CustomAlerterEndpoint { url }) => {
          (DestinationKind::Custom, url)
        }
        AlerterEndpoint::Slack(SlackAlerterEndpoint { url }) => {
          (DestinationKind::Slack, url)
        }
        AlerterEndpoint::Discord(DiscordAlerterEndpoint { url }) => {
          (DestinationKind::Discord, url)
        }
        AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, email }) => {
          (
            DestinationKind::Ntfy {
              email: email.clone(),
            },
            url,
          )
        }
        AlerterEndpoint::Pushover(PushoverAlerterEndpoint {
          url,
        }) => (DestinationKind::Pushover, url),
      };
      // The url is stored encrypted.
      let url =
        encryption::open(url, ALERTER_ENDPOINT_URL, &alerter.id)?;
      let url = EndpointUrl::interpolate_with(
        &url,
        &variables.variables,
        &variables.secrets,
      )?;
      anyhow::Ok(Destination {
        alerter_id: alerter.id.clone(),
        alerter_name: alerter.name.clone(),
        kind,
        url,
      })
    };
    resolve().with_context(|| {
      format!("Failed to send alert to Alerter {}", alerter.name)
    })
  }

  /// One attempt to send the alert.
  async fn send(&self, alert: &Alert) -> anyhow::Result<()> {
    let url = &self.url;
    let (res, kind) = match &self.kind {
      DestinationKind::Custom => {
        (send_custom_alert(url, alert).await, "Custom")
      }
      DestinationKind::Slack => {
        (slack::send_alert(url, alert).await, "Slack")
      }
      DestinationKind::Discord => {
        (discord::send_alert(url, alert).await, "Discord")
      }
      DestinationKind::Ntfy { email } => {
        (ntfy::send_alert(url, email.as_deref(), alert).await, "ntfy")
      }
      DestinationKind::Pushover => {
        (pushover::send_alert(url, alert).await, "Pushover")
      }
    };
    res.with_context(|| {
      format!(
        "Failed to send alert to {kind} Alerter {}",
        self.alerter_name
      )
    })
  }
}

/// What the alert says ([AlertContent::new]), linking to this Core.
/// None when there is nothing to send.
fn alert_content(alert: &Alert) -> Option<AlertContent> {
  AlertContent::new(alert, &core_config().host)
}

/// Sends the request to the endpoint at `url`, failing on a failed
/// status, which is kept typed ([SendStatusError]) for the retries.
/// The errors are logged and shown in Update logs, so they are
/// redacted ([EndpointUrl::redact]).
async fn send_request(
  url: &EndpointUrl,
  request: reqwest::RequestBuilder,
  destination: &str,
) -> anyhow::Result<()> {
  let mut response = request.send().await.map_err(|e| {
    url.sanitize_error(
      &format!("Error with request to {destination}"),
      e.without_url(),
    )
  })?;
  let status = response.status();
  if status.is_success() {
    debug!("alert sent to {destination} | {status}");
    return Ok(());
  }
  let retry_after = retry_after(response.headers());
  let text = match read_capped(&mut response, ERROR_BODY_LIMIT).await
  {
    Ok((body, cut)) => url.redact_body(&body, cut),
    Err(e) => format!(
      "{:#}",
      url.sanitize_error(
        "failed to get response text",
        e.without_url()
      )
    ),
  };
  Err(SendStatusError::error(
    status,
    format!(
      "Failed to send message to {destination} | {status} | {text}"
    ),
    retry_after,
  ))
}

/// Reads the response body up to `limit` bytes, then stops reading.
/// Whether the body was cut there.
async fn read_capped(
  response: &mut reqwest::Response,
  limit: usize,
) -> reqwest::Result<(Vec<u8>, bool)> {
  let mut body = Vec::new();
  while let Some(chunk) = response.chunk().await? {
    let room = limit - body.len();
    if chunk.len() > room {
      body.extend_from_slice(&chunk[..room]);
      return Ok((body, true));
    }
    body.extend_from_slice(&chunk);
  }
  Ok((body, false))
}

async fn send_custom_alert(
  url: &EndpointUrl,
  alert: &Alert,
) -> anyhow::Result<()> {
  let request = http_client().post(&url.interpolated).json(alert);
  send_request(url, request, "the custom endpoint").await
}

/// Shown in place of an alerter endpoint url.
const REDACTED_URL: &str = "<redacted url>";

/// An alerter endpoint url, decrypted and with the variables and
/// secrets interpolated.
///
/// The url is itself a secret (Slack / Discord webhook urls, ntfy
/// topics, Pushover tokens, custom urls with tokens), and http
/// client errors include the request url. Errors sending to it are
/// logged and shown in Update logs, so they must pass through
/// [EndpointUrl::sanitize_error] / [EndpointUrl::redact] first.
struct EndpointUrl {
  /// As configured (decrypted).
  raw: String,
  /// With the variables and secrets interpolated.
  interpolated: String,
  /// The interpolated secret values, and their names.
  secret_replacers: HashSet<(String, String)>,
}

impl EndpointUrl {
  fn interpolate_with(
    raw: &str,
    variables: &HashMap<String, String>,
    secrets: &HashMap<String, String>,
  ) -> anyhow::Result<Self> {
    let mut interpolated = raw.to_string();
    let mut interpolator =
      Interpolator::new(Some(variables), secrets);
    // The interpolation error includes the url.
    if let Err(e) = interpolator.interpolate_string(&mut interpolated)
    {
      return Err(anyhow!(
        "Failed to interpolate the endpoint url | {}",
        redact_urls(&format!("{e:#}"), &[raw])
      ));
    }
    Ok(EndpointUrl {
      raw: raw.to_string(),
      interpolated,
      secret_replacers: interpolator.secret_replacers,
    })
  }

  /// The text with the url and the interpolated secrets replaced.
  fn redact(&self, text: &str) -> String {
    let text = redact_urls(text, &[&self.raw, &self.interpolated]);
    command::replace_secrets(&text, &self.secret_replacers)
  }

  /// A failed answer's body, read up to [ERROR_BODY_LIMIT]
  /// ([read_capped]), redacted. A body `cut` there may end in the
  /// start of the url or of a secret, too short for [Self::redact] to
  /// find: so it also loses as many chars as the longest of them
  /// holds, which leaves no part of one.
  fn redact_body(&self, body: &[u8], cut: bool) -> String {
    let text = self.redact(&String::from_utf8_lossy(body));
    if !cut {
      return text;
    }
    let longest = url_targets(&[&self.raw, &self.interpolated])
      .iter()
      .map(String::len)
      .chain(
        self.secret_replacers.iter().map(|(value, _)| value.len()),
      )
      .max()
      .unwrap_or_default();
    let keep = text.chars().count().saturating_sub(longest);
    let mut text = text.chars().take(keep).collect::<String>();
    text.push_str(" ... (cut)");
    text
  }

  /// An error sending to the url, redacted, as
  /// `{context}: {error:?}`.
  fn sanitize_error(
    &self,
    context: &str,
    e: impl std::fmt::Debug,
  ) -> anyhow::Error {
    anyhow::Error::msg(format!(
      "{context}: {}",
      self.redact(&format!("{e:?}"))
    ))
  }
}

/// Replaces the urls in the text: as given, as url parsing normalizes
/// them (as http clients print them), and their path and query, which
/// may show up on their own (eg. echoed in a response body, or in
/// the url of a redirect from http to https).
fn redact_urls(text: &str, urls: &[&str]) -> String {
  let mut text = text.to_string();
  for target in url_targets(urls) {
    text = text.replace(&target, REDACTED_URL);
  }
  text
}

/// What [redact_urls] replaces, longest first.
fn url_targets(urls: &[&str]) -> Vec<String> {
  let mut targets = Vec::new();
  for url in urls {
    let url = url.trim();
    if url.is_empty() {
      continue;
    }
    targets.push(url.to_string());
    let Ok(parsed) = reqwest::Url::parse(url) else {
      continue;
    };
    targets.push(parsed.as_str().to_string());
    if parsed.path().len() > 1 {
      targets.push(parsed.path().to_string());
    }
    if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
      targets.push(query.to_string());
    }
  }
  // Longest first, so a url isn't left partly
  // replaced by one of its parts.
  targets.sort_by_key(|target| std::cmp::Reverse(target.len()));
  targets.dedup();
  targets
}

#[cfg(test)]
mod tests {
  use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
  };

  use komodo_client::entities::alert::AlertData;
  use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
  };

  use super::*;

  fn test_alert() -> Alert {
    Alert {
      data: AlertData::Test {
        id: String::from("alerter-id"),
        name: String::from("ops-alerts"),
      },
      ..Default::default()
    }
  }

  /// A Test alert checks the endpoint, so it passes a disabled
  /// Alerter and every filter, which other alerts don't.
  #[test]
  fn test_alert_passes_a_disabled_or_filtering_alerter() {
    use komodo_client::entities::ResourceTarget;
    let mut alerter = Alerter::default();
    alerter.config.enabled = false;
    alerter.config.alert_types = vec![AlertDataVariant::BuildFailed];
    alerter.config.resources =
      vec![ResourceTarget::Server(String::from("s1"))];
    let ts = komodo_timestamp();
    let other = Alert {
      data: AlertData::None {},
      ..Default::default()
    };

    assert_eq!(skip_reason(&alerter, &test_alert(), ts), None);
    assert_eq!(
      skip_reason(&alerter, &other, ts),
      Some("the Alerter is disabled")
    );

    alerter.config.enabled = true;
    assert_eq!(skip_reason(&alerter, &test_alert(), ts), None);
    assert_eq!(
      skip_reason(&alerter, &other, ts),
      Some("the alert type is not in the Alerter's alert types")
    );
  }

  /// A destination of its own Alerter (id), so its queue is too.
  fn destination(kind: DestinationKind, url: &str) -> Destination {
    Destination {
      alerter_id: uuid::Uuid::new_v4().to_string(),
      alerter_name: String::from("test"),
      kind,
      url: endpoint(url),
    }
  }

  /// Reads one http request (headers and body) off the socket.
  async fn read_request(socket: &mut TcpStream) -> String {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
      let n = socket.read(&mut chunk).await.unwrap();
      if n == 0 {
        break;
      }
      request.extend_from_slice(&chunk[..n]);
      let text = String::from_utf8_lossy(&request);
      let Some(end) = text.find("\r\n\r\n") else {
        continue;
      };
      let content_length = text[..end]
        .lines()
        .find_map(|line| {
          let (name, value) = line.split_once(':')?;
          name
            .eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<usize>().ok())?
        })
        .unwrap_or_default();
      if request.len() >= end + 4 + content_length {
        break;
      }
    }
    String::from_utf8_lossy(&request).into_owned()
  }

  /// An endpoint on localhost which answers one request with
  /// `response`. Returns its url, and the request it got.
  async fn endpoint_answering(
    response: &'static str,
  ) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    let request = tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      let request = read_request(&mut socket).await;
      socket.write_all(response.as_bytes()).await.unwrap();
      request
    });
    (url, request)
  }

  const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

  struct TestEndpoint {
    url: String,
    /// The requests, in the order they arrived.
    requests: Arc<Mutex<Vec<String>>>,
    /// The most requests it had in flight at once.
    max_in_flight: Arc<AtomicUsize>,
  }

  /// An endpoint on localhost answering each request, one connection
  /// per request, after `delay`, with the next of `responses`, then
  /// with [OK].
  async fn test_endpoint(
    responses: Vec<&'static str>,
    delay: Duration,
  ) -> TestEndpoint {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let responses = Arc::new(Mutex::new(responses.into_iter()));
    tokio::spawn({
      let requests = requests.clone();
      let max_in_flight = max_in_flight.clone();
      async move {
        loop {
          let (mut socket, _) = listener.accept().await.unwrap();
          let requests = requests.clone();
          let max_in_flight = max_in_flight.clone();
          let in_flight = in_flight.clone();
          let responses = responses.clone();
          tokio::spawn(async move {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            max_in_flight.fetch_max(now, Ordering::SeqCst);
            let request = read_request(&mut socket).await;
            requests.lock().unwrap().push(request);
            tokio::time::sleep(delay).await;
            let response =
              responses.lock().unwrap().next().unwrap_or(OK);
            // Before answering: the next request may follow at once.
            in_flight.fetch_sub(1, Ordering::SeqCst);
            socket.write_all(response.as_bytes()).await.unwrap();
          });
        }
      }
    });
    TestEndpoint {
      url,
      requests,
      max_in_flight,
    }
  }

  #[test]
  fn retry_after_is_read_and_capped() {
    let retry_after = |value: &str| {
      let mut headers = reqwest::header::HeaderMap::new();
      headers
        .insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
      super::retry_after(&headers)
    };
    assert_eq!(retry_after("1"), Some(Duration::from_secs(1)));
    assert_eq!(retry_after(" 30 "), Some(Duration::from_secs(30)));
    assert_eq!(retry_after("0.5"), Some(Duration::from_millis(500)));
    for unread in
      ["Wed, 21 Oct 2015 07:28:00 GMT", "-1", "1e300", "x"]
    {
      assert_eq!(retry_after(unread), None, "{unread}");
    }

    let limited = |retry_after| {
      SendStatusError::error(
        429u16,
        String::from("rate limited"),
        retry_after,
      )
      .context("Failed to send alert to Slack Alerter a")
    };
    assert_eq!(
      retry_delay(&limited(Some(Duration::from_secs(3))), 1),
      Duration::from_secs(3)
    );
    // Capped.
    assert_eq!(
      retry_delay(&limited(Some(Duration::from_secs(600))), 1),
      MAX_RETRY_AFTER
    );
    // Without one, the growing delay.
    assert_eq!(
      retry_delay(&limited(None), 1),
      Duration::from_secs(2)
    );
    assert_eq!(
      retry_delay(&limited(None), 2),
      Duration::from_secs(4)
    );
  }

  #[tokio::test]
  async fn a_rate_limited_send_waits_for_its_retry_after() {
    let endpoint = test_endpoint(
      vec![
        "HTTP/1.1 429 Too Many Requests\r\nretry-after: 1\r\n\
        content-length: 0\r\nconnection: close\r\n\r\n",
      ],
      Duration::ZERO,
    )
    .await;
    let started = Instant::now();
    send_with_retries(
      &destination(DestinationKind::Slack, &endpoint.url),
      &test_alert(),
    )
    .await
    .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(endpoint.requests.lock().unwrap().len(), 2);
    // The Retry-After (1 s), not the usual 2 s delay.
    assert!(
      elapsed >= Duration::from_millis(900)
        && elapsed < Duration::from_millis(1900),
      "{elapsed:?}"
    );
  }

  #[tokio::test]
  async fn an_alerters_queue_sends_one_at_a_time_in_order() {
    let endpoint =
      test_endpoint(Vec::new(), Duration::from_millis(100)).await;
    let destination =
      Arc::new(destination(DestinationKind::Custom, &endpoint.url));
    let mut sent = Vec::new();
    for ts in 1..=3 {
      let (result, done) = oneshot::channel();
      queue_send(
        destination.clone(),
        Alert { ts, ..test_alert() },
        Some(result),
      );
      sent.push(done);
    }
    for done in sent {
      done.await.unwrap().unwrap();
    }
    assert_eq!(endpoint.max_in_flight.load(Ordering::SeqCst), 1);
    let order = endpoint
      .requests
      .lock()
      .unwrap()
      .iter()
      .map(|request| {
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        serde_json::from_str::<serde_json::Value>(body).unwrap()["ts"]
          .clone()
      })
      .collect::<Vec<_>>();
    assert_eq!(order, [1, 2, 3]);
  }

  #[tokio::test]
  async fn a_full_queue_drops_the_newer_alerts() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    // Takes the first send and never answers it.
    let _endpoint = tokio::spawn(async move {
      let (socket, _) = listener.accept().await.unwrap();
      tokio::time::sleep(Duration::from_secs(60)).await;
      drop(socket);
    });
    let destination =
      Arc::new(destination(DestinationKind::Custom, &url));
    let (result, first) = oneshot::channel();
    queue_send(destination.clone(), test_alert(), Some(result));
    // Wait for the first to be taken off the queue (in flight).
    while queues()
      .lock()
      .unwrap()
      .get(&destination.alerter_id)
      .unwrap()
      .capacity()
      < QUEUE_CAPACITY
    {
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for _ in 0..QUEUE_CAPACITY {
      queue_send(destination.clone(), test_alert(), None);
    }
    let (result, dropped) = oneshot::channel();
    queue_send(destination.clone(), test_alert(), Some(result));
    let e = dropped.await.unwrap().unwrap_err();
    assert!(format!("{e:#}").contains("dropped this one"), "{e:#}");
    drop(first);
  }

  #[tokio::test]
  async fn a_silent_endpoint_times_out() {
    assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(10));
    assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(5));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    // Accepts the connection, and never answers.
    let _endpoint = tokio::spawn(async move {
      let (socket, _) = listener.accept().await.unwrap();
      tokio::time::sleep(Duration::from_secs(60)).await;
      drop(socket);
    });
    let client = build_http_client(
      Duration::from_millis(200),
      Duration::from_millis(200),
    );
    let started = Instant::now();
    let e = client.post(&url).send().await.unwrap_err();
    assert!(e.is_timeout(), "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
  }

  /// K4-3: a redirect is a failed send, which shows its status, and
  /// is never followed.
  #[tokio::test]
  async fn redirects_are_not_followed() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let location =
      format!("http://{}/internal", elsewhere.local_addr().unwrap());
    for status in [
      "301 Moved Permanently",
      "302 Found",
      "307 Temporary Redirect",
    ] {
      let response: &'static str = format!(
        "HTTP/1.1 {status}\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
      )
      .leak();
      let (url, request) = endpoint_answering(response).await;
      let e = destination(DestinationKind::Custom, &url)
        .send(&test_alert())
        .await
        .unwrap_err();
      let message = format!("{e:#}");
      assert!(message.contains(status), "{message}");
      assert!(!is_retryable(&e), "{message}");
      request.await.unwrap();
    }
    assert!(
      tokio::time::timeout(
        Duration::from_millis(200),
        elsewhere.accept()
      )
      .await
      .is_err(),
      "a redirect was followed"
    );
  }

  /// K4-3: an error answer's body is read up to 4 KiB, then the read
  /// stops, also when the body never ends.
  #[tokio::test]
  async fn long_error_bodies_are_cut() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    let endpoint = tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      read_request(&mut socket).await;
      socket
        .write_all(
          b"HTTP/1.1 500 Internal Server Error\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();
      // Endless, until the client stops reading.
      let chunk = [b'x'; 16 * 1024];
      let mut sent = 0usize;
      while socket.write_all(&chunk).await.is_ok() {
        sent += chunk.len();
        if sent > 512 * 1024 * 1024 {
          panic!("the client kept reading");
        }
      }
    });
    let started = Instant::now();
    let e = destination(DestinationKind::Custom, &url)
      .send(&test_alert())
      .await
      .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    let message = format!("{e:#}");
    assert!(message.contains("500 Internal Server Error"));
    assert!(message.ends_with(" ... (cut)"), "{}", &message[..200]);
    assert!(
      message.len() < ERROR_BODY_LIMIT + 200,
      "{}",
      message.len()
    );
    tokio::time::timeout(Duration::from_secs(5), endpoint)
      .await
      .expect("the client never stopped reading")
      .unwrap();
  }

  /// A body cut in the middle of the url (eg. echoed back) keeps no
  /// part of it: the redaction can't find a partial url.
  #[test]
  fn cut_error_bodies_keep_no_part_of_the_url() {
    let url = endpoint(RAW);
    let a = "a".repeat(100);
    let b = "b".repeat(3_000);
    // The read stopped in the url's secret.
    assert_eq!(&RAW[44..50], "/XXSEC");
    let read = format!("{a} {RAW} {b} {}", &RAW[..50]);
    let text = url.redact_body(read.as_bytes(), true);
    no_secret(&text);
    assert!(!text.contains("https://hooks"), "{text}");
    assert!(!text.contains("XXSE"), "{text}");
    // The url in full earlier in the body is redacted.
    assert!(text.starts_with(&format!("{a} {REDACTED_URL} bbb")));
    assert!(text.ends_with(" ... (cut)"));
    // Not cut: only redacted.
    let read = format!("{a} {RAW} {b}");
    assert_eq!(
      url.redact_body(read.as_bytes(), false),
      format!("{a} {REDACTED_URL} {b}")
    );
  }

  #[tokio::test]
  async fn sends_do_not_wait_for_the_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
      format!("http://{}/hook", listener.local_addr().unwrap());
    // Returns at once (it isn't async), while the endpoint
    // takes the request below and never answers.
    queue_send(
      Arc::new(destination(DestinationKind::Custom, &url)),
      test_alert(),
      None,
    );
    let (mut socket, _) =
      tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("the send should reach the endpoint")
        .unwrap();
    let request = read_request(&mut socket).await;
    assert!(request.starts_with("POST /hook"), "{request}");
  }

  #[tokio::test]
  async fn discord_pings_nobody() {
    let (url, request) = endpoint_answering(
      "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n",
    )
    .await;
    destination(DestinationKind::Discord, &url)
      .send(&test_alert())
      .await
      .unwrap();
    let request = request.await.unwrap();
    assert!(
      request.contains(r#""allowed_mentions":{"parse":[]}"#),
      "{request}"
    );
  }

  #[tokio::test]
  async fn failed_statuses_stay_typed_for_the_retries() {
    let kinds = || {
      [
        DestinationKind::Custom,
        DestinationKind::Slack,
        DestinationKind::Discord,
        DestinationKind::Ntfy { email: None },
        DestinationKind::Pushover,
      ]
    };
    for (status, retry) in [
      ("503 Service Unavailable", true),
      ("400 Bad Request", false),
    ] {
      for kind in kinds() {
        let response: &'static str = format!(
          "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        )
        .leak();
        let (url, request) = endpoint_answering(response).await;
        let e = destination(kind, &url)
          .send(&test_alert())
          .await
          .unwrap_err();
        assert_eq!(is_retryable(&e), retry, "{e:#}");
        request.await.unwrap();
      }
    }
  }

  #[test]
  fn only_rate_limits_and_server_errors_are_retried() {
    for (status, retry) in [
      (429u16, true),
      (500, true),
      (503, true),
      (400, false),
      (404, false),
    ] {
      let e =
        SendStatusError::error(status, String::from("failed"), None)
          .context("Failed to send alert to Slack Alerter a");
      assert_eq!(is_retryable(&e), retry, "{status}");
    }
    // A failed request without a response, eg. a bad url.
    assert!(!is_retryable(&anyhow!("Failed to send message")));
  }

  const RAW: &str = "https://hooks.example.com/services/T000/B000/XXSECRETXX?token=hunter2";

  fn no_secret(text: &str) {
    for secret in ["XXSECRETXX", "hunter2", "tok3n"] {
      assert!(!text.contains(secret), "{secret} in: {text}");
    }
  }

  fn endpoint(raw: &str) -> EndpointUrl {
    EndpointUrl::interpolate_with(
      raw,
      &HashMap::new(),
      &HashMap::new(),
    )
    .unwrap()
  }

  /// A reqwest error which carries the url, without any network.
  async fn reqwest_error(url: &str) -> reqwest::Error {
    let url = url.replacen("https://", "ftp://", 1);
    reqwest::Client::new().post(url).send().await.unwrap_err()
  }

  #[tokio::test]
  async fn send_errors_do_not_include_the_url() {
    let url = endpoint(RAW);

    // reqwest puts the url in its errors.
    let e = reqwest_error(&url.interpolated).await;
    assert!(format!("{e} {e:?}").contains("XXSECRETXX"));

    // Stripped where the reqwest error is at hand.
    let e = reqwest_error(&url.interpolated).await.without_url();
    no_secret(&format!("{e} {e:?}"));

    // Redacted as text otherwise (eg. the Slack client).
    let e =
      anyhow::Error::from(reqwest_error(&url.interpolated).await)
        .context("Failed to send message");
    let e = url.sanitize_error("Error with request to Slack", e);
    let message = format!("{e:#}");
    no_secret(&message);
    assert!(message.contains(REDACTED_URL), "{message}");
  }

  #[test]
  fn url_forms_are_redacted() {
    let url = endpoint(RAW);
    // Echoed in a response body, or redirected to https.
    for text in [
      "Cannot POST /services/T000/B000/XXSECRETXX",
      "invalid query token=hunter2",
      "error following redirect for url \
      (https://other.example.com/services/T000/B000/XXSECRETXX)",
    ] {
      no_secret(&url.redact(text));
    }
    // As url parsing normalizes it.
    assert_eq!(
      redact_urls(
        "error sending request for url (https://ntfy.example.com/)",
        &["HTTPS://NTFY.example.com"],
      ),
      "error sending request for url (<redacted url>)"
    );
    // Other text is left alone.
    assert_eq!(url.redact("status 404"), "status 404");
    assert_eq!(redact_urls("text", &["", "  "]), "text");
  }

  #[test]
  fn interpolated_secrets_are_redacted() {
    let secrets = HashMap::from([(
      String::from("SLACK_TOKEN"),
      String::from("tok3n"),
    )]);
    let raw = "https://hooks.example.com/[[SLACK_TOKEN]]";
    let url =
      EndpointUrl::interpolate_with(raw, &HashMap::new(), &secrets)
        .unwrap();
    assert_eq!(url.interpolated, "https://hooks.example.com/tok3n");
    let text = url.redact(&format!(
      "for url ({}) | echoed: tok3n",
      url.interpolated
    ));
    no_secret(&text);
    assert!(text.contains("<SLACK_TOKEN>"), "{text}");
  }

  #[test]
  fn interpolation_errors_do_not_include_the_url() {
    let raw = "https://hooks.example.com/XXSECRETXX[[[[oops";
    let Err(e) = EndpointUrl::interpolate_with(
      raw,
      &HashMap::new(),
      &HashMap::new(),
    ) else {
      panic!("interpolation should fail");
    };
    no_secret(&format!("{e:#}"));
  }
}
