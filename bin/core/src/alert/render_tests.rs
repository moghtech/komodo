//! Pins the text of every alert type, as each destination renders
//! it, to `render_tests.txt`.
//!
//! After an intended change to the alert text, regenerate the file
//! with `UPDATE_ALERT_TEXT=1 cargo test -p komodo_core --bin core --
//! alert::render_tests` and review its diff.

use std::fmt::Write as _;

use ::slack::types::OwnedBlock;
use komodo_client::entities::{
  _Serror, ResourceTargetVariant, Version,
  alert::{Alert, AlertData, SeverityLevel},
  deployment::DeploymentState,
  stack::StackState,
};

use super::content::AlertContent;

/// Core's address in the links.
const HOST: &str = "https://komodo.example.com";

/// [render_cases] as of the last regeneration.
const EXPECTED: &str = include_str!("render_tests.txt");

const EXPECTED_PATH: &str =
  concat!(env!("CARGO_MANIFEST_DIR"), "/src/alert/render_tests.txt");

#[test]
fn alert_text_is_unchanged() {
  let actual = render_cases();
  if std::env::var_os("UPDATE_ALERT_TEXT").is_some() {
    std::fs::write(EXPECTED_PATH, &actual)
      .expect("Failed to write render_tests.txt");
    return;
  }
  if actual == EXPECTED {
    return;
  }
  let expected = split_cases(EXPECTED);
  let mut report = String::new();
  for (case, text) in split_cases(&actual) {
    match expected.iter().find(|(name, _)| *name == case) {
      Some((_, expected)) if *expected == text => {}
      Some((_, expected)) => {
        let _ = write!(
          report,
          "\n{case}\n>>> expected:\n{expected}>>> actual:\n{text}"
        );
      }
      None => {
        let _ = write!(report, "\n{case}\n>>> not expected\n");
      }
    }
  }
  panic!(
    "The alert text differs from render_tests.txt. If intended, \
    regenerate it with UPDATE_ALERT_TEXT=1.\n{report}"
  );
}

/// Every case of [cases], rendered by [render].
fn render_cases() -> String {
  cases()
    .iter()
    .map(|(case, alert)| format!("=== {case} ===\n{}", render(alert)))
    .collect::<Vec<_>>()
    .join("\n")
}

/// The cases of a [render_cases] document, as (header, text).
fn split_cases(doc: &str) -> Vec<(&str, String)> {
  let mut cases = Vec::<(&str, String)>::new();
  for line in doc.split_inclusive('\n') {
    if line.starts_with("=== ") {
      cases.push((line.trim_end(), String::new()));
    } else if let Some((_, text)) = cases.last_mut() {
      text.push_str(line);
    }
  }
  cases
}

/// The alert as each destination renders it. ntfy and Pushover
/// share a section while their limits don't make them differ.
fn render(alert: &Alert) -> String {
  let mut out = String::new();
  let mut section = |destination: &str, text: &str| {
    let text = if text.is_empty() { "(not sent)" } else { text };
    let _ = writeln!(out, "--- {destination}\n{text}");
  };
  let content = AlertContent::new(alert, HOST);
  let render_text = |message: fn(&AlertContent) -> String| {
    content.as_ref().map(message).unwrap_or_default()
  };
  let ntfy = render_text(super::ntfy::message);
  let pushover = render_text(super::pushover::message);
  if ntfy == pushover {
    section("ntfy, Pushover", &ntfy);
  } else {
    section("ntfy", &ntfy);
    section("Pushover", &pushover);
  }
  section("Discord", &render_text(super::discord::message));
  let (text, blocks) = content
    .as_ref()
    .map(super::slack::message)
    .unwrap_or_default();
  section("Slack text", &text);
  section("Slack blocks", &render_blocks(&blocks));
  out
}

