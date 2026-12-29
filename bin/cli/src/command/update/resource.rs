use anyhow::{Context, anyhow};
use colored::Colorize;
use komodo_client::{
  api::write::{
    UpdateBuild, UpdateDeployment, UpdateRepo, UpdateResourceSync,
    UpdateServer, UpdateStack,
  },
  entities::{
    build::PartialBuildConfig,
    config::cli::args::update::UpdateResource,
    deployment::PartialDeploymentConfig, repo::PartialRepoConfig,
    server::PartialServerConfig, stack::PartialStackConfig,
    sync::PartialResourceSyncConfig,
  },
};
use serde::{Serialize, de::DeserializeOwned};

pub async fn update<
  T: Serialize + DeserializeOwned + ResourceUpdate,
>(
  UpdateResource {
    resource,
    update,
    yes,
  }: &UpdateResource,
) -> anyhow::Result<()> {
  println!("\n{}: Update {}\n", "Mode".dimmed(), T::resource_type());
  println!(" - {}: {resource}", "Name".dimmed());

  // `-` reads the update from stdin, for one holding a secret.
  let update = if update == "-" {
    crate::secret::read_stdin("update", false)?
  } else {
    update.clone()
  };
  let config = parse_update::<T>(&update)
    .context("Failed to deserialize config")?;

  // Only the fields: their values may be secrets
  // (eg. `webhook_secret`, `environment`).
  println!(
    " - {}: {}",
    "Update Fields".dimmed(),
    updated_fields(&config)?.join(", ")
  );

  crate::command::wait_for_enter("update resource", *yes)?;

  config.apply(resource).await
}

/// Parses an update in the query string form (`field=value&...`).
/// The errors name the field and what was expected, never a value:
/// an update read from stdin may hold a secret, and serde's own
/// messages quote the value they failed on (`invalid type: string
/// "...", expected u64`). Redacted the way mogh_config reads a
/// config (its `deserialize_final`).
fn parse_update<T: DeserializeOwned>(
  update: &str,
) -> anyhow::Result<T> {
  use mogh_env_parser::redact_serde_message;
  let deserializer = serde_qs::Deserializer::new(update.as_bytes())
    .map_err(|e| match e {
    // The query string syntax: the message may name a key
    // (redacted all the same), the position tells where.
    serde_qs::Error::Parse(message, position) => anyhow!(
      "Invalid query string at position {position}: {}",
      redact_serde_message(&message)
    ),
    e => anyhow!(
      "Invalid query string: {}",
      redact_serde_message(&e.to_string())
    ),
  })?;
  serde_path_to_error::deserialize(deserializer).map_err(|e| {
    anyhow!(
      "Invalid value for '{}': {}",
      e.path(),
      redact_serde_message(&e.inner().to_string())
    )
  })
}

/// The names of the fields a partial config sets.
fn updated_fields(
  config: &impl Serialize,
) -> anyhow::Result<Vec<String>> {
  let serde_json::Value::Object(fields) =
    serde_json::to_value(config)
      .context("Failed to serialize config")?
  else {
    return Ok(Vec::new());
  };
  Ok(
    fields
      .into_iter()
      .filter(|(_, value)| !value.is_null())
      .map(|(field, _)| field)
      .collect(),
  )
}

pub trait ResourceUpdate {
  fn resource_type() -> &'static str;
  async fn apply(self, resource: &str) -> anyhow::Result<()>;
}

impl ResourceUpdate for PartialBuildConfig {
  fn resource_type() -> &'static str {
    "Build"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateBuild {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update build config")?;
    Ok(())
  }
}

impl ResourceUpdate for PartialDeploymentConfig {
  fn resource_type() -> &'static str {
    "Deployment"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateDeployment {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update deployment config")?;
    Ok(())
  }
}

impl ResourceUpdate for PartialRepoConfig {
  fn resource_type() -> &'static str {
    "Repo"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateRepo {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update repo config")?;
    Ok(())
  }
}

impl ResourceUpdate for PartialServerConfig {
  fn resource_type() -> &'static str {
    "Server"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateServer {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update server config")?;
    Ok(())
  }
}

impl ResourceUpdate for PartialStackConfig {
  fn resource_type() -> &'static str {
    "Stack"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateStack {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update stack config")?;
    Ok(())
  }
}

impl ResourceUpdate for PartialResourceSyncConfig {
  fn resource_type() -> &'static str {
    "Sync"
  }
  async fn apply(self, resource: &str) -> anyhow::Result<()> {
    let client = crate::command::komodo_client().await?;
    client
      .write(UpdateResourceSync {
        id: resource.to_string(),
        config: self,
      })
      .await
      .context("Failed to update sync config")?;
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The confirmation shows which fields change, never their values.
  #[test]
  fn updated_fields_leave_out_values() {
    let config = serde_qs::from_str::<PartialStackConfig>(
      "webhook_secret=hunter2&environment=DB_PASSWORD%3Dhunter2&branch=main",
    )
    .unwrap();
    let mut fields = updated_fields(&config).unwrap();
    fields.sort();
    assert_eq!(fields, ["branch", "environment", "webhook_secret"]);
    assert!(!format!("{fields:?}").contains("hunter2"));
  }

  /// An update parses as serde_qs parses it, the same fields.
  #[test]
  fn updates_parse_like_serde_qs() {
    let update = "webhook_secret=hunter2&environment=DB_PASSWORD%3Dhunter2&branch=main&auto_pull=true&links[0]=https%3A%2F%2Fa";
    let json = |config: PartialStackConfig| {
      serde_json::to_value(config).unwrap()
    };
    assert_eq!(
      json(parse_update(update).unwrap()),
      json(serde_qs::from_str(update).unwrap())
    );
  }

  /// An update which doesn't parse is an error naming the field,
  /// never the value (km prints the whole error chain, and an update
  /// read from stdin may hold a secret). serde_qs's own message
  /// quotes it.
  #[test]
  fn update_errors_leave_out_values() {
    let update = "branch=main&auto_pull=hunter2";
    let qs = serde_qs::from_str::<PartialStackConfig>(update)
      .unwrap_err()
      .to_string();
    assert!(qs.contains("hunter2"), "{qs}");
    let e = format!(
      "{:#}",
      parse_update::<PartialStackConfig>(update).unwrap_err()
    );
    assert!(e.contains("'auto_pull'"), "{e}");
    assert!(e.contains("expected a boolean"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
    // A query string which doesn't parse.
    for update in [
      "webhook_secret=hunter2&webhook_secret[hunter2]=x",
      "environment[hunter2=x",
    ] {
      let e = format!(
        "{:#}",
        parse_update::<PartialStackConfig>(update).unwrap_err()
      );
      assert!(e.contains("Invalid query string"), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
    }
  }
}
