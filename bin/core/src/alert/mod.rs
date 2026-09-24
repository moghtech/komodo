use std::collections::{HashMap, HashSet};

use anyhow::{Context, anyhow};
use database::mungos::{find::find_collect, mongodb::bson::doc};
use futures_util::future::join_all;
use interpolate::Interpolator;
use komodo_client::entities::{
  ResourceTargetVariant,
  alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
  alerter::*,
  deployment::DeploymentState,
  komodo_timestamp,
  stack::StackState,
};

use crate::helpers::query::get_variables_and_secrets;
use crate::helpers::{
  maintenance::is_in_maintenance, query::VariablesAndSecrets,
};
use crate::{
  config::core_config,
  encryption::{self, ALERTER_ENDPOINT_URL},
  state::db_client,
};

mod discord;
mod ntfy;
mod pushover;
mod slack;

pub async fn send_alerts(alerts: &[Alert]) {
  if alerts.is_empty() {
    return;
  }

  let Ok(alerters) = find_collect(
    &db_client().alerters,
    doc! { "config.enabled": true },
    None,
  )
  .await
  .inspect_err(|e| {
    error!(
      "ERROR sending alerts | failed to get alerters from db | {e:#}"
    )
  }) else {
    return;
  };

  let handles = alerts
    .iter()
    .map(|alert| send_alert_to_alerters(&alerters, alert));

  join_all(handles).await;
}

async fn send_alert_to_alerters(alerters: &[Alerter], alert: &Alert) {
  if alerters.is_empty() {
    return;
  }

  let handles = alerters
    .iter()
    .map(|alerter| send_alert_to_alerter(alerter, alert));

  join_all(handles)
    .await
    .into_iter()
    .filter_map(|res| res.err())
    .for_each(|e| error!("{e:#}"));
}

/// Whether an alert was actually sent to an alerter,
/// or skipped by one of the alerter's filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertSendResult {
  Sent,
  Skipped(&'static str),
}

pub async fn send_alert_to_alerter(
  alerter: &Alerter,
  alert: &Alert,
) -> anyhow::Result<AlertSendResult> {
  // Don't send if not enabled
  if !alerter.config.enabled {
    return Ok(AlertSendResult::Skipped("the Alerter is disabled"));
  }

  if is_in_maintenance(
    &alerter.config.maintenance_windows,
    komodo_timestamp(),
  ) {
    return Ok(AlertSendResult::Skipped(
      "the Alerter is in a maintenance window",
    ));
  }

  let alert_variant: AlertDataVariant = (&alert.data).into();

  // In the test case, we don't want the filters inside this
  // block to stop the test from being sent to the alerting endpoint.
  if alert_variant != AlertDataVariant::Test {
    // Don't send if alert type not configured on the alerter
    if !alerter.config.alert_types.is_empty()
      && !alerter.config.alert_types.contains(&alert_variant)
    {
      return Ok(AlertSendResult::Skipped(
        "the alert type is not in the Alerter's alert types",
      ));
    }

    // Don't send if resource is in the blacklist
    if alerter.config.except_resources.contains(&alert.target) {
      return Ok(AlertSendResult::Skipped(
        "the target resource is excluded by the Alerter",
      ));
    }

    // Don't send if whitelist configured and target is not included
    if !alerter.config.resources.is_empty()
      && !alerter.config.resources.contains(&alert.target)
    {
      return Ok(AlertSendResult::Skipped(
        "the target resource is not in the Alerter's resources",
      ));
    }
  }

  // The endpoint url is stored encrypted.
  let mut endpoint = alerter.config.endpoint.clone();
  open_endpoint_url(&mut endpoint, &alerter.id).with_context(
    || format!("Failed to send alert to Alerter {}", alerter.name),
  )?;

  let res = match &endpoint {
    AlerterEndpoint::Custom(CustomAlerterEndpoint { url }) => {
      send_custom_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Custom Alerter {}",
          alerter.name
        )
      })
    }
    AlerterEndpoint::Slack(SlackAlerterEndpoint { url }) => {
      slack::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Slack Alerter {}",
          alerter.name
        )
      })
    }
    AlerterEndpoint::Discord(DiscordAlerterEndpoint { url }) => {
      discord::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Discord Alerter {}",
          alerter.name
        )
      })
    }
    AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, email }) => {
      ntfy::send_alert(url, email.as_deref(), alert)
        .await
        .with_context(|| {
          format!(
            "Failed to send alert to ntfy Alerter {}",
            alerter.name
          )
        })
    }
    AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }) => {
      pushover::send_alert(url, alert).await.with_context(|| {
        format!(
          "Failed to send alert to Pushover Alerter {}",
          alerter.name
        )
      })
    }
  };
  res.map(|_| AlertSendResult::Sent)
}

