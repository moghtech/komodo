use serde::Serialize;

use super::{content::TextLimit, *};

/// Discord rejects message content over 2000 characters.
const CONTENT_LIMIT: TextLimit = TextLimit::Chars(2000);

pub async fn send_alert(
  url: &EndpointUrl,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };
  let content = message(&content);
  let body = DiscordMessageBody {
    content: &content,
    allowed_mentions: AllowedMentions { parse: Vec::new() },
  };
  let request = http_client().post(&url.interpolated).json(&body);
  send_request(url, request, "Discord").await
}

/// The message content: the alert as markdown, within the limit.
pub(super) fn message(content: &AlertContent) -> String {
  content.render_within(Markup::Markdown, CONTENT_LIMIT)
}

#[derive(Serialize)]
struct DiscordMessageBody<'a> {
  content: &'a str,
  /// Without it, Discord pings whoever the content mentions
  /// (`@everyone`, `@here`, `<@id>`). The user text is escaped too
  /// ([content](super::content)), this holds whatever gets through.
  allowed_mentions: AllowedMentions,
}

#[derive(Serialize)]
struct AllowedMentions {
  /// The mention types to ping: none.
  parse: Vec<&'static str>,
}
