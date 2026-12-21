use std::collections::HashMap;

use anyhow::Context;
use database::mungos::mongodb::bson::{Document, doc};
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

pub mod discovery;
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
/// (`monitor::resources`). A deploy is refused the same way
/// ([ensure_deploy_project]).
pub async fn ensure_own_project(stack: &Stack) -> anyhow::Result<()> {
  if stack.info.deployed_project_name.is_some() {
    return Ok(());
  }
  let host_stacks = read_hosted_stacks(host_stacks_filter(stack))
    .await
    .context("Failed to read the Stacks on the same host")?;
  own_project_or_conflict(
    stack,
    &stack.project_name(false),
    &host_stacks,
  )
}

/// Refuses a run of `stack` which goes to the project its config
/// names now (a deploy, or RunStackService: `project_name(true)`),
/// when Komodo deployed another Stack on the same Server (Swarm) to
/// that project. The deploy would recreate that Stack's services with
/// this one's definitions (with `destroy_before_deploy`, take all of
/// it down first), and from then on both Stacks would act on it,
/// deleting either one taking it down. Also for a Stack Komodo
/// deployed whose project name was changed since to the one of
/// another. Deploying a Stack to the project Komodo deployed it to
/// is never refused, also where another Stack shares it.
pub async fn ensure_deploy_project(
  stack: &Stack,
) -> anyhow::Result<()> {
  let project = stack.project_name(true);
  if stack.info.deployed_project_name.as_deref()
    == Some(project.as_str())
  {
    return Ok(());
  }
  let host_stacks = read_hosted_stacks(host_stacks_filter(stack))
    .await
    .context("Failed to read the Stacks on the same host")?;
  own_project_or_conflict(stack, &project, &host_stacks)
}

/// The filter of the Stacks on the host of `stack`: the ones of its
/// Swarm, or else the ones on its Server which aren't in Swarm mode
/// (which the refresh of the Server leaves to their Swarm's, see
/// `monitor::hosted`).
pub(crate) fn host_stacks_filter(stack: &Stack) -> Document {
  if stack.config.swarm_id.is_empty() {
    doc! {
      "config.server_id": &stack.config.server_id,
      "$or": [
        { "config.swarm_id": "" },
        { "config.swarm_id": { "$exists": false } },
      ],
    }
  } else {
    doc! { "config.swarm_id": &stack.config.swarm_id }
  }
}

/// [ensure_own_project] and [ensure_deploy_project], given the
/// `project` the run of `stack` goes to and the Stacks on its host
/// ([host_stacks_filter]): `409` when the project is one Komodo
/// deployed another of them to ([project_of_another_stack]).
pub(crate) fn own_project_or_conflict(
  stack: &Stack,
  project: &str,
  host_stacks: &[Stack],
) -> anyhow::Result<()> {
  if project_of_another_stack(stack, project, host_stacks) {
    return Err(conflict(format!(
      "The project name '{project}' of Stack {} is the one of another Stack deployed on the same host. Set another project name, or delete the Stack which deployed it first.",
      stack.name,
    )));
  }
  Ok(())
}

/// Whether `project` (a compose project, or a Swarm stack), which
/// Komodo didn't deploy `stack` to, is one it deployed another of
/// `host_stacks` to: the Stacks on the Server (Swarm) of `stack`,
/// which may include it. Naming that project doesn't make the other
/// Stack's containers this one's: what reaches the host by the
/// project name refuses it ([ensure_own_project] with the project of
/// the Stack, [ensure_deploy_project] with the one a deploy goes to),
/// and the monitor takes none of them for it (`monitor::resources`).
/// The one rule for all of them, so they agree.
pub fn project_of_another_stack(
  stack: &Stack,
  project: &str,
  host_stacks: &[Stack],
) -> bool {
  stack.info.deployed_project_name.as_deref() != Some(project)
    && host_stacks.iter().any(|other| {
      other.id != stack.id
        && other.info.deployed_project_name.as_deref()
          == Some(project)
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

  fn others() -> [Stack; 3] {
    [
      stack("owner", "", Some("owner")),
      stack("renamed", "", Some("old-name")),
      stack("pending", "wanted", None),
    ]
  }

  /// A Stack Komodo never deployed doesn't get the project it
  /// deployed for another Stack. Once deployed, its project is its
  /// own, whatever its config names since.
  #[test]
  fn never_deployed_stack_cant_have_the_project_of_another() {
    let others = others();
    let of_another = |stack: &Stack| {
      project_of_another_stack(
        stack,
        &stack.project_name(false),
        &others,
      )
    };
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

  /// A deploy goes to the project the config names now: it may not
  /// go to one Komodo deployed another Stack to, also for a Stack it
  /// deployed elsewhere before. Deploying a Stack to its own deployed
  /// project again is never refused, even shared with another.
  #[test]
  fn deploy_cant_go_to_the_project_of_another() {
    let others = others();
    let deploy_goes_to_another = |stack: &Stack| {
      project_of_another_stack(
        stack,
        &stack.project_name(true),
        &others,
      )
    };
    // Never deployed.
    assert!(deploy_goes_to_another(&stack("claimer", "owner", None)));
    assert!(!deploy_goes_to_another(&stack(
      "claimer", "fresh", None
    )));
    // Deployed to its own project, its config edited since.
    assert!(deploy_goes_to_another(&stack(
      "moved",
      "owner",
      Some("moved")
    )));
    assert!(!deploy_goes_to_another(&stack(
      "moved",
      "fresh",
      Some("moved")
    )));
    // Redeployed to the project it was deployed to, shared or not.
    assert!(!deploy_goes_to_another(&stack(
      "twin",
      "owner",
      Some("owner")
    )));
    assert!(!deploy_goes_to_another(&stack(
      "same",
      "",
      Some("same")
    )));
  }
}