/// Decrypts the url of an alerter endpoint read from the database.
fn open_endpoint_url(
  endpoint: &mut AlerterEndpoint,
  alerter_id: &str,
) -> anyhow::Result<()> {
  let url = match endpoint {
    AlerterEndpoint::Custom(CustomAlerterEndpoint { url })
    | AlerterEndpoint::Slack(SlackAlerterEndpoint { url })
    | AlerterEndpoint::Discord(DiscordAlerterEndpoint { url })
    | AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, .. })
    | AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }) => {
      url
    }
  };
  *url = encryption::open(url, ALERTER_ENDPOINT_URL, alerter_id)?
    .to_string();
  Ok(())
}

async fn send_custom_alert(
  url: &str,
  alert: &Alert,
) -> anyhow::Result<()> {
  let url = EndpointUrl::interpolate(url).await?;

  let res = reqwest::Client::new()
    .post(&url.interpolated)
    .json(alert)
    .send()
    .await
    .map_err(|e| {
      url.sanitize_error("Error with request", e.without_url())
    })
    .context("failed at post request to alerter")?;
  let status = res.status();
  if !status.is_success() {
    let text = res
      .text()
      .await
      .map_err(|e| {
        url.sanitize_error("Error with response", e.without_url())
      })
      .context("failed to get response text on alerter response")?;
    return Err(anyhow!(
      "post to alerter failed | {status} | {}",
      url.redact(&text)
    ));
  }
  Ok(())
}

/// Shown in place of an alerter endpoint url.
const REDACTED_URL: &str = "<redacted url>";

/// An alerter endpoint url, decrypted and with the variables and
/// secrets interpolated.
///
/// The url is itself a secret (Slack / Discord webhook urls, ntfy
/// topics, Pushover tokens, custom urls with tokens), and http
/// client errors include the request url. Errors sending to it are
/// logged and shown in Update logs, so they must pass through
/// [EndpointUrl::sanitize_error] / [EndpointUrl::redact] first.
struct EndpointUrl<'a> {
  /// As configured (decrypted).
  raw: &'a str,
  /// With the variables and secrets interpolated.
  interpolated: String,
  /// The interpolated secret values, and their names.
  secret_replacers: HashSet<(String, String)>,
}

impl<'a> EndpointUrl<'a> {
  async fn interpolate(raw: &'a str) -> anyhow::Result<Self> {
    let VariablesAndSecrets { variables, secrets } =
      get_variables_and_secrets().await?;
    Self::interpolate_with(raw, &variables, &secrets)
  }

  fn interpolate_with(
    raw: &'a str,
    variables: &HashMap<String, String>,
    secrets: &HashMap<String, String>,
  ) -> anyhow::Result<Self> {
    let mut interpolated = raw.to_string();
    let mut interpolator =
      Interpolator::new(Some(variables), secrets);
    // The interpolation error includes the url.
    if let Err(e) = interpolator.interpolate_string(&mut interpolated)
    {
      return Err(anyhow!(
        "Failed to interpolate the endpoint url | {}",
        redact_urls(&format!("{e:#}"), &[raw])
      ));
    }
    Ok(EndpointUrl {
      raw,
      interpolated,
      secret_replacers: interpolator.secret_replacers,
    })
  }

  /// The text with the url and the interpolated secrets replaced.
  fn redact(&self, text: &str) -> String {
    let text = redact_urls(text, &[self.raw, &self.interpolated]);
    svi::replace_in_string(&text, &self.secret_replacers)
  }

  /// An error sending to the url, redacted, as
  /// `{context}: {error:?}`.
  fn sanitize_error(
    &self,
    context: &str,
    e: impl std::fmt::Debug,
  ) -> anyhow::Error {
    anyhow::Error::msg(format!(
      "{context}: {}",
      self.redact(&format!("{e:?}"))
    ))
  }
}

