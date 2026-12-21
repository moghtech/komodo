use std::{
  borrow::Cow, collections::HashMap, path::PathBuf, time::Duration,
};

use anyhow::{Context, anyhow};
use command::{
  CommandOptions, run_komodo_shell_command,
  run_komodo_standard_command,
};
use formatting::format_serror;
use komodo_client::entities::{
  FileContents, all_logs_success, random_string,
  stack::{StackRemoteFileContents, StackServiceNames},
  to_path_compatible_name,
  update::{Log, file_contents_stage},
};
use mogh_resolver::Resolve;
use periphery_client::api::{DeployStackResponse, compose::*};
use shell_escape::unix::escape;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::{
  config::periphery_config,
  deploy::RunningDeploy,
  docker::compose::{
    ConfigFormat, compose_command, config_command, docker_compose,
    ignore_buildable, ordered_env_files, parse_compose_services,
  },
  helpers::{format_extra_args, format_log_grep},
  stack::{
    ComposeWrapper, StackRun, log_missing_files,
    maybe_login_registry, prepare_stack, run_compose_step,
    run_deploy_hook, validate_files,
  },
};

impl Resolve<crate::api::Args> for GetComposeLog {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let GetComposeLog {
      project,
      services,
      tail,
      timestamps,
    } = self;
    let docker_compose = docker_compose();
    let timestamps = if timestamps {
      " --timestamps"
    } else {
      Default::default()
    };
    let command = format!(
      "{docker_compose} -p {} logs --tail {tail}{timestamps} -- {}",
      escape(project.into()),
      services
        .iter()
        .map(|service| escape(service.into()))
        .collect::<Vec<_>>()
        .join(" ")
    );
    Ok(
      run_komodo_standard_command(
        "Get Stack Log",
        command,
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

impl Resolve<crate::api::Args> for GetComposeLogSearch {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let GetComposeLogSearch {
      project,
      services,
      terms,
      combinator,
      invert,
      timestamps,
    } = self;
    let docker_compose = docker_compose();
    let grep = format_log_grep(&terms, combinator, invert);
    let timestamps = if timestamps {
      " --timestamps"
    } else {
      Default::default()
    };
    let command = format!(
      "{docker_compose} -p {} logs --tail 5000{timestamps} -- {} 2>&1 | {grep}",
      escape(project.into()),
      services
        .iter()
        .map(|service| escape(service.into()))
        .collect::<Vec<_>>()
        .join(" ")
    );
    Ok(
      run_komodo_shell_command(
        "Search Stack Log",
        command,
        CommandOptions::default().timeout(Duration::from_secs(10)),
      )
      .await,
    )
  }
}

//

impl Resolve<crate::api::Args> for GetComposeContentsOnHost {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<GetComposeContentsOnHostResponse> {
    let GetComposeContentsOnHost {
      name,
      run_directory,
      file_paths,
    } = self;
    let root = periphery_config()
      .stack_dir()
      .join(to_path_compatible_name(&name));
    let run_directory =
      root.join(&run_directory).components().collect::<PathBuf>();

    let mut res = GetComposeContentsOnHostResponse::default();

    for file in file_paths {
      let full_path = run_directory
        .join(&file.path)
        .components()
        .collect::<PathBuf>();
      // Only a regular file up to 1 MiB is read: Core keeps the
      // contents on the Stack.
      match git::read_capped_file(&full_path)
        .await
        .context("Failed to read compose file contents")
      {
        Ok(contents) => {
          // The path we store here has to be the same as incoming file path in the array,
          // in order for WriteComposeContentsToHost to write to the correct path.
          res.contents.push(StackRemoteFileContents {
            path: file.path,
            contents,
            services: file.services,
            requires: file.requires,
          });
        }
        Err(e) => {
          res.errors.push(FileContents {
            path: file.path,
            contents: format_serror(&e.into()),
          });
        }
      }
    }

    Ok(res)
  }
}

//

impl Resolve<crate::api::Args> for WriteComposeContentsToHost {
  #[instrument(
    "WriteComposeContentsToHost",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = self.name,
      run_directory = self.run_directory,
      file_path = self.file_path,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let WriteComposeContentsToHost {
      name,
      run_directory,
      file_path,
      contents,
    } = self;
    let file_path = periphery_config()
      .stack_dir()
      .join(to_path_compatible_name(&name))
      .join(&run_directory)
      .join(file_path)
      .components()
      .collect::<PathBuf>();
    mogh_secret_file::write_async(&file_path, contents)
      .await
      .with_context(|| {
        format!(
          "Failed to write compose file contents to {file_path:?}"
        )
      })?;
    Ok(Log::simple(
      "Write contents to host",
      format!("File contents written to {file_path:?}"),
    ))
  }
}

//

impl Resolve<crate::api::Args> for ComposePull {
  #[instrument(
    "ComposePull",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = &self.stack.name,
      services = format!("{:?}", self.services),
      write_only = self.write_only,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<ComposePullResponse> {
    let ComposePull {
      mut stack,
      repo,
      services,
      git_token,
      registry_token,
      mut replacers,
      write_only,
    } = self;

    let mut res = ComposePullResponse::default();

    let Some(StackRun {
      run_directory,
      env_file_path,
      ..
    }) = prepare_stack(
      &mut stack,
      repo.as_ref(),
      git_token,
      &mut replacers,
      &mut res,
      args,
    )
    .await?
    else {
      return Ok(res);
    };

    let file_paths = stack
      .all_tracked_file_paths()
      .into_iter()
      .map(|path| {
        (
          // This will remove any intermediate uneeded '/./' in the path
          run_directory.join(&path).components().collect::<PathBuf>(),
          path,
        )
      })
      .collect::<Vec<_>>();

    // Validate files
    for (full_path, path) in &file_paths {
      if !full_path.exists() {
        res.missing_files.push(path.clone());
      }
    }
    if log_missing_files(&res.missing_files, &mut res.logs) {
      return Ok(res);
    }

    // The Stack is written, which is all a write only run is for.
    if write_only {
      return Ok(res);
    }

    maybe_login_registry(&stack, registry_token, &mut res.logs).await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    let docker_compose = docker_compose();

    let service_args = if services.is_empty() {
      String::new()
    } else {
      // `--` so a service beginning with `-` is not parsed as a flag.
      format!(" -- {}", escaped_services(&services))
    };

    let env_files = ordered_env_files(
      env_file_path.as_deref(),
      &stack.config.additional_env_files,
    );

    let project_name = stack.project_name(false);
    let compose_command = compose_command(
      docker_compose,
      &project_name,
      stack.compose_file_paths(),
      &env_files,
    );

    let wrapper = ComposeWrapper::new(&stack, "up");

    let ignore_buildable = ignore_buildable();
    let pull_command = format!(
      "{compose_command} pull{ignore_buildable}{service_args}",
    );
    let log = run_compose_step(
      "Compose Pull",
      "pull",
      pull_command,
      &wrapper,
      false,
      CommandOptions::default().path(run_directory.as_path()),
      &replacers,
    )
    .await
    .unwrap_or_else(|log| log);
    res.logs.push(log);

    Ok(res)
  }
}

//

impl Resolve<crate::api::Args> for ComposeUp {
  #[instrument(
    "ComposeUp",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = self.stack.name,
      repo = self.repo.as_ref().map(|repo| &repo.name),
      services = format!("{:?}", self.services),
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<DeployStackResponse> {
    let ComposeUp {
      mut stack,
      repo,
      services,
      git_token,
      registry_token,
      mut replacers,
    } = self;

    // CancelDeploy finds the deploy by the Stack's id until it
    // returns. Each step below takes its token: a cancel stops the
    // one running, and the ones after it don't start.
    let deploy = RunningDeploy::register(&stack.id, args.id);

    let mut res = DeployStackResponse::default();

    let Some(StackRun {
      run_directory,
      env_file_path,
      written_secrets,
    }) = prepare_stack(
      &mut stack,
      repo.as_ref(),
      git_token,
      &mut replacers,
      &mut res,
      args,
    )
    .await?
    else {
      return Ok(res);
    };

    // From here on, as things have run on the host (the stack files
    // written, the pre deploy hook, the stack taken down), a failure
    // goes in the logs rather than returning Err, which would only
    // carry its message and lose the logs of what ran.

    validate_files(
      &stack,
      &run_directory,
      &written_secrets,
      &mut res,
    )
    .await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    maybe_login_registry(&stack, registry_token, &mut res.logs).await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    if let Some(log) = run_deploy_hook(
      "Pre Deploy",
      &stack.config.pre_deploy,
      &run_directory,
      &replacers,
      deploy.cancel(),
    )
    .await
    {
      res.logs.push(log);
      if !all_logs_success(&res.logs) {
        return Ok(res);
      }
    }

    let docker_compose = docker_compose();

    // This will be the last project name, which is the one that needs to be destroyed.
    // Might be different from the current project name, if user renames stack / changes to custom project name.
    let last_project_name = stack.project_name(false);
    let project_name = stack.project_name(true);

    // A rename moves the whole project, so a service filter cannot be honored:
    // the old project has to come down entirely, and everything has to come back
    // under the new name. Deploying only the given services would leave the rest
    // running under the old project name, where Komodo can no longer find them
    // once `deployed_project_name` advances to the new one.
    let services = if !services.is_empty()
      && last_project_name != project_name
    {
      res.logs.push(Log::simple(
        "Deploy All Services",
        format!(
          "Project renamed '{last_project_name}' -> '{project_name}', deploying all services."
        ),
      ));
      Vec::new()
    } else {
      services
    };
    let env_files = ordered_env_files(
      env_file_path.as_deref(),
      &stack.config.additional_env_files,
    );
    let compose_command = compose_command(
      docker_compose,
      &project_name,
      stack.compose_file_paths(),
      &env_files,
    );

    let service_args = if services.is_empty() {
      String::new()
    } else {
      // `--` so a service beginning with `-` is not parsed as a flag.
      format!(" -- {}", escaped_services(&services))
    };

    let wrapper = ComposeWrapper::new(&stack, "up");

    // Uses 'docker compose config' command to extract services (including image)
    // after performing interpolation
    {
      let command = config_command(
        docker_compose,
        &project_name,
        stack.compose_file_paths(),
        &env_files,
        ConfigFormat::Yaml,
      );
      let (command, wrapped) = match wrapper.wrap(command, "config") {
        Ok(result) => result,
        Err(log) => {
          res.logs.push(log);
          return Ok(res);
        }
      };
      let span = info_span!("GetComposeConfig", command);
      let options = CommandOptions::default()
        .path(run_directory.as_path())
        .cancel(deploy.cancel());
      let mut config_log = if wrapped {
        run_komodo_shell_command(
          file_contents_stage::COMPOSE_CONFIG,
          command,
          options,
        )
        .instrument(span)
        .await
      } else {
        run_komodo_standard_command(
          file_contents_stage::COMPOSE_CONFIG,
          command,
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

      // attach sanitized merged config in any case.
      res.merged_config =
        command::replace_secrets(&config_log.stdout, &replacers)
          .into();

      if let Err(e) = parse_compose_services(
        &config_log.stdout,
        &project_name,
        &mut res.services,
      ) {
        config_log.sanitize(&replacers);
        res.logs.push(config_log);
        res.logs.push(Log::error(
          "Parse Compose Services",
          format_serror(&e.into()),
        ));
        // early return with error log
        // including sanitized config log
        // and parse error for clear view
        // of what the issue might be.
        return Ok(res);
      }

      config_log.sanitize(&replacers);
      res.logs.push(config_log);
    }

    if stack.config.run_build {
      let build_extra_args =
        format_extra_args(&stack.config.build_extra_args);
      let command = format!(
        "{compose_command} build{build_extra_args}{service_args}",
      );
      let log = run_compose_step(
        "Compose Build",
        "build",
        command,
        &wrapper,
        false,
        CommandOptions::default()
          .path(run_directory.as_path())
          .cancel(deploy.cancel()),
        &replacers,
      )
      .await
      .unwrap_or_else(|log| log);
      res.logs.push(log);
      if !all_logs_success(&res.logs) {
        return Ok(res);
      }
    }

    // Pull images before deploying
    if stack.config.auto_pull {
      // Pull images before destroying to minimize downtime.
      // If this fails, do not continue.
      let ignore_buildable = ignore_buildable();
      let command = format!(
        "{compose_command} pull{ignore_buildable}{service_args}",
      );
      let log = run_compose_step(
        "Compose Pull",
        "pull",
        command,
        &wrapper,
        false,
        CommandOptions::default()
          .path(run_directory.as_path())
          .cancel(deploy.cancel()),
        &replacers,
      )
      .await
      .unwrap_or_else(|log| log);
      res.logs.push(log);
      if !all_logs_success(&res.logs) {
        return Ok(res);
      }
    }

    if stack.config.destroy_before_deploy
      // Also check if project name changed, which also requires taking down.
      || last_project_name != project_name
    {
      // Take down the existing compose stack.
      // This one tries to use the previously deployed project name,
      // to ensure the right stack is taken down.
      // A partial deploy only takes down the services it deploys again
      // (on a rename the filter was cleared above).
      if !compose_down(
        &last_project_name,
        &services,
        &mut res,
        deploy.cancel(),
      )
      .await
      {
        return Ok(res);
      }
    }

    // Run compose up
    let force_recreate = if stack.config.force_recreate {
      " --force-recreate"
    } else {
      ""
    };
    let extra_args = format_extra_args(&stack.config.extra_args);
    let command = format!(
      "{compose_command} up -d{force_recreate}{extra_args}{service_args}",
    );
    let log = run_compose_step(
      "Compose Up",
      "up",
      command,
      &wrapper,
      true,
      CommandOptions::default()
        .path(run_directory.as_path())
        .cancel(deploy.cancel()),
      &replacers,
    )
    .await
    .unwrap_or_else(|log| log);

    res.deployed = log.success;
    res.logs.push(log);
    // A cancel during `compose up` can leave a service compose was
    // replacing down, under a container which the next deploy
    // doesn't bring back (see [remove_cancelled_replacements]).
    if !res.deployed
      && deploy.is_cancelled()
      && let Some(log) =
        remove_cancelled_replacements(&project_name, &res.services)
          .await
    {
      res.logs.push(log);
    }

    if res.deployed
      && let Some(log) = run_deploy_hook(
        "Post Deploy",
        &stack.config.post_deploy,
        &run_directory,
        &replacers,
        deploy.cancel(),
      )
      .await
    {
      res.logs.push(log);
    }

    Ok(res)
  }
}

impl Resolve<crate::api::Args> for ComposeExecution {
  #[instrument(
    "ComposeExecution",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      project = self.project,
      command = self.command,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let ComposeExecution { project, command } = self;
    let docker_compose = docker_compose();
    let log = run_komodo_standard_command(
      "Compose Command",
      format!("{docker_compose} -p {project} {command}"),
      CommandOptions::default(),
    )
    .await;
    Ok(log)
  }
}

impl Resolve<crate::api::Args> for ComposeRun {
  #[instrument(
    "ComposeRun",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      stack = self.stack.name,
      repo = self.repo.as_ref().map(|repo| &repo.name),
      service = &self.service
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let ComposeRun {
      mut stack,
      repo,
      git_token,
      registry_token,
      mut replacers,
      service,
      command,
      no_tty,
      no_deps,
      detach,
      service_ports,
      env,
      workdir,
      user,
      entrypoint,
      pull,
    } = self;

