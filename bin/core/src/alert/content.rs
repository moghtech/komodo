//! What each alert says, written once for every destination.
//!
//! [AlertContent::new] builds an alert's content: its level, title,
//! detail lines, link and error, with the parts to emphasize marked.
//! Each destination renders it in its own format: ntfy and Pushover
//! as plain text and Discord as markdown ([AlertContent::render]),
//! Slack as blocks (`slack::message`).
//!
//! The text which isn't Komodo's own (names, regions, images,
//! messages, errors, ...) is escaped for the markup it is rendered
//! in, see [Text]. Each destination limits the size of a message
//! ([TextLimit]): a longer alert is cut to fit
//! ([AlertContent::render_within]).

use std::borrow::Cow;

use komodo_client::entities::{
  _Serror, ResourceTargetVariant,
  alert::{Alert, AlertData, SeverityLevel},
  deployment::DeploymentState,
  resource_link,
  stack::StackState,
};

/// What an alert says, independent of the destination's format.
#[derive(Debug)]
pub struct AlertContent {
  /// Shown before the title. None for the alerts shown without it
  /// (the state changes and image updates).
  pub level: Option<SeverityLevel>,
  /// Whether the destinations with a header (Slack) show the level
  /// alone in it, with the title below. Otherwise the header shows
  /// the [headline](AlertContent::headline).
  pub level_header: bool,
  /// The first line, eg. "Build **x** failed".
  pub title: Line,
  /// The lines below the title, eg. "image: **x**".
  pub details: Vec<Line>,
  /// The alert's resource in Komodo.
  pub link: Option<String>,
  /// The error behind the alert. It can be long (it has the trace),
  /// so the text formats show it last, after the link.
  pub error: Option<Line>,
}

/// The text formats of the destinations.
#[derive(Debug, Clone, Copy)]
pub enum Markup {
  /// No emphasis (ntfy, Pushover, Slack's header).
  Plain,
  /// Markdown (Discord): `**bold**`, `` `code` ``.
  Markdown,
  /// Slack's mrkdwn: `*bold*`, `` `code` ``.
  Mrkdwn,
}