/// Replaces the urls in the text: as given, as url parsing normalizes
/// them (as http clients print them), and their path and query, which
/// may show up on their own (eg. echoed in a response body, or in
/// the url of a redirect from http to https).
fn redact_urls(text: &str, urls: &[&str]) -> String {
  let mut targets = Vec::new();
  for url in urls {
    let url = url.trim();
    if url.is_empty() {
      continue;
    }
    targets.push(url.to_string());
    let Ok(parsed) = reqwest::Url::parse(url) else {
      continue;
    };
    targets.push(parsed.as_str().to_string());
    if parsed.path().len() > 1 {
      targets.push(parsed.path().to_string());
    }
    if let Some(query) = parsed.query().filter(|q| !q.is_empty()) {
      targets.push(query.to_string());
    }
  }
  // Longest first, so a url isn't left partly
  // replaced by one of its parts.
  targets.sort_by_key(|target| std::cmp::Reverse(target.len()));
  targets.dedup();
  let mut text = text.to_string();
  for target in targets {
    text = text.replace(&target, REDACTED_URL);
  }
  text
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

fn fmt_level(level: SeverityLevel) -> &'static str {
  match level {
    SeverityLevel::Critical => "CRITICAL 🚨",
    SeverityLevel::Warning => "WARNING ‼️",
    SeverityLevel::Ok => "OK ✅",
  }
}

fn resource_link(
  resource_type: ResourceTargetVariant,
  id: &str,
) -> String {
  komodo_client::entities::resource_link(
    &core_config().host,
    resource_type,
    id,
  )
}

