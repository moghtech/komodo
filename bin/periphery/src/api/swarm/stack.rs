use std::{
  fmt::Write,
  path::{Path, PathBuf},
};

use anyhow::Context as _;
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_komodo_shell_command,
  run_komodo_standard_command,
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
use shell_escape::unix::escape;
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
      command += &escape(stack.into());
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

    // From here on, as things have run on the host (the stack files
    // written, the pre deploy hook, the stack taken down), a failure
    // goes in the logs rather than returning Err, which would only
    // carry its message and lose the logs of what ran.

    // Canonicalize the path to ensure it exists, and is the cleanest path to the run directory.
    let run_directory = match run_directory.canonicalize().context(
      "Failed to validate run directory on host after stack write (canonicalize error)",
    ) {
      Ok(run_directory) => run_directory,
      Err(e) => {
        res.logs.push(Log::error(
          "Validate Run Directory",
          format_serror(&e.into()),
        ));
        return Ok(res);
      }
    };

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

    let untracked_env_files = untracked_env_files(
      env_file_path,
      &stack.config.additional_env_files,
    );
    // Periphery's own values of the docker CLI variables, to put
    // back after sourcing the untracked env files.
    let kept_docker_cli_variables = if untracked_env_files.is_empty()
    {
      Vec::new()
    } else {
      DOCKER_CLI_VARIABLES
        .iter()
        .filter_map(|var| Some((*var, std::env::var(var).ok()?)))
        .collect::<Vec<_>>()
    };
    let source_env_files = source_env_files(
      &untracked_env_files,
      &kept_docker_cli_variables
        .iter()
        .map(|(var, _)| *var)
        .collect::<Vec<_>>(),
    );

    // The commands are put together before the pre deploy hook,
    // so a configuration which can't work fails before anything runs.
    let (config_command, config_in_shell) = match maybe_wrap_command(
      format!("{source_env_files}docker stack config -c {file_args}"),
      &compose_cmd_wrapper,
      &wrapper_include,
      "config",
    ) {
      Ok((command, wrapped)) => {
        (command, wrapped || !source_env_files.is_empty())
      }
      Err(log) => {
        res.logs.push(log);
        return Ok(res);
      }
    };
    let deploy_command = match deploy_command(
      &source_env_files,
      &file_args,
      use_with_registry_auth,
      &stack.config.extra_args,
      &project_name,
    ) {
      Ok(command) => command,
      Err(e) => {
        res.logs.push(Log::error(
          "Deploy Swarm Stack",
          format_serror(&e.into()),
        ));
        return Ok(res);
      }
    };
    // Apply compose cmd wrapper if configured
    let deploy_command = match maybe_wrap_command(
      deploy_command,
      &compose_cmd_wrapper,
      &wrapper_include,
      "deploy",
    ) {
      Ok((command, _)) => command,
      Err(log) => {
        res.logs.push(log);
        return Ok(res);
      }
    };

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

    // `docker stack deploy` has no `--env-file`, it interpolates the
    // compose files with its own environment. So the (tracked) env
    // files are read like `docker compose --env-file` reads them, and
    // passed as the environment of the `docker stack` commands.
    // Read after the pre deploy hook, which may write them.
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
    let (mut env, left_out) = without_docker_cli_variables(env);
    if !left_out.is_empty() {
      res.logs.push(Log::simple(
        "Env Files",
        format!(
          "Left out of the 'docker stack' environment, as the docker CLI would also use them for its own connection / credentials: {}. The compose files get Periphery's own values for them instead.",
          left_out.join(", ")
        ),
      ));
    }
    env.extend(
      kept_docker_cli_variables
        .into_iter()
        .map(|(var, value)| (format!("{KEEP_PREFIX}{var}"), value)),
    );

    // Uses 'docker stack config' command to extract services (including image)
    // after performing interpolation
    {
      let span =
        info_span!("GetStackConfig", command = config_command);
      let options = CommandOptions::default()
        .path(run_directory.as_path())
        .env(&env);
      // Sanitized only after the services are read: they need the
      // images as interpolated, and the sanitized output has every
      // secret value replaced, including within an image name.
      let mut config_log = if config_in_shell {
        run_komodo_shell_command(
          "Stack Config",
          config_command,
          options,
        )
        .instrument(span)
        .await
      } else {
        run_komodo_standard_command(
          "Stack Config",
          config_command,
          options,
        )
        .instrument(span)
        .await
      };
      if !config_log.success {
        config_log.sanitize(&replacers);
        res.logs.push(config_log);
        return Ok(res);
      }
      let compose = match serde_yaml_ng::from_str::<ComposeFile>(
        &config_log.stdout,
      )
      .context("Failed to parse compose contents")
      {
        Ok(compose) => compose,
        Err(e) => {
          config_log.sanitize(&replacers);
          res.logs.push(config_log);
          res.logs.push(Log::error(
            "Parse Stack Config",
            format_serror(&e.into()),
          ));
          return Ok(res);
        }
      };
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
      // Store sanitized stack config output
      config_log.sanitize(&replacers);
      res.merged_config = Some(config_log.stdout);
    }

    if stack.config.destroy_before_deploy
      // Also check if project name changed, which also requires taking down.
      || last_project_name != project_name
    {
      // Take down the existing stack.
      // This one tries to use the previously deployed project name, to ensure the right stack is taken down.
      if !remove_stack(&last_project_name, &mut res).await {
        return Ok(res);
      }
    }

    // Run stack deploy
    let span = info_span!("ExecuteStackDeploy");
    let Some(log) = run_komodo_command_with_sanitization(
      "Deploy Swarm Stack",
      deploy_command,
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
        // The Swarm service name, `{stack}_{service}`.
        // `--` so a name beginning with `-` is not parsed as a flag.
        command += " -- ";
        command += &escape(service.container_name.as_str().into());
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

/// The `docker stack deploy` command, before any compose command
/// wrapper is applied.
fn deploy_command(
  source_env_files: &str,
  file_args: &str,
  use_with_registry_auth: bool,
  extra_args: &[String],
  project_name: &str,
) -> anyhow::Result<String> {
  let mut command = format!(
    "{source_env_files}docker stack deploy --detach=true -c {file_args}"
  );
  if use_with_registry_auth {
    command += " --with-registry-auth";
  }
  push_extra_args(&mut command, extra_args)?;
  // `--` so a name beginning with `-` is not parsed as a flag.
  write!(&mut command, " -- {}", escape(project_name.into()))?;
  Ok(command)
}

/// The env files Periphery reads, in the order `docker compose
/// --env-file` would get them: the tracked additional env files, then
/// the env file Komodo writes, which wins. Relative to the run
/// directory. The untracked ones are sourced instead, see
/// [source_env_files].
fn env_file_paths(
  run_directory: &Path,
  env_file_path: Option<&str>,
  additional_env_files: &[AdditionalEnvFile],
) -> Vec<PathBuf> {
  additional_env_files
    .iter()
    .filter(|file| file.track)
    .map(|file| file.path.as_str())
    .filter(|path| env_file_path != Some(*path))
    .chain(env_file_path)
    .map(|path| run_directory.join(path).components().collect())
    .collect()
}

/// The untracked additional env files, as configured (relative to the
/// run directory).
fn untracked_env_files<'a>(
  env_file_path: Option<&str>,
  additional_env_files: &'a [AdditionalEnvFile],
) -> Vec<&'a str> {
  additional_env_files
    .iter()
    .filter(|file| !file.track)
    .map(|file| file.path.as_str())
    .filter(|path| env_file_path != Some(*path))
    .collect()
}

