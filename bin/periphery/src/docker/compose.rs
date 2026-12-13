use std::time::Duration;

use anyhow::{Context, anyhow};
use command::{CommandOptions, run_komodo_standard_command};
use komodo_client::entities::stack::*;
use serde::{Deserialize, Serialize};

use crate::config::periphery_config;

pub fn docker_compose() -> &'static str {
  if periphery_config().legacy_compose_cli {
    "docker-compose"
  } else {
    "docker compose"
  }
}

/// The `compose pull` flag to skip services with a `build` section, which
/// would otherwise fail the whole pull for a locally built image.
///
/// Empty for the legacy `docker-compose` (Compose v1) CLI, which does not
/// have the flag and would reject the command outright.
pub fn ignore_buildable() -> &'static str {
  if periphery_config().legacy_compose_cli {
    ""
  } else {
    " --ignore-buildable"
  }
}

pub async fn list_compose_projects()
-> anyhow::Result<Vec<ComposeProject>> {
  let docker_compose = docker_compose();
  let res = run_komodo_standard_command(
    "List Projects",
    format!("{docker_compose} ls --all --format json"),
    CommandOptions::default().timeout(Duration::from_secs(5)),
  )
  .await;

  if !res.success {
    return Err(anyhow!("{}", res.combined()).context(format!(
      "Failed to list compose projects using {docker_compose} ls"
    )));
  }

  let mut res =
    serde_json::from_str::<Vec<DockerComposeLsItem>>(&res.stdout)
      .with_context(|| res.stdout.clone())
      .with_context(|| {
        format!(
          "Failed to parse '{docker_compose} ls' response from json"
        )
      })?
      .into_iter()
      .filter(|item| !item.name.is_empty())
      .map(|item| ComposeProject {
        name: item.name,
        status: item.status,
        compose_files: item
          .config_files
          .split(',')
          .map(str::to_string)
          .collect(),
      })
      .collect::<Vec<_>>();

  res.sort_by(|a, b| {
    a.status.cmp(&b.status).then_with(|| a.name.cmp(&b.name))
  });

  Ok(res)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockerComposeLsItem {
  #[serde(default, alias = "Name")]
  pub name: String,
  #[serde(alias = "Status")]
  pub status: Option<String>,
  /// Comma seperated list of paths
  #[serde(default, alias = "ConfigFiles")]
  pub config_files: String,
}

/// One entry per compose service, named as compose names it, like
/// Core's own parsing of the compose files. A service with
/// `deploy.replicas` runs `{project}-{service}-{i}` containers, which
/// Core matches to the service by its container name prefix: they
/// aren't separate services, and compose doesn't know them by
/// `{service}-{i}` (per service restart, logs, image update checks).
pub fn parse_compose_services(
  raw_config: &str,
  project_name: &str,
  services: &mut Vec<StackServiceNames>,
) -> anyhow::Result<()> {
  let compose = serde_yaml_ng::from_str::<ComposeFile>(raw_config)
    .context("Failed to parse compose contents")?;

  for (
    service_name,
    ComposeService {
      container_name,
      image,
      ..
    },
  ) in compose.services
  {
    services.push(StackServiceNames {
      container_name: container_name
        .unwrap_or_else(|| format!("{project_name}-{service_name}")),
      service_name,
      image: image.unwrap_or_default(),
      image_digest: None,
    });
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn replicated_services_are_one_service() {
    let mut services = Vec::new();
    parse_compose_services(
      "services:\n  web:\n    image: nginx:1.27\n    deploy:\n      replicas: 3\n  db:\n    image: postgres:17\n    container_name: my-db\n",
      "app",
      &mut services,
    )
    .unwrap();
    services.sort_by(|a, b| a.service_name.cmp(&b.service_name));
    let names = services
      .iter()
      .map(|s| {
        (
          s.service_name.as_str(),
          s.container_name.as_str(),
          s.image.as_str(),
        )
      })
      .collect::<Vec<_>>();
    assert_eq!(
      names,
      [
        ("db", "my-db", "postgres:17"),
        ("web", "app-web", "nginx:1.27"),
      ]
    );
  }
}
