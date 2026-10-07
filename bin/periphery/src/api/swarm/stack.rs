use std::{
  fmt::Write,
  path::{Path, PathBuf},
};

use anyhow::{Context as _, anyhow};
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_komodo_standard_command,
};
use environment::read_env_files;
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  entities::{
    all_logs_success,
    docker::stack::SwarmStack,
    stack::{
      AdditionalEnvFile, ComposeFile, ComposeService,
      StackServiceNames,
    },
    update::Log,
  },
  parsers::parse_multiline_command,
};
use mogh_resolver::Resolve;
use periphery_client::api::{
  DeployStackResponse,
  swarm::{DeploySwarmStack, InspectSwarmStack, RemoveSwarmStacks},
};
use tracing::Instrument as _;

use crate::{
  config::periphery_config,
  helpers::push_extra_args,
  stack::{
    maybe_login_registry, maybe_wrap_command, validate_files,
    wrapper_include, write::write_stack,
  },
  state::docker_client,
};

impl Resolve<crate::api::Args> for InspectSwarmStack {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<SwarmStack> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    client.inspect_swarm_stack(self.stack).await
  }
}

impl Resolve<crate::api::Args> for RemoveSwarmStacks {
  #[instrument(
    "RemoveSwarmStacks",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stacks = serde_json::to_string(&self.stacks).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let mut command = String::from("docker stack rm");
    // This defaults to true, only need when false
    if !self.detach {
      command += " --detach=false"
    }
    // `--` so a stack beginning with `-` is not parsed as a flag.
    command += " --";
    for stack in self.stacks {
      command += " ";
      command += &stack;
    }
    Ok(
      run_komodo_standard_command(
        "Remove Swarm Stacks",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for DeploySwarmStack {
  #[instrument(
    "DeploySwarmStack",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = self.stack.name,
      repo = self.repo.as_ref().map(|repo| &repo.name),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> Result<Self::Response, Self::Error> {
    let DeploySwarmStack {
      mut stack,
      repo,
      git_token,
      registry_token,
      mut replacers,
    } = self;

    let mut res = DeployStackResponse::default();

    let mut interpolator =
      Interpolator::new(None, &periphery_config().secrets);
    // Only interpolate Stack. Repo interpolation will be handled
    // by the CloneRepo / PullOrCloneRepo call.
    interpolator
      .interpolate_stack(&mut stack)?
      .push_logs(&mut res.logs);
    replacers.extend(interpolator.secret_replacers);

    let (run_directory, env_file_path) = match write_stack(
      &stack,
      repo.as_ref(),
      git_token,
      replacers.clone(),
      &mut res,
      args,
    )
    .await
    {
      Ok(res) => res,
      Err(e) => {
        res
          .logs
          .push(Log::error("Write Stack", format_serror(&e.into())));
        return Ok(res);
      }
    };

    // Canonicalize the path to ensure it exists, and is the cleanest path to the run directory.
    let run_directory = run_directory.canonicalize().context(
      "Failed to validate run directory on host after stack write (canonicalize error)",
    )?;

    validate_files(&stack, &run_directory, &mut res).await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    let use_with_registry_auth =
      maybe_login_registry(&stack, registry_token, &mut res.logs)
        .await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    // Pre deploy
    if !stack.config.pre_deploy.is_none() {
      let pre_deploy_path =
        run_directory.join(&stack.config.pre_deploy.path);
      let span = info_span!("ExecutePreDeploy");
      if let Some(log) = run_komodo_command_with_sanitization(
        "Pre Deploy",
        &stack.config.pre_deploy.command,
        CommandOptions::default().path(pre_deploy_path.as_path()),
        if stack.config.pre_deploy.shell_mode {
          KomodoCommandMode::Shell
        } else {
          KomodoCommandMode::Multiline
        },
        &replacers,
      )
      .instrument(span)
      .await
      {
        res.logs.push(log);
        if !all_logs_success(&res.logs) {
          return Ok(res);
        }
      };
    }

    let file_args = stack.compose_file_paths().join(" -c ");

    // This will be the last project name, which is the one that needs to be destroyed.
    // Might be different from the current project name, if user renames stack / changes to custom project name.
    let last_project_name = stack.project_name(false);
    let project_name = stack.project_name(true);

    // Parse wrapper configuration once for reuse
    let compose_cmd_wrapper =
      parse_multiline_command(&stack.config.compose_cmd_wrapper);
    let wrapper_include = wrapper_include(
      &stack.config.compose_cmd_wrapper_include,
      &compose_cmd_wrapper,
      "deploy",
    );

    // `docker stack deploy` has no `--env-file`, it interpolates the
    // compose files with its own environment. So the env files are
    // read like `docker compose --env-file` reads them, and passed as
    // the environment of the `docker stack` commands.
    let env = match read_env_files(&env_file_paths(
      &run_directory,
      env_file_path,
      &stack.config.additional_env_files,
    )) {
      Ok(env) => env,
      Err(e) => {
        res.logs.push(Log::error(
          "Read Env Files",
          format_serror(&e.into()),
        ));
        return Ok(res);
      }
    };

    // Uses 'docker stack config' command to extract services (including image)
    // after performing interpolation
    {
      let command = format!("docker stack config -c {file_args}");
      let (command, wrapped) = match maybe_wrap_command(
        command,
        &compose_cmd_wrapper,
        &wrapper_include,
        "config",
      ) {
        Ok(result) => result,
        Err(log) => {
          res.logs.push(log);
          return Ok(res);
        }
      };
      let mode = if wrapped {
        KomodoCommandMode::Shell
      } else {
        KomodoCommandMode::Standard
      };
      let span = info_span!("GetStackConfig", command);
      let Some(config_log) = run_komodo_command_with_sanitization(
        "Stack Config",
        command,
        CommandOptions::default()
          .path(run_directory.as_path())
          .env(&env),
        mode,
        &replacers,
      )
      .instrument(span)
      .await
      else {
        // Only reachable if command is empty,
        // not the case since it is provided above.
        unreachable!()
      };
      if !config_log.success {
        res.logs.push(config_log);
        return Ok(res);
      }
      let compose =
        serde_yaml_ng::from_str::<ComposeFile>(&config_log.stdout)
          .context("Failed to parse compose contents")?;
      // Store sanitized stack config output
      res.merged_config = Some(config_log.stdout);
      for (service_name, ComposeService { image, .. }) in
        compose.services
      {
        let image = image.unwrap_or_default();
        res.services.push(StackServiceNames {
          // Swarm names the services `{stack}_{service}`.
          container_name: format!("{project_name}_{service_name}"),
          service_name,
          image,
          image_digest: None,
        });
      }
    }

    if stack.config.destroy_before_deploy
      // Also check if project name changed, which also requires taking down.
      || last_project_name != project_name
    {
      // Take down the existing stack.
      // This one tries to use the previously deployed project name, to ensure the right stack is taken down.
      remove_stack(&last_project_name, &mut res)
        .await
        .context("Failed to destroy existing stack")?;
    }

    // Run stack deploy
    let mut command =
      format!("docker stack deploy --detach=true -c {file_args}");
    if use_with_registry_auth {
      command += " --with-registry-auth";
    }
    push_extra_args(&mut command, &stack.config.extra_args)?;
    // `--` so a name beginning with `-` is not parsed as a flag.
    write!(&mut command, " -- {project_name}")?;

    // Apply compose cmd wrapper if configured
    let (command, _) = match maybe_wrap_command(
      command,
      &compose_cmd_wrapper,
      &wrapper_include,
      "deploy",
    ) {
      Ok(result) => result,
      Err(log) => {
        res.logs.push(log);
        return Ok(res);
      }
    };

    let span = info_span!("ExecuteStackDeploy");
    let Some(log) = run_komodo_command_with_sanitization(
      "Deploy Swarm Stack",
      command,
      CommandOptions::default()
        .path(run_directory.as_path())
        .env(&env),
      KomodoCommandMode::Shell,
      &replacers,
    )
    .instrument(span)
    .await
    else {
      unreachable!()
    };

    res.deployed = log.success;
    res.logs.push(log);

    // `docker stack deploy` only updates the services whose spec
    // changed. `force_recreate` restarts every service (rolling, per
    // its update config), eg. to pick up a changed bind mounted file.
    if res.deployed && stack.config.force_recreate {
      for service in &res.services {
        let mut command =
          String::from("docker service update --force --detach");
        if use_with_registry_auth {
          command += " --with-registry-auth";
        }
        write!(
          &mut command,
          " -- {project_name}_{}",
          service.service_name
        )?;
        let log = run_komodo_standard_command(
          "Force Update Service",
          command,
          CommandOptions::default(),
        )
        .await;
        // A failed restart leaves the stack not (fully) redeployed,
        // so the next deploy if changed tries again.
        res.deployed &= log.success;
        res.logs.push(log);
      }
    }

    if res.deployed && !stack.config.post_deploy.is_none() {
      let post_deploy_path =
        run_directory.join(&stack.config.post_deploy.path);
      let span = info_span!("ExecutePostDeploy");
      if let Some(log) = run_komodo_command_with_sanitization(
        "Post Deploy",
        &stack.config.post_deploy.command,
        CommandOptions::default().path(post_deploy_path.as_path()),
        if stack.config.post_deploy.shell_mode {
          KomodoCommandMode::Shell
        } else {
          KomodoCommandMode::Multiline
        },
        &replacers,
      )
      .instrument(span)
      .await
      {
        res.logs.push(log);
      };
    }

    Ok(res)
  }
}

/// The env files of the Stack, in the order `docker compose
/// --env-file` would get them: the additional env files, then the
/// env file Komodo writes, which wins. Relative to the run directory.
fn env_file_paths(
  run_directory: &Path,
  env_file_path: Option<&str>,
  additional_env_files: &[AdditionalEnvFile],
) -> Vec<PathBuf> {
  additional_env_files
    .iter()
    .map(|file| file.path.as_str())
    .filter(|path| env_file_path != Some(*path))
    .chain(env_file_path)
    .map(|path| run_directory.join(path).components().collect())
    .collect()
}

#[instrument("RemoveStack", skip(res))]
async fn remove_stack(
  stack: &str,
  res: &mut DeployStackResponse,
) -> anyhow::Result<()> {
  let log = run_komodo_standard_command(
    "Remove Stack",
    // `--` so a name beginning with `-` is not parsed as a flag.
    format!("docker stack rm --detach=false -- {stack}"),
    CommandOptions::default(),
  )
  .await;
  let success = log.success;
  res.logs.push(log);
  if !success {
    return Err(anyhow!(
      "Failed to remove existing stack with docker stack rm. Stopping run."
    ));
  }
  Ok(())
}
