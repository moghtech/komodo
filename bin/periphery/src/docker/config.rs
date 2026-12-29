use std::{fmt::Write, time::Duration};

use anyhow::{Context, anyhow};
use command::{CommandOptions, run_komodo_standard_command};
use data_encoding::{BASE64, BASE64URL};
use komodo_client::entities::docker::{
  config::{SwarmConfigDetails, SwarmConfigListItem},
  service::SwarmServiceListItem,
};
use periphery_client::api::swarm::CreateSwarmConfig;
use shell_escape::unix::escape;

use super::{
  rotation::{SwarmObject, rotate_swarm_object, service_files},
  *,
};

pub async fn list_swarm_configs(
  services: &[SwarmServiceListItem],
) -> anyhow::Result<Vec<SwarmConfigListItem>> {
  let res = run_komodo_standard_command(
    "List Swarm Configs",
    "docker config ls --format json",
    CommandOptions::default().timeout(Duration::from_secs(10)),
  )
  .await;

  if !res.success {
    return Err(anyhow!("{}", res.combined()).context(
      "Failed to list swarm configs using 'docker config ls'",
    ));
  }

  // The output is in JSONL, need to convert to standard JSON vec.
  let mut res = serde_json::from_str::<Vec<SwarmConfigListItem>>(
    &format!("[{}]", res.stdout.trim().replace('\n', ",")),
  )
  .context("Failed to parse 'docker config ls' response from json")?
  .into_iter()
  .map(|mut res| {
    res.in_use = res
      .name
      .as_ref()
      .map(|name| {
        services
          .iter()
          .any(|service| service.configs.contains(name))
      })
      .unwrap_or_default();
    res
  })
  .collect::<Vec<_>>();

  res.sort_by(|a, b| {
    a.name
      .cmp(&b.name)
      .then_with(|| b.updated_at.cmp(&a.updated_at))
  });

  Ok(res)
}

pub async fn inspect_swarm_config(
  config: &str,
) -> anyhow::Result<SwarmConfigDetails> {
  let res = run_komodo_standard_command(
    "Inspect Swarm Config",
    // `--` so a name beginning with `-` is not parsed as a flag.
    format!("docker config inspect -- {}", escape(config.into())),
    CommandOptions::default().timeout(Duration::from_secs(10)),
  )
  .await;

  if !res.success {
    return Err(anyhow!("{}", res.combined()).context(format!(
      "Failed to inspect swarm config using 'docker config inspect {config}'"
    )));
  }

  let mut res =
    serde_json::from_str::<Vec<SwarmConfigDetails>>(&res.stdout)
      .context(
        "Failed to parse 'docker config inspect' response from json",
      )?
      .pop()
      .with_context(|| {
        format!("Did not find any config matching {config}")
      })?;

  // Convert data back to readable / editable format
  res.spec.iter_mut().next().map(|spec| {
    spec.data.iter_mut().next().map(|data| {
      // Docker marshals the data with standard base64,
      // but fall back to URL-safe in case it is encountered.
      if let Ok(res) = BASE64
        .decode(data.as_bytes())
        .or_else(|_| BASE64URL.decode(data.as_bytes()))
        .map_err(anyhow::Error::new)
        .and_then(|data| {
          String::from_utf8(data).map_err(anyhow::Error::new)
        })
      {
        *data = res;
      }
    })
  });

  Ok(res)
}

pub async fn create_swarm_config(
  CreateSwarmConfig {
    name,
    data,
    labels,
    template_driver,
  }: &CreateSwarmConfig,
) -> anyhow::Result<Log> {
  validate_config_data(data)?;

  let mut flags = String::new();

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

  let command =
    format!("docker config create{flags} {} -", escape(name.into()));
  // The data goes on stdin exactly as given, so the config file holds
  // exactly the content which was entered. Stdin also avoids the size
  // limit of a command (a config can be up to 500KB), and keeps the
  // content out of the arguments any user on the host can read.
  let log = run_komodo_standard_command(
    "Create Config",
    command,
    CommandOptions::default().stdin(data.as_str()),
  )
  .await;

  Ok(log)
}

/// Docker refuses empty config data. Checked before anything is
/// created or removed, so a rotation which can't succeed leaves the
/// existing config untouched.
fn validate_config_data(data: &str) -> anyhow::Result<()> {
  if data.is_empty() {
    return Err(anyhow!("Config data cannot be empty"));
  }
  if data.len() >= super::secret::MAX_SWARM_DATA_BYTES {
    return Err(anyhow!(
      "Config data must be smaller than 500 KiB, got {} bytes",
      data.len()
    ));
  }
  Ok(())
}

pub async fn remove_swarm_configs(
  configs: impl Iterator<Item = &str>,
) -> Log {
  let mut command = String::from("docker config rm");
  // `--` so a name beginning with `-` is not parsed as a flag.
  command += " --";
  for config in configs {
    command += " ";
    command += &escape(config.into());
  }
  run_komodo_standard_command(
    "Remove Swarm Configs",
    command,
    CommandOptions::default(),
  )
  .await
}

impl SwarmObject for CreateSwarmConfig {
  const KIND: &'static str = "config";
  const SWITCH_STAGE: &'static str = "Switch Service Config";

  fn name(&self) -> &str {
    &self.name
  }

  fn renamed(&self, name: String) -> Self {
    CreateSwarmConfig {
      name,
      ..self.clone()
    }
  }

  async fn create(&self) -> anyhow::Result<Log> {
    create_swarm_config(self).await
  }

  async fn remove(name: &str) -> Log {
    remove_swarm_configs([name].into_iter()).await
  }
}

impl DockerClient {
  /// Replaces the config's data without taking down the services
  /// using it, see [rotate_swarm_object].
  pub async fn rotate_swarm_config(
    &self,
    config: &str,
    data: String,
    logs: &mut Vec<Log>,
  ) -> anyhow::Result<()> {
    // Before the config is removed for the recreate.
    validate_config_data(&data)?;
    let config = inspect_swarm_config(config).await?;
    let config_id = config.id.context("Failed to get config id")?;
    let spec = config.spec.context("Failed to get config spec")?;
    let name = spec.name.context("Failed to get config name")?;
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

    let services = self
      .filter_map_swarm_services(|service| {
        let spec = service.spec?;
        let references = spec
          .task_template?
          .container_spec?
          .configs?
          .into_iter()
          .map(|config| (config.config_id, config.file));
        service_files::<CreateSwarmConfig>(
          spec.name, references, &config_id,
        )
      })
      .await?
      .into_iter()
      .collect::<anyhow::Result<Vec<_>>>()?;

    let config = CreateSwarmConfig {
      name,
      data,
      labels,
      template_driver,
    };
    rotate_swarm_object(config, services, logs).await
  }
}
