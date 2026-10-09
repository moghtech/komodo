use super::{content::TextLimit, *};

/// Pushover rejects messages over 1024 characters.
const MESSAGE_LIMIT: TextLimit = TextLimit::Chars(1024);

pub async fn send_alert(
  url: &EndpointUrl,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };
  // The url carries the Pushover user key and application token,
  // and any of the optional parameters (https://pushover.net/api).
  // The message goes in the form body.
  let request = http_client()
    .post(&url.interpolated)
    .form(&[("message", message(&content))]);
  send_request(url, request, "Pushover").await
}

/// The message: the alert as plain text, within the limit.
pub(super) fn message(content: &AlertContent) -> String {
  content.render_within(Markup::Plain, MESSAGE_LIMIT)
}
