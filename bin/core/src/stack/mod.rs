use std::collections::HashMap;

use anyhow::Context;
use interpolate::Interpolator;
use komodo_client::entities::{
  SwarmOrServer, permission::PermissionLevelAndSpecifics, repo::Repo,
  stack::Stack, update::Log, user::User,
};

use crate::{
  helpers::{
    git_token_for, query::get_swarm_or_server, registry_token,
  },
  permission::get_check_permissions,
  resource::contents::ensure_opened,
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

pub mod execute;
pub mod mask;
pub mod remote;
pub mod services;
pub mod state;

/// What every run of a Stack on Periphery (deploy, pull, run a
/// service) needs, made the same way for each: the tokens, the Stack
/// (and its linked Repo) interpolated, and the secrets to mask its
/// logs with.
pub struct StackRun {
  pub git_token: Option<String>,
  pub registry_token: Option<String>,
  /// The interpolated secret values with their names, for Periphery
  /// to sanitize the commands it logs.
  pub replacers: Vec<(String, String)>,
  /// Every secret Core knows, to mask the logs Periphery returns
  /// (see [crate::helpers::mask::mask_logs]). The ones loaded to interpolate
  /// are reused.
  pub secrets: anyhow::Result<HashMap<String, String>>,
}

/// Prepares a run of `stack` (see [StackRun]): fetches the git and
/// registry tokens and interpolates the Stack and its linked Repo,
/// unless they skip secret interpolation, pushing the
/// interpolation logs to `logs`. Refuses an environment or compose
/// file of either which failed to decrypt
/// ([ensure_opened](crate::resource::contents::ensure_opened)),
/// rather than writing its ciphertext on the host.
pub async fn prepare_stack_run(
  stack: &mut Stack,
  mut repo: Option<&mut Repo>,
  logs: Option<&mut Vec<Log>>,
) -> anyhow::Result<StackRun> {
  ensure_opened::<Stack>(&mut stack.config)?;
  if let Some(repo) = repo.as_deref_mut() {
    ensure_opened::<Repo>(&mut repo.config)?;
  }

  let git_token = git_token_for(
    &stack.config.git_provider,
    &stack.config.git_account,
    &mut stack.config.git_https,
    repo.as_deref_mut(),
  )
  .await?;

  let registry_token = registry_token(
    &stack.config.registry_provider,
    &stack.config.registry_account,
  )
  .await
  .with_context(|| {
    format!(
      "Failed to get registry token in call to db. Stopping run. | {} | {}",
      stack.config.registry_provider, stack.config.registry_account
    )
  })?;

  if stack.config.skip_secret_interp {
    return Ok(StackRun {
      git_token,
      registry_token,
      replacers: Vec::new(),
      secrets: get_variables_and_secrets().await.map(|vs| vs.secrets),
    });
  }

  let VariablesAndSecrets { variables, secrets } =
    get_variables_and_secrets().await?;

  let mut interpolator =
    Interpolator::new(Some(&variables), &secrets);

  interpolator.interpolate_stack(stack)?;
  if let Some(repo) = repo
    && !repo.config.skip_secret_interp
  {
    interpolator.interpolate_repo(repo)?;
  }
  if let Some(logs) = logs {
    interpolator.push_logs(logs);
  }

  let replacers = interpolator.secret_replacers.into_iter().collect();

  Ok(StackRun {
    git_token,
    registry_token,
    replacers,
    secrets: Ok(secrets),
  })
}

pub async fn setup_stack_execution(
  stack: &str,
  user: &User,
  permissions: PermissionLevelAndSpecifics,
) -> anyhow::Result<(Stack, SwarmOrServer)> {
  let stack =
    get_check_permissions::<Stack>(stack, user, permissions).await?;

  let swarm_or_server = get_swarm_or_server(
    &stack.config.swarm_id,
    &stack.config.server_id,
  )
  .await?;

  Ok((stack, swarm_or_server))
}
