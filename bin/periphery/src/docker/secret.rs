use std::{borrow::Cow, fmt::Write, time::Duration};

use anyhow::{Context, anyhow};
use bollard::query_parameters::ListSecretsOptions;
use command::{CommandOptions, run_komodo_standard_command};
use futures_util::{StreamExt as _, stream::FuturesUnordered};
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
    command += &escape(secret.into());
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

struct ServiceSecretFiles {
  /// Service name
  service: String,
  /// Every file the service mounts the secret as.
  files: Vec<TaskSpecContainerSpecFile>,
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
      name: rotation_tmp_name(&create_secret.name),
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
    .await;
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
    .await;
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
  services: &[ServiceSecretFiles],
  from: &str,
  to: &str,
  logs: &mut Vec<Log>,
) {
  let res = services
    .iter()
    .map(|service| {
      switch_service_references(
        "secret",
        "Switch Service Secret",
        &service.service,
        from,
        to,
        &service.files,
      )
    })
    .collect::<FuturesUnordered<_>>()
    .collect::<Vec<_>>()
    .await;
  logs.extend(res);
}

fn extract_from_service(
  service: SwarmService,
  secret_id: &str,
) -> Option<ServiceSecretFiles> {
  let spec = service.spec?;
  // A service can mount the same secret more than once,
  // eg. at different targets.
  let files = spec
    .task_template?
    .container_spec?
    .secrets?
    .into_iter()
    .filter(|secret| secret.secret_id.as_deref() == Some(secret_id))
    .filter_map(|secret| secret.file)
    .collect::<Vec<_>>();
  if files.is_empty() {
    return None;
  }
  Some(ServiceSecretFiles {
    service: spec.name?,
    files,
  })
}

/// Docker's limit on the length of secret and config names.
const MAX_SWARM_NAME_LEN: usize = 64;

/// The name of the temporary secret / config a rotation switches the
/// services over to. The original name is shortened as needed to fit
/// the suffix within Docker's limit on the length of names.
pub fn rotation_tmp_name(name: &str) -> String {
  let suffix = format!("-tmp-{}", random_string(10));
  let name = name
    .chars()
    .take(MAX_SWARM_NAME_LEN - suffix.len())
    .collect::<String>();
  name + &suffix
}

/// How long switching a service over to another secret / config may
/// take. With `--detach` it's done once Docker accepts the service
/// update, normally within a second. The limit is for a manager
/// which stops answering, so the rotation can't hang on it.
const SWITCH_SERVICE_TIMEOUT: Duration = Duration::from_secs(120);

/// Switches the service's references of the secret / config (`kind`)
/// named `from` over to `to`.
pub async fn switch_service_references(
  kind: &str,
  stage: &str,
  service: &str,
  from: &str,
  to: &str,
  files: &[TaskSpecContainerSpecFile],
) -> Log {
  run_komodo_standard_command(
    stage,
    switch_references_command(kind, service, from, to, files),
    CommandOptions::default().timeout(SWITCH_SERVICE_TIMEOUT),
  )
  .await
}

/// The `docker service update` switching the service's references of
/// the secret / config (`kind`) named `from` over to `to`. With
/// `--{kind}-rm`, Docker removes every reference with the name, so each
/// of the `files` is added back, with the same target and mode.
///
/// `--detach`, as Docker only checks the service specs (not their
/// tasks) when a secret / config is removed. Waiting for the tasks to
/// converge would hold up the rotation, forever on a service whose
/// tasks can't be scheduled.
fn switch_references_command(
  kind: &str,
  service: &str,
  from: &str,
  to: &str,
  files: &[TaskSpecContainerSpecFile],
) -> String {
  let mut command = format!(
    "docker service update --detach --{kind}-rm {}",
    escape(from.into())
  );
  for file in files {
    let _ = write!(
      &mut command,
      " --{kind}-add {}",
      escape(file_reference(to, file).into())
    );
  }
  // `--` so a name beginning with `-` is not parsed as a flag.
  let _ = write!(&mut command, " -- {}", escape(service.into()));
  command
}

/// The `--secret-add` / `--config-add` value for a reference to
/// `source` mounted as `file`. Docker reads it as CSV.
fn file_reference(
  source: &str,
  TaskSpecContainerSpecFile {
    name: target,
    uid,
    gid,
    mode,
  }: &TaskSpecContainerSpecFile,
) -> String {
  let mut fields = vec![format!("source={source}")];
  if let Some(target) = target {
    fields.push(format!("target={target}"));
  }
  if let Some(uid) = uid {
    fields.push(format!("uid={uid}"));
  }
  if let Some(gid) = gid {
    fields.push(format!("gid={gid}"));
  }
  if let Some(mode) = mode {
    fields.push(format!("mode={mode}"));
  }
  fields
    .iter()
    .map(|field| csv_field(field))
    .collect::<Vec<_>>()
    .join(",")
}

/// Quotes a CSV field which needs it, eg. a target path with a comma.
fn csv_field(field: &str) -> Cow<'_, str> {
  if field.contains([',', '"', '\n', '\r']) {
    format!("\"{}\"", field.replace('"', "\"\"")).into()
  } else {
    field.into()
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

  #[test]
  fn rotation_tmp_names_fit_dockers_limit() {
    let name = rotation_tmp_name("db_pass");
    assert!(name.starts_with("db_pass-tmp-"), "{name}");
    assert_eq!(name.len(), "db_pass".len() + 15);
    let long = "production-monitoring-eu_grafana_admin_password_hash";
    assert!(long.len() > MAX_SWARM_NAME_LEN - 15);
    let name = rotation_tmp_name(long);
    assert_eq!(name.len(), MAX_SWARM_NAME_LEN);
    assert!(name.starts_with(&long[..MAX_SWARM_NAME_LEN - 15]));
    assert!(name[MAX_SWARM_NAME_LEN - 15..].starts_with("-tmp-"));
  }

  #[test]
  fn switch_keeps_every_reference() {
    let file = |target: &str, mode| TaskSpecContainerSpecFile {
      name: Some(target.to_string()),
      uid: Some(String::from("0")),
      gid: Some(String::from("0")),
      mode,
    };
    let command = switch_references_command(
      "secret",
      "app_web",
      "db_pass",
      "db_pass-tmp-1234567890",
      &[
        file("db_pass", Some(292)),
        file("/app/conf/db pass,old", Some(256)),
      ],
    );
    assert_eq!(
      shlex::split(&command).unwrap(),
      [
        "docker",
        "service",
        "update",
        "--detach",
        "--secret-rm",
        "db_pass",
        "--secret-add",
        "source=db_pass-tmp-1234567890,target=db_pass,uid=0,gid=0,mode=292",
        "--secret-add",
        "source=db_pass-tmp-1234567890,\"target=/app/conf/db pass,old\",uid=0,gid=0,mode=256",
        "--",
        "app_web",
      ]
    );
    let command = switch_references_command(
      "config",
      "app_web",
      "nginx.conf",
      "nginx.conf-tmp",
      &[TaskSpecContainerSpecFile::default()],
    );
    assert_eq!(
      command,
      "docker service update --detach --config-rm nginx.conf --config-add source=nginx.conf-tmp -- app_web"
    );
  }
}
