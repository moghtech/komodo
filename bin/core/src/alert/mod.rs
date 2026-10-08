use std::{
  collections::{HashMap, HashSet},
  time::Duration,
};

use anyhow::{Context, anyhow};
use database::mungos::{find::find_collect, mongodb::bson::doc};
use futures_util::future::join_all;
use interpolate::Interpolator;
use komodo_client::entities::{
  alert::{Alert, AlertDataVariant},
  alerter::*,
  komodo_timestamp,
};

use crate::helpers::query::get_variables_and_secrets;
use crate::helpers::{
  maintenance::is_in_maintenance, query::VariablesAndSecrets,
};
use crate::{
  config::core_config,
  encryption::{self, ALERTER_ENDPOINT_URL},
  state::db_client,
};

use self::content::{AlertContent, Markup};

mod content;
mod discord;
mod ntfy;
mod pushover;
mod slack;

#[cfg(test)]
mod render_tests;

pub async fn send_alerts(alerts: &[Alert]) {
  if alerts.is_empty() {
    return;
  }

  let Ok(alerters) = find_collect(
    &db_client().alerters,
    doc! { "config.enabled": true },
    None,
  )
  .await
  .inspect_err(|e| {
    error!(
      "ERROR sending alerts | failed to get alerters from db | {e:#}"
    )
  }) else {
    return;
  };

  let handles = alerts
    .iter()
    .map(|alert| send_alert_to_alerters(&alerters, alert));

  join_all(handles).await;
}

async fn send_alert_to_alerters(alerters: &[Alerter], alert: &Alert) {
  if alerters.is_empty() {
    return;
  }

  let handles = alerters.iter().map(|alerter| async move {
    let endpoint = match alert_destination(alerter, alert) {
      Ok(AlertDestination::Send(endpoint)) => endpoint,
      Ok(AlertDestination::Skip(_)) => return,
      Err(e) => {
        error!("{e:#}");
        return;
      }
    };
    match send_to_endpoint(&endpoint, alert, &alerter.name).await {
      Ok(()) => {}
      // Retried in the background, so an alert endpoint which is
      // failing doesn't hold up the caller (eg. the monitoring loop).
      Err(e) if is_retryable(&e) => {
        warn!("{e:#} | Retrying");
        let alert = alert.clone();
        let alerter_name = alerter.name.clone();
        tokio::spawn(async move {
          if let Err(e) =
            send_with_retries(&endpoint, &alert, &alerter_name, 2)
              .await
          {
            error!("{e:#}");
          }
        });
      }
      Err(e) => error!("{e:#}"),
    }
  });

  join_all(handles).await;
}

/// Whether an alert was actually sent to an alerter,
/// or skipped by one of the alerter's filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSendResult {
  Sent,
  Skipped(&'static str),
}

/// Sends `alert` through `alerter`, retrying a failed send which is
/// worth retrying ([is_retryable]) before returning.
pub async fn send_alert_to_alerter(
  alerter: &Alerter,
  alert: &Alert,
) -> anyhow::Result<AlertSendResult> {
  match alert_destination(alerter, alert)? {
    AlertDestination::Skip(reason) => {
      Ok(AlertSendResult::Skipped(reason))
    }
    AlertDestination::Send(endpoint) => {
      send_with_retries(&endpoint, alert, &alerter.name, 1).await?;
      Ok(AlertSendResult::Sent)
    }
  }
}

/// How many times a send is attempted, see [send_with_retries].
const SEND_ATTEMPTS: u32 = 3;

/// Sends with up to [SEND_ATTEMPTS] attempts, retrying the failures
/// worth retrying ([is_retryable]) after a growing delay: 2 seconds
/// before the second attempt, 4 before the third. `attempt` is the
/// number of the first attempt made here, so a caller which already
/// made one passes 2.
async fn send_with_retries(
  endpoint: &AlerterEndpoint,
  alert: &Alert,
  alerter_name: &str,
  mut attempt: u32,
) -> anyhow::Result<()> {
  loop {
    if attempt > 1 {
      tokio::time::sleep(Duration::from_secs(1 << (attempt - 1)))
        .await;
    }
    match send_to_endpoint(endpoint, alert, alerter_name).await {
      Err(e) if attempt < SEND_ATTEMPTS && is_retryable(&e) => {
        attempt += 1;
      }
      res => return res,
    }
  }
}