/// The variables the docker CLI takes its own configuration from: the
/// daemon it connects to and how, and where it finds the registry
/// credentials which `--with-registry-auth` passes on (in
/// `$DOCKER_CONFIG`, else `$HOME/.docker`). A Stack's env files are
/// for its services, so they mustn't point the `docker stack` commands
/// at another daemon, or other credentials. These always come from
/// Periphery's own environment.
const DOCKER_CLI_VARIABLES: [&str; 9] = [
  "DOCKER_API_VERSION",
  "DOCKER_CERT_PATH",
  "DOCKER_CONFIG",
  "DOCKER_CONTENT_TRUST",
  "DOCKER_CONTEXT",
  "DOCKER_HOST",
  "DOCKER_TLS",
  "DOCKER_TLS_VERIFY",
  "HOME",
];

/// Prefix of the variables holding Periphery's own values of the
/// [DOCKER_CLI_VARIABLES], put back after [source_env_files].
const KEEP_PREFIX: &str = "KOMODO_KEEP_";

/// Leaves the [DOCKER_CLI_VARIABLES] out of the variables read from the
/// env files, returning the rest, and the names left out.
fn without_docker_cli_variables(
  env: Vec<(String, String)>,
) -> (Vec<(String, String)>, Vec<String>) {
  let (left_out, env): (Vec<_>, Vec<_>) =
    env.into_iter().partition(|(var, _)| {
      DOCKER_CLI_VARIABLES.contains(&var.as_str())
    });
  (env, left_out.into_iter().map(|(var, _)| var).collect())
}

/// Sources the untracked env files in the shell running the `docker
/// stack` command, within the compose command wrapper. These are
/// managed outside of Komodo, and may only exist while the wrapper
/// runs (eg. the file `sops exec-file` decrypts to, given as `{}`),
/// so Periphery can't read them itself. Like any variable set in the
/// shell, theirs win over the other env files and Periphery's own
/// environment.
///
/// Afterwards the [DOCKER_CLI_VARIABLES] are put back as Periphery has
/// them: the ones in `kept` from their [KEEP_PREFIX] copy in the
/// environment (a reference rather than the value, which would need
/// quoting within the wrapper's own quotes), and the others unset.
fn source_env_files(paths: &[&str], kept: &[&str]) -> String {
  if paths.is_empty() {
    return String::new();
  }
  let mut res = String::from("set -a && ");
  for path in paths {
    res += ". ";
    res += path;
    res += " && ";
  }
  let mut unset = Vec::new();
  for var in DOCKER_CLI_VARIABLES {
    if kept.contains(&var) {
      res += &format!("{var}=${KEEP_PREFIX}{var} && ");
    } else {
      unset.push(var);
    }
  }
  if !unset.is_empty() {
    res += "unset ";
    res += &unset.join(" ");
    res += " && ";
  }
  res
}