    let mut res = ComposeRunResponse::default();
    let run = prepare_stack(
      &mut stack,
      repo.as_ref(),
      git_token,
      &mut replacers,
      &mut res,
      args,
    )
    .await?;

    // Eg. the repo pull failed. Never run against a stale checkout.
    let Some(StackRun {
      run_directory,
      env_file_path,
      ..
    }) = run.filter(|_| all_logs_success(&res.logs))
    else {
      let failed = res
        .logs
        .iter()
        .filter(|log| !log.success)
        .map(|log| format!("[{}]\n{}", log.stage, log.stderr))
        .collect::<Vec<_>>()
        .join("\n\n");
      return Ok(Log::error(
        "Write Stack",
        format!(
          "Failed to write Stack before compose run. The command was not run.\n\n{failed}"
        ),
      ));
    };

    maybe_login_registry(&stack, registry_token, &mut Vec::new())
      .await;

    let docker_compose = docker_compose();

    let env_files = ordered_env_files(
      env_file_path.as_deref(),
      &stack.config.additional_env_files,
    );

    let project_name = stack.project_name(true);
    let compose_command = compose_command(
      docker_compose,
      &project_name,
      stack.compose_file_paths(),
      &env_files,
    );

    // Comes straight off the request and interpolated into a
    // command string which is handed to `bash -c`, so must be escaped.
    let service = escape(Cow::Borrowed(&service));

