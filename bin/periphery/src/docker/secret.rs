use std::fmt::Write;

use anyhow::{Context, anyhow};
use bollard::query_parameters::ListSecretsOptions;
use command::{CommandOptions, run_komodo_standard_command};
use futures_util::{TryStreamExt as _, stream::FuturesUnordered};
use komodo_client::entities::{
  all_logs_success,
  docker::{
    secret::{SecretSpec, SwarmSecret, SwarmSecretListItem},
    service::{SwarmService, SwarmServiceListItem},
    task::TaskSpecContainerSpecFile,
  },
  random_string,
  update::Log,
};
use periphery_client::api::swarm::CreateSwarmSecret;
use shell_escape::unix::escape;

use super::DockerClient;

impl DockerClient {
  pub async fn list_swarm_secrets(
    &self,
    services: &[SwarmServiceListItem],
  ) -> anyhow::Result<Vec<SwarmSecretListItem>> {
    let mut secrets = self
      .docker
      .list_secrets(Option::<ListSecretsOptions>::None)
      .await
      .context("Failed to query for swarm secret list")?
      .into_iter()
      .map(|secret| convert_secret_list_item(secret, services))
      .collect::<Vec<_>>();

    secrets.sort_by(|a, b| {
      a.name
        .cmp(&b.name)
        .then_with(|| b.updated_at.cmp(&a.updated_at))
    });

    Ok(secrets)
  }

  pub async fn inspect_swarm_secret(
    &self,
    secret_id: &str,
  ) -> anyhow::Result<SwarmSecret> {
    self
      .docker
      .inspect_secret(secret_id)
      .await
      .map(convert_secret)
      .with_context(|| {
        format!(
          "Failed to query for swarm secret with id {secret_id}"
        )
      })
  }
}

fn convert_secret_list_item(
  secret: bollard::models::Secret,
  services: &[SwarmServiceListItem],
) -> SwarmSecretListItem {
  let (name, driver, templating) = secret
    .spec
    .map(|spec| {
      (
        spec.name,
        spec.driver.map(|driver| driver.name),
        spec.templating.map(|driver| driver.name),
      )
    })
    .unwrap_or_default();
  let in_use = name
    .as_ref()
    .map(|name| {
      services
        .iter()
        .any(|service| service.secrets.contains(name))
    })
    .unwrap_or_default();
  SwarmSecretListItem {
    id: secret.id,
    name,
    driver,
    templating,
    in_use,
    created_at: secret.created_at,
    updated_at: secret.updated_at,
  }
}

fn convert_secret(secret: bollard::models::Secret) -> SwarmSecret {
  SwarmSecret {
    id: secret.id,
    version: secret.version.map(super::convert_object_version),
    created_at: secret.created_at,
    updated_at: secret.updated_at,
    spec: secret.spec.map(|spec| SecretSpec {
      name: spec.name,
      labels: spec.labels,
      data: spec.data,
      driver: spec.driver.map(super::convert_driver),
      templating: spec.templating.map(super::convert_driver),
    }),
  }
}

pub async fn create_swarm_secret(
  CreateSwarmSecret {
    name,
    data,
    driver,
    labels,
    template_driver,
  }: &CreateSwarmSecret,
) -> anyhow::Result<Log> {
  let driver = driver.as_deref().filter(|driver| !driver.is_empty());
  validate_secret_data(data, driver)?;

  let mut flags = String::new();

  if let Some(driver) = driver {
    write!(&mut flags, " --driver {}", escape(driver.into()))?;
  }

  for label in labels {
    write!(&mut flags, " --label {}", escape(label.into()))?;
  }

  if let Some(driver) = template_driver {
    write!(
      &mut flags,
      " --template-driver {}",
      escape(driver.into())
    )?;
  }

  let name = escape(name.into());
  // The data goes on stdin exactly as given. Programs read a secret
  // byte for byte, so a trimmed space or an added trailing newline
  // would break eg. a password. Stdin also keeps it out of the
  // command, whose arguments any user on the host can read.
  // A driver provides the value itself, and Docker refuses any
  // data source (even `-`) alongside it.
  let (command, stdin) = if driver.is_some() {
    (format!("docker secret create{flags} {name}"), None)
  } else {
    (
      format!("docker secret create{flags} {name} -"),
      Some(data.as_str()),
    )
  };
  let log = run_komodo_standard_command(
    "Create Secret",
    command,
    CommandOptions::default().stdin(stdin),
  )
  .await;

  Ok(log)
}

