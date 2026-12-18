use anyhow::{Context, anyhow};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  api::execute::*,
  entities::{
    Operation, ResourceTarget, SwarmOrServer, Version,
    build::{Build, ImageRegistryConfig},
    deployment::{
      Deployment, DeploymentActionState, DeploymentImage,
      DeploymentInfo, extract_registry_domain,
    },
    optional_string,
    permission::PermissionLevel,
    server::Server,
    update::{Log, Update},
    user::{User, auto_redeploy_user},
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::{HasResponse, Resolve};
use periphery_client::api;
use reqwest::StatusCode;
use uuid::Uuid;

use crate::{
  helpers::{
    cancel::{
      DeployCancels, cancel_deploy, deploy_in_progress,
      validate_cancel_run,
    },
    channel::deployment_cancel_channel,
    periphery_client, registry_token,
    swarm::{swarm_deploy_request, swarm_request},
    update::update_update,
  },
  monitor::{refresh_server_cache, refresh_swarm_cache},
  periphery::LiveLogs,
  permission::get_check_permissions,
  resource::{self, setup_deployment_execution},
  state::action_states,
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::{ExecuteArgs, ExecuteRequest};

impl super::BatchExecute for BatchDeploy {
  type Resource = Deployment;
  type Single = Deploy;
  const REQUEST: fn(Deploy) -> ExecuteRequest =
    ExecuteRequest::Deploy;
  const EXECUTION: fn(Deploy) -> Execution = Execution::Deploy;
  fn single(&self, deployment: String) -> Deploy {
    Deploy {
      deployment,
      stop_signal: None,
      stop_time: None,
    }
  }
}

impl Resolve<ExecuteArgs> for BatchDeploy {
  #[instrument(
    "BatchDeploy",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      pattern = self.pattern,
      tags = self.tags.join(","),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs { user, task_id, .. }: &ExecuteArgs,
  ) -> mogh_error::Result<BatchExecutionResponse> {
    Ok(
      super::batch_execute(&self, &self.pattern, &self.tags, user)
        .await?,
    )
  }
}

impl Resolve<ExecuteArgs> for Deploy {
  async fn resolve(
    self,
    args: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deploy(self, args, DeployOrigin::Request).await
  }
}

/// What started a Deploy, which decides what a failed image pull
/// does. Never derived from the operator: the post-build redeploy
/// runs as the Auto Redeploy user too, and its image may exist only
/// on the host which built it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeployOrigin {
  /// A Deploy request, from whichever caller: the api, a Procedure,
  /// a Resource Sync, the post-build redeploy. A failed pull still
  /// runs the image already on the host (eg. one built there, which
  /// no registry has).
  Request,
  /// The deploy of an image auto update
  /// ([spawn_auto_update_deploy]), which only runs to get a newer
  /// image: a failed pull leaves the running container as is.
  AutoUpdate,
}

impl DeployOrigin {
  fn require_pull(self) -> bool {
    self == DeployOrigin::AutoUpdate
  }
}

/// Starts the deploy of an image auto update (a Deployment with
/// `auto_update` whose registry has a newer digest) as the Auto
/// Redeploy user, in the background like an `/execute` call, and
/// returns its in progress Update. Unlike a Deploy request it
/// requires the image pull to succeed (see [DeployOrigin]).
pub async fn spawn_auto_update_deploy(
  deployment: String,
) -> anyhow::Result<Update> {
  let request = Deploy {
    deployment,
    stop_signal: None,
    stop_time: None,
  };
  let user = auto_redeploy_user().to_owned();
  let update = super::init_execution_update(
    &ExecuteRequest::Deploy(request.clone()),
    &user,
  )
  .await?;
  let task_id = Uuid::new_v4();
  let args = ExecuteArgs {
    task_id,
    user,
    update: update.clone(),
  };
  super::spawn_execution_task(
    task_id,
    update.id.clone(),
    async move {
      deploy(request, &args, DeployOrigin::AutoUpdate)
        .await
        .map_err(|e| e.error)
    },
  );
  Ok(update)
}