    let wrapper = ComposeWrapper::new(&stack, "up");

    if pull.unwrap_or_default() {
      let pull_command =
        format!("{compose_command} pull -- {service}",);
      let pull_log = run_compose_step(
        "Compose Pull",
        "pull",
        pull_command,
        &wrapper,
        false,
        CommandOptions::default().path(run_directory.as_path()),
        &replacers,
      )
      .await
      .unwrap_or_else(|log| log);
      if !pull_log.success {
        return Ok(pull_log);
      }
    }

    let mut run_flags = String::from(" --rm");
    if detach.unwrap_or_default() {
      run_flags.push_str(" -d");
    }
    if no_tty.unwrap_or_default() {
      run_flags.push_str(" --no-tty");
    }
    if no_deps.unwrap_or_default() {
      run_flags.push_str(" --no-deps");
    }
    if service_ports.unwrap_or_default() {
      run_flags.push_str(" --service-ports");
    }
    if let Some(dir) = workdir.as_ref() {
      run_flags
        .push_str(&format!(" --workdir {}", escape(dir.into())));
    }
    if let Some(user) = user.as_ref() {
      run_flags.push_str(&format!(" --user {}", escape(user.into())));
    }
    if let Some(entrypoint) = entrypoint.as_ref() {
      run_flags.push_str(&format!(
        " --entrypoint {}",
        escape(entrypoint.into())
      ));
    }