/// An alert endpoint answered with a failed status. Kept typed, so
/// the responses worth retrying can be told apart ([is_retryable]).
#[derive(Debug)]
struct SendStatusError {
  status: u16,
  message: String,
}

impl SendStatusError {
  fn error(status: impl Into<u16>, message: String) -> anyhow::Error {
    anyhow::Error::new(SendStatusError {
      status: status.into(),
      message,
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

/// Where an [Alerter] sends an alert, or why it skips it.
enum AlertDestination {
  /// The decrypted endpoint.
  Send(AlerterEndpoint),
  Skip(&'static str),
}

fn alert_destination(
  alerter: &Alerter,
  alert: &Alert,
) -> anyhow::Result<AlertDestination> {
  // Don't send if not enabled
  if !alerter.config.enabled {
    return Ok(AlertDestination::Skip("the Alerter is disabled"));
  }

  if is_in_maintenance(
    &alerter.config.maintenance_windows,
    komodo_timestamp(),
  ) {
    return Ok(AlertDestination::Skip(
      "the Alerter is in a maintenance window",
    ));
  }

  let alert_variant: AlertDataVariant = (&alert.data).into();

  // In the test case, we don't want the filters inside this
  // block to stop the test from being sent to the alerting endpoint.
  if alert_variant != AlertDataVariant::Test {
    // Don't send if alert type not configured on the alerter
    if !alerter.config.alert_types.is_empty()
      && !alerter.config.alert_types.contains(&alert_variant)
    {
      return Ok(AlertDestination::Skip(
        "the alert type is not in the Alerter's alert types",
      ));
    }

    // Don't send if resource is in the blacklist
    if alerter.config.except_resources.contains(&alert.target) {
      return Ok(AlertDestination::Skip(
        "the target resource is excluded by the Alerter",
      ));
    }

    // Don't send if whitelist configured and target is not included
    if !alerter.config.resources.is_empty()
      && !alerter.config.resources.contains(&alert.target)
    {
      return Ok(AlertDestination::Skip(
        "the target resource is not in the Alerter's resources",
      ));
    }
  }

  // The endpoint url is stored encrypted.
  let mut endpoint = alerter.config.endpoint.clone();
  open_endpoint_url(&mut endpoint, &alerter.id).with_context(
    || format!("Failed to send alert to Alerter {}", alerter.name),
  )?;

  Ok(AlertDestination::Send(endpoint))
}

/// One attempt to send `alert` to the (decrypted) `endpoint`.
async fn send_to_endpoint(
  endpoint: &AlerterEndpoint,
  alert: &Alert,
  alerter_name: &str,
) -> anyhow::Result<()> {
  match endpoint {
    AlerterEndpoint::Custom(CustomAlerterEndpoint { url }) => {
      send_custom_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Custom Alerter {}",
          alerter_name
        )
      })
    }
    AlerterEndpoint::Slack(SlackAlerterEndpoint { url }) => {
      slack::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Slack Alerter {}",
          alerter_name
        )
      })
    }
    AlerterEndpoint::Discord(DiscordAlerterEndpoint { url }) => {
      discord::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Discord Alerter {}",
          alerter_name
        )
      })
    }
    AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, email }) => {
      ntfy::send_alert(url, email.as_deref(), alert)
        .await
        .with_context(|| {
          format!(
            "Failed to send alert to ntfy Alerter {}",
            alerter_name
          )
        })
    }
    AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }) => {
      pushover::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Pushover Alerter {}",
          alerter_name
        )
      })
    }
  }
}