impl AlertContent {
  /// What the alert says, with the links to the resources on `host`
  /// (Core's address). None when there is nothing to send
  /// ([AlertData::None]).
  pub fn new(alert: &Alert, host: &str) -> Option<AlertContent> {
    let level = alert.level;
    let link_to = |resource_type, id: &str| {
      resource_link(host, resource_type, id)
    };
    let content = match &alert.data {
      AlertData::None {} => return None,

      AlertData::Test { id, name } => AlertContent::with_level(
        level,
        text("If you see this message, then Alerter ")
          .bold(name)
          .text(" is ")
          .bold("working"),
      )
      .level_header()
      .link(link_to(ResourceTargetVariant::Alerter, id)),

      AlertData::SwarmUnhealthy { id, name, err } => {
        let swarm = text("Swarm ").bold(name);
        match level {
          SeverityLevel::Ok => AlertContent::with_level(
            level,
            swarm.text(" is now ").bold("healthy"),
          ),
          // Only ever Critical, a Warning reads the same.
          SeverityLevel::Critical | SeverityLevel::Warning => {
            AlertContent::with_level(
              level,
              swarm.text(" is ").bold("unhealthy").text(" ❌"),
            )
            .error(err.as_ref())
          }
        }
        .level_header()
        .link(link_to(ResourceTargetVariant::Swarm, id))
      }

      AlertData::ServerUnreachable {
        id,
        name,
        region,
        err,
      } => {
        let server = server(name, region);
        match level {
          SeverityLevel::Ok => AlertContent::with_level(
            level,
            server.text(" is now ").bold("connected"),
          ),
          // Only ever Critical, a Warning reads the same.
          SeverityLevel::Critical | SeverityLevel::Warning => {
            AlertContent::with_level(
              level,
              server.text(" is ").bold("unreachable").text(" ❌"),
            )
            .error(err.as_ref())
          }
        }
        .level_header()
        .link(link_to(ResourceTargetVariant::Server, id))
      }

      AlertData::ServerDockerUnavailable {
        id,
        name,
        region,
        err,
      } => {
        let docker = text("Docker on ").bold(name);
        let docker = match region {
          Some(region) => docker.text(" (").text(region).text(")"),
          None => docker,
        };
        match level {
          SeverityLevel::Ok => AlertContent::with_level(
            level,
            docker.text(" lists the containers ").bold("again"),
          ),
          // Only ever Critical, a Warning reads the same.
          SeverityLevel::Critical | SeverityLevel::Warning => {
            AlertContent::with_level(
              level,
              docker.text(" is ").bold("unavailable").text(" ❌"),
            )
            .detail(text(
              "The states of its Stacks and Deployments are unknown",
            ))
            .error(err.as_ref())
          }
        }
        .level_header()
        .link(link_to(ResourceTargetVariant::Server, id))
      }

      AlertData::ServerVersionMismatch {
        id,
        name,
        region,
        server_version,
        core_version,
      } => {
        let server = server(name, region);
        match level {
          SeverityLevel::Ok => AlertContent::with_level(
            level,
            server.text(
              " | Periphery version now matches Core version ✅",
            ),
          ),
          _ => AlertContent::with_level(
            level,
            server.text(" | Version mismatch detected ⚠️"),
          )
          .detail(
            text("Periphery: ")
              .bold(server_version)
              .text(" | Core: ")
              .bold(core_version),
          ),
        }
        .link(link_to(ResourceTargetVariant::Server, id))
      }

      AlertData::ServerCpu {
        id,
        name,
        region,
        percentage,
      } => AlertContent::with_level(
        level,
        server(name, region)
          .text(" cpu usage at ")
          .bold(format!("{percentage:.1}%")),
      )
      .level_header()
      .link(link_to(ResourceTargetVariant::Server, id)),

      AlertData::ServerMem {
        id,
        name,
        region,
        used_gb,
        total_gb,
      } => {
        let percentage = 100.0 * used_gb / total_gb;
        AlertContent::with_level(
          level,
          server(name, region)
            .text(" memory usage at ")
            .bold(format!("{percentage:.1}%"))
            .text(" 💾"),
        )
        .level_header()
        .detail(
          text("Using ")
            .bold(format!("{used_gb:.1} GiB"))
            .text(" / ")
            .bold(format!("{total_gb:.1} GiB")),
        )
        .link(link_to(ResourceTargetVariant::Server, id))
      }

      AlertData::ServerDisk {
        id,
        name,
        region,
        path,
        used_gb,
        total_gb,
      } => {
        let percentage = 100.0 * used_gb / total_gb;
        AlertContent::with_level(
          level,
          server(name, region)
            .text(" disk usage at ")
            .bold(format!("{percentage:.1}%"))
            .text(" 💿"),
        )
        .level_header()
        .detail(text("mount point: ").code(format!("{path:?}")))
        .detail(
          text("using ")
            .bold(format!("{used_gb:.1} GiB"))
            .text(" / ")
            .bold(format!("{total_gb:.1} GiB")),
        )
        .link(link_to(ResourceTargetVariant::Server, id))
      }

      AlertData::ContainerStateChange {
        id,
        name,
        swarm_name,
        server_name,
        from,
        to,
        ..
      } => AlertContent::without_level(
        text("📦 Deployment ")
          .bold(name)
          .text(" is now ")
          .bold(fmt_docker_container_state(to)),
      )
      .detail(target(swarm_name, server_name))
      .detail(text("previous: ").bold(from.to_string()))
      .link(link_to(ResourceTargetVariant::Deployment, id)),

      AlertData::ContainerUnhealthy {
        id,
        name,
        swarm_name,
        server_name,
        ..
      } => {
        let deployment = text("Deployment ").bold(name);
        let title = match level {
          SeverityLevel::Ok => {
            deployment.text(" is ").bold("healthy").text(" again")
          }
          _ => deployment
            .text(" is ")
            .bold("unhealthy")
            .text(" 🤒 (")
            .text(unhealthy_reason(swarm_name))
            .text(")"),
        };
        AlertContent::with_level(level, title)
          .level_header()
          .detail(target(swarm_name, server_name))
          .link(link_to(ResourceTargetVariant::Deployment, id))
      }

      AlertData::DeploymentImageUpdateAvailable {
        id,
        name,
        swarm_name,
        server_name,
        image,
        ..
      } => AlertContent::without_level(
        text("⬆ Deployment ")
          .bold(name)
          .text(" has an update available"),
      )
      .detail(target(swarm_name, server_name))
      .detail(text("image: ").bold(image))
      .link(link_to(ResourceTargetVariant::Deployment, id)),

      AlertData::DeploymentAutoUpdated {
        id,
        name,
        swarm_name,
        server_name,
        image,
        ..
      } => AlertContent::without_level(
        text("⬆ Deployment ")
          .bold(name)
          .text(" was updated automatically ⏫"),
      )
      .detail(target(swarm_name, server_name))
      .detail(text("image: ").bold(image))
      .link(link_to(ResourceTargetVariant::Deployment, id)),

      AlertData::StackStateChange {
        id,
        name,
        swarm_name,
        server_name,
        from,
        to,
        ..
      } => AlertContent::without_level(
        text("🥞 Stack ")
          .bold(name)
          .text(" is now ")
          .bold(fmt_stack_state(to)),
      )
      .detail(target(swarm_name, server_name))
      .detail(text("previous: ").bold(from.to_string()))
      .link(link_to(ResourceTargetVariant::Stack, id)),

      AlertData::StackUnhealthy {
        id,
        name,
        swarm_name,
        server_name,
        services,
        ..
      } => {
        let stack = text("Stack ").bold(name);
        match level {
          SeverityLevel::Ok => AlertContent::with_level(
            level,
            stack.text(" is ").bold("healthy").text(" again"),
          )
          .detail(target(swarm_name, server_name)),
          _ => AlertContent::with_level(
            level,
            stack
              .text(" has ")
              .bold("unhealthy")
              .text(" services 🤒 (")
              .text(unhealthy_reason(swarm_name))
              .text(")"),
          )
          .detail(target(swarm_name, server_name))
          .detail(text("services: ").bold(services.join(", "))),
        }
        .level_header()
        .link(link_to(ResourceTargetVariant::Stack, id))
      }

      AlertData::StackImageUpdateAvailable {
        id,
        name,
        swarm_name,
        server_name,
        service,
        image,
        ..
      } => AlertContent::without_level(
        text("⬆ Stack ").bold(name).text(" has an update available"),
      )
      .detail(target(swarm_name, server_name))
      .detail(text("service: ").bold(service))
      .detail(text("image: ").bold(image))
      .link(link_to(ResourceTargetVariant::Stack, id)),

      AlertData::StackAutoUpdated {
        id,
        name,
        swarm_name,
        server_name,
        images,
        ..
      } => {
        let label = if images.len() > 1 { "images" } else { "image" };
        AlertContent::without_level(
          text("⬆ Stack ")
            .bold(name)
            .text(" was updated automatically ⏫"),
        )
        .detail(target(swarm_name, server_name))
        .detail(text(label).text(": ").bold(images.join(", ")))
        .link(link_to(ResourceTargetVariant::Stack, id))
      }

      AlertData::AwsBuilderTerminationFailed {
        instance_id,
        message,
      } => AlertContent::with_level(
        level,
        text("Failed to terminate AWS builder instance"),
      )
      .detail(text("instance id: ").bold(instance_id))
      .detail(text(message)),

      AlertData::ResourceSyncPendingUpdates { id, name } => {
        AlertContent::with_level(
          level,
          text("Pending resource sync updates on ").bold(name),
        )
        .link(link_to(ResourceTargetVariant::ResourceSync, id))
      }

      AlertData::BuildFailed { id, name, version } => {
        AlertContent::with_level(
          level,
          text("Build ").bold(name).text(" failed"),
        )
        .detail(text("version: ").bold(format!("v{version}")))
        .link(link_to(ResourceTargetVariant::Build, id))
      }

      AlertData::RepoBuildFailed { id, name } => {
        AlertContent::with_level(
          level,
          text("Repo build for ").bold(name).text(" failed"),
        )
        .link(link_to(ResourceTargetVariant::Repo, id))
      }

      AlertData::ProcedureFailed { id, name } => {
        AlertContent::with_level(
          level,
          text("Procedure ").bold(name).text(" failed"),
        )
        .link(link_to(ResourceTargetVariant::Procedure, id))
      }

      AlertData::ActionFailed { id, name } => {
        AlertContent::with_level(
          level,
          text("Action ").bold(name).text(" failed"),
        )
        .link(link_to(ResourceTargetVariant::Action, id))
      }

      AlertData::ScheduleRun {
        resource_type,
        id,
        name,
      } => AlertContent::with_level(
        level,
        bold(name)
          .text(" (")
          .text(resource_type.to_string())
          .text(") | Scheduled run started 🕝"),
      )
      .link(link_to(*resource_type, id)),

      AlertData::Custom { message, details } => {
        AlertContent::with_level(level, text(message))
          .detail((!details.is_empty()).then(|| text(details)))
      }
    };
    Some(content)
  }

