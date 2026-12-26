//! The Server executions. Each is one Periphery request against
//! the Server, run by [server_op].

use std::fmt::Debug;

use formatting::format_serror;
use komodo_client::{
  api::execute::*,
  entities::{
    all_logs_success,
    permission::PermissionLevel,
    server::{Server, ServerActionState},
    update::Update,
    user::User,
  },
};
use mogh_resolver::{HasResponse, Resolve};
use periphery_client::api;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
  helpers::{
    action_state::{ActionState, UpdateGuard},
    periphery_client,
    update::update_update,
  },
  monitor::refresh_server_cache,
  permission::get_check_permissions,
  state::action_states,
};

use super::{ExecuteArgs, IntoLogs};

/// How an operation marks its Server busy while it runs.
enum ServerFlag {
  /// Refused while the Server is busy with anything else, eg. a
  /// prune (or a delete of the same kind of object).
  Exclusive(fn(&mut ServerActionState) -> &mut bool),
  /// Runs alongside the others of its kind, eg. the container
  /// operations, which are counted.
  Counted(fn(&mut ServerActionState) -> &mut u32),
}

impl ServerFlag {
  fn mark(
    self,
    action_state: &ActionState<ServerActionState>,
  ) -> anyhow::Result<UpdateGuard<'_, ServerActionState>> {
    match self {
      ServerFlag::Exclusive(flag) => action_state.update_custom(
        move |state| *flag(state) = true,
        move |state| *flag(state) = false,
        true,
      ),
      ServerFlag::Counted(count) => action_state.update_custom(
        move |state| *count(state) += 1,
        move |state| {
          let count = count(state);
          *count = count.saturating_sub(1)
        },
        false,
      ),
    }
  }
}

