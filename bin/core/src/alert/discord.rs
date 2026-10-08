use std::sync::OnceLock;

use serde::Serialize;

use super::*;

pub async fn send_alert(
  url: &str,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };

  let url = EndpointUrl::interpolate(url).await?;

  send_message(&url.interpolated, &content.render(Markup::Markdown))
    .await
    .map_err(|e| {
      url.sanitize_error("Error with request to Discord", e)
    })
}

async fn send_message(
  url: &str,
  content: &str,
) -> anyhow::Result<()> {
  let body = DiscordMessageBody { content };

  let response = http_client()
    .post(url)
    .json(&body)
    .send()
    .await
    .map_err(reqwest::Error::without_url)
    .context("Failed to send message")?;

  let status = response.status();

  if status.is_success() {
    Ok(())
  } else {
    let text = response
      .text()
      .await
      .map_err(reqwest::Error::without_url)
      .unwrap_or_else(|e| {
        format!("failed to get response text | {e}")
      });
    Err(super::SendStatusError::error(
      status,
      format!(
        "Failed to send message to Discord | {status} | {text}"
      ),
    ))
  }
}

fn http_client() -> &'static reqwest::Client {
  static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
  CLIENT.get_or_init(reqwest::Client::new)
}

#[derive(Serialize)]
struct DiscordMessageBody<'a> {
  content: &'a str,
}