  /// The level, if shown, and the title: `{level} | {title}`.
  pub fn headline(&self, markup: Markup) -> String {
    self.headline_line().render(markup)
  }

  /// The [headline](AlertContent::headline), cut short to the limit.
  pub fn headline_within(
    &self,
    markup: Markup,
    limit: TextLimit,
  ) -> String {
    self
      .headline_line()
      .render_within(markup, limit, limit.max())
  }

  fn headline_line(&self) -> Line {
    let mut spans = Vec::with_capacity(self.title.0.len() + 2);
    if let Some(level) = self.level {
      spans.push(Span::text(fmt_level(level)));
      spans.push(Span::text(" | "));
    }
    spans.extend(self.title.0.iter().cloned());
    Line(spans)
  }

  /// The whole alert as text: the headline, details, link and
  /// error, one per line.
  pub fn render(&self, markup: Markup) -> String {
    let mut lines = vec![self.headline(markup)];
    lines.extend(self.details.iter().map(|line| line.render(markup)));
    lines.extend(self.link.clone());
    lines.extend(self.error.iter().map(|error| error.render(markup)));
    lines.join("\n")
  }

  /// The alert as [render](AlertContent::render)ed, cut to the
  /// destination's limit: past it, the destination refuses the
  /// message (a 4xx, not retried), and the alert is lost. The link
  /// is kept whole, being short and where the whole alert can be
  /// seen. The headline, the details and the error get the rest in
  /// this order, the first which doesn't fit cut short with "…".
  pub fn render_within(
    &self,
    markup: Markup,
    limit: TextLimit,
  ) -> String {
    let text = self.render(markup);
    if limit.len(&text) <= limit.max() {
      return text;
    }
    let link = self
      .link
      .as_ref()
      .map(|link| limit.len(link) + 1)
      .unwrap_or_default();
    let headline = self.headline_line();
    let lines = std::iter::once(&headline)
      .chain(&self.details)
      .chain(&self.error)
      .collect::<Vec<_>>();
    let mut lines = fit_lines(
      &lines,
      markup,
      limit,
      limit.max().saturating_sub(link),
    );
    if let Some(link) = &self.link {
      // After the details, before the error.
      let at = lines.len().min(1 + self.details.len());
      lines.insert(at, link.clone());
    }
    // Only over still if the link alone is.
    limit.cut(lines.join("\n"))
  }

