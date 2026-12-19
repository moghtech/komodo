use super::{content::TextLimit, *};

/// ntfy's default message size limit (`message-size-limit`). Over
/// it, ntfy turns the message into an attachment, or refuses it
/// where attachments aren't set up.
const MESSAGE_LIMIT: TextLimit = TextLimit::Bytes(4096);

pub async fn send_alert(
  url: &EndpointUrl,
  email: Option<&str>,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };
  let mut request = http_client()
    .post(&url.interpolated)
    .header("Title", "Komodo Alert")
    .body(message(&content));
  if let Some(email) = email {
    request = request.header("X-Email", email);
  }
  send_request(url, request, "ntfy").await
}

/// The message: the alert as plain text, within the limit.
pub(super) fn message(content: &AlertContent) -> String {
  content.render_within(Markup::Plain, MESSAGE_LIMIT)
}
