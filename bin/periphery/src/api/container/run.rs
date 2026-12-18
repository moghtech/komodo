use std::fmt::Write;

use anyhow::Context;
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization,
};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::entities::{
  deployment::{
    Deployment, DeploymentConfig, DeploymentImage, RestartMode,
    conversions_from_str, extract_registry_domain,
  },
  environment_vars_from_str,
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::container::{
  RemoveContainer, RunContainer,
};
use shell_escape::unix::escape;
use tracing::Instrument;

use crate::{
  config::periphery_config,
  deploy::RunningDeploy,
  docker::{docker_login, pull_image},
  helpers::{
    push_conversions, push_environment, push_extra_args, push_labels,
  },
};

use super::remove_container;

impl Resolve<crate::api::Args> for RunContainer {
  #[instrument(
    "DeployContainer",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      deployment = &self.deployment.name,
      stop_signal = format!("{:?}", self.stop_signal),
      stop_time = self.stop_time,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let RunContainer {
      mut deployment,
      stop_signal,
      stop_time,
      registry_token,
      mut replacers,
      require_pull,
    } = self;

    // CancelDeploy finds the deploy by the Deployment's id until it
    // returns. Each step below takes its token: a cancel stops the
    // one running, and the ones after it don't start.
    let deploy = RunningDeploy::register(&deployment.id, args.id);

    let mut interpolator =
      Interpolator::new(None, &periphery_config().secrets);
    interpolator.interpolate_deployment(&mut deployment)?;
    replacers.extend(interpolator.secret_replacers);

    let image = if let DeploymentImage::Image { image } =
      &deployment.config.image
    {
      if image.is_empty() {
        return Ok(Log::error(
          "Get Image",
          String::from("Deployment does not have image attached"),
        ));
      }
      image
    } else {
      return Ok(Log::error(
        "Get Image",
        String::from("Deployment does not have image attached"),
      ));
    };

    if let Err(e) = docker_login(
      &extract_registry_domain(image)?,
      &deployment.config.image_registry_account,
      registry_token.as_deref(),
    )
    .await
    {
      return Ok(Log::error(
        "Docker Login",
        format_serror(
          &e.context("Failed to login to docker registry").into(),
        ),
      ));
    }

    // A failed pull deploys the image already on the host (eg. one
    // built there, which no registry has), so it doesn't stop the run,
    // unless the run is only for a newer image (an auto update).
    let mut pull =
      pull_image(image, deploy.cancel(), args.live_log.clone()).await;
    debug!("image pulled");
    // Cancelled during the pull (or before it): nothing after it
    // runs, so the running container is left as is. The pull log is
    // what ran.
    if !pull.success && deploy.is_cancelled() {
      pull.sanitize(&replacers);
      return Ok(pull);
    }
    if !pull.success && require_pull {
      return Ok(Log::error(
        "Docker Pull",
        format!(
          "Docker Pull failed, so the running container was left as is:\n{}",
          command::replace_secrets(&pull.combined(), &replacers),
        ),
      ));
    }

    // Remove the existing container under the previously deployed name,
    // in case the name configuration changed since the last deploy.
    let removal = remove_container(
      RemoveContainer {
        name: deployment.deployed_name().to_string(),
        signal: stop_signal,
        time: stop_time,
      },
      Some(deploy.cancel()),
    )
    .await;
    // Cancelled while the container was stopped and removed (or
    // before that): the new one isn't run, and the removal log shows
    // how far it got. A removal which went through leaves the
    // `docker run` below to fail as cancelled.
    if !removal.success && deploy.is_cancelled() {
      return Ok(removal);
    }
    debug!("container stopped and removed");

    let command = docker_run_command(&deployment, image)
      .context("Unable to generate valid docker run command")?;

    let span = info_span!("ExecuteDockerRun");
    let Some(mut log) = run_komodo_command_with_sanitization(
      "Docker Run",
      command,
      CommandOptions::default()
        .cancel(deploy.cancel())
        .live_log(args.live_log.clone()),
      KomodoCommandMode::Shell,
      &replacers,
    )
    .instrument(span)
    .await
    else {
      // The none case is only for empty command,
      // this won't be the case given it is populated above.
      unreachable!()
    };

    // But it's shown, so a deploy of the old image (eg. an auto
    // update repeating each poll) can be told from an update.
    if !pull.success {
      log.stdout = format!(
        "Docker Pull failed, so the image already on the host was used:\n{}\n\n{}",
        command::replace_secrets(&pull.combined(), &replacers),
        log.stdout
      );
    }

    Ok(log)
  }
}

fn docker_run_command(
  deployment: &Deployment,
  image: &str,
) -> anyhow::Result<String> {
  let name = deployment.custom_name();
  let DeploymentConfig {
    volumes,
    ports,
    network,
    command,
    restart,
    environment,
    labels,
    extra_args,
    ..
  } = &deployment.config;
  let mut res =
    format!("docker run -d --name {name} --network {network}");

  push_conversions(
    &mut res,
    &conversions_from_str(ports).context("Invalid ports")?,
    "-p",
  )?;

  push_conversions(
    &mut res,
    &conversions_from_str(volumes).context("Invalid volumes")?,
    "-v",
  )?;

  push_environment(
    &mut res,
    &environment_vars_from_str(environment)
      .context("Invalid environment")?,
  )?;

  push_restart(&mut res, restart)?;

  push_labels(
    &mut res,
    &environment_vars_from_str(labels).context("Invalid labels")?,
  )?;

  push_extra_args(&mut res, extra_args)?;

  // The command runs in a shell. The image of a Deployment attached
  // to a Build comes from the Build's config, which the Deployment's
  // editors don't control, so it must stay a single argument.
  write!(&mut res, " {}", escape(image.into()))?;

  if !command.is_empty() {
    write!(&mut res, " {command}")?;
  }

  Ok(res)
}

fn push_restart(
  command: &mut String,
  restart: &RestartMode,
) -> anyhow::Result<()> {
  let restart = match restart {
    RestartMode::OnFailure => "on-failure:10",
    _ => restart.as_ref(),
  };
  write!(command, " --restart {restart}")
    .context("Failed to write restart mode")
}

#[cfg(test)]
mod tests {
  use super::*;

  fn run_command_image(image: &str) -> String {
    let mut deployment = Deployment {
      name: String::from("app"),
      ..Default::default()
    };
    deployment.config.image = DeploymentImage::Image {
      image: image.to_string(),
    };
    let command = docker_run_command(&deployment, image).unwrap();
    // The last word the shell sees.
    shlex::split(&command).unwrap().pop().unwrap()
  }

  #[test]
  fn image_is_a_single_shell_word() {
    assert_eq!(
      run_command_image("ghcr.io/org/app:1.2.3"),
      "ghcr.io/org/app:1.2.3"
    );
    // Shell syntax in the image is passed on as part of it.
    for image in [
      "app:1.2.3$(touch /tmp/pwned)",
      "app:1.2.3`id`",
      "app:1.2.3';id;'",
      "app:1.2.3 && id",
      "app:1.2.3\nid",
    ] {
      assert_eq!(run_command_image(image), image);
    }
  }
}