  fn with_level(level: SeverityLevel, title: Line) -> AlertContent {
    AlertContent {
      level: Some(level),
      ..AlertContent::without_level(title)
    }
  }

  fn without_level(title: Line) -> AlertContent {
    AlertContent {
      level: None,
      level_header: false,
      title,
      details: Vec::new(),
      link: None,
      error: None,
    }
  }

  fn level_header(mut self) -> AlertContent {
    self.level_header = true;
    self
  }

  fn detail(mut self, line: impl Into<Option<Line>>) -> AlertContent {
    self.details.extend(line.into());
    self
  }

  fn link(mut self, link: String) -> AlertContent {
    self.link = Some(link);
    self
  }

  fn error(mut self, error: Option<&_Serror>) -> AlertContent {
    self.error =
      error.map(|e| bold("error").text(": ").text(format!("{e:#?}")));
    self
  }
}

/// A line of alert text, with the parts to emphasize marked.
#[derive(Debug, Default)]
pub struct Line(Vec<Span>);

/// A part of a [Line].
#[derive(Debug, Clone)]
struct Span {
  style: Style,
  text: Text,
}

#[derive(Debug, Clone, Copy)]
enum Style {
  Plain,
  Bold,
  Code,
}

impl Span {
  fn text(text: impl Into<Text>) -> Span {
    Span {
      style: Style::Plain,
      text: text.into(),
    }
  }