#[instrument(
  "Deploy",
  skip_all,
  fields(
    task_id = task_id.to_string(),
    operator = user.id,
    update_id = update.id,
    deployment = request.deployment,
    stop_signal = format!("{:?}", request.stop_signal),
    stop_time = request.stop_time,
    auto_update = origin == DeployOrigin::AutoUpdate,
  )
)]
async fn deploy(
  request: Deploy,
  ExecuteArgs {
    user,
    update,
    task_id,
  }: &ExecuteArgs,
  origin: DeployOrigin,
) -> mogh_error::Result<Update> {
  let (mut deployment, swarm_or_server) = setup_deployment_execution(
    &request.deployment,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  swarm_or_server.verify_has_target()?;

  // An environment which failed to decrypt is refused rather than
  // deployed as its ciphertext.
  resource::contents::ensure_opened::<Deployment>(
    &mut deployment.config,
  )?;

  // Subscribed before the deployment is marked deploying (see
  // [DeployCancels::subscribe]).
  let mut cancels = DeployCancels::subscribe(
    deployment_cancel_channel(),
    &deployment.id,
    &update.id,
  );

  // get the action state for the deployment (or insert default).
  let action_state = action_states()
    .deployment
    .get_or_insert_default(&deployment.id)
    .await;

  // Will check to ensure deployment not already busy before updating, and return Err if so.
  // The returned guard will set the action state back to default when dropped.
  let action_guard =
    action_state.update(|state| state.deploying = true)?;

  // From here the cancels of the deployment are this deploy's.
  cancels.deploying();

  let mut update = update.clone();

  // Send update after setting action state, this way UI gets correct state.
  update_update(update.clone()).await?;

  // Resolves an attached Build to its versioned image.
  let DeploymentImageRun {
    image,
    version,
    account,
    token: registry_token,
  } = resolve_deployment_image(&deployment).await?;
  deployment.config.image = DeploymentImage::Image { image };
  deployment.config.image_registry_account = account;

  // interpolate variables / secrets, returning the sanitizing replacers to send to
  // periphery so it may sanitize the final command for safe logging (avoids exposing secret values)
  let secret_replacers = if !deployment.config.skip_secret_interp {
    let VariablesAndSecrets { variables, secrets } =
      get_variables_and_secrets().await?;

    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);

    interpolator
      .interpolate_deployment(&mut deployment)?
      .push_logs(&mut update.logs);

    interpolator.secret_replacers
  } else {
    Default::default()
  };

  update.version = version;
  update_update(update.clone()).await?;

  let deployment_id = deployment.id.clone();
  // Track the name the container / service is deployed under,
  // so the Deployment stays matched to it even if the
  // name configuration changes before the next deploy.
  let fresh_name = deployment.custom_name().to_string();
  let prev_deployed_name = deployment.info.deployed_name.clone();
  let mut deployed = false;

  // The request is sent with the cancels of the deploy, which stop
  // it on the Server: the response is then what ran until it stopped.
  match swarm_or_server {
    SwarmOrServer::None => unreachable!(),
    SwarmOrServer::Swarm(swarm) => {
      match swarm_deploy_request(
        &swarm.config.server_ids,
        api::swarm::CreateSwarmService {
          deployment,
          registry_token,
          replacers: secret_replacers.into_iter().collect(),
        },
        &mut cancels,
      )
      .await
      {
        Ok(logs) => {
          refresh_swarm_cache(&swarm, true).await;
          deployed = logs.iter().all(|log| log.success);
          update.logs.extend(logs)
        }
        Err(e) => {
          update.push_error_log(
            "Create Swarm Service",
            format_serror(&e.into()),
          );
        }
      };
    }
    SwarmOrServer::Server(server) => {
      let periphery = periphery_client(&server).await?;
      match cancels
        .request(
          &periphery,
          api::container::RunContainer {
            deployment,
            stop_signal: request.stop_signal,
            stop_time: request.stop_time,
            registry_token,
            replacers: secret_replacers.into_iter().collect(),
            require_pull: origin.require_pull(),
          },
          Some(LiveLogs {
            update: &update,
            mask: &|_| {},
          }),
        )
        .await
      {
        Ok(log) => {
          refresh_server_cache(&server, true).await;
          deployed = log.success;
          update.logs.push(log)
        }
        Err(e) => {
          update.push_error_log(
            "Deploy Container",
            format_serror(&e.into()),
          );
        }
      };
    }
  }

  // A deploy stopped by a cancel failed as cancelled.
  cancels.record(&mut update);

  if let Err(e) = resource::update_info::<Deployment>(
    &deployment_id,
    &DeploymentInfo {
      latest_image_digest: Default::default(),
      deployed_name: if deployed {
        fresh_name
      } else {
        prev_deployed_name
      },
    },
  )
  .await
  {
    warn!(
      "Failed to update deployment {} info after deploy | {e:#}",
      deployment_id
    );
  }

  update.finalize();

  // Drop action guard before updating
  // clients to requery action state
  drop(action_guard);

  update_update(update.clone()).await?;

  Ok(update)
}

