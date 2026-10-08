use std::{fmt::Write, time::Duration};

use anyhow::Context as _;
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_komodo_shell_command,
  run_komodo_standard_command,
};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::entities::{
  deployment::{
    Conversion, Deployment, DeploymentConfig, DeploymentImage,
    conversions_from_str, extract_registry_domain,
  },
  docker::service::SwarmService,
  environment_vars_from_str,
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::swarm::{
  CreateSwarmService, GetSwarmServiceLog, GetSwarmServiceLogSearch,
  InspectSwarmService, RemoveSwarmServices, RollbackSwarmService,
  UpdateSwarmService,
};
use shell_escape::unix::escape;
use tracing::Instrument;

use crate::{
  config::periphery_config,
  docker::docker_login,
  helpers::{
    format_log_grep, push_conversions, push_environment,
    push_extra_args, push_labels,
  },
  state::docker_client,
};

impl Resolve<crate::api::Args> for InspectSwarmService {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<SwarmService> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    client.inspect_swarm_service(&self.service).await
  }
}

impl Resolve<crate::api::Args> for GetSwarmServiceLog {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let GetSwarmServiceLog {
      service,
      tail,
      timestamps,
      no_task_ids,
      no_resolve,
      details,
    } = self;
    let timestamps = if timestamps {
      " --timestamps"
    } else {
      Default::default()
    };
    let no_task_ids = if no_task_ids {
      " --no-task-ids"
    } else {
      Default::default()
    };
    let no_resolve = if no_resolve {
      " --no-resolve"
    } else {
      Default::default()
    };
    let details = if details {
      " --details"
    } else {
      Default::default()
    };
    let service = escape(service.into());
    let command = format!(
      "docker service logs --tail {tail}{timestamps}{no_task_ids}{no_resolve}{details} -- {service}",
    );
    Ok(
      run_komodo_standard_command(
        "Get Swarm Service Log",
        command,
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for GetSwarmServiceLogSearch {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let GetSwarmServiceLogSearch {
      service,
      terms,
      combinator,
      invert,
      timestamps,
      no_task_ids,
      no_resolve,
      details,
    } = self;
    let timestamps = if timestamps {
      " --timestamps"
    } else {
      Default::default()
    };
    let no_task_ids = if no_task_ids {
      " --no-task-ids"
    } else {
      Default::default()
    };
    let no_resolve = if no_resolve {
      " --no-resolve"
    } else {
      Default::default()
    };
    let details = if details {
      " --details"
    } else {
      Default::default()
    };
    let grep = format_log_grep(&terms, combinator, invert);
    let service = escape(service.into());
    let command = format!(
      "docker service logs --tail 5000{timestamps}{no_task_ids}{no_resolve}{details} {service} 2>&1 | {grep}",
    );
    Ok(
      run_komodo_shell_command(
        "Search Swarm Service Log",
        command,
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for RemoveSwarmServices {
  #[instrument(
    "RemoveSwarmServices",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      services = serde_json::to_string(&self.services).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let mut command = String::from("docker service rm");
    // `--` so a service beginning with `-` is not parsed as a flag.
    command += " --";
    for service in self.services {
      command += " ";
      command += &escape(service.into());
    }
    Ok(
      run_komodo_standard_command(
        "Remove Swarm Services",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for RollbackSwarmService {
  #[instrument(
    "RollbackSwarmService",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      service = self.service,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Rollback Swarm Service",
        format!(
          "docker service rollback -- {}",
          escape(self.service.into())
        ),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for CreateSwarmService {
  #[instrument(
    "CreateSwarmService",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      deployment = &self.deployment.name,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> Result<Self::Response, Self::Error> {
    let CreateSwarmService {
      mut deployment,
      registry_token,
      mut replacers,
    } = self;

    let mut logs = Vec::new();

    let mut interpolator =
      Interpolator::new(None, &periphery_config().secrets);
    interpolator.interpolate_deployment(&mut deployment)?;
    replacers.extend(interpolator.secret_replacers);

    let image = if let DeploymentImage::Image { image } =
      &deployment.config.image
    {
      if image.is_empty() {
        logs.push(Log::error(
          "Get Image",
          String::from("Deployment does not have image attached"),
        ));
        return Ok(logs);
      }
      image
    } else {
      logs.push(Log::error(
        "Get Image",
        String::from(
          "Deployment does not have build replaced by Core",
        ),
      ));
      return Ok(logs);
    };

    let use_with_registry_auth = match docker_login(
      &extract_registry_domain(image)?,
      &deployment.config.image_registry_account,
      registry_token.as_deref(),
    )
    .await
    {
      Ok(res) => res,
      Err(e) => {
        logs.push(Log::error(
          "Docker Login",
          format_serror(
            &e.context("Failed to login to docker registry").into(),
          ),
        ));
        return Ok(logs);
      }
    };

    // Before the existing service is removed,
    // so an invalid configuration leaves it running.
    let command = docker_service_create_command(
      &deployment,
      image,
      use_with_registry_auth,
    )
    .context(
      "Unable to generate valid docker service create command",
    )?;

    // Remove the existing service under the previously deployed name,
    // in case the name configuration changed since the last deploy.
    let log = (RemoveSwarmServices {
      services: vec![deployment.deployed_name().to_string()],
    })
    .resolve(args)
    .await;

    // This is only necessary when it successfully
    // takes down existing service before redeploy.
    if let Ok(log) = log
      && log.success
    {
      logs.push(log)
    }

    let span = info_span!("ExecuteDockerServiceCreate");
    if let Some(log) = run_komodo_command_with_sanitization(
      "Docker Service Create",
      command,
      CommandOptions::default(),
      KomodoCommandMode::Shell,
      &replacers,
    )
    .instrument(span)
    .await
    {
      logs.push(log)
    };

    Ok(logs)
  }
}

fn docker_service_create_command(
  deployment: &Deployment,
  image: &str,
  use_with_registry_auth: bool,
) -> anyhow::Result<String> {
  let name = deployment.custom_name();
  let DeploymentConfig {
    volumes,
    ports,
    network,
    command,
    environment,
    labels,
    extra_args,
    replicas,
    ..
  } = &deployment.config;
  // `--detach` returns once the service is created, like the stack
  // deploys. Otherwise it waits for the service to converge, which
  // never happens when its tasks can't start (eg. the image can't be
  // pulled, or no node matches a constraint), and the deploy would
  // hang. The task states show the convergence instead.
  let mut res = format!(
    "docker service create --detach --name {name} --network {network}"
  );

  // Unless the extra args set the replicas themselves,
  // or a global mode, which takes none.
  if !sets_replicas_or_global_mode(extra_args) {
    write!(&mut res, " --replicas {replicas}")?;
  }

  push_conversions(
    &mut res,
    &conversions_from_str(ports).context("Invalid ports")?,
    "-p",
  )?;

  push_mounts(
    &mut res,
    &conversions_from_str(volumes).context("Invalid volumes")?,
  )?;

  push_environment(
    &mut res,
    &environment_vars_from_str(environment)
      .context("Invalid environment")?,
  )?;

  push_labels(
    &mut res,
    &environment_vars_from_str(labels).context("Invalid labels")?,
  )?;

  if use_with_registry_auth {
    res += " --with-registry-auth";
  }

  push_extra_args(&mut res, extra_args)?;

  // The image may come from a Build, which other users can edit,
  // and the command runs in a shell.
  write!(&mut res, " {}", escape(image.into()))?;

  if !command.is_empty() {
    write!(&mut res, " {command}")?;
  }

  Ok(res)
}

impl Resolve<crate::api::Args> for UpdateSwarmService {
  #[instrument(
    "UpdateSwarmService",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      service = self.service,
      update = serde_json::to_string(&self).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> Result<Self::Response, Self::Error> {
    let UpdateSwarmService {
      service,
      registry_account,
      registry_token,
      image,
      replicas,
      rollback,
      extra_args,
    } = self;

    let mut command = String::from("docker service update");

    if let Some(image) = image {
      write!(
        &mut command,
        " --image {}",
        escape(image.as_str().into())
      )?;

      match docker_login(
        &extract_registry_domain(&image)?,
        &registry_account.unwrap_or_default(),
        registry_token.as_deref(),
      )
      .await
      {
        Ok(res) if res => {
          write!(&mut command, " --with-registry-auth")?;
        }
        Ok(_) => {}
        Err(e) => {
          return Ok(Log::error(
            "Docker Login",
            format_serror(
              &e.context("Failed to login to docker registry").into(),
            ),
          ));
        }
      };
    }

    if let Some(replicas) = replicas {
      write!(&mut command, " --replicas={replicas}")?;
    }

    if rollback {
      write!(&mut command, " --rollback")?;
    }

    push_extra_args(&mut command, &extra_args)?;

    // `--` so a name beginning with `-` is not parsed as a flag.
    write!(&mut command, " -- {}", escape(service.into()))?;

    let span = info_span!("ExecuteDockerServiceUpdate");
    let log = run_komodo_standard_command(
      "Docker Service Update",
      command,
      CommandOptions::default(),
    )
    .instrument(span)
    .await;

    Ok(log)
  }
}

/// Whether the extra args set `--replicas`,
/// or a global `--mode` (which can't take replicas).
fn sets_replicas_or_global_mode(extra_args: &[String]) -> bool {
  let args = extra_args.join(" ");
  let tokens = shlex::split(&args).unwrap_or_else(|| {
    args.split_whitespace().map(str::to_string).collect()
  });
  tokens.iter().enumerate().any(|(i, token)| {
    // Matched exactly, as eg. `--replicas-max-per-node` is another flag.
    token == "--replicas"
      || token.starts_with("--replicas=")
      || token.starts_with("--mode=global")
      || (token == "--mode"
        && tokens
          .get(i + 1)
          .is_some_and(|mode| mode.starts_with("global")))
  })
}

pub fn push_mounts(
  command: &mut String,
  mounts: &[Conversion],
) -> anyhow::Result<()> {
  for Conversion { local, container } in mounts {
    let (typ, src) = if local == "tmpfs" {
      ("tmpfs", None)
    } else if local.starts_with('/') || local.starts_with('.') {
      ("bind", Some(local))
    } else {
      ("volume", Some(local))
    };
    let (dst, readonly) =
      if let Some((container, mode)) = container.split_once(':') {
        (container, mode == "ro")
      } else {
        (container.as_str(), false)
      };
    write!(command, " --mount type={typ}")
      .context("Failed to format mounts 'type'")?;
    if let Some(src) = src {
      write!(command, ",src={src}")
        .context("Failed to format mounts 'src'")?;
    }
    write!(command, ",dst={dst}")
      .context("Failed to format mounts 'dst'")?;
    if readonly {
      command.push_str(",ro=true");
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
  }

  #[test]
  fn replicas_come_from_the_config_unless_extra_args_set_them() {
    assert!(!sets_replicas_or_global_mode(&[]));
    assert!(!sets_replicas_or_global_mode(&args(&[
      "--constraint node.role==worker"
    ])));
    assert!(sets_replicas_or_global_mode(&args(&["--replicas 3"])));
    assert!(sets_replicas_or_global_mode(&args(&["--replicas=3"])));
    assert!(sets_replicas_or_global_mode(&args(&[
      "--mode", "global"
    ])));
    assert!(sets_replicas_or_global_mode(&args(&[
      "--mode global-job"
    ])));
    assert!(sets_replicas_or_global_mode(&args(&["--mode=global"])));
    // Replicated modes take replicas.
    assert!(!sets_replicas_or_global_mode(&args(&[
      "--mode replicated-job"
    ])));
    // A different flag, which caps the tasks per node.
    assert!(!sets_replicas_or_global_mode(&args(&[
      "--replicas-max-per-node 1"
    ])));
    assert!(!sets_replicas_or_global_mode(&args(&[
      "--replicas-max-per-node=1"
    ])));
    assert!(sets_replicas_or_global_mode(&args(&[
      "--replicas-max-per-node 1",
      "--replicas 2"
    ])));
  }

  #[test]
  fn service_create_passes_the_replicas() {
    let mut deployment = Deployment {
      name: String::from("web"),
      ..Default::default()
    };
    deployment.config.replicas = 3;
    let command = docker_service_create_command(
      &deployment,
      "nginx:latest",
      false,
    )
    .unwrap();
    assert!(command.contains(" --replicas 3 "), "{command}");
    // Doesn't wait for the service to converge.
    assert!(
      command.starts_with("docker service create --detach "),
      "{command}"
    );

    deployment.config.extra_args =
      args(&["--replicas-max-per-node 1"]);
    let command = docker_service_create_command(
      &deployment,
      "nginx:latest",
      false,
    )
    .unwrap();
    assert!(command.contains(" --replicas 3 "), "{command}");

    deployment.config.extra_args = args(&["--mode global"]);
    let command = docker_service_create_command(
      &deployment,
      "nginx:latest",
      false,
    )
    .unwrap();
    assert!(!command.contains("--replicas"), "{command}");
  }

  #[test]
  fn service_create_escapes_the_image() {
    let deployment = Deployment {
      name: String::from("web"),
      ..Default::default()
    };
    let command = docker_service_create_command(
      &deployment,
      "nginx:latest$(touch /tmp/pwned)",
      false,
    )
    .unwrap();
    assert!(
      command.ends_with(" 'nginx:latest$(touch /tmp/pwned)'"),
      "{command}"
    );
  }
}