  /// The span in the markup, emphasized if it is.
  fn render(&self, markup: Markup) -> String {
    match (markup, self.style) {
      (Markup::Plain, _) | (_, Style::Plain) => {
        self.text.render(markup, false).into_owned()
      }
      (Markup::Markdown, Style::Bold) => {
        format!("**{}**", self.text.render(markup, false))
      }
      (Markup::Mrkdwn, Style::Bold) => {
        format!("*{}*", self.text.render(markup, false))
      }
      (Markup::Markdown | Markup::Mrkdwn, Style::Code) => {
        format!("`{}`", self.text.render(markup, true))
      }
    }
  }
}

/// The text of a [Span]. Komodo's own text is a `&'static str`, and
/// is rendered as written. Any other text (names, regions, images,
/// messages, errors, ...) may carry user input, and is escaped for
/// the markup ([escape]): it must not mention or ping anyone (Slack
/// `<!channel>`, Discord `@everyone`), add a link (`<url|text>`,
/// `[text](url)`), or break out of the emphasis around it.
#[derive(Debug, Clone)]
pub enum Text {
  Own(&'static str),
  Value(String),
}

impl From<&'static str> for Text {
  fn from(text: &'static str) -> Text {
    Text::Own(text)
  }
}

impl From<String> for Text {
  fn from(text: String) -> Text {
    Text::Value(text)
  }
}

impl From<&String> for Text {
  fn from(text: &String) -> Text {
    Text::Value(text.clone())
  }
}

impl Text {
  fn as_str(&self) -> &str {
    match self {
      Text::Own(text) => text,
      Text::Value(text) => text,
    }
  }

  /// The text up to the byte index `end` (a char boundary).
  fn prefix(&self, end: usize) -> Text {
    match self {
      Text::Own(text) => Text::Own(&text[..end]),
      Text::Value(text) => Text::Value(text[..end].to_string()),
    }
  }

  fn render(&self, markup: Markup, in_code: bool) -> Cow<'_, str> {
    match self {
      Text::Own(text) => Cow::Borrowed(text),
      Text::Value(text) => escape(text, markup, in_code),
    }
  }
}

/// The characters which start markdown in a Discord message:
/// emphasis, code, spoilers, masked links, mentions (`<@id>`,
/// `@everyone`), quotes and headings.
const MARKDOWN_SPECIAL: &[char] = &[
  '\\', '*', '_', '~', '`', '|', '[', ']', '(', ')', '<', '>', '#',
  '@',
];

/// Escapes text which isn't Komodo's own for the markup.
fn escape(text: &str, markup: Markup, in_code: bool) -> Cow<'_, str> {
  match markup {
    Markup::Plain => Cow::Borrowed(text),
    // Slack parses its control sequences (mentions, links) between
    // `<` and `>`, in code as well. Escaping these three is all
    // Slack asks for, its emphasis has no escape.
    Markup::Mrkdwn => {
      if text.contains(['&', '<', '>']) {
        Cow::Owned(
          text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
        )
      } else {
        Cow::Borrowed(text)
      }
    }
    // Discord doesn't parse markdown (or escapes) in code,
    // so only the backtick which would end it is replaced.
    Markup::Markdown if in_code => {
      if text.contains('`') {
        Cow::Owned(text.replace('`', "ˋ"))
      } else {
        Cow::Borrowed(text)
      }
    }
    Markup::Markdown => {
      if !text.contains(MARKDOWN_SPECIAL) {
        return Cow::Borrowed(text);
      }
      let mut escaped = String::with_capacity(text.len() + 8);
      for c in text.chars() {
        if MARKDOWN_SPECIAL.contains(&c) {
          escaped.push('\\');
        }
        escaped.push(c);
      }
      Cow::Owned(escaped)
    }
  }
}

