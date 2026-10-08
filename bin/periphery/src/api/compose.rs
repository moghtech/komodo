use std::{
  borrow::Cow, collections::HashMap, fmt::Write, path::PathBuf,
  time::Duration,
};

use anyhow::{Context, anyhow};
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_komodo_shell_command,
  run_komodo_standard_command,
};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  entities::{
    FileContents, all_logs_success, random_string,
    stack::{AdditionalEnvFile, StackRemoteFileContents},
    to_path_compatible_name,
    update::Log,
  },
  parsers::parse_multiline_command,
};
use mogh_resolver::Resolve;
use periphery_client::api::{DeployStackResponse, compose::*};
use shell_escape::unix::escape;
use tracing::Instrument;

use crate::{
  config::periphery_config,
  docker::compose::{
    docker_compose, ignore_buildable, parse_compose_services,
  },
  helpers::{format_extra_args, format_log_grep},
  stack::{
    log_missing_files, maybe_login_registry, maybe_wrap_command,
    validate_files, wrapper_include, write::write_stack,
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
      match tokio::fs::read_to_string(&full_path).await.with_context(
        || {
          format!(
            "Failed to read compose file contents at {full_path:?}"
          )
        },
      ) {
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
    } = self;

    let mut res = ComposePullResponse::default();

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
    let run_directory = run_directory.canonicalize().with_context(||
      format!("Failed to validate run directory on host after stack write (canonicalize error), path={}", run_directory.to_string_lossy()),
    )?;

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

    let file_args = stack.compose_file_paths().join(" -f ");

    let env_file_args = env_file_args(
      env_file_path,
      &stack.config.additional_env_files,
    )?;

    let project_name = stack.project_name(false);

    // Parse wrapper configuration
    let compose_cmd_wrapper =
      parse_multiline_command(&stack.config.compose_cmd_wrapper);
    let wrapper_include = wrapper_include(
      &stack.config.compose_cmd_wrapper_include,
      &compose_cmd_wrapper,
      "up",
    );

    let ignore_buildable = ignore_buildable();
    let pull_command = format!(
      "{docker_compose} -p {project_name} -f {file_args}{env_file_args} pull{ignore_buildable}{service_args}",
    );
    let (pull_command, wrapped) = match maybe_wrap_command(
      pull_command,
      &compose_cmd_wrapper,
      &wrapper_include,
      "pull",
    ) {
      Ok(result) => result,
      Err(log) => {
        res.logs.push(log);
        return Ok(res);
      }
    };

    let span = info_span!("RunComposePull");
    let mode = if wrapped {
      KomodoCommandMode::Shell
    } else {
      KomodoCommandMode::Standard
    };
    let Some(log) = run_komodo_command_with_sanitization(
      "Compose Pull",
      pull_command,
      CommandOptions::default().path(run_directory.as_path()),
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
    let run_directory = run_directory.canonicalize().with_context(||
      format!("Failed to validate run directory on host after stack write (canonicalize error), path={}", run_directory.to_string_lossy()),
    )?;

    validate_files(&stack, &run_directory, &mut res).await;
    if !all_logs_success(&res.logs) {
      return Ok(res);
    }

    maybe_login_registry(&stack, registry_token, &mut res.logs).await;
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

    let docker_compose = docker_compose();

    let file_args = stack.compose_file_paths().join(" -f ");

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

    let service_args = if services.is_empty() {
      String::new()
    } else {
      // `--` so a service beginning with `-` is not parsed as a flag.
      format!(" -- {}", escaped_services(&services))
    };

    let env_file_args = env_file_args(
      env_file_path,
      &stack.config.additional_env_files,
    )?;

    // Parse wrapper configuration once for reuse
    let compose_cmd_wrapper =
      parse_multiline_command(&stack.config.compose_cmd_wrapper);
    let wrapper_include = wrapper_include(
      &stack.config.compose_cmd_wrapper_include,
      &compose_cmd_wrapper,
      "up",
    );

    // Uses 'docker compose config' command to extract services (including image)
    // after performing interpolation
    {
      let command = format!(
        "{docker_compose} -p {project_name} -f {file_args}{env_file_args} config",
      );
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
      let span = info_span!("GetComposeConfig", command);
      let mut config_log = if wrapped {
        run_komodo_shell_command(
          "Compose Config",
          command,
          CommandOptions::default().path(run_directory.as_path()),
        )
        .instrument(span)
        .await
      } else {
        run_komodo_standard_command(
          "Compose Config",
          command,
          CommandOptions::default().path(run_directory.as_path()),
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
        "{docker_compose} -p {project_name} -f {file_args}{env_file_args} build{build_extra_args}{service_args}",
      );
      let (command, wrapped) = match maybe_wrap_command(
        command,
        &compose_cmd_wrapper,
        &wrapper_include,
        "build",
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
      let span = info_span!("ExecuteComposeBuild");
      let Some(log) = run_komodo_command_with_sanitization(
        "Compose Build",
        command,
        CommandOptions::default().path(run_directory.as_path()),
        mode,
        &replacers,
      )
      .instrument(span)
      .await
      else {
        unreachable!()
      };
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
        "{docker_compose} -p {project_name} -f {file_args}{env_file_args} pull{ignore_buildable}{service_args}",
      );
      let (command, wrapped) = match maybe_wrap_command(
        command,
        &compose_cmd_wrapper,
        &wrapper_include,
        "pull",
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
      let span = info_span!("RunComposePull");
      let Some(log) = run_komodo_command_with_sanitization(
        "Compose Pull",
        command,
        CommandOptions::default().path(run_directory.as_path()),
        mode,
        &replacers,
      )
      .instrument(span)
      .await
      else {
        unreachable!()
      };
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
      compose_down(&last_project_name, &services, &mut res)
        .await
        .context("Failed to take down existing compose stack")?;
    }

    // Run compose up
    let force_recreate = if stack.config.force_recreate {
      " --force-recreate"
    } else {
      ""
    };
    let extra_args = format_extra_args(&stack.config.extra_args);
    let command = format!(
      "{docker_compose} -p {project_name} -f {file_args}{env_file_args} up -d{force_recreate}{extra_args}{service_args}",
    );
    let (command, _) = match maybe_wrap_command(
      command,
      &compose_cmd_wrapper,
      &wrapper_include,
      "up",
    ) {
      Ok(result) => result,
      Err(log) => {
        res.logs.push(log);
        return Ok(res);
      }
    };

    let span = info_span!("ExecuteComposeUp");
    let Some(log) = run_komodo_command_with_sanitization(
      "Compose Up",
      command,
      CommandOptions::default().path(run_directory.as_path()),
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

//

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

//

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

    let mut interpolator =
      Interpolator::new(None, &periphery_config().secrets);
    interpolator
      .interpolate_stack(&mut stack)?
      .push_logs(&mut Vec::new());
    replacers.extend(interpolator.secret_replacers);

    let mut res = ComposeRunResponse::default();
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
        return Ok(Log::error(
          "Write Stack",
          format_serror(&e.into()),
        ));
      }
    };

    // Eg. the repo pull failed. Never run against a stale checkout.
    if !all_logs_success(&res.logs) {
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
    }

    let run_directory = run_directory.canonicalize().with_context(||
      format!("Failed to validate run directory on host after stack write (canonicalize error), path={}", run_directory.to_string_lossy())
    )?;

    maybe_login_registry(&stack, registry_token, &mut Vec::new())
      .await;

    let docker_compose = docker_compose();

    let file_args = if stack.config.file_paths.is_empty() {
      String::from("compose.yaml")
    } else {
      stack.config.file_paths.join(" -f ")
    };

    let env_file_args = env_file_args(
      env_file_path,
      &stack.config.additional_env_files,
    )?;

    let project_name = stack.project_name(true);

    // Comes straight off the request and interpolated into a
    // command string which is handed to `bash -c`, so must be escaped.
    let service = escape(Cow::Borrowed(&service));

    // Parse wrapper configuration
    let compose_cmd_wrapper =
      parse_multiline_command(&stack.config.compose_cmd_wrapper);
    let wrapper_include = wrapper_include(
      &stack.config.compose_cmd_wrapper_include,
      &compose_cmd_wrapper,
      "up",
    );

    if pull.unwrap_or_default() {
      let pull_command = format!(
        "{docker_compose} -p {project_name} -f {file_args}{env_file_args} pull -- {service}",
      );
      let (pull_command, wrapped) = match maybe_wrap_command(
        pull_command,
        &compose_cmd_wrapper,
        &wrapper_include,
        "pull",
      ) {
        Ok(result) => result,
        Err(log) => return Ok(log),
      };
      let mode = if wrapped {
        KomodoCommandMode::Shell
      } else {
        KomodoCommandMode::Standard
      };
      let Some(pull_log) = run_komodo_command_with_sanitization(
        "Compose Pull",
        pull_command,
        CommandOptions::default().path(run_directory.as_path()),
        mode,
        &replacers,
      )
      .await
      else {
        unreachable!()
      };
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
      "{docker_compose} -p {project_name} -f {file_args}{env_file_args} run{run_flags} -- {service}{command_args}",
    );
    let mut log = match maybe_wrap_command(
      run_command,
      &compose_cmd_wrapper,
      &wrapper_include,
      "run",
    ) {
      Ok((run_command, _)) => {
        let span = info_span!("RunComposeRun", run_command);
        let Some(log) = run_komodo_command_with_sanitization(
          "Compose Run",
          run_command,
          CommandOptions::default().path(run_directory.as_path()),
          KomodoCommandMode::Shell,
          &replacers,
        )
        .instrument(span)
        .await
        else {
          unreachable!()
        };
        log
      }
      Err(log) => log,
    };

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

fn env_file_args(
  env_file_path: Option<&str>,
  additional_env_files: &[AdditionalEnvFile],
) -> anyhow::Result<String> {
  let mut res = String::new();

  // Add additional env files (except komodo's own, which comes last)
  for file in additional_env_files
    .iter()
    .filter(|f| env_file_path != Some(f.path.as_str()))
  {
    let path = &file.path;
    write!(res, " --env-file {path}").with_context(|| {
      format!("Failed to write --env-file arg for {path}")
    })?;
  }

  // Add komodo's env file last for highest priority
  if let Some(file) = env_file_path {
    write!(res, " --env-file {file}").with_context(|| {
      format!("Failed to write --env-file arg for {file}")
    })?;
  }

  Ok(res)
}

/// Takes down the currently deployed container(s) before `compose up`.
///
/// A full deploy uses `compose down`, taking the project network with it.
/// A partial (per service) deploy uses `compose rm -sf` instead, because
/// `compose down` expands the given services to include everything which
/// `depends_on` them, while the following `compose up` only brings back
/// the given services - leaving those dependents stopped. `compose rm`
/// touches just the given services, and matches `compose down` in leaving
/// named / anonymous volumes alone.
#[instrument("ComposeDown", skip(res))]
async fn compose_down(
  project: &str,
  services: &[String],
  res: &mut DeployStackResponse,
) -> anyhow::Result<()> {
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
    CommandOptions::default(),
  )
  .await;
  let success = log.success;
  res.logs.push(log);
  if !success {
    return Err(anyhow!(
      "Failed to bring down existing container(s). Stopping run."
    ));
  }

  Ok(())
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
  use super::*;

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
}