pub async fn validate_cancel_deploy(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelDeploy(req) = request {
    let deployment =
      resource::get::<Deployment>(&req.deployment).await?;
    let deploying = action_states()
      .deployment
      .get(&deployment.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.deploying))
      .unwrap_or_default();
    validate_cancel_run(
      &ResourceTarget::Deployment(deployment.id),
      deploying,
      &[Operation::Deploy],
      Operation::CancelDeploy,
      "Deploy",
    )
    .await?;
  }
  Ok(())
}

impl Resolve<ExecuteArgs> for CancelDeploy {
  #[instrument(
    "CancelDeploy",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let deployment = get_check_permissions::<Deployment>(
      &self.deployment,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // Make sure the deployment is deploying, and find the deploy:
    // the cancel is for that one only.
    let deploying = action_states()
      .deployment
      .get(&deployment.id)
      .await
      .and_then(|s| s.get().ok().map(|s| s.deploying))
      .unwrap_or_default();
    let Some(deploy) = deploying
      .then(|| deploy_in_progress(&deployment.id))
      .flatten()
    else {
      return Err(anyhow!("Deployment is not deploying.").into());
    };

    let mut update = update.clone();

    update.push_simple_log(
      "Cancel Triggered",
      "The deploy cancel has been triggered",
    );
    update_update(update.clone()).await?;

    // The deploy finishes the Update with what came of the cancel,
    // once it is over.
    let update =
      cancel_deploy(deployment_cancel_channel(), deploy, &update)
        .await?;

    Ok(update)
  }
}

/// The image a Deployment runs, and the registry login to pull it.
struct DeploymentImageRun {
  image: String,
  /// The attached Build's version (default for a plain image).
  version: Version,
  /// The registry account, empty for none.
  account: String,
  token: Option<String>,
}

/// Resolves the image a Deployment runs, for Deploy and for
/// PullDeployment, which must pull exactly what the next deploy
/// runs. An attached Build gives its image at the configured version
/// (latest when unset), from its first registry, where the
/// Deployment's own registry account wins over the Build's.
async fn resolve_deployment_image(
  deployment: &Deployment,
) -> anyhow::Result<DeploymentImageRun> {
  let account = &deployment.config.image_registry_account;
  let (image, version, domain, account) =
    match &deployment.config.image {
      DeploymentImage::Build { build_id, version } => {
        let build = resource::get::<Build>(build_id).await?;
        let version = if version.is_none() {
          build.config.version
        } else {
          *version
        };
        let image = build.get_deployment_image(version)?;
        let registry = build
          .config
          .image_registry
          .first()
          .unwrap_or(ImageRegistryConfig::static_default());
        // No registry on the Build: nothing to log in to.
        if registry.domain.is_empty() {
          return Ok(DeploymentImageRun {
            image,
            version,
            account: account.clone(),
            token: None,
          });
        }
        let account = if account.is_empty() {
          registry.account.clone()
        } else {
          account.clone()
        };
        (image, version, registry.domain.clone(), account)
      }
      DeploymentImage::Image { image } => {
        let domain = extract_registry_domain(image)?;
        (image.clone(), Version::default(), domain, account.clone())
      }
    };
  let token = if account.is_empty() {
    None
  } else {
    registry_token(&domain, &account).await.with_context(|| {
      format!(
        "Failed to get registry token in call to db. Stopping run. | {domain} | {account}"
      )
    })?
  };
  Ok(DeploymentImageRun {
    image,
    version,
    account,
    token,
  })
}