/// A line starting with plain text.
fn text(text: impl Into<Text>) -> Line {
  Line::default().text(text)
}

/// A line starting with bold text.
fn bold(text: impl Into<Text>) -> Line {
  Line::default().bold(text)
}

impl Line {
  /// The line in the markup, the emphasized parts marked up.
  pub fn render(&self, markup: Markup) -> String {
    self.0.iter().map(|span| span.render(markup)).collect()
  }

  /// The line [render](Line::render)ed within `max` (in the limit's
  /// units), cut short with "…" when it is longer. The span which
  /// doesn't fit is cut before it is escaped and marked up, so the
  /// cut neither splits an escape nor leaves its emphasis open.
  fn render_within(
    &self,
    markup: Markup,
    limit: TextLimit,
    max: usize,
  ) -> String {
    let full = self.render(markup);
    if limit.len(&full) <= max {
      return full;
    }
    let max = max.saturating_sub(limit.len(ELLIPSIS));
    let mut line = String::new();
    for span in &self.0 {
      let rendered = span.render(markup);
      let used = limit.len(&line);
      if used + limit.len(&rendered) <= max {
        line.push_str(&rendered);
        continue;
      }
      // The longest start of the span which fits. Its rendered
      // length only grows with its length, so a binary search.
      let ends = span
        .text
        .as_str()
        .char_indices()
        .map(|(i, _)| i)
        .skip(1)
        .chain([span.text.as_str().len()])
        .collect::<Vec<_>>();
      let render_to = |end: usize| {
        Span {
          style: span.style,
          text: span.text.prefix(end),
        }
        .render(markup)
      };
      let fitting = ends.partition_point(|&end| {
        used + limit.len(&render_to(end)) <= max
      });
      if fitting > 0 {
        line.push_str(&render_to(ends[fitting - 1]));
      }
      break;
    }
    line.push_str(ELLIPSIS);
    line
  }

  fn text(mut self, text: impl Into<Text>) -> Line {
    self.0.push(Span::text(text));
    self
  }

  fn bold(mut self, text: impl Into<Text>) -> Line {
    self.0.push(Span {
      style: Style::Bold,
      text: text.into(),
    });
    self
  }

  fn code(mut self, text: impl Into<Text>) -> Line {
    self.0.push(Span {
      style: Style::Code,
      text: text.into(),
    });
    self
  }
}

/// Ends the text which was cut short.
const ELLIPSIS: &str = "…";

/// The least room worth showing the start of a line in, after the
/// first: less is left out rather than cut to a few characters.
const MIN_CUT: usize = 16;

/// A destination's limit on the size of a message's text.
#[derive(Debug, Clone, Copy)]
pub enum TextLimit {
  /// Characters, counted as UTF-16 code units: at least as many as
  /// any destination counts (code points or UTF-16), so the text is
  /// never over however it counts.
  Chars(usize),
  /// Bytes of UTF-8.
  Bytes(usize),
}

impl TextLimit {
  pub fn max(self) -> usize {
    match self {
      TextLimit::Chars(max) | TextLimit::Bytes(max) => max,
    }
  }

  pub fn len(self, text: &str) -> usize {
    match self {
      TextLimit::Chars(_) => text.encode_utf16().count(),
      TextLimit::Bytes(_) => text.len(),
    }
  }

  /// The text cut to the limit, with "…" in place of the rest. Text
  /// within it is returned as it is.
  fn cut(self, text: String) -> String {
    if self.len(&text) <= self.max() {
      return text;
    }
    let max = self.max().saturating_sub(self.len(ELLIPSIS));
    let mut len = 0;
    let end = text
      .char_indices()
      .find(|(_, c)| {
        len += match self {
          TextLimit::Chars(_) => c.len_utf16(),
          TextLimit::Bytes(_) => c.len_utf8(),
        };
        len > max
      })
      .map(|(i, _)| i)
      .unwrap_or(text.len());
    format!("{}{ELLIPSIS}", &text[..end])
  }
}