/// Docker's limit on the size of secret and config data.
pub const MAX_SWARM_DATA_BYTES: usize = 500 * 1024;

/// Docker takes a secret's value from either its data or its driver,
/// never both, and refuses empty data. Checked before anything is
/// created or removed, so a rotation which can't succeed leaves the
/// existing secret untouched.
fn validate_secret_data(
  data: &str,
  driver: Option<&str>,
) -> anyhow::Result<()> {
  match driver {
    Some(driver) if !data.is_empty() => Err(anyhow!(
      "The secret gets its value from the '{driver}' driver, so its data must be empty"
    )),
    Some(_) => Ok(()),
    None if data.is_empty() => {
      Err(anyhow!("Secret data cannot be empty"))
    }
    None if data.len() >= MAX_SWARM_DATA_BYTES => Err(anyhow!(
      "Secret data must be smaller than 500 KiB, got {} bytes",
      data.len()
    )),
    None => Ok(()),
  }
}

pub async fn remove_swarm_secrets(
  secrets: impl Iterator<Item = &str>,
) -> Log {
  let mut command = String::from("docker secret rm");
  // `--` so a name beginning with `-` is not parsed as a flag.
  command += " --";
  for secret in secrets {
    command += " ";
    command += secret;
  }
  run_komodo_standard_command(
    "Remove Swarm Secrets",
    command,
    CommandOptions::default(),
  )
  .await
}

pub async fn recreate_swarm_secret(
  secret: &CreateSwarmSecret,
  logs: &mut Vec<Log>,
) -> anyhow::Result<()> {
  let remove =
    remove_swarm_secrets([secret.name.as_str()].into_iter()).await;
  let success = remove.success;
  logs.push(remove);
  if !success {
    return Ok(());
  }
  let log = create_swarm_secret(secret).await?;
  logs.push(log);
  Ok(())
}

struct ServiceSecretFile {
  /// Service name
  service: String,
  /// Secret file spec
  file: TaskSpecContainerSpecFile,
}

impl DockerClient {
  pub async fn rotate_swarm_secret(
    &self,
    secret: &str,
    data: String,
    logs: &mut Vec<Log>,
  ) -> anyhow::Result<()> {
    let secret = self.inspect_swarm_secret(secret).await?;
    let secret_id = secret.id.context("Failed to get secret id")?;
    let spec = secret.spec.context("Failed to get secret spec")?;
    let name = spec.name.context("Failed to get secret name")?;
    let driver = spec.driver.map(|driver| driver.name);
    let labels = spec
      .labels
      .map(|labels| {
        labels
          .into_iter()
          .map(|(variable, value)| format!("{variable}={value}"))
          .collect::<Vec<_>>()
      })
      .unwrap_or_default();
    let template_driver =
      spec.templating.map(|templating| templating.name);

    // Before the secret is removed for the recreate.
    validate_secret_data(
      &data,
      driver.as_deref().filter(|driver| !driver.is_empty()),
    )?;

    let create_secret = CreateSwarmSecret {
      name,
      data,
      driver,
      labels,
      template_driver,
    };

    let services = self
      .filter_map_swarm_services(|service| {
        extract_from_service(service, &secret_id)
      })
      .await?;
    if services.is_empty() {
      return recreate_swarm_secret(&create_secret, logs).await;
    }

    // Create a tmp secret for rotation
    let tmp_create_config = CreateSwarmSecret {
      name: format!(
        "{}-tmp-{}",
        create_secret.name,
        random_string(10)
      ),
      data: create_secret.data.clone(),
      driver: create_secret.driver.clone(),
      labels: create_secret.labels.clone(),
      template_driver: create_secret.template_driver.clone(),
    };
    let log = create_swarm_secret(&tmp_create_config).await?;
    logs.push(log);
    if !all_logs_success(logs) {
      return Ok(());
    }

    // Update services to tmp
    switch_services_secret(
      &services,
      &create_secret.name,
      &tmp_create_config.name,
      logs,
    )
    .await?;
    if !all_logs_success(logs) {
      return Ok(());
    }

    // Recreate actual secret
    recreate_swarm_secret(&create_secret, logs).await?;
    if !all_logs_success(logs) {
      return Ok(());
    }

    // Update back to original
    switch_services_secret(
      &services,
      &tmp_create_config.name,
      &create_secret.name,
      logs,
    )
    .await?;
    if !all_logs_success(logs) {
      return Ok(());
    }

    // Remove tmp secret
    let log = remove_swarm_secrets(
      [tmp_create_config.name.as_str()].into_iter(),
    )
    .await;
    logs.push(log);

    Ok(())
  }
}

