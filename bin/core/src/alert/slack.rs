use ::slack::types::OwnedBlock as Block;

use super::{content::fmt_level, *};

pub async fn send_alert(
  url: &str,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };
  let (text, blocks) = message(&content);
  let url = EndpointUrl::interpolate(url).await?;

  // The slack client's errors (from its own reqwest version)
  // include the url, so they are redacted as text.
  let slack = ::slack::Client::new(url.interpolated.as_str());
  slack
    .send_owned_message_single(&text, None, blocks.as_slice())
    .await
    .map_err(|e| {
      let status = response_status(&e);
      let e = url.sanitize_error("Error with request to Slack", e);
      match status {
        Some(status) => {
          super::SendStatusError::error(status, format!("{e:#}"))
        }
        None => e,
      }
    })?;
  Ok(())
}

/// Slack rejects header blocks over 150 characters.
const HEADER_LIMIT: usize = 150;

/// The message for the alert: its text, which Slack shows in
/// notifications, and its blocks.
///
/// The header block is plain text: the level alone if the content
/// has a [level header](AlertContent::level_header), with the title
/// in the section below, otherwise the headline. Then a section with
/// the details and the error, and one with the link.
pub(super) fn message(
  content: &AlertContent,
) -> (String, Vec<Block>) {
  let text = content.headline(Markup::Mrkdwn);
  let mut blocks = Vec::new();
  // The lines of the section below the header.
  let mut lines = Vec::new();
  match content.level {
    Some(level) if content.level_header => {
      blocks.push(Block::header(fmt_level(level)));
      lines.push(content.title.render(Markup::Mrkdwn));
    }
    _ => {
      // A headline over the limit is cut short in the header,
      // and given whole in a section below it.
      let header = content.headline(Markup::Plain);
      if header.chars().count() > HEADER_LIMIT {
        let header =
          header.chars().take(HEADER_LIMIT - 1).collect::<String>();
        blocks.push(Block::header(format!("{header}…")));
        blocks.push(Block::section(text.clone()));
      } else {
        blocks.push(Block::header(header));
      }
    }
  }
  lines.extend(
    content
      .details
      .iter()
      .map(|line| line.render(Markup::Mrkdwn)),
  );
  lines.extend(
    content
      .error
      .iter()
      .map(|error| error.render(Markup::Mrkdwn)),
  );
  // Slack rejects empty sections.
  if !lines.is_empty() {
    blocks.push(Block::section(lines.join("\n")));
  }
  if let Some(link) = &content.link {
    blocks.push(Block::section(link));
  }
  (text, blocks)
}

/// The status of a failed response, which the slack client only
/// puts in its error message (`status: 429 Too Many Requests | ...`).
pub(super) fn response_status(e: &anyhow::Error) -> Option<u16> {
  e.chain().find_map(|e| {
    let message = e.to_string();
    let (_, rest) = message.split_once("status: ")?;
    rest.get(..3)?.parse().ok()
  })
}