/// The lines joined by newlines within `max` (in the limit's units),
/// whole while they fit. The first which doesn't is cut short to the
/// room left, the first line always, a later one if at least
/// [MIN_CUT] is left. The lines after it are left out.
pub fn fit_lines(
  lines: &[&Line],
  markup: Markup,
  limit: TextLimit,
  max: usize,
) -> Vec<String> {
  // Every line costs a newline, but the first.
  let mut room = max + 1;
  let mut fitted = Vec::with_capacity(lines.len());
  for line in lines {
    let rendered = line.render(markup);
    let cost = limit.len(&rendered) + 1;
    if cost <= room {
      room -= cost;
      fitted.push(rendered);
      continue;
    }
    if fitted.is_empty() || room > MIN_CUT {
      fitted.push(line.render_within(
        markup,
        limit,
        room.saturating_sub(1),
      ));
    }
    break;
  }
  fitted
}

/// The server's name, and its region if any.
fn server(name: &String, region: &Option<String>) -> Line {
  let server = bold(name);
  match region {
    Some(region) => server.text(" (").text(region).text(")"),
    None => server,
  }
}

/// The swarm or server a Deployment / Stack is on.
/// The swarm takes precedence.
fn target(
  swarm_name: &Option<String>,
  server_name: &Option<String>,
) -> Option<Line> {
  match (swarm_name, server_name) {
    (Some(swarm), _) => Some(text("swarm: ").bold(swarm)),
    (None, Some(server)) => Some(text("server: ").bold(server)),
    (None, None) => None,
  }
}

/// The level as alerts show it.
pub fn fmt_level(level: SeverityLevel) -> &'static str {
  match level {
    SeverityLevel::Critical => "CRITICAL 🚨",
    SeverityLevel::Warning => "WARNING ‼️",
    SeverityLevel::Ok => "OK ✅",
  }
}

fn fmt_docker_container_state(state: &DeploymentState) -> String {
  match state {
    DeploymentState::Running => String::from("Running ▶️"),
    DeploymentState::Exited => String::from("Exited 🛑"),
    DeploymentState::Restarting => String::from("Restarting 🔄"),
    DeploymentState::Unhealthy => String::from("Unhealthy 🤒"),
    DeploymentState::NotDeployed => String::from("Not Deployed"),
    _ => state.to_string(),
  }
}

fn fmt_stack_state(state: &StackState) -> String {
  match state {
    StackState::Running => String::from("Running ▶️"),
    StackState::Stopped => String::from("Stopped 🛑"),
    StackState::Restarting => String::from("Restarting 🔄"),
    StackState::Unhealthy => String::from("Unhealthy 🤒"),
    StackState::Down => String::from("Down ⬇️"),
    _ => state.to_string(),
  }
}

