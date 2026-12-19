use ::slack::types::{OwnedBlock as Block, OwnedSlackMessageBody};

use super::{
  content::{TextLimit, fit_lines, fmt_level},
  *,
};

pub async fn send_alert(
  url: &EndpointUrl,
  alert: &Alert,
) -> anyhow::Result<()> {
  let Some(content) = alert_content(alert) else {
    return Ok(());
  };
  let (text, blocks) = message(&content);
  // Posted with the shared client and its timeouts, rather than
  // through the slack client (its own reqwest version, no timeout).
  let body = OwnedSlackMessageBody {
    text: &text,
    thread_ts: None,
    blocks: Some(&blocks),
  };
  let request = http_client().post(&url.interpolated).json(&body);
  send_request(url, request, "Slack").await
}

/// Slack rejects header blocks over 150 characters.
const HEADER_LIMIT: TextLimit = TextLimit::Chars(150);

/// Slack rejects section text over 3000 characters. The message
/// text (shown in notifications) is cut to it as well.
const SECTION_LIMIT: TextLimit = TextLimit::Chars(3000);

/// The message for the alert: its text, which Slack shows in
/// notifications, and its blocks.
///
/// The header block is plain text: the level alone if the content
/// has a [level header](AlertContent::level_header), with the title
/// in the section below, otherwise the headline. Then a section with
/// the details and the error, and one with the link. The text over
/// a limit is cut short with "…".
pub(super) fn message(
  content: &AlertContent,
) -> (String, Vec<Block>) {
  let text = content.headline_within(Markup::Mrkdwn, SECTION_LIMIT);
  let mut blocks = Vec::new();
  // The lines of the section below the header.
  let mut lines = Vec::new();
  match content.level {
    Some(level) if content.level_header => {
      blocks.push(Block::header(fmt_level(level)));
      lines.push(&content.title);
    }
    _ => {
      // A headline over the limit is cut short in the header,
      // and given whole (up to the section limit) below it.
      let header = content.headline(Markup::Plain);
      if HEADER_LIMIT.len(&header) > HEADER_LIMIT.max() {
        blocks.push(Block::header(
          content.headline_within(Markup::Plain, HEADER_LIMIT),
        ));
        blocks.push(Block::section(text.clone()));
      } else {
        blocks.push(Block::header(header));
      }
    }
  }
  lines.extend(&content.details);
  lines.extend(&content.error);
  // Slack rejects empty sections.
  if !lines.is_empty() {
    let lines = fit_lines(
      &lines,
      Markup::Mrkdwn,
      SECTION_LIMIT,
      SECTION_LIMIT.max(),
    );
    blocks.push(Block::section(lines.join("\n")));
  }
  if let Some(link) = &content.link {
    blocks.push(Block::section(link));
  }
  (text, blocks)
}