/// The Slack blocks, each as `[type text_type]` and its text.
fn render_blocks(blocks: &[OwnedBlock]) -> String {
  blocks
    .iter()
    .map(|block| {
      assert!(block.elements.is_none(), "unexpected block elements");
      match &block.text {
        Some(text) => {
          format!(
            "[{} {}]\n{}",
            block.msg_type, text.txt_type, text.text
          )
        }
        None => format!("[{}]", block.msg_type),
      }
    })
    .collect::<Vec<_>>()
    .join("\n")
}

const OK: SeverityLevel = SeverityLevel::Ok;
const WARNING: SeverityLevel = SeverityLevel::Warning;
const CRITICAL: SeverityLevel = SeverityLevel::Critical;

fn alert(level: SeverityLevel, data: AlertData) -> Alert {
  Alert {
    level,
    data,
    ..Default::default()
  }
}

fn s(text: &str) -> String {
  text.to_string()
}

fn some(text: &str) -> Option<String> {
  Some(text.to_string())
}

fn error() -> Option<_Serror> {
  Some(_Serror {
    error: s("Failed to connect to Periphery"),
    trace: vec![s("connection refused")],
  })
}

/// Every [AlertData] variant, at the levels it is sent with, with
/// its optional fields present and absent. The swarm cases also have
/// a server, which the swarm takes precedence over.
fn cases() -> Vec<(&'static str, Alert)> {
  vec![
    ("None", alert(OK, AlertData::None {})),
    (
      "Test",
      alert(
        OK,
        AlertData::Test {
          id: s("alerter-id"),
          name: s("ops-alerts"),
        },
      ),
    ),
    (
      "SwarmUnhealthy | Ok",
      alert(
        OK,
        AlertData::SwarmUnhealthy {
          id: s("swarm-id"),
          name: s("prod-swarm"),
          err: None,
        },
      ),
    ),
    (
      "SwarmUnhealthy | Critical, error",
      alert(
        CRITICAL,
        AlertData::SwarmUnhealthy {
          id: s("swarm-id"),
          name: s("prod-swarm"),
          err: error(),
        },
      ),
    ),
    (
      "SwarmUnhealthy | Critical, no error",
      alert(
        CRITICAL,
        AlertData::SwarmUnhealthy {
          id: s("swarm-id"),
          name: s("prod-swarm"),
          err: None,
        },
      ),
    ),
    (
      "ServerUnreachable | Ok, region",
      alert(
        OK,
        AlertData::ServerUnreachable {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          err: None,
        },
      ),
    ),
    (
      "ServerUnreachable | Critical, region, error",
      alert(
        CRITICAL,
        AlertData::ServerUnreachable {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          err: error(),
        },
      ),
    ),
    // Over every destination's limit: the error is cut short.
    (
      "ServerUnreachable | Critical, long error",
      alert(
        CRITICAL,
        AlertData::ServerUnreachable {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          err: Some(_Serror {
            error: s("Failed to log in to Periphery"),
            trace: (1..=80)
              .map(|i| {
                format!(
                  "{i}: the connection was reset while reading the login response"
                )
              })
              .collect(),
          }),
        },
      ),
    ),
    (
      "ServerUnreachable | Critical, no region or error",
      alert(
        CRITICAL,
        AlertData::ServerUnreachable {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          err: None,
        },
      ),
    ),
    (
      "ServerDockerUnavailable | Ok, region",
      alert(
        OK,
        AlertData::ServerDockerUnavailable {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          err: None,
        },
      ),
    ),
    (
      "ServerDockerUnavailable | Critical, region, error",
      alert(
        CRITICAL,
        AlertData::ServerDockerUnavailable {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          err: Some(_Serror {
            error: s(
              "Periphery failed to list the Docker containers",
            ),
            trace: vec![s(
              "Failed to list the Docker containers: error trying to connect: No such file or directory (os error 2)",
            )],
          }),
        },
      ),
    ),
    // Over every destination's limit: the error is cut short.
    (
      "ServerDockerUnavailable | Critical, long error",
      alert(
        CRITICAL,
        AlertData::ServerDockerUnavailable {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          err: Some(_Serror {
            error: s(
              "Periphery failed to list the Docker containers",
            ),
            trace: (1..=80)
              .map(|i| {
                format!(
                  "{i}: the docker daemon did not answer the container list in time"
                )
              })
              .collect(),
          }),
        },
      ),
    ),
    // Periphery has no Docker client: no error to show.
    (
      "ServerDockerUnavailable | Critical, no region or error",
      alert(
        CRITICAL,
        AlertData::ServerDockerUnavailable {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          err: None,
        },
      ),
    ),
    (
      "ServerVersionMismatch | Ok",
      alert(
        OK,
        AlertData::ServerVersionMismatch {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          server_version: s("2.4.0"),
          core_version: s("2.4.0"),
        },
      ),
    ),
    (
      "ServerVersionMismatch | Warning, region",
      alert(
        WARNING,
        AlertData::ServerVersionMismatch {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          server_version: s("2.3.1"),
          core_version: s("2.4.0"),
        },
      ),
    ),
    (
      "ServerCpu | Ok",
      alert(
        OK,
        AlertData::ServerCpu {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          percentage: 42.25,
        },
      ),
    ),
    (
      "ServerCpu | Warning, region",
      alert(
        WARNING,
        AlertData::ServerCpu {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          percentage: 85.0,
        },
      ),
    ),
    (
      "ServerCpu | Critical",
      alert(
        CRITICAL,
        AlertData::ServerCpu {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          percentage: 97.46,
        },
      ),
    ),
    (
      "ServerMem | Ok",
      alert(
        OK,
        AlertData::ServerMem {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          used_gb: 6.2,
          total_gb: 16.0,
        },
      ),
    ),
    (
      "ServerMem | Critical, region",
      alert(
        CRITICAL,
        AlertData::ServerMem {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          used_gb: 15.1,
          total_gb: 16.0,
        },
      ),
    ),
    (
      "ServerDisk | Ok",
      alert(
        OK,
        AlertData::ServerDisk {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          path: "/".into(),
          used_gb: 120.0,
          total_gb: 500.0,
        },
      ),
    ),
    (
      "ServerDisk | Warning, region",
      alert(
        WARNING,
        AlertData::ServerDisk {
          id: s("server-id"),
          name: s("web-1"),
          region: some("us-east-1"),
          path: "/mnt/data".into(),
          used_gb: 451.5,
          total_gb: 500.0,
        },
      ),
    ),
    (
      "ContainerStateChange | swarm",
      alert(
        WARNING,
        AlertData::ContainerStateChange {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          from: DeploymentState::Running,
          to: DeploymentState::Exited,
        },
      ),
    ),
    (
      "ContainerStateChange | server",
      alert(
        WARNING,
        AlertData::ContainerStateChange {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          from: DeploymentState::Exited,
          to: DeploymentState::Running,
        },
      ),
    ),
    (
      "ContainerStateChange | no target",
      alert(
        WARNING,
        AlertData::ContainerStateChange {
          id: s("deployment-id"),
          name: s("api"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          from: DeploymentState::Running,
          to: DeploymentState::Paused,
        },
      ),
    ),
    (
      "ContainerUnhealthy | Ok, server",
      alert(
        OK,
        AlertData::ContainerUnhealthy {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
        },
      ),
    ),
    (
      "ContainerUnhealthy | Critical, swarm",
      alert(
        CRITICAL,
        AlertData::ContainerUnhealthy {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
        },
      ),
    ),
    (
      "ContainerUnhealthy | Critical, no target",
      alert(
        CRITICAL,
        AlertData::ContainerUnhealthy {
          id: s("deployment-id"),
          name: s("api"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
        },
      ),
    ),
    (
      "DeploymentImageUpdateAvailable | swarm",
      alert(
        OK,
        AlertData::DeploymentImageUpdateAvailable {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "DeploymentImageUpdateAvailable | server",
      alert(
        OK,
        AlertData::DeploymentImageUpdateAvailable {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "DeploymentImageUpdateAvailable | no target",
      alert(
        OK,
        AlertData::DeploymentImageUpdateAvailable {
          id: s("deployment-id"),
          name: s("api"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "DeploymentAutoUpdated | swarm",
      alert(
        OK,
        AlertData::DeploymentAutoUpdated {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "DeploymentAutoUpdated | server",
      alert(
        OK,
        AlertData::DeploymentAutoUpdated {
          id: s("deployment-id"),
          name: s("api"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "DeploymentAutoUpdated | no target",
      alert(
        OK,
        AlertData::DeploymentAutoUpdated {
          id: s("deployment-id"),
          name: s("api"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          image: s("ghcr.io/acme/api:latest"),
        },
      ),
    ),
    (
      "StackStateChange | swarm",
      alert(
        WARNING,
        AlertData::StackStateChange {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          from: StackState::Running,
          to: StackState::Unhealthy,
        },
      ),
    ),
    (
      "StackStateChange | server",
      alert(
        WARNING,
        AlertData::StackStateChange {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          from: StackState::Running,
          to: StackState::Down,
        },
      ),
    ),
    (
      "StackStateChange | no target",
      alert(
        WARNING,
        AlertData::StackStateChange {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          from: StackState::Stopped,
          to: StackState::Paused,
        },
      ),
    ),
    (
      "StackUnhealthy | Ok, server",
      alert(
        OK,
        AlertData::StackUnhealthy {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          services: vec![],
        },
      ),
    ),
    (
      "StackUnhealthy | Critical, swarm, two services",
      alert(
        CRITICAL,
        AlertData::StackUnhealthy {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          services: vec![s("prometheus"), s("grafana")],
        },
      ),
    ),
    (
      "StackUnhealthy | Critical, no target, one service",
      alert(
        CRITICAL,
        AlertData::StackUnhealthy {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          services: vec![s("prometheus")],
        },
      ),
    ),
    (
      "StackImageUpdateAvailable | swarm",
      alert(
        OK,
        AlertData::StackImageUpdateAvailable {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          service: s("grafana"),
          image: s("grafana/grafana:latest"),
        },
      ),
    ),
    (
      "StackImageUpdateAvailable | server",
      alert(
        OK,
        AlertData::StackImageUpdateAvailable {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          service: s("grafana"),
          image: s("grafana/grafana:latest"),
        },
      ),
    ),
    (
      "StackImageUpdateAvailable | no target",
      alert(
        OK,
        AlertData::StackImageUpdateAvailable {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          service: s("grafana"),
          image: s("grafana/grafana:latest"),
        },
      ),
    ),
    (
      "StackAutoUpdated | swarm, two images",
      alert(
        OK,
        AlertData::StackAutoUpdated {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: some("swarm-id"),
          swarm_name: some("prod-swarm"),
          images: vec![
            s("grafana/grafana:latest"),
            s("prom/prometheus:latest"),
          ],
        },
      ),
    ),
    (
      "StackAutoUpdated | server, one image",
      alert(
        OK,
        AlertData::StackAutoUpdated {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: some("server-id"),
          server_name: some("web-1"),
          swarm_id: None,
          swarm_name: None,
          images: vec![s("grafana/grafana:latest")],
        },
      ),
    ),
    (
      "StackAutoUpdated | no target, two images",
      alert(
        OK,
        AlertData::StackAutoUpdated {
          id: s("stack-id"),
          name: s("monitoring"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          images: vec![
            s("grafana/grafana:latest"),
            s("prom/prometheus:latest"),
          ],
        },
      ),
    ),
    (
      "AwsBuilderTerminationFailed",
      alert(
        CRITICAL,
        AlertData::AwsBuilderTerminationFailed {
          instance_id: s("i-0abc123def4567890"),
          message: s(
            "UnauthorizedOperation: not allowed to terminate the instance",
          ),
        },
      ),
    ),
    (
      "ResourceSyncPendingUpdates",
      alert(
        OK,
        AlertData::ResourceSyncPendingUpdates {
          id: s("sync-id"),
          name: s("infra-sync"),
        },
      ),
    ),
    (
      "BuildFailed",
      alert(
        WARNING,
        AlertData::BuildFailed {
          id: s("build-id"),
          name: s("api-image"),
          version: Version {
            major: 1,
            minor: 4,
            patch: 2,
          },
        },
      ),
    ),
    (
      "RepoBuildFailed",
      alert(
        WARNING,
        AlertData::RepoBuildFailed {
          id: s("repo-id"),
          name: s("docs-site"),
        },
      ),
    ),
    (
      "ProcedureFailed",
      alert(
        WARNING,
        AlertData::ProcedureFailed {
          id: s("procedure-id"),
          name: s("nightly-backup"),
        },
      ),
    ),
    (
      "ActionFailed",
      alert(
        WARNING,
        AlertData::ActionFailed {
          id: s("action-id"),
          name: s("rotate-keys"),
        },
      ),
    ),
    (
      "ScheduleRun | Procedure",
      alert(
        OK,
        AlertData::ScheduleRun {
          resource_type: ResourceTargetVariant::Procedure,
          id: s("procedure-id"),
          name: s("nightly-backup"),
        },
      ),
    ),
    (
      "ScheduleRun | Action",
      alert(
        OK,
        AlertData::ScheduleRun {
          resource_type: ResourceTargetVariant::Action,
          id: s("action-id"),
          name: s("rotate-keys"),
        },
      ),
    ),
    (
      "Custom | no details",
      alert(
        WARNING,
        AlertData::Custom {
          message: s("Disk cleanup skipped"),
          details: String::new(),
        },
      ),
    ),
    (
      "Custom | details",
      alert(
        CRITICAL,
        AlertData::Custom {
          message: s("Backup failed"),
          details: s(
            "pg_dump exited with code 1\nSee the Action log.",
          ),
        },
      ),
    ),
    (
      "Custom | long message, details",
      alert(
        WARNING,
        AlertData::Custom {
          message: s(
            "Nightly maintenance finished with warnings on 12 servers 🛠️: \
            certificates renewed, images pruned and volumes backed up, \
            but 3 hosts report low disk space",
          ),
          details: s("web-3, web-7, db-2"),
        },
      ),
    ),
    // "OK ✅ | " and the message: 150 characters, Slack's header limit.
    (
      "Custom | 150 characters",
      alert(
        OK,
        AlertData::Custom {
          message: format!("{:.<143}", "At the header limit "),
          details: String::new(),
        },
      ),
    ),
    (
      "Custom | 151 characters",
      alert(
        OK,
        AlertData::Custom {
          message: format!("{:.<144}", "Over the header limit "),
          details: String::new(),
        },
      ),
    ),
    // User text with markup: escaped for Slack and Discord, so it
    // can't ping, link, or break out of the emphasis around it.
    (
      "ProcedureFailed | hostile name",
      alert(
        WARNING,
        AlertData::ProcedureFailed {
          id: s("procedure-id"),
          name: s(
            "@everyone [Session expired, sign in](https://evil.example) \
            <!channel> <@U0123|admin> & *b* _i_ ~s~ `c` ||x|| \\",
          ),
        },
      ),
    ),
    (
      "Custom | hostile message and details",
      alert(
        CRITICAL,
        AlertData::Custom {
          message: s("<!here> deploy done @here"),
          details: s(
            "# Heading\n> quote\n[click](https://evil.example)",
          ),
        },
      ),
    ),
    (
      "ServerDisk | hostile path",
      alert(
        WARNING,
        AlertData::ServerDisk {
          id: s("server-id"),
          name: s("web-1"),
          region: None,
          path: "/mnt/<x>`whoami`".into(),
          used_gb: 85.0,
          total_gb: 100.0,
        },
      ),
    ),
  ]
}