    // The run env goes to compose in a private file, not on the
    // command line as `-e KEY=VALUE`, where every user on the host
    // could read the values (`ps`), and the logs showed them.
    // `--env-from-file` only sets the container environment. Values
    // in the environment of the compose process (for `-e KEY`), or in
    // an `--env-file`, would also be interpolated into the compose
    // files, and the process environment reaches the shell the command
    // runs in, where a variable like SHELLOPTS or BASH_ENV runs
    // commands on the host.
    let run_env = match env.filter(|env| !env.is_empty()) {
      Some(env) => match RunEnvFile::write(env).await {
        Ok(file) => Some(file),
        Err(e) => {
          return Ok(Log::error(
            "Write Run Env",
            format_serror(&e.into()),
          ));
        }
      },
      None => None,
    };
    if let Some(run_env) = &run_env {
      run_flags.push_str(&format!(
        " --env-from-file {}",
        escape(run_env.path().display().to_string().into())
      ));
    }

    let command_args = command
      .as_ref()
      .filter(|v| !v.is_empty())
      .map(|argv| {
        let joined = argv
          .iter()
          .map(|s| escape(s.into()).into_owned())
          .collect::<Vec<_>>()
          .join(" ");
        format!(" {joined}")
      })
      .unwrap_or_default();

    let run_command = format!(
      "{compose_command} run{run_flags} -- {service}{command_args}",
    );
    // In a shell, wrapped or not.
    let mut log = run_compose_step(
      "Compose Run",
      "run",
      run_command,
      &wrapper,
      true,
      CommandOptions::default().path(run_directory.as_path()),
      &replacers,
    )
    .await
    .unwrap_or_else(|log| log);

    // Compose has read the run env by the time it returns,
    // also with `--detach`.
    if let Some(run_env) = run_env {
      run_env.remove().await;
      if !log.success && log.stderr.contains("--env-from-file") {
        log.stderr.push_str(
          "\n\nThe run env is passed with 'docker compose run --env-from-file', which needs docker compose v2.34.0 or newer. Update docker compose on the host to run with an env.",
        );
      }
    }

    Ok(log)
  }
}

/// The run env of a [ComposeRun], in a file only the Periphery
/// user can read, passed to compose with `--env-from-file`.
/// Like the build secrets, the file is outside the run directory,
/// and removed after the run.
struct RunEnvFile {
  dir: PathBuf,
}

impl RunEnvFile {
  const FILE_NAME: &str = "run.env";

  async fn write(
    env: HashMap<String, String>,
  ) -> anyhow::Result<Self> {
    let contents = run_env_file_contents(env)?;
    let dir = std::env::temp_dir()
      .join(format!("komodo-run-env-{}", random_string(16)));
    tokio::fs::create_dir_all(&dir).await.with_context(|| {
      format!("Failed to create run env directory {dir:?}")
    })?;
    let file = RunEnvFile { dir };
    let res = async {
      #[cfg(unix)]
      {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(
          &file.dir,
          std::fs::Permissions::from_mode(0o700),
        )
        .await
        .context("Failed to set run env directory permissions")?;
      }
      mogh_secret_file::write_async(file.path(), contents)
        .await
        .context("Failed to write run env file")
    }
    .await;
    match res {
      Ok(()) => Ok(file),
      Err(e) => {
        file.remove().await;
        Err(e)
      }
    }
  }

  fn path(&self) -> PathBuf {
    self.dir.join(Self::FILE_NAME)
  }

