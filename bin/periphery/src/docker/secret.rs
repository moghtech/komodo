use std::fmt::Write;

use anyhow::{Context, anyhow};
use bollard::query_parameters::ListSecretsOptions;
use command::{CommandOptions, run_komodo_standard_command};
use komodo_client::entities::{
  docker::{
    secret::{SecretSpec, SwarmSecret, SwarmSecretListItem},
    service::SwarmServiceListItem,
  },
  update::Log,
};
use periphery_client::api::swarm::CreateSwarmSecret;
use shell_escape::unix::escape;

use super::{
  DockerClient,
  rotation::{SwarmObject, rotate_swarm_object, service_files},
  url_path_name,
};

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
      .inspect_secret(url_path_name("secret", secret_id)?)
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
    command += &escape(secret.into());
  }
  run_komodo_standard_command(
    "Remove Swarm Secrets",
    command,
    CommandOptions::default(),
  )
  .await
}

impl SwarmObject for CreateSwarmSecret {
  const KIND: &'static str = "secret";
  const SWITCH_STAGE: &'static str = "Switch Service Secret";

  fn name(&self) -> &str {
    &self.name
  }

  fn renamed(&self, name: String) -> Self {
    CreateSwarmSecret {
      name,
      ..self.clone()
    }
  }

  async fn create(&self) -> anyhow::Result<Log> {
    create_swarm_secret(self).await
  }

  async fn remove(name: &str) -> Log {
    remove_swarm_secrets([name].into_iter()).await
  }
}

impl DockerClient {
  /// Replaces the secret's data without taking down the services
  /// using it, see [rotate_swarm_object].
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

    let services = self
      .filter_map_swarm_services(|service| {
        let spec = service.spec?;
        let references = spec
          .task_template?
          .container_spec?
          .secrets?
          .into_iter()
          .map(|secret| (secret.secret_id, secret.file));
        service_files::<CreateSwarmSecret>(
          spec.name, references, &secret_id,
        )
      })
      .await?
      .into_iter()
      .collect::<anyhow::Result<Vec<_>>>()?;

    let secret = CreateSwarmSecret {
      name,
      data,
      driver,
      labels,
      template_driver,
    };
    rotate_swarm_object(secret, services, logs).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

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
