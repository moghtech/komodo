//! What each alert says, written once for every destination.
//!
//! [AlertContent::new] builds an alert's content: its level, title,
//! detail lines, link and error, with the parts to emphasize marked.
//! Each destination renders it in its own format: ntfy and Pushover
//! as plain text and Discord as markdown ([AlertContent::render]),
//! Slack as blocks (`slack::message`).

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
            .text(format!(" 🤒 ({})", unhealthy_reason(swarm_name))),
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
            stack.text(" has ").bold("unhealthy").text(format!(
              " services 🤒 ({})",
              unhealthy_reason(swarm_name)
            )),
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
        .detail(text(format!("{label}: ")).bold(images.join(", ")))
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
        bold(name).text(format!(
          " ({resource_type}) | Scheduled run started 🕝"
        )),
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
    let title = self.title.render(markup);
    match self.level {
      Some(level) => format!("{} | {title}", fmt_level(level)),
      None => title,
    }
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
      error.map(|e| bold("error").text(format!(": {e:#?}")));
    self
  }
}

/// A line of alert text, with the parts to emphasize marked.
#[derive(Debug, Default)]
pub struct Line(Vec<Span>);

/// A part of a [Line].
#[derive(Debug)]
enum Span {
  Text(String),
  Bold(String),
  Code(String),
}

/// A line starting with plain text.
fn text(text: impl Into<String>) -> Line {
  Line::default().text(text)
}

/// A line starting with bold text.
fn bold(text: impl Into<String>) -> Line {
  Line::default().bold(text)
}

impl Line {
  /// The line in the markup, the emphasized parts marked up.
  pub fn render(&self, markup: Markup) -> String {
    self
      .0
      .iter()
      .map(|span| match (markup, span) {
        (_, Span::Text(text))
        | (Markup::Plain, Span::Bold(text) | Span::Code(text)) => {
          text.clone()
        }
        (Markup::Markdown, Span::Bold(text)) => format!("**{text}**"),
        (Markup::Mrkdwn, Span::Bold(text)) => format!("*{text}*"),
        (Markup::Markdown | Markup::Mrkdwn, Span::Code(text)) => {
          format!("`{text}`")
        }
      })
      .collect()
  }

  fn text(mut self, text: impl Into<String>) -> Line {
    self.0.push(Span::Text(text.into()));
    self
  }

  fn bold(mut self, text: impl Into<String>) -> Line {
    self.0.push(Span::Bold(text.into()));
    self
  }

  fn code(mut self, text: impl Into<String>) -> Line {
    self.0.push(Span::Code(text.into()));
    self
  }
}

/// The server's name, and its region if any.
fn server(name: &str, region: &Option<String>) -> Line {
  bold(name).text(fmt_region(region))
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

fn fmt_region(region: &Option<String>) -> String {
  match region {
    Some(region) => format!(" ({region})"),
    None => String::new(),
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
