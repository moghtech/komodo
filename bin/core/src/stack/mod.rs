use std::collections::HashMap;

use anyhow::Context;
use database::mungos::mongodb::bson::doc;
use interpolate::Interpolator;
use komodo_client::entities::{
  SwarmOrServer, permission::PermissionLevelAndSpecifics, repo::Repo,
  stack::Stack, update::Log, user::User,
};

use crate::{
  helpers::{
    git_token_for, query::get_swarm_or_server, registry_token,
    status::conflict,
  },
  monitor::read_hosted_stacks,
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

/// Refuses a Stack Komodo never deployed while its compose project
/// (Swarm stack) is one Komodo deployed for another Stack on the
/// same Server (Swarm). Its project is whatever its config names
/// until its first deploy, and what reaches the host by the project
/// name (its logs, Stop, Destroy, ...) would reach the other Stack.
/// The monitor takes none of that Stack's containers for it either
/// (`monitor::resources`).
pub async fn ensure_own_project(stack: &Stack) -> anyhow::Result<()> {
  if stack.info.deployed_project_name.is_some() {
    return Ok(());
  }
  // The Stacks on the same host: the ones of its Swarm, or else the
  // ones on its Server which aren't in Swarm mode.
  let filter = if stack.config.swarm_id.is_empty() {
    doc! {
      "config.server_id": &stack.config.server_id,
      "$or": [
        { "config.swarm_id": "" },
        { "config.swarm_id": { "$exists": false } },
      ],
    }
  } else {
    doc! { "config.swarm_id": &stack.config.swarm_id }
  };
  let others = read_hosted_stacks(filter)
    .await
    .context("Failed to read the Stacks on the same host")?;
  if project_of_another_stack(stack, &others) {
    return Err(conflict(format!(
      "Stack {} was never deployed by Komodo, and its project name '{}' is the one of another Stack deployed on the same host. Set another project name.",
      stack.name,
      stack.project_name(false),
    )));
  }
  Ok(())
}

/// Whether the project of a Stack Komodo never deployed is one it
/// deployed for one of the `others` ([ensure_own_project]).
fn project_of_another_stack(stack: &Stack, others: &[Stack]) -> bool {
  let project_name = stack.project_name(false);
  stack.info.deployed_project_name.is_none()
    && others.iter().any(|other| {
      other.id != stack.id
        && other.info.deployed_project_name.as_deref()
          == Some(project_name.as_str())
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

#[cfg(test)]
mod tests {
  use komodo_client::entities::stack::{StackConfig, StackInfo};

  use super::*;

  fn stack(
    id: &str,
    project_name: &str,
    deployed_project_name: Option<&str>,
  ) -> Stack {
    Stack {
      id: id.to_string(),
      name: id.to_string(),
      config: StackConfig {
        project_name: project_name.to_string(),
        ..Default::default()
      },
      info: StackInfo {
        deployed_project_name: deployed_project_name
          .map(str::to_string),
        ..Default::default()
      },
      ..Default::default()
    }
  }

  /// A Stack Komodo never deployed doesn't get the project it
  /// deployed for another Stack. Once deployed, its project is its
  /// own, whatever its config names since.
  #[test]
  fn never_deployed_stack_cant_have_the_project_of_another() {
    let others = [
      stack("owner", "", Some("owner")),
      stack("renamed", "", Some("old-name")),
      stack("pending", "wanted", None),
    ];
    let of_another =
      |stack: &Stack| project_of_another_stack(stack, &others);
    assert!(of_another(&stack("claimer", "owner", None)));
    // By its name alone too.
    assert!(of_another(&stack("old-name", "", None)));
    // Not a project nothing was deployed to: neither Stack has it
    // yet.
    assert!(!of_another(&stack("claimer", "wanted", None)));
    assert!(!of_another(&stack("claimer", "", None)));
    // Itself, as the Stacks on its host include it.
    assert!(!of_another(&others[2]));
    // A Stack which was deployed.
    assert!(!of_another(&stack("twin", "owner", Some("owner"))));
  }
}
