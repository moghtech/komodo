use std::sync::OnceLock;

use super::*;

pub async fn send_alert(
  url: &str,
  email: Option<&str>,
  alert: &Alert,
) -> anyhow::Result<()> {
  let content = standard_alert_content(alert);
  if content.is_empty() {
    return Ok(());
  }

  let url = EndpointUrl::interpolate(url).await?;

  send_message(&url.interpolated, email, content)
    .await
    .map_err(|e| url.sanitize_error("Error with request to Ntfy", e))
}

async fn send_message(
  url: &str,
  email: Option<&str>,
  content: String,
) -> anyhow::Result<()> {
  let mut request = http_client()
    .post(url)
    .header("Title", "Komodo Alert")
    .body(content);

  if let Some(email) = email {
    request = request.header("X-Email", email);
  }

  let response = request
    .send()
    .await
    .map_err(reqwest::Error::without_url)
    .context("Failed to send message")?;

  let status = response.status();
  if status.is_success() {
    debug!("ntfy alert sent successfully: {}", status);
    Ok(())
  } else {
    let text = response
      .text()
      .await
      .map_err(reqwest::Error::without_url)
      .with_context(|| {
        format!(
          "Failed to send message to ntfy | {status} | failed to get response text"
        )
      })?;
    Err(anyhow!(
      "Failed to send message to ntfy | {status} | {text}",
    ))
  }
}

fn http_client() -> &'static reqwest::Client {
  static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
  CLIENT.get_or_init(reqwest::Client::new)
}