/// Why a Deployment / Stack is unhealthy, for the Unhealthy alerts.
fn unhealthy_reason(swarm_name: &Option<String>) -> &'static str {
  if swarm_name.is_some() {
    "tasks don't match desired state"
  } else {
    "failing healthcheck"
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn user_text_is_escaped_per_markup() {
    let line = text("Procedure ")
      .bold(String::from(
        "<!channel> @everyone [x](https://evil.example) & *b*",
      ))
      .text(" failed");
    assert_eq!(
      line.render(Markup::Plain),
      "Procedure <!channel> @everyone [x](https://evil.example) & *b* failed"
    );
    assert_eq!(
      line.render(Markup::Mrkdwn),
      "Procedure *&lt;!channel&gt; @everyone [x](https://evil.example) &amp; *b** failed"
    );
    assert_eq!(
      line.render(Markup::Markdown),
      "Procedure **\\<!channel\\> \\@everyone \\[x\\]\\(https://evil.example\\) & \\*b\\*** failed"
    );
  }

  #[test]
  fn own_text_is_rendered_as_written() {
    // Komodo's own markup characters are meant.
    let line = text(" | (ok) ").bold("[x]");
    assert_eq!(line.render(Markup::Markdown), " | (ok) **[x]**");
    assert_eq!(line.render(Markup::Mrkdwn), " | (ok) *[x]*");
  }

  fn long_alert() -> AlertContent {
    AlertContent::with_level(
      SeverityLevel::Critical,
      text("Server ").bold(String::from("web-1")).text(" is down"),
    )
    .detail(text("region: ").bold(String::from("us-east-1")))
    .link(String::from("https://komodo.example.com/servers/id"))
    .error(Some(&_Serror {
      error: String::from("Failed to connect"),
      trace: vec![String::from("connection_refused ").repeat(400)],
    }))
  }

  #[test]
  fn alerts_are_cut_to_the_limit() {
    for limit in [
      TextLimit::Chars(1024),
      TextLimit::Chars(2000),
      TextLimit::Bytes(4096),
    ] {
      for markup in [Markup::Plain, Markup::Markdown, Markup::Mrkdwn]
      {
        let text = long_alert().render_within(markup, limit);
        assert!(limit.len(&text) <= limit.max(), "{limit:?}");
        let lines = text.lines().collect::<Vec<_>>();
        // The headline, details and link whole, the error cut.
        assert_eq!(lines[0], long_alert().headline(markup));
        assert_eq!(lines[1], long_alert().details[0].render(markup));
        assert_eq!(lines[2], "https://komodo.example.com/servers/id");
        assert!(text.ends_with(ELLIPSIS), "{text}");
        assert!(
          limit.len(&text) > limit.max() - 32,
          "uses the room: {limit:?}"
        );
      }
    }
    // Within the limit, as it is.
    let limit = TextLimit::Chars(100_000);
    assert_eq!(
      long_alert().render_within(Markup::Markdown, limit),
      long_alert().render(Markup::Markdown)
    );
  }

  #[test]
  fn a_long_headline_is_cut_and_the_link_kept() {
    let content = AlertContent::with_level(
      SeverityLevel::Warning,
      text("m".repeat(3000)),
    )
    .link(String::from("https://k.example/x"));
    let limit = TextLimit::Chars(2000);
    let text = content.render_within(Markup::Markdown, limit);
    assert_eq!(limit.len(&text), 2000);
    assert!(text.starts_with("WARNING ‼️ | mmm"), "{text}");
    assert!(text.ends_with("m…\nhttps://k.example/x"), "{text}");
  }

  #[test]
  fn a_cut_leaves_escapes_and_emphasis_whole() {
    let limit = TextLimit::Chars(100);
    let line = text("x ").bold(String::from("a*b*c*d"));
    assert_eq!(
      line.render_within(Markup::Markdown, limit, 12),
      "x **a\\*b**…"
    );
    let line = text("x ").bold(String::from("a<b<c<d"));
    assert_eq!(
      line.render_within(Markup::Mrkdwn, limit, 12),
      "x *a&lt;b*…"
    );
    // No room for any of the span: left out, not left empty.
    assert_eq!(line.render_within(Markup::Mrkdwn, limit, 5), "x …");
  }

  #[test]
  fn text_is_cut_on_char_boundaries() {
    assert_eq!(
      TextLimit::Chars(4).cut(String::from("ab🚨cd")),
      "ab…"
    );
    assert_eq!(
      TextLimit::Chars(6).cut(String::from("ab🚨cd")),
      "ab🚨cd"
    );
    assert_eq!(TextLimit::Bytes(5).cut(String::from("aé€x")), "a…");
  }

  #[test]
  fn code_is_escaped_for_code() {
    let line = text("path: ").code(String::from("/a_b/<c>`d`"));
    // Discord parses no escapes in code: only the backtick
    // which would end it is replaced.
    assert_eq!(line.render(Markup::Markdown), "path: `/a_b/<c>ˋdˋ`");
    assert_eq!(
      line.render(Markup::Mrkdwn),
      "path: `/a_b/&lt;c&gt;`d``"
    );
    assert_eq!(line.render(Markup::Plain), "path: /a_b/<c>`d`");
  }
}