/// Takes down the existing stack, waiting until it's gone. Returns
/// whether it succeeded, its log goes in `res`.
#[instrument("RemoveStack", skip(res))]
async fn remove_stack(
  stack: &str,
  res: &mut DeployStackResponse,
) -> bool {
  let log = run_komodo_standard_command(
    "Remove Stack",
    // `--` so a name beginning with `-` is not parsed as a flag.
    format!(
      "docker stack rm --detach=false -- {}",
      escape(stack.into())
    ),
    CommandOptions::default(),
  )
  .await;
  let success = log.success;
  res.logs.push(log);
  success
}

#[cfg(test)]
mod tests {
  use super::*;

  fn env_file(path: &str, track: bool) -> AdditionalEnvFile {
    AdditionalEnvFile {
      path: path.to_string(),
      track,
    }
  }

  #[test]
  fn only_tracked_env_files_are_read() {
    let files = [
      env_file("base.env", true),
      env_file("{}", false),
      env_file(".env", true),
      env_file("secrets/app.env", false),
    ];
    assert_eq!(
      env_file_paths(Path::new("/run"), Some(".env"), &files),
      [PathBuf::from("/run/base.env"), PathBuf::from("/run/.env")]
    );
    assert_eq!(
      untracked_env_files(Some(".env"), &files),
      ["{}", "secrets/app.env"]
    );
    // Komodo writes its own env file, so it's always read.
    assert!(
      untracked_env_files(Some(".env"), &[env_file(".env", false)])
        .is_empty()
    );
  }

  #[test]
  fn env_files_leave_the_docker_cli_alone() {
    let env = vec![
      (
        String::from("DOCKER_HOST"),
        String::from("tcp://proxy:2375"),
      ),
      (String::from("DOCKER_REGISTRY"), String::from("ghcr.io")),
      (String::from("HOME"), String::from("/app")),
      (String::from("TAG"), String::from("1.2")),
    ];
    let (env, left_out) = without_docker_cli_variables(env);
    assert_eq!(
      env,
      [
        (String::from("DOCKER_REGISTRY"), String::from("ghcr.io")),
        (String::from("TAG"), String::from("1.2")),
      ]
    );
    assert_eq!(left_out, ["DOCKER_HOST", "HOME"]);
  }

  #[test]
  fn untracked_env_files_are_sourced() {
    assert_eq!(source_env_files(&[], &["HOME"]), "");
    let source = source_env_files(&["{}", "./more.env"], &["HOME"]);
    assert_eq!(
      source,
      "set -a && . {} && . ./more.env && HOME=$KOMODO_KEEP_HOME && unset DOCKER_API_VERSION DOCKER_CERT_PATH DOCKER_CONFIG DOCKER_CONTENT_TRUST DOCKER_CONTEXT DOCKER_HOST DOCKER_TLS DOCKER_TLS_VERIFY && "
    );
    // The `{}` placeholder of `sops exec-file` is kept as is.
    let command = deploy_command(
      &source,
      "compose.yaml",
      true,
      &[String::from("--prune")],
      "my-stack",
    )
    .unwrap();
    assert_eq!(
      command,
      format!(
        "{source}docker stack deploy --detach=true -c compose.yaml --with-registry-auth --prune -- my-stack"
      )
    );
  }

  /// Runs the sourcing in a real shell: the env file values reach
  /// the command, except for the docker CLI variables.
  #[test]
  fn sourced_env_files_keep_the_docker_cli_variables() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-swarm-env-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
      dir.join("secrets.env"),
      "SECRET='hunter 2'\nDOCKER_HOST=tcp://proxy:2375\nHOME=/elsewhere\nDOCKER_CONFIG=/elsewhere\n",
    )
    .unwrap();
    let command = format!(
      "{}echo \"$SECRET|${{DOCKER_HOST-unset}}|$HOME|${{DOCKER_CONFIG-unset}}\"",
      source_env_files(&["./secrets.env"], &["HOME"])
    );
    let output = std::process::Command::new("sh")
      .args(["-c", &command])
      .current_dir(&dir)
      .env_clear()
      .env("PATH", std::env::var("PATH").unwrap_or_default())
      .env("HOME", "/root")
      .env("KOMODO_KEEP_HOME", "/root")
      .output()
      .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
      String::from_utf8_lossy(&output.stdout).trim(),
      "hunter 2|unset|/root|unset"
    );
  }
}