/// One Server execution: checks Execute on the Server, marks it busy
/// ([ServerFlag]), stores the Update, sends `request` to its
/// Periphery and records the outcome: the logs Periphery returns, or
/// the error (`failure` as its context) as a `stage` log. Then
/// refreshes the Server's cache and finalizes the Update. With
/// `done`, a `stage` log with it notes that every log succeeded.
#[allow(clippy::too_many_arguments)]
async fn server_op<R>(
  server: &str,
  user: &User,
  update: &Update,
  flag: ServerFlag,
  stage: &str,
  failure: String,
  request: R,
  done: Option<&str>,
) -> mogh_error::Result<Update>
where
  R: Debug + Serialize + HasResponse,
  R::Response: IntoLogs + DeserializeOwned,
{
  let server = get_check_permissions::<Server>(
    server,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  // get the action state for the server (or insert default).
  let action_state = action_states()
    .server
    .get_or_insert_default(&server.id)
    .await;

  // The returned guard sets the action state back when dropped.
  let action_guard = flag.mark(&action_state)?;

  let mut update = update.clone();

  // Send update after setting action state, this way UI gets correct state.
  update_update(update.clone()).await?;

  let res =
    async { periphery_client(&server).await?.request(request).await }
      .await;

  match res {
    Ok(res) => update.logs.extend(res.into_logs()),
    Err(e) => update.push_error_log(
      stage,
      format_serror(&e.context(failure).into()),
    ),
  }

  if let Some(done) = done
    && all_logs_success(&update.logs)
  {
    update.push_simple_log(stage, done);
  }

  refresh_server_cache(&server, true).await;
  update.finalize();

  // Drop action guard before updating
  // clients to requery action state
  drop(action_guard);
  update_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<ExecuteArgs> for StartContainer {
  #[instrument(
    "StartContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.starting_containers),
      "Start Container",
      String::from("Failed to start container"),
      api::container::StartContainer {
        name: self.container,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RestartContainer {
  #[instrument(
    "RestartContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.restarting_containers),
      "Restart Container",
      String::from("Failed to restart container"),
      api::container::RestartContainer {
        name: self.container,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PauseContainer {
  #[instrument(
    "PauseContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.pausing_containers),
      "Pause Container",
      String::from("Failed to pause container"),
      api::container::PauseContainer {
        name: self.container,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for UnpauseContainer {
  #[instrument(
    "UnpauseContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.unpausing_containers),
      "Unpause Container",
      String::from("Failed to unpause container"),
      api::container::UnpauseContainer {
        name: self.container,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for StopContainer {
  #[instrument(
    "StopContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.stopping_containers),
      "Stop Container",
      String::from("Failed to stop container"),
      api::container::StopContainer {
        name: self.container,
        signal: self.signal,
        time: self.time,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for DestroyContainer {
  #[instrument(
    "DestroyContainer",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      container = self.container,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.destroying_containers),
      "Remove Container",
      String::from("Failed to remove container"),
      api::container::RemoveContainer {
        name: self.container,
        signal: self.signal,
        time: self.time,
      },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for StartAllContainers {
  #[instrument(
    "StartAllContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.starting_containers),
      "Start All Containers",
      String::from("Failed to start all containers on host"),
      api::container::StartAllContainers {},
      Some("All containers have been started on the host."),
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RestartAllContainers {
  #[instrument(
    "RestartAllContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.restarting_containers),
      "Restart All Containers",
      String::from("Failed to restart all containers on host"),
      api::container::RestartAllContainers {},
      Some("All containers have been restarted on the host."),
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PauseAllContainers {
  #[instrument(
    "PauseAllContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.pausing_containers),
      "Pause All Containers",
      String::from("Failed to pause all containers on host"),
      api::container::PauseAllContainers {},
      Some("All containers have been paused on the host."),
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for UnpauseAllContainers {
  #[instrument(
    "UnpauseAllContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.unpausing_containers),
      "Unpause All Containers",
      String::from("Failed to unpause all containers on host"),
      api::container::UnpauseAllContainers {},
      Some("All containers have been unpaused on the host."),
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for StopAllContainers {
  #[instrument(
    "StopAllContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Counted(|state| &mut state.stopping_containers),
      "Stop All Containers",
      String::from("Failed to stop all containers on host"),
      api::container::StopAllContainers {},
      Some("All containers have been stopped on the host."),
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneContainers {
  #[instrument(
    "PruneContainers",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_containers),
      "Prune Containers",
      String::from("Failed to prune containers"),
      api::container::PruneContainers {},
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for DeleteNetwork {
  #[instrument(
    "DeleteNetwork",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      network = self.name,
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
    let failure = format!("Failed to delete network {}", self.name);
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_networks),
      "Delete Network",
      failure,
      api::docker::DeleteNetwork { name: self.name },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneNetworks {
  #[instrument(
    "PruneNetworks",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_networks),
      "Prune Networks",
      String::from("Failed to prune networks"),
      api::docker::PruneNetworks {},
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for DeleteImage {
  #[instrument(
    "DeleteImage",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      image = self.name,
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
    let failure = format!("Failed to delete image {}", self.name);
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_images),
      "Delete Image",
      failure,
      api::docker::DeleteImage { name: self.name },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneImages {
  #[instrument(
    "PruneImages",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_images),
      "Prune Images",
      String::from("Failed to prune images"),
      api::docker::PruneImages {},
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for DeleteVolume {
  #[instrument(
    "DeleteVolume",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
      volume = self.name,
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
    let failure = format!("Failed to delete volume {}", self.name);
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_volumes),
      "Delete Volume",
      failure,
      api::docker::DeleteVolume { name: self.name },
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneVolumes {
  #[instrument(
    "PruneVolumes",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_volumes),
      "Prune Volumes",
      String::from("Failed to prune volumes"),
      api::docker::PruneVolumes {},
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneDockerBuilders {
  #[instrument(
    "PruneDockerBuilders",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_builders),
      "Prune Builders",
      String::from("Failed to prune docker builders"),
      api::build::PruneBuilders {},
      None,
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for PruneBuildx {
  #[instrument(
    "PruneBuildx",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    let flag =
      ServerFlag::Exclusive(|state| &mut state.pruning_buildx);
    let failure = String::from("Failed to prune buildx cache");
    if let Some(max_used_space) = self.max_used_space {
      server_op(
        &self.server,
        user,
        update,
        flag,
        "Prune Buildx",
        failure,
        api::build::PruneBuildxWithLimit { max_used_space },
        None,
      )
      .await
    } else {
      server_op(
        &self.server,
        user,
        update,
        flag,
        "Prune Buildx",
        failure,
        api::build::PruneBuildx {},
        None,
      )
      .await
    }
  }
}

impl Resolve<ExecuteArgs> for PruneSystem {
  #[instrument(
    "PruneSystem",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      server = self.server,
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
    server_op(
      &self.server,
      user,
      update,
      ServerFlag::Exclusive(|state| &mut state.pruning_system),
      "Prune System",
      String::from("Failed to prune docker system"),
      api::PruneSystem {},
      None,
    )
    .await
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::busy::Busy as _;

  use super::*;

  #[test]
  fn deletes_and_prunes_are_exclusive_container_ops_counted() {
    let state = ActionState::<ServerActionState>::default();
    let start =
      || ServerFlag::Counted(|state| &mut state.starting_containers);
    let images =
      || ServerFlag::Exclusive(|state| &mut state.pruning_images);

    // Container operations run alongside each other.
    let first = start().mark(&state).unwrap();
    let second = start().mark(&state).unwrap();
    assert_eq!(state.get().unwrap().starting_containers, 2);
    // A prune / delete waits for the Server to be idle.
    assert!(images().mark(&state).is_err());
    drop(first);
    drop(second);
    assert!(!state.get().unwrap().busy());

    // A DeleteImage holds the flag a PruneImages takes.
    let delete = images().mark(&state).unwrap();
    assert!(state.get().unwrap().pruning_images);
    assert!(images().mark(&state).is_err());
    drop(delete);
    assert!(!state.get().unwrap().busy());
  }
}