/// What the alert says ([AlertContent::new]), linking to this Core.
/// None when there is nothing to send.
fn alert_content(alert: &Alert) -> Option<AlertContent> {
  AlertContent::new(alert, &core_config().host)
}

/// Decrypts the url of an alerter endpoint read from the database.
fn open_endpoint_url(
  endpoint: &mut AlerterEndpoint,
  alerter_id: &str,
) -> anyhow::Result<()> {
  let url = match endpoint {
    AlerterEndpoint::Custom(CustomAlerterEndpoint { url })
    | AlerterEndpoint::Slack(SlackAlerterEndpoint { url })
    | AlerterEndpoint::Discord(DiscordAlerterEndpoint { url })
    | AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, .. })
    | AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }) => {
      url
    }
  };
  *url = encryption::open(url, ALERTER_ENDPOINT_URL, alerter_id)?
    .to_string();
  Ok(())
}

async fn send_custom_alert(
  url: &str,
  alert: &Alert,
) -> anyhow::Result<()> {
  let url = EndpointUrl::interpolate(url).await?;

  let res = reqwest::Client::new()
    .post(&url.interpolated)
    .json(alert)
    .send()
    .await
    .map_err(|e| {
      url.sanitize_error("Error with request", e.without_url())
    })
    .context("failed at post request to alerter")?;
  let status = res.status();
  if !status.is_success() {
    let text = match res.text().await {
      Ok(text) => url.redact(&text),
      Err(e) => format!(
        "{:#}",
        url.sanitize_error(
          "failed to get response text",
          e.without_url()
        )
      ),
    };
    return Err(SendStatusError::error(
      status,
      format!("post to alerter failed | {status} | {text}"),
    ));
  }
  Ok(())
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
struct EndpointUrl<'a> {
  /// As configured (decrypted).
  raw: &'a str,
  /// With the variables and secrets interpolated.
  interpolated: String,
  /// The interpolated secret values, and their names.
  secret_replacers: HashSet<(String, String)>,
}

impl<'a> EndpointUrl<'a> {
  async fn interpolate(raw: &'a str) -> anyhow::Result<Self> {
    let VariablesAndSecrets { variables, secrets } =
      get_variables_and_secrets().await?;
    Self::interpolate_with(raw, &variables, &secrets)
  }

  fn interpolate_with(
    raw: &'a str,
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
      raw,
      interpolated,
      secret_replacers: interpolator.secret_replacers,
    })
  }

  /// The text with the url and the interpolated secrets replaced.
  fn redact(&self, text: &str) -> String {
    let text = redact_urls(text, &[self.raw, &self.interpolated]);
    command::replace_secrets(&text, &self.secret_replacers)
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
  let mut text = text.to_string();
  for target in targets {
    text = text.replace(&target, REDACTED_URL);
  }
  text
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn only_rate_limits_and_server_errors_are_retried() {
    for (status, retry) in [
      (429u16, true),
      (500, true),
      (503, true),
      (400, false),
      (404, false),
    ] {
      let e = SendStatusError::error(status, String::from("failed"))
        .context("Failed to send alert to Slack Alerter a");
      assert_eq!(is_retryable(&e), retry, "{status}");
    }
    // A failed request without a response, eg. a bad url.
    assert!(!is_retryable(&anyhow!("Failed to send message")));
  }

  #[test]
  fn slack_response_status_is_read_from_its_error() {
    let e =
      anyhow!("status: 429 Too Many Requests | text: rate_limited")
        .context("Failed to send message");
    assert_eq!(slack::response_status(&e), Some(429));
    assert_eq!(
      slack::response_status(&anyhow!("error sending request")),
      None
    );
  }

  const RAW: &str = "https://hooks.example.com/services/T000/B000/XXSECRETXX?token=hunter2";

  fn no_secret(text: &str) {
    for secret in ["XXSECRETXX", "hunter2", "tok3n"] {
      assert!(!text.contains(secret), "{secret} in: {text}");
    }
  }

  fn endpoint(raw: &str) -> EndpointUrl<'_> {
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