  async fn remove(self) {
    if let Err(e) = tokio::fs::remove_dir_all(&self.dir).await {
      warn!(
        "Failed to clean up run env directory {:?} | {e:?}",
        self.dir
      );
    }
  }
}

/// The run env as an env file: each value double quoted, with the
/// characters the compose dotenv parser treats specially inside
/// double quotes escaped (`\`, `"`, `$`, and line breaks / tabs), so
/// compose sets each value exactly as given, without expanding it.
/// Sorted by key, so the file doesn't depend on the map order.
fn run_env_file_contents(
  env: HashMap<String, String>,
) -> anyhow::Result<String> {
  let mut env = env.into_iter().collect::<Vec<_>>();
  env.sort();
  let mut contents = String::new();
  for (key, value) in env {
    // The variable names the compose dotenv parser accepts.
    if key.is_empty()
      || !key.chars().all(|c| {
        c.is_alphanumeric()
          || matches!(c, '_' | '.' | '-' | '[' | ']')
      })
    {
      return Err(anyhow!(
        "Invalid run env variable name {key:?}. Only letters, numbers and _ . - [ ] are allowed."
      ));
    }
    contents.push_str(&key);
    contents.push_str("=\"");
    for c in value.chars() {
      match c {
        '\\' => contents.push_str("\\\\"),
        '"' => contents.push_str("\\\""),
        '$' => contents.push_str("\\$"),
        '\n' => contents.push_str("\\n"),
        '\r' => contents.push_str("\\r"),
        '\t' => contents.push_str("\\t"),
        c => contents.push(c),
      }
    }
    contents.push_str("\"\n");
  }
  Ok(contents)
}

/// Takes down the currently deployed container(s) before `compose up`.
/// Returns whether it succeeded, its log goes in `res` (like the
/// Swarm deploy's `remove_stack`).
///
/// A full deploy uses `compose down`, taking the project network with it.
/// A partial (per service) deploy uses `compose rm -sf` instead, because
/// `compose down` expands the given services to include everything which
/// `depends_on` them, while the following `compose up` only brings back
/// the given services - leaving those dependents stopped. `compose rm`
/// touches just the given services, and matches `compose down` in leaving
/// named / anonymous volumes alone.
#[instrument("ComposeDown", skip(res, cancel))]
async fn compose_down(
  project: &str,
  services: &[String],
  res: &mut DeployStackResponse,
  // The deploy's, see [RunningDeploy::cancel].
  cancel: CancellationToken,
) -> bool {
  let docker_compose = docker_compose();
  let (stage, command) = if services.is_empty() {
    (
      "Compose Down",
      format!("{docker_compose} -p {project} down"),
    )
  } else {
    (
      "Compose Remove",
      format!(
        // `--` so a service beginning with `-` is not parsed as a flag.
        "{docker_compose} -p {project} rm -sf -- {}",
        escaped_services(services)
      ),
    )
  };
  let log = run_komodo_standard_command(
    stage,
    command,
    CommandOptions::default().cancel(cancel),
  )
  .await;
  let success = log.success;
  res.logs.push(log);
  success
}

/// How long the commands of [remove_cancelled_replacements] may take.
const REMOVE_REPLACEMENTS_TIMEOUT: Duration = Duration::from_secs(30);

/// Removes what a cancel during `docker compose up` of the `project`
/// left of a service compose was replacing. Compose creates the new
/// container under a temporary name (`<12 hex of the old container's
/// id>_<container name>`), stops and removes the old one, and only
/// then names the new one. Stopped in between, the new container is
/// left created under the temporary name, and the next `compose up`
/// doesn't recover it: it removes the old container, and leaves the
/// service down with only the temporary one (a further `up` starts
/// it under that name, where Komodo doesn't find it). Without it, the
/// next deploy brings the service up under its own name again.
///
/// Only the project's containers (by its compose project label)
/// which are created, not running, and named that way for one of
/// the Stack's `services` ([is_replacement_leftover]) are removed. The
/// log is None when there were none.
async fn remove_cancelled_replacements(
  project: &str,
  services: &[StackServiceNames],
) -> Option<Log> {
  const STAGE: &str = "Remove Cancelled Replacements";
  // Not with the deploy's token, which is cancelled: these must run.
  let options =
    CommandOptions::default().timeout(REMOVE_REPLACEMENTS_TIMEOUT);
  let list = run_komodo_standard_command(
    STAGE,
    format!(
      "docker ps --all --filter status=created --filter label=com.docker.compose.project={} --format {{{{.Names}}}}",
      escape(project.into())
    ),
    options.clone(),
  )
  .await;
  // The listing's own log says why it failed.
  if !list.success {
    return Some(list);
  }
  let leftovers = list
    .stdout
    .lines()
    .map(str::trim)
    .filter(|name| is_replacement_leftover(name, services))
    .map(|name| escape(name.into()).into_owned())
    .collect::<Vec<_>>();
  if leftovers.is_empty() {
    return None;
  }
  Some(
    run_komodo_standard_command(
      STAGE,
      // Not forced: one which was started meanwhile stays.
      format!("docker rm -- {}", leftovers.join(" ")),
      options,
    )
    .await,
  )
}

/// Whether `name` is the temporary name compose gives the new
/// container of a service it replaces: the old container's id (12
/// lowercase hex) and `_` before the name of a container of one of
/// the `services` (its `container_name`, or `<project>-<service>`
/// and the replica number).
fn is_replacement_leftover(
  name: &str,
  services: &[StackServiceNames],
) -> bool {
  let Some((id, container)) = name.split_once('_') else {
    return false;
  };
  if id.len() != 12
    || !id
      .bytes()
      .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
  {
    return false;
  }
  services.iter().any(|service| {
    let Some(rest) = container.strip_prefix(&service.container_name)
    else {
      return false;
    };
    rest.is_empty()
      || rest.strip_prefix('-').is_some_and(|number| {
        !number.is_empty()
          && number.bytes().all(|b| b.is_ascii_digit())
      })
  })
}

/// Shell escape each service name. Services come straight off the
/// request and are interpolated into commands which may run
/// through `sh -c` (eg. when a compose command wrapper is set).
fn escaped_services(services: &[String]) -> String {
  services
    .iter()
    .map(|service| escape(service.into()))
    .collect::<Vec<_>>()
    .join(" ")
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::stack::{
    Stack, StackConfig, StackFileDependency,
  };
  use uuid::Uuid;

  use super::*;

  /// A failed `compose down` is a failed log in the response, not an
  /// Err which would drop the logs of what ran before (here, docker
  /// refuses the project name; without docker, the command fails).
  #[tokio::test]
  async fn a_failed_compose_down_keeps_its_log() {
    let mut res = DeployStackResponse::default();
    res
      .logs
      .push(Log::simple("Pre Deploy", String::from("ran")));
    assert!(
      !compose_down(
        "Not A Valid Project!",
        &[],
        &mut res,
        CancellationToken::new()
      )
      .await
    );
    assert_eq!(res.logs.len(), 2);
    assert!(res.logs[0].success);
    assert!(!res.logs[1].success, "{:?}", res.logs[1]);
  }

  /// A run directory which isn't there after the stack write is a
  /// "Validate Run Directory" error log, the response kept.
  #[tokio::test]
  async fn a_missing_run_directory_is_logged() {
    let stack = Stack {
      name: String::from("komodo-k5-3-missing-run-directory"),
      config: StackConfig {
        files_on_host: true,
        run_directory: String::from("missing"),
        ..Default::default()
      },
      ..Default::default()
    };
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let res = ComposeUp {
      stack,
      repo: None,
      services: Vec::new(),
      git_token: None,
      registry_token: None,
      replacers: Vec::new(),
    }
    .resolve(&args)
    .await
    .unwrap();
    let last = res.logs.last().unwrap();
    assert_eq!(last.stage, "Validate Run Directory");
    assert!(!last.success);
    assert!(!res.deployed);
  }

  /// A write only ComposePull (the restart of DeployStackIfChanged)
  /// writes the Stack and stops there: no registry login, no
  /// `docker compose pull`, whose failure would cancel the restart
  /// (K3-8). Without it the images are pulled as before.
  #[tokio::test]
  async fn write_only_compose_pull_skips_the_image_pull() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-write-only-pull-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("compose.yaml"), "services: {}\n")
      .unwrap();
    let pull = |write_only| ComposePull {
      stack: Stack {
        name: String::from("komodo-k3-8-write-only"),
        config: StackConfig {
          files_on_host: true,
          // Absolute, so it replaces the stack directory.
          run_directory: dir.display().to_string(),
          ..Default::default()
        },
        ..Default::default()
      },
      services: Vec::new(),
      repo: None,
      git_token: None,
      registry_token: None,
      replacers: Vec::new(),
      write_only,
    };
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let written = pull(true).resolve(&args).await.unwrap();
    let pulled = pull(false).resolve(&args).await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(written.missing_files.is_empty());
    assert!(all_logs_success(&written.logs), "{:?}", written.logs);
    assert!(
      written.logs.iter().all(|log| log.stage != "Compose Pull"),
      "{:?}",
      written.logs
    );
    // Succeeds or fails with the host's docker, but runs.
    assert!(
      pulled.logs.iter().any(|log| log.stage == "Compose Pull"),
      "{:?}",
      pulled.logs
    );
  }

  /// A ComposeUp cancelled (CancelDeploy, by the Stack's id) while
  /// its pre deploy hook runs returns what ran until then: the hook
  /// stopped, with what it printed, and no step after it. Nothing was
  /// deployed, and nothing is left to cancel.
  #[tokio::test]
  async fn a_cancelled_compose_up_stops_at_its_step() {
    use komodo_client::entities::SystemCommand;

    let dir = std::env::temp_dir().join(format!(
      "komodo-cancelled-compose-up-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("compose.yaml"), "services: {}\n")
      .unwrap();
    let id = format!("cancelled-compose-up-{}", Uuid::new_v4());
    let request = ComposeUp {
      stack: Stack {
        id: id.clone(),
        name: String::from("komodo-cancelled-compose-up"),
        config: StackConfig {
          files_on_host: true,
          // Absolute, so it replaces the stack directory.
          run_directory: dir.display().to_string(),
          pre_deploy: SystemCommand {
            path: String::new(),
            command: String::from(
              "echo migrating; touch started; sleep 60",
            ),
            shell_mode: true,
          },
          post_deploy: SystemCommand {
            path: String::new(),
            command: String::from("touch deployed"),
            shell_mode: true,
          },
          ..Default::default()
        },
        ..Default::default()
      },
      repo: None,
      services: Vec::new(),
      git_token: None,
      registry_token: None,
      replacers: Vec::new(),
    };
    // The deploy request's id, which Core's cancel names.
    let request_id = Uuid::new_v4();
    let deploy = tokio::spawn(async move {
      let args = crate::api::Args {
        core: String::from("test"),
        id: request_id,
      };
      request.resolve(&args).await
    });
    // The hook is running.
    for _ in 0..200 {
      if dir.join("started").exists() {
        break;
      }
      tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(dir.join("started").exists(), "the hook never started");

    crate::deploy::cancel(&id, Some(request_id)).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(20), deploy)
      .await
      .expect("the cancelled deploy kept running")
      .unwrap()
      .unwrap();

    assert!(!res.deployed);
    let last = res.logs.last().unwrap();
    assert_eq!(last.stage, "Pre Deploy", "{:?}", res.logs);
    assert!(!last.success);
    assert_eq!(last.stdout, "migrating\n");
    // It stopped on SIGTERM, within its grace.
    assert!(
      last
        .stderr
        .ends_with("Command cancelled (process group terminated)"),
      "{}",
      last.stderr
    );
    assert!(
      res.logs.iter().all(|log| log.stage != "Compose Up"),
      "{:?}",
      res.logs
    );
    assert!(!dir.join("deployed").exists());
    // The files it read before are still returned.
    assert_eq!(res.file_contents.len(), 1);
    // It is no longer running.
    let e = crate::deploy::cancel(&id, Some(request_id))
      .await
      .unwrap_err();
    assert_eq!(e.to_string(), "No running deploy found");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A ComposeUp cancelled while compose replaces a service (its new
  /// container created under the temporary name, the old one
  /// stopping) stops on SIGTERM and removes the new container, and a
  /// plain deploy after it brings the service up under its own name.
  /// Runs real `docker compose` against a throwaway daemon:
  /// `KOMODO_TEST_DOCKER_HOST=tcp://127.0.0.1:23751
  /// DOCKER_HOST=tcp://127.0.0.1:23751 cargo test -p komodo_periphery
  /// cancelled_compose_up_recovers -- --ignored`, with the image
  /// `KOMODO_TEST_DOCKER_IMAGE` (default `alpine:3.20`, it needs
  /// `sleep`) present in it: nothing is pulled.
  #[tokio::test]
  #[ignore = "needs a throwaway Docker daemon at KOMODO_TEST_DOCKER_HOST"]
  async fn a_cancelled_compose_up_recovers_on_the_next_deploy() {
    let Ok(host) = std::env::var("KOMODO_TEST_DOCKER_HOST") else {
      eprintln!("KOMODO_TEST_DOCKER_HOST is unset, skipping");
      return;
    };
    // The docker commands of the deploy go where DOCKER_HOST points.
    assert_eq!(
      std::env::var("DOCKER_HOST").ok(),
      Some(host),
      "DOCKER_HOST must be the throwaway daemon"
    );
    let image = std::env::var("KOMODO_TEST_DOCKER_IMAGE")
      .unwrap_or_else(|_| String::from("alpine:3.20"));
    let project =
      format!("komodo-cancel-test-{}", std::process::id());

    fn docker(args: &[&str]) -> String {
      let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .unwrap();
      String::from_utf8_lossy(&out.stdout).to_string()
    }
    let states = || {
      docker(&[
        "ps",
        "--all",
        "--filter",
        &format!("label=com.docker.compose.project={project}"),
        "--format",
        "{{.Names}} {{.State}}",
      ])
    };
    /// Takes the project down however the test ends.
    struct Down(String);
    impl Drop for Down {
      fn drop(&mut self) {
        docker(&["compose", "-p", &self.0, "down", "-t", "0"]);
      }
    }
    let _down = Down(project.clone());

    let dir = std::env::temp_dir().join(&project);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let write_compose = |version: &str| {
      let service = |name: &str| {
        format!(
          "  {name}:\n    image: {image}\n    entrypoint: [\"sleep\", \"3600\"]\n    stop_grace_period: 20s\n    environment:\n      VERSION: \"{version}\"\n"
        )
      };
      std::fs::write(
        dir.join("compose.yaml"),
        format!(
          "services:\n{}{}    depends_on:\n      - db\n",
          service("db"),
          service("web")
        ),
      )
      .unwrap();
    };
    let id = format!("cancelled-compose-up-{}", Uuid::new_v4());
    let compose_up = |request: Uuid| {
      let request_up = ComposeUp {
        stack: Stack {
          id: id.clone(),
          name: project.clone(),
          config: StackConfig {
            files_on_host: true,
            run_directory: dir.display().to_string(),
            project_name: project.clone(),
            auto_pull: false,
            ..Default::default()
          },
          ..Default::default()
        },
        repo: None,
        services: Vec::new(),
        git_token: None,
        registry_token: None,
        replacers: Vec::new(),
      };
      async move {
        request_up
          .resolve(&crate::api::Args {
            core: String::from("test"),
            id: request,
          })
          .await
          .unwrap()
      }
    };

    write_compose("1");
    let res = compose_up(Uuid::new_v4()).await;
    assert!(res.deployed, "{:?}", res.logs);

    // The redeploy, cancelled while compose replaces db.
    write_compose("2");
    let request = Uuid::new_v4();
    let deploy = tokio::spawn(compose_up(request));
    let temporary = format!("_{project}-db-1 created");
    for _ in 0..400 {
      if states().contains(&temporary) {
        break;
      }
      tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(states().contains(&temporary), "{}", states());
    crate::deploy::cancel(&id, Some(request)).await.unwrap();
    let res = tokio::time::timeout(Duration::from_secs(30), deploy)
      .await
      .expect("the cancelled deploy kept running")
      .unwrap();
    assert!(!res.deployed);
    let up = res
      .logs
      .iter()
      .find(|log| log.stage == "Compose Up")
      .unwrap();
    // Compose stopped on SIGTERM.
    assert!(
      up.stderr
        .ends_with("Command cancelled (process group terminated)"),
      "{up:?}"
    );
    let removal = res.logs.last().unwrap();
    assert_eq!(removal.stage, "Remove Cancelled Replacements");
    assert!(removal.success, "{removal:?}");
    assert!(!states().contains(&temporary), "{}", states());

    // Once the old db stopped, a plain deploy brings it up under its
    // own name.
    let old = format!("{project}-db-1 running");
    for _ in 0..300 {
      if !states().contains(&old) {
        break;
      }
      tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let res = compose_up(Uuid::new_v4()).await;
    assert!(res.deployed, "{:?}", res.logs);
    let states = states();
    assert!(states.contains(&old), "{states}");
    assert!(
      states.contains(&format!("{project}-web-1 running")),
      "{states}"
    );
    let db_env = docker(&[
      "inspect",
      &format!("{project}-db-1"),
      "--format",
      "{{json .Config.Env}}",
    ]);
    assert!(db_env.contains("VERSION=2"), "{db_env}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// After a cancelled `compose up`, only the containers compose
  /// left under its temporary name for a replaced service are taken
  /// for removal: `<12 hex>_` and the name of a container of one of
  /// the Stack's services, with its replica number or as its
  /// `container_name`.
  #[test]
  fn only_temporary_replacement_names_are_leftovers() {
    let services = [
      StackServiceNames {
        service_name: String::from("db"),
        container_name: String::from("app-db"),
        image: String::new(),
        image_digest: None,
      },
      StackServiceNames {
        service_name: String::from("cache"),
        container_name: String::from("my-cache"),
        image: String::new(),
        image_digest: None,
      },
    ];
    for name in [
      "9643a577e32b_app-db-1",
      "9643a577e32b_app-db-12",
      "93553148b95b_my-cache",
    ] {
      assert!(is_replacement_leftover(name, &services), "{name}");
    }
    for name in [
      // The service's own containers.
      "app-db-1",
      "my-cache",
      // Not compose's temporary form.
      "9643a577e32_app-db-1",
      "9643a577e32bb_app-db-1",
      "9643A577E32B_app-db-1",
      "9643a577e32g_app-db-1",
      "9643a577e32b-app-db-1",
      // Not a container of one of the services.
      "9643a577e32b_other-db-1",
      "9643a577e32b_app-dbx-1",
      "9643a577e32b_app-db-",
      "9643a577e32b_app-db-1a",
      "9643a577e32b_my-cache-old",
    ] {
      assert!(!is_replacement_leftover(name, &services), "{name}");
    }
  }

  /// ComposeRun shares the preparation: the same failure is the
  /// run's log, and nothing runs.
  #[tokio::test]
  async fn compose_run_refuses_a_failed_preparation() {
    let stack = Stack {
      name: String::from("komodo-k5-4-compose-run"),
      config: StackConfig {
        files_on_host: true,
        run_directory: String::from("missing"),
        ..Default::default()
      },
      ..Default::default()
    };
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let log = ComposeRun {
      stack,
      repo: None,
      git_token: None,
      registry_token: None,
      replacers: Vec::new(),
      service: String::from("app"),
      command: None,
      no_tty: None,
      no_deps: None,
      detach: None,
      service_ports: None,
      env: None,
      workdir: None,
      user: None,
      entrypoint: None,
      pull: None,
    }
    .resolve(&args)
    .await
    .unwrap();
    assert!(!log.success);
    assert!(log.stderr.contains("Validate Run Directory"), "{log:?}");
  }

  #[test]
  fn run_env_file_keeps_values_as_given() {
    let env = HashMap::from(
      [
        ("PLAIN", "value"),
        ("QUOTES", r#"say "hi", it's 'quoted'"#),
        ("DOLLARS", "pa$$word $HOME ${HOME:-x} $"),
        ("BACKSLASHES", r"C:\path\ \n \$ \"),
        ("LINES", "line 1\nline 2\r\n\ttabbed"),
        ("COMMENT", "a # b"),
        ("EMPTY", ""),
        ("unicode_ключ.v-1[0]", "värde"),
      ]
      .map(|(k, v)| (k.to_string(), v.to_string())),
    );
    let contents = run_env_file_contents(env.clone()).unwrap();
    // Read back the way compose reads it.
    let mut parsed = Vec::new();
    environment::parse_env(&contents, &mut parsed, &|_| None)
      .unwrap();
    assert_eq!(parsed.into_iter().collect::<HashMap<_, _>>(), env);
    // One line per variable, sorted by name.
    assert_eq!(contents.lines().count(), env.len());
    assert!(contents.starts_with("BACKSLASHES="));
  }

  #[test]
  fn run_env_file_refuses_invalid_names() {
    for key in ["", "A B", "A=B", "A\nB=c", "BASH_FUNC_x%%", "$A"] {
      let env = HashMap::from([(key.to_string(), String::from("x"))]);
      assert!(run_env_file_contents(env).is_err(), "{key:?}");
    }
  }

  /// A file over the 1 MiB cap is an error naming the file and its
  /// size, not contents sent to Core (which keeps them on the Stack).
  /// The Stack's other files are still read.
  #[tokio::test]
  async fn compose_files_over_the_cap_are_not_read() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-capped-compose-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("compose.yaml"), "services: {}\n")
      .unwrap();
    std::fs::write(
      dir.join("big.yaml"),
      vec![b'#'; git::MAX_READ_FILE_BYTES as usize + 1],
    )
    .unwrap();
    let args = crate::api::Args {
      core: String::from("test"),
      id: Uuid::new_v4(),
    };
    let res = GetComposeContentsOnHost {
      name: String::from("komodo-capped-compose"),
      // Absolute, so it replaces the stack directory.
      run_directory: dir.display().to_string(),
      file_paths: ["compose.yaml", "big.yaml"]
        .map(|path| StackFileDependency::full_redeploy(path.into()))
        .to_vec(),
    }
    .resolve(&args)
    .await
    .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();

    let read = res
      .contents
      .iter()
      .map(|c| c.path.as_str())
      .collect::<Vec<_>>();
    assert_eq!(read, ["compose.yaml"]);
    assert_eq!(res.errors.len(), 1, "{:?}", res.errors);
    assert_eq!(res.errors[0].path, "big.yaml");
    let error = &res.errors[0].contents;
    assert!(error.contains("big.yaml"), "{error}");
    assert!(error.contains("is 1048577 bytes"), "{error}");
  }
}

impl Resolve<crate::api::Args> for ResolveComposeStack {
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Self::Response> {
    use periphery_client::api::compose::ResolveComposeStackResponse;
    if let Err(error) = self.validate() {
      return Ok(ResolveComposeStackResponse::Failure {
        request_identity: None,
        error,
      });
    }
    Ok(
      crate::stack::resolve::resolve_sources(
        self,
        args.core.clone(),
        periphery_config(),
      )
      .await,
    )
  }
}

#[cfg(test)]
mod resolution_tests {
  use super::*;
  use crate::api::{Args, PeripheryRequest};
  use komodo_client::entities::stack::{
    ComposeResolutionErrorKind, ComposeResolutionSource,
    ResolutionRequestIdentity, Stack,
  };

  #[tokio::test]
  async fn compose_resolution_dispatch_rejects_invalid_ui_identity()
  -> anyhow::Result<()> {
    {
      let mut stack = Stack::default();
      stack.id = "a".repeat(24);
      stack.config.file_contents = "synthetic-secret".into();
      let request = ResolveComposeStack {
        request_identity: ResolutionRequestIdentity {
          stack_id: "another-stack".into(),
          config_generation: "generation".into(),
          source: ComposeResolutionSource::Ui,
        },
        stack,
        repo: None,
        git_token: Some("synthetic-secret".into()),
        replacers: Vec::new(),
      };
      let encoded = serde_json::json!({"type":"ResolveComposeStack","params":request});
      let request: PeripheryRequest =
        serde_json::from_value(encoded)?;
      assert!(!format!("{request:?}").contains("synthetic-secret"));
      let PeripheryRequest::ResolveComposeStack(request) = request
      else {
        panic!("Resolver request was not registered");
      };
      let response = request
        .resolve(&Args {
          core: "synthetic".into(),
          id: uuid::Uuid::new_v4(),
        })
        .await?;
      let ResolveComposeStackResponse::Failure {
        request_identity,
        error,
      } = response
      else {
        panic!(
          "Invalid requests must never produce a successful snapshot"
        );
      };
      assert!(request_identity.is_none());
      assert_eq!(
        error.category,
        ComposeResolutionErrorKind::InvalidIdentity
      );
    }
    Ok(())
  }
}