async fn switch_services_secret(
  services: &[ServiceSecretFile],
  from: &str,
  to: &str,
  logs: &mut Vec<Log>,
) -> anyhow::Result<()> {
  let res = services
    .iter()
    .map(|service| async move {
      switch_service_secret(&service.service, from, to, &service.file)
        .await
    })
    .collect::<FuturesUnordered<_>>()
    .try_collect::<Vec<_>>()
    .await?;
  logs.extend(res);
  Ok(())
}

async fn switch_service_secret(
  service: &str,
  from: &str,
  to: &str,
  TaskSpecContainerSpecFile {
    name: path,
    uid,
    gid,
    mode,
  }: &TaskSpecContainerSpecFile,
) -> anyhow::Result<Log> {
  let mut command = format!(
    "docker service update --secret-rm {from} --secret-add source={to}"
  );

  // Add same file mount options
  if let Some(container_path) = path {
    write!(&mut command, ",target={container_path}")?;
  }
  if let Some(uid) = uid {
    write!(&mut command, ",uid={uid}")?;
  }
  if let Some(gid) = gid {
    write!(&mut command, ",gid={gid}")?;
  }
  if let Some(mode) = mode {
    write!(&mut command, ",mode={mode}")?;
  }

  // `--` so a name beginning with `-` is not parsed as a flag.
  write!(&mut command, " -- {service}")?;

  let log = run_komodo_standard_command(
    "Switch Service Secret",
    command,
    CommandOptions::default(),
  )
  .await;

  Ok(log)
}

fn extract_from_service(
  service: SwarmService,
  secret_id: &str,
) -> Option<ServiceSecretFile> {
  let spec = service.spec?;
  let secrets = spec.task_template?.container_spec?.secrets?;
  let secret = secrets.into_iter().find(|cfg| {
    cfg
      .secret_id
      .as_ref()
      .map(|id| id == secret_id)
      .unwrap_or_default()
  })?;
  Some(ServiceSecretFile {
    service: spec.name?,
    file: secret.file?,
  })
}

#[cfg(test)]
mod tests {
  use super::{MAX_SWARM_DATA_BYTES, validate_secret_data};

  #[test]
  fn secret_data_follows_docker_rules() {
    assert!(validate_secret_data("hunter2", None).is_ok());
    assert!(validate_secret_data(" spaced\n", None).is_ok());
    assert!(validate_secret_data("", None).is_err());
    assert!(
      validate_secret_data(&"a".repeat(MAX_SWARM_DATA_BYTES), None)
        .is_err()
    );
    // A driver provides the value, so data must be empty.
    assert!(validate_secret_data("", Some("vault")).is_ok());
    assert!(validate_secret_data("hunter2", Some("vault")).is_err());
  }
}
