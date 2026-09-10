use std::sync::OnceLock;

use serde::Serialize;

use super::*;

pub async fn send_alert(
  url: &str,
  alert: &Alert,
) -> anyhow::Result<()> {
  let level = fmt_level(alert.level);
  let content = match &alert.data {
    AlertData::Test { id, name } => {
      let link = resource_link(ResourceTargetVariant::Alerter, id);
      format!(
        "{level} | If you see this message, then Alerter **{name}** is **working**\n{link}"
      )
    }
    AlertData::SwarmUnhealthy { id, name, err } => {
      let link = resource_link(ResourceTargetVariant::Swarm, id);
      match alert.level {
        SeverityLevel::Ok => {
          format!(
            "{level} | Swarm **{name}** is now **healthy**\n{link}"
          )
        }
        SeverityLevel::Critical => {
          let err = err
            .as_ref()
            .map(|e| format!("\n**error**: {e:#?}"))
            .unwrap_or_default();
          format!(
            "{level} | Swarm **{name}** is **unhealthy** ❌\n{link}{err}"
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
          format!(
            "{level} | **{name}**{region} is now **connected**\n{link}"
          )
        }
        SeverityLevel::Critical => {
          let err = err
            .as_ref()
            .map(|e| format!("\n**error**: {e:#?}"))
            .unwrap_or_default();
          format!(
            "{level} | **{name}**{region} is **unreachable** ❌\n{link}{err}"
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
            "{level} | **{name}**{region} | Periphery version now matches Core version ✅\n{link}"
          )
        }
        _ => {
          format!(
            "{level} | **{name}**{region} | Version mismatch detected ⚠️\nPeriphery: **{server_version}** | Core: **{core_version}**\n{link}"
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
        "{level} | **{name}**{region} cpu usage at **{percentage:.1}%**\n{link}"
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
        "{level} | **{name}**{region} memory usage at **{percentage:.1}%** 💾\n\nUsing **{used_gb:.1} GiB** / **{total_gb:.1} GiB**\n{link}"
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
        "{level} | **{name}**{region} disk usage at **{percentage:.1}%** 💿\nmount point: `{path:?}`\nusing **{used_gb:.1} GiB** / **{total_gb:.1} GiB**\n{link}"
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
      let to = fmt_docker_container_state(to);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "📦 Deployment **{name}** is now **{to}**{target}\nprevious: **{from}**\n{link}"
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
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      let reason = super::unhealthy_reason(swarm_name);
      match alert.level {
        SeverityLevel::Ok => format!(
          "{level} | Deployment **{name}** is **healthy** again{target}\n{link}"
        ),
        _ => format!(
          "{level} | Deployment **{name}** is **unhealthy** 🤒 ({reason}){target}\n{link}"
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
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "⬆ Deployment **{name}** has an update available{target}\nimage: **{image}**\n{link}"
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
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "⬆ Deployment **{name}** was updated automatically ⏫{target}\nimage: **{image}**\n{link}"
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
      let to = fmt_stack_state(to);
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "🥞 Stack **{name}** is now {to}{target}\nprevious: **{from}**\n{link}"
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
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      let reason = super::unhealthy_reason(swarm_name);
      match alert.level {
        SeverityLevel::Ok => format!(
          "{level} | Stack **{name}** is **healthy** again{target}\n{link}"
        ),
        _ => {
          let services = services.join(", ");
          format!(
            "{level} | Stack **{name}** has **unhealthy** services 🤒 ({reason}){target}\nservices: **{services}**\n{link}"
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
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "⬆ Stack **{name}** has an update available{target}\nservice: **{service}**\nimage: **{image}**\n{link}"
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
      let images = images.join(", ");
      let target = if let Some(swarm) = swarm_name {
        format!("\nswarm: **{swarm}**")
      } else if let Some(server) = server_name {
        format!("\nserver: **{server}**")
      } else {
        String::new()
      };
      format!(
        "⬆ Stack **{name}** was updated automatically ⏫{target}\n{images_label}: **{images}**\n{link}"
      )
    }
    AlertData::AwsBuilderTerminationFailed {
      instance_id,
      message,
    } => {
      format!(
        "{level} | Failed to terminated AWS builder instance\ninstance id: **{instance_id}**\n{message}"
      )
    }
    AlertData::ResourceSyncPendingUpdates { id, name } => {
      let link =
        resource_link(ResourceTargetVariant::ResourceSync, id);
      format!(
        "{level} | Pending resource sync updates on **{name}**\n{link}"
      )
    }
    AlertData::BuildFailed { id, name, version } => {
      let link = resource_link(ResourceTargetVariant::Build, id);
      format!(
        "{level} | Build **{name}** failed\nversion: **v{version}**\n{link}"
      )
    }
    AlertData::RepoBuildFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Repo, id);
      format!("{level} | Repo build for **{name}** failed\n{link}")
    }
    AlertData::ProcedureFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Procedure, id);
      format!("{level} | Procedure **{name}** failed\n{link}")
    }
    AlertData::ActionFailed { id, name } => {
      let link = resource_link(ResourceTargetVariant::Action, id);
      format!("{level} | Action **{name}** failed\n{link}")
    }
    AlertData::ScheduleRun {
      resource_type,
      id,
      name,
    } => {
      let link = resource_link(*resource_type, id);
      format!(
        "{level} | **{name}** ({resource_type}) | Scheduled run started 🕝\n{link}"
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
  };

  if content.is_empty() {
    return Ok(());
  }

  let VariablesAndSecrets { variables, secrets } =
    get_variables_and_secrets().await?;
  let mut url_interpolated = url.to_string();

  let mut interpolator =
    Interpolator::new(Some(&variables), &secrets);

  interpolator.interpolate_string(&mut url_interpolated)?;

  send_message(&url_interpolated, &content)
    .await
    .map_err(|e| {
      let replacers = interpolator
        .secret_replacers
        .into_iter()
        .collect::<Vec<_>>();
      let sanitized_error =
        svi::replace_in_string(&format!("{e:?}"), &replacers);
      anyhow::Error::msg(format!(
        "Error with request to Discord: {sanitized_error}"
      ))
    })
}

async fn send_message(
  url: &str,
  content: &str,
) -> anyhow::Result<()> {
  let body = DiscordMessageBody { content };

  let response = http_client()
    .post(url)
    .json(&body)
    .send()
    .await
    .context("Failed to send message")?;

  let status = response.status();

  if status.is_success() {
    Ok(())
  } else {
    let text = response.text().await.with_context(|| {
      format!("Failed to send message to Discord | {status} | failed to get response text")
    })?;
    Err(anyhow::anyhow!(
      "Failed to send message to Discord | {status} | {text}"
    ))
  }
}

fn http_client() -> &'static reqwest::Client {
  static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
  CLIENT.get_or_init(reqwest::Client::new)
}

#[derive(Serialize)]
struct DiscordMessageBody<'a> {
  content: &'a str,
}