/// Standard message content format
/// used by Ntfy, Pushover.
fn standard_alert_content(alert: &Alert) -> String {
  let level = fmt_level(alert.level);
  match &alert.data {
    AlertData::Test { id, name } => {
      let link = resource_link(ResourceTargetVariant::Alerter, id);
      format!(
        "{level} | If you see this message, then Alerter {name} is working\n{link}",
      )
    }
    AlertData::SwarmUnhealthy { id, name, err } => {
      let link = resource_link(ResourceTargetVariant::Swarm, id);
      match alert.level {
        SeverityLevel::Ok => {
          format!("{level} | Swarm {name} is now healthy\n{link}")
        }
        SeverityLevel::Critical => {
          let err = err
            .as_ref()
            .map(|e| format!("\nerror: {e:#?}"))
            .unwrap_or_default();
          format!(
            "{level} | Swarm {name} is unhealthy ❌\n{link}{err}"
          )
        }
        _ => unreachable!(),
      }
    }
    AlertData::ServerUnreachable {
      id,
      name,
      region,
      err,
    } => {
      let region = fmt_region(region);
      let link = resource_link(ResourceTargetVariant::Server, id);
      match alert.level {
        SeverityLevel::Ok => {
          format!("{level} | {name}{region} is now connected\n{link}")
        }
        SeverityLevel::Critical => {
          let err = err
            .as_ref()
            .map(|e| format!("\nerror: {e:#?}"))
            .unwrap_or_default();
          format!(
            "{level} | {name}{region} is unreachable ❌\n{link}{err}"
          )
        }
        _ => unreachable!(),
      }
    }
    AlertData::ServerVersionMismatch {
      id,
      name,
      region,
      server_version,
      core_version,
    } => {
      let region = fmt_region(region);
      let link = resource_link(ResourceTargetVariant::Server, id);
      match alert.level {
        SeverityLevel::Ok => {
          format!(
            "{level} | {name}{region} | Periphery version now matches Core version ✅\n{link}"
          )
        }
        _ => {
          format!(
            "{level} | {name}{region} | Version mismatch detected ⚠️\nPeriphery: {server_version} | Core: {core_version}\n{link}"
          )
        }
      }
    }
    AlertData::ServerCpu {
      id,
      name,
      region,
      percentage,
    } => {
      let region = fmt_region(region);
      let link = resource_link(ResourceTargetVariant::Server, id);
      format!(
        "{level} | {name}{region} cpu usage at {percentage:.1}%\n{link}",
      )
    }
    AlertData::ServerMem {
      id,
      name,
      region,
      used_gb,
      total_gb,
    } => {
      let region = fmt_region(region);
      let link = resource_link(ResourceTargetVariant::Server, id);
      let percentage = 100.0 * used_gb / total_gb;
      format!(
        "{level} | {name}{region} memory usage at {percentage:.1}%💾\n\nUsing {used_gb:.1} GiB / {total_gb:.1} GiB\n{link}",
      )
    }
    AlertData::ServerDisk {
      id,
      name,
      region,
      path,
      used_gb,
      total_gb,
    } => {
      let region = fmt_region(region);
      let link = resource_link(ResourceTargetVariant::Server, id);
      let percentage = 100.0 * used_gb / total_gb;
      format!(
        "{level} | {name}{region} disk usage at {percentage:.1}%💿\nmount point: {path:?}\nusing {used_gb:.1} GiB / {total_gb:.1} GiB\n{link}",
      )
    }
    AlertData::ContainerStateChange {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      from,
      to,
    } => {
      let link = resource_link(ResourceTargetVariant::Deployment, id);
      let to_state = fmt_docker_container_state(to);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "📦Deployment {name} is now {to_state}{target}\nprevious: {from}\n{link}",
      )
    }
    AlertData::ContainerUnhealthy {
      id,
      name,
      server_id: _server_id,
      server_name,
      swarm_id: _swarm_id,
      swarm_name,
    } => {
      let link = resource_link(ResourceTargetVariant::Deployment, id);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      let reason = unhealthy_reason(swarm_name);
      match alert.level {
        SeverityLevel::Ok => format!(
          "{level} | Deployment {name} is healthy again{target}\n{link}"
        ),
        _ => format!(
          "{level} | Deployment {name} is unhealthy 🤒 ({reason}){target}\n{link}"
        ),
      }
    }
    AlertData::DeploymentImageUpdateAvailable {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      image,
    } => {
      let link = resource_link(ResourceTargetVariant::Deployment, id);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "⬆ Deployment {name} has an update available{target}\nimage: {image}\n{link}",
      )
    }
    AlertData::DeploymentAutoUpdated {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      image,
    } => {
      let link = resource_link(ResourceTargetVariant::Deployment, id);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "⬆ Deployment {name} was updated automatically{target}\nimage: {image}\n{link}",
      )
    }
    AlertData::StackStateChange {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      from,
      to,
    } => {
      let link = resource_link(ResourceTargetVariant::Stack, id);
      let to_state = fmt_stack_state(to);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "🥞 Stack {name} is now {to_state}{target}\nprevious: {from}\n{link}",
      )
    }
    AlertData::StackUnhealthy {
      id,
      name,
      server_id: _server_id,
      server_name,
      swarm_id: _swarm_id,
      swarm_name,
      services,
    } => {
      let link = resource_link(ResourceTargetVariant::Stack, id);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      let reason = unhealthy_reason(swarm_name);
      match alert.level {
        SeverityLevel::Ok => format!(
          "{level} | Stack {name} is healthy again{target}\n{link}"
        ),
        _ => {
          let services = services.join(", ");
          format!(
            "{level} | Stack {name} has unhealthy services 🤒 ({reason}){target}\nservices: {services}\n{link}"
          )
        }
      }
    }
    AlertData::StackImageUpdateAvailable {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      service,
      image,
    } => {
      let link = resource_link(ResourceTargetVariant::Stack, id);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "⬆ Stack {name} has an update available{target}\nservice: {service}\nimage: {image}\n{link}",
      )
    }
    AlertData::StackAutoUpdated {
      id,
      name,
      swarm_id: _swarm_id,
      swarm_name,
      server_id: _server_id,
      server_name,
      images,
    } => {
      let link = resource_link(ResourceTargetVariant::Stack, id);
      let images_label =
        if images.len() > 1 { "images" } else { "image" };
      let images_str = images.join(", ");
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: {swarm}")
      } else if let Some(server) = server_name {
        format!("\nserver: {server}")
      } else {
        String::new()
      };
      format!(
        "⬆ Stack {name} was updated automatically ⏫{target}\n{images_label}: {images_str}\n{link}",
      )
    }
    AlertData::AwsBuilderTerminationFailed {
      instance_id,
      message,
    } => {
      format!(
        "{level} | Failed to terminate AWS builder instance\ninstance id: {instance_id}\n{message}",
      )
    }
    AlertData::ResourceSyncPendingUpdates { id, name } => {
      let link =
        resource_link(ResourceTargetVariant::ResourceSync, id);
      format!(
        "{level} | Pending resource sync updates on {name}\n{link}",
      )
    }
    AlertData::BuildFailed { id, name, version } => {
      let link = resource_link(ResourceTargetVariant::Build, id);
      format!(
        "{level} | Build {name} failed\nversion: v{version}\n{link}",
      )
    }
    AlertData::RepoBuildFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Repo, id);
      format!("{level} | Repo build for {name} failed\n{link}",)
    }
    AlertData::ProcedureFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Procedure, id);
      format!("{level} | Procedure {name} failed\n{link}")
    }
    AlertData::ActionFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Action, id);
      format!("{level} | Action {name} failed\n{link}")
    }
    AlertData::ScheduleRun {
      resource_type,
      id,
      name,
    } => {
      let link = resource_link(*resource_type, id);
      format!(
        "{level} | {name} ({resource_type}) | Scheduled run started 🕝\n{link}"
      )
    }
    AlertData::Custom { message, details } => {
      format!(
        "{level} | {message}{}",
        if details.is_empty() {
          String::new()
        } else {
          format!("\n{details}")
        }
      )
    }
    AlertData::None {} => Default::default(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const RAW: &str = "https://hooks.example.com/services/T000/B000/XXSECRETXX?token=hunter2";

  fn no_secret(text: &str) {
    for secret in ["XXSECRETXX", "hunter2", "tok3n"] {
      assert!(!text.contains(secret), "{secret} in: {text}");
    }
  }

  fn endpoint(raw: &str) -> EndpointUrl<'_> {
    EndpointUrl::interpolate_with(
      raw,
      &HashMap::new(),
      &HashMap::new(),
    )
    .unwrap()
  }

  /// A reqwest error which carries the url, without any network.
  async fn reqwest_error(url: &str) -> reqwest::Error {
    let url = url.replacen("https://", "ftp://", 1);
    reqwest::Client::new().post(url).send().await.unwrap_err()
  }

  #[tokio::test]
  async fn send_errors_do_not_include_the_url() {
    let url = endpoint(RAW);

    // reqwest puts the url in its errors.
    let e = reqwest_error(&url.interpolated).await;
    assert!(format!("{e} {e:?}").contains("XXSECRETXX"));

    // Stripped where the reqwest error is at hand.
    let e = reqwest_error(&url.interpolated).await.without_url();
    no_secret(&format!("{e} {e:?}"));

    // Redacted as text otherwise (eg. the Slack client).
    let e =
      anyhow::Error::from(reqwest_error(&url.interpolated).await)
        .context("Failed to send message");
    let e = url.sanitize_error("Error with request to Slack", e);
    let message = format!("{e:#}");
    no_secret(&message);
    assert!(message.contains(REDACTED_URL), "{message}");
  }

  #[test]
  fn url_forms_are_redacted() {
    let url = endpoint(RAW);
    // Echoed in a response body, or redirected to https.
    for text in [
      "Cannot POST /services/T000/B000/XXSECRETXX",
      "invalid query token=hunter2",
      "error following redirect for url \
      (https://other.example.com/services/T000/B000/XXSECRETXX)",
    ] {
      no_secret(&url.redact(text));
    }
    // As url parsing normalizes it.
    assert_eq!(
      redact_urls(
        "error sending request for url (https://ntfy.example.com/)",
        &["HTTPS://NTFY.example.com"],
      ),
      "error sending request for url (<redacted url>)"
    );
    // Other text is left alone.
    assert_eq!(url.redact("status 404"), "status 404");
    assert_eq!(redact_urls("text", &["", "  "]), "text");
  }

  #[test]
  fn interpolated_secrets_are_redacted() {
    let secrets = HashMap::from([(
      String::from("SLACK_TOKEN"),
      String::from("tok3n"),
    )]);
    let raw = "https://hooks.example.com/[[SLACK_TOKEN]]";
    let url =
      EndpointUrl::interpolate_with(raw, &HashMap::new(), &secrets)
        .unwrap();
    assert_eq!(url.interpolated, "https://hooks.example.com/tok3n");
    let text = url.redact(&format!(
      "for url ({}) | echoed: tok3n",
      url.interpolated
    ));
    no_secret(&text);
    assert!(text.contains("<SLACK_TOKEN>"), "{text}");
  }

  #[test]
  fn interpolation_errors_do_not_include_the_url() {
    let raw = "https://hooks.example.com/XXSECRETXX[[[[oops";
    let Err(e) = EndpointUrl::interpolate_with(
      raw,
      &HashMap::new(),
      &HashMap::new(),
    ) else {
      panic!("interpolation should fail");
    };
    no_secret(&format!("{e:#}"));
  }
}