#[instrument(
  "PullDeploymentInner",
  skip_all,
  fields(
    deployment = deployment.id,
    server = server.id
  )
)]
async fn pull_deployment_inner(
  deployment: Deployment,
  server: &Server,
  update: &Update,
) -> anyhow::Result<Log> {
  // The same image, account and token Deploy runs with.
  let DeploymentImageRun {
    image,
    account,
    token,
    ..
  } = resolve_deployment_image(&deployment).await?;
  let account = optional_string(&account);

  // Periphery serializes the pulls of an image and replays the
  // result of one for a few seconds, so concurrent pulls of the same
  // image (eg. a batch over Deployments sharing it) cost one.
  let log = match periphery_client(server)
    .await?
    .request_with_live_logs(
      api::docker::PullImage {
        name: image,
        account,
        token,
      },
      Some(LiveLogs {
        update,
        mask: &|_| {},
      }),
    )
    .await
  {
    Ok(log) => log,
    Err(e) => Log::error("Pull image", format_serror(&e.into())),
  };

  refresh_server_cache(server, true).await;

  Ok(log)
}

impl Resolve<ExecuteArgs> for PullDeployment {
  #[instrument(
    "PullDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let (deployment, swarm_or_server) = setup_deployment_execution(
      &self.deployment,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    let SwarmOrServer::Server(server) = swarm_or_server else {
      return Err(
        anyhow!("PullDeployment should not be called for Deployment in Swarm Mode")
          .status_code(StatusCode::BAD_REQUEST),
      );
    };

    // get the action state for the deployment (or insert default).
    let action_state = action_states()
      .deployment
      .get_or_insert_default(&deployment.id)
      .await;

    // Will check to ensure deployment not already busy before updating, and return Err if so.
    // The returned guard will set the action state back to default when dropped.
    let action_guard =
      action_state.update(|state| state.pulling = true)?;

    let mut update = update.clone();
    // Send update after setting action state, this way UI gets correct state.
    update_update(update.clone()).await?;

    let log =
      pull_deployment_inner(deployment, &server, &update).await?;

    update.logs.push(log);
    update.finalize();

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);
    update_update(update.clone()).await?;

    Ok(update)
  }
}

/// One container operation of a Deployment (Start / Restart /
/// Pause / Unpause / Stop): checks Execute, refuses Swarm mode (the
/// container is a Swarm service there), marks the Deployment busy
/// with `flag`, stores the Update, sends the request `make_request`
/// builds for it to its Server and records the outcome: the log
/// Periphery returns, or the error (`failure` as its context) as a
/// `stage` log. Then refreshes the Server's cache and finalizes the
/// Update.
#[allow(clippy::too_many_arguments)]
async fn deployment_container_op<R>(
  deployment: &str,
  user: &User,
  update: &Update,
  method: &str,
  flag: fn(&mut DeploymentActionState) -> &mut bool,
  stage: &str,
  failure: &str,
  make_request: impl FnOnce(&Deployment) -> R,
) -> mogh_error::Result<Update>
where
  R: std::fmt::Debug + serde::Serialize + HasResponse<Response = Log>,
{
  let (deployment, swarm_or_server) = setup_deployment_execution(
    deployment,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  let SwarmOrServer::Server(server) = swarm_or_server else {
    return Err(
      anyhow!(
        "{method} is not available for a Deployment in Swarm mode."
      )
      .status_code(StatusCode::BAD_REQUEST),
    );
  };

  // get the action state for the deployment (or insert default).
  let action_state = action_states()
    .deployment
    .get_or_insert_default(&deployment.id)
    .await;

  // Will check to ensure deployment not already busy before updating, and return Err if so.
  // The returned guard will set the action state back to default when dropped.
  let action_guard =
    action_state.update(|state| *flag(state) = true)?;

  let mut update = update.clone();

  // Send update after setting action state, this way UI gets correct state.
  update_update(update.clone()).await?;

  let request = make_request(&deployment);
  let res =
    async { periphery_client(&server).await?.request(request).await }
      .await;

  match res {
    Ok(log) => update.logs.push(log),
    Err(e) => update.push_error_log(
      stage,
      format_serror(&e.context(failure.to_string()).into()),
    ),
  }

  refresh_server_cache(&server, true).await;
  update.finalize();

  // Drop action guard before updating
  // clients to requery action state
  drop(action_guard);
  update_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<ExecuteArgs> for StartDeployment {
  #[instrument(
    "StartDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deployment_container_op(
      &self.deployment,
      user,
      update,
      "StartDeployment",
      |state| &mut state.starting,
      "Start Container",
      "Failed to start container",
      |deployment| api::container::StartContainer {
        name: deployment.deployed_name().to_string(),
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RestartDeployment {
  #[instrument(
    "RestartDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deployment_container_op(
      &self.deployment,
      user,
      update,
      "RestartDeployment",
      |state| &mut state.restarting,
      "Restart Container",
      "Failed to restart container",
      |deployment| api::container::RestartContainer {
        name: deployment.deployed_name().to_string(),
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PauseDeployment {
  #[instrument(
    "PauseDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deployment_container_op(
      &self.deployment,
      user,
      update,
      "PauseDeployment",
      |state| &mut state.pausing,
      "Pause Container",
      "Failed to pause container",
      |deployment| api::container::PauseContainer {
        name: deployment.deployed_name().to_string(),
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for UnpauseDeployment {
  #[instrument(
    "UnpauseDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deployment_container_op(
      &self.deployment,
      user,
      update,
      "UnpauseDeployment",
      |state| &mut state.unpausing,
      "Unpause Container",
      "Failed to unpause container",
      |deployment| api::container::UnpauseContainer {
        name: deployment.deployed_name().to_string(),
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for StopDeployment {
  #[instrument(
    "StopDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
      signal = format!("{:?}", self.signal),
      time = self.time,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    deployment_container_op(
      &self.deployment,
      user,
      update,
      "StopDeployment",
      |state| &mut state.stopping,
      "Stop Container",
      "Failed to stop container",
      |deployment| api::container::StopContainer {
        name: deployment.deployed_name().to_string(),
        signal: self
          .signal
          .unwrap_or(deployment.config.termination_signal)
          .into(),
        time: self
          .time
          .unwrap_or(deployment.config.termination_timeout)
          .into(),
      },
    )
    .await
  }
}

impl super::BatchExecute for BatchDestroyDeployment {
  type Resource = Deployment;
  type Single = DestroyDeployment;
  const REQUEST: fn(DestroyDeployment) -> ExecuteRequest =
    ExecuteRequest::DestroyDeployment;
  const EXECUTION: fn(DestroyDeployment) -> Execution =
    Execution::DestroyDeployment;
  fn single(&self, deployment: String) -> DestroyDeployment {
    DestroyDeployment {
      deployment,
      signal: None,
      time: None,
    }
  }
}

impl Resolve<ExecuteArgs> for BatchDestroyDeployment {
  #[instrument(
    "BatchDestroyDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      pattern = self.pattern,
      tags = self.tags.join(","),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs { user, task_id, .. }: &ExecuteArgs,
  ) -> mogh_error::Result<BatchExecutionResponse> {
    Ok(
      super::batch_execute(&self, &self.pattern, &self.tags, user)
        .await?,
    )
  }
}

impl Resolve<ExecuteArgs> for DestroyDeployment {
  #[instrument(
    "DestroyDeployment",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      deployment = self.deployment,
      signal = format!("{:?}", self.signal),
      time = self.time,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let (deployment, swarm_or_server) = setup_deployment_execution(
      &self.deployment,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;

    // get the action state for the deployment (or insert default).
    let action_state = action_states()
      .deployment
      .get_or_insert_default(&deployment.id)
      .await;

    // Will check to ensure deployment not already busy before updating, and return Err if so.
    // The returned guard will set the action state back to default when dropped.
    let action_guard =
      action_state.update(|state| state.destroying = true)?;

    let mut update = update.clone();

    // Send update after setting action state, this way UI gets correct state.
    update_update(update.clone()).await?;

    let log = match swarm_or_server {
      SwarmOrServer::None => unreachable!(),
      SwarmOrServer::Swarm(swarm) => {
        match swarm_request(
          &swarm.config.server_ids,
          api::swarm::RemoveSwarmServices {
            services: vec![deployment.deployed_name().to_string()],
          },
        )
        .await
        {
          Ok(log) => {
            refresh_swarm_cache(&swarm, true).await;
            log
          }
          Err(e) => Log::error(
            "Remove Swarm Service",
            format_serror(
              &e.context("Failed to remove swarm service").into(),
            ),
          ),
        }
      }
      SwarmOrServer::Server(server) => {
        match periphery_client(&server)
          .await?
          .request(api::container::RemoveContainer {
            name: deployment.deployed_name().to_string(),
            signal: self
              .signal
              .unwrap_or(deployment.config.termination_signal)
              .into(),
            time: self
              .time
              .unwrap_or(deployment.config.termination_timeout)
              .into(),
          })
          .await
        {
          Ok(log) => {
            refresh_server_cache(&server, true).await;
            log
          }
          Err(e) => Log::error(
            "Destroy Container",
            format_serror(
              &e.context("Failed to destroy container").into(),
            ),
          ),
        }
      }
    };

    // Clear the tracked deployed name once the container / service
    // is confirmed removed, so the next deploy uses the fresh name.
    if log.success
      && let Err(e) = resource::update_info_fields::<Deployment>(
        &deployment.id,
        &DeploymentInfo::default(),
        &["deployed_name"],
      )
      .await
    {
      warn!(
        "Failed to clear deployment {} ({}) deployed name after destroy | {e:#}",
        deployment.name, deployment.id,
      );
    }

    update.logs.push(log);
    update.finalize();

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);
    update_update(update.clone()).await?;

    Ok(update)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Only the deploy of an image auto update stops at a failed
  /// pull. A Deploy request runs the image already on the host,
  /// whoever its operator: the post-build redeploy runs as the Auto
  /// Redeploy user, and a Build without a registry has its image
  /// only on the host which built it.
  #[test]
  fn only_the_auto_update_requires_the_pull() {
    assert!(!DeployOrigin::Request.require_pull());
    assert!(DeployOrigin::AutoUpdate.require_pull());
  }

  /// A plain image is run as configured, logging in only with
  /// a configured account.
  #[tokio::test]
  async fn plain_image_runs_as_configured() {
    let mut deployment = Deployment::default();
    deployment.config.image = DeploymentImage::Image {
      image: String::from("ghcr.io/moghtech/komodo-core:2"),
    };
    let run = resolve_deployment_image(&deployment).await.unwrap();
    assert_eq!(run.image, "ghcr.io/moghtech/komodo-core:2");
    assert_eq!(run.version, Version::default());
    assert!(run.account.is_empty());
    assert!(run.token.is_none());
  }
}
