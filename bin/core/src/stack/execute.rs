use anyhow::anyhow;
use komodo_client::{
  api::execute::*,
  entities::{
    SwarmOrServer,
    permission::PermissionLevel,
    server::Server,
    stack::{Stack, StackActionState},
    update::{Log, Update},
    user::User,
  },
};
use periphery_client::api::compose::*;
use shell_escape::unix::escape;

use crate::{
  helpers::{periphery_client, update::update_update},
  monitor::refresh_server_cache,
  periphery::PeripheryClient,
  state::action_states,
};

use super::{
  ensure_own_project, services::forget_removed_services,
  setup_stack_execution,
};

pub trait ExecuteCompose {
  type Extras;

  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    extras: Self::Extras,
  ) -> anyhow::Result<Log>;

  /// Follows up on the execution, once the status of the Stack was
  /// refreshed from its Server. Returns whether it changed what the
  /// status is derived from, for it to be refreshed again.
  async fn after_refresh(
    _stack: &Stack,
    _services: &[String],
    _log: &Log,
  ) -> bool {
    false
  }
}

pub async fn execute_compose<T: ExecuteCompose>(
  stack: &str,
  services: Vec<String>,
  user: &User,
  set_in_progress: impl Fn(&mut StackActionState),
  update: Update,
  extras: T::Extras,
) -> anyhow::Result<Update> {
  let (stack, swarm_or_server) = setup_stack_execution(
    stack,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  let SwarmOrServer::Server(server) = swarm_or_server else {
    return Err(anyhow!(
      "Compose executions (Start, Stop, Restart) should not be called for Stack in Swarm Mode"
    ));
  };

  execute_compose_with_stack_and_server::<T>(
    stack,
    server,
    services,
    set_in_progress,
    update,
    extras,
  )
  .await
}

pub async fn execute_compose_with_stack_and_server<
  T: ExecuteCompose,
>(
  stack: Stack,
  server: Server,
  services: Vec<String>,
  set_in_progress: impl Fn(&mut StackActionState),
  mut update: Update,
  extras: T::Extras,
) -> anyhow::Result<Update> {
  // These reach the host by the project name of the Stack.
  ensure_own_project(&stack).await?;

  // get the action state for the stack (or insert default).
  let action_state =
    action_states().stack.get_or_insert_default(&stack.id).await;

  // Will check to ensure stack not already busy before updating, and return Err if so.
  // The returned guard will set the action state back to default when dropped.
  let action_guard = action_state.update(set_in_progress)?;

  // Send update here for UI to recheck action state
  update_update(update.clone()).await?;

  let periphery = periphery_client(&server).await?;

  if !services.is_empty() {
    update.logs.push(Log::simple(
      "Service/s",
      format!(
        "Execution requested for Stack service/s {}",
        services.join(", ")
      ),
    ))
  }

  let log = T::execute(periphery, &stack, &services, extras).await?;

  // Ensure cached stack state up to date by updating server cache
  refresh_server_cache(&server, true).await;
  if T::after_refresh(&stack, &services, &log).await {
    refresh_server_cache(&server, true).await;
  }

  update.logs.push(log);

  update.finalize();

  // Drop action guard before updating
  // clients to requery action state
  drop(action_guard);
  update_update(update.clone()).await?;

  Ok(update)
}

/// Services come straight off the request and are interpolated into
/// a compose command which periphery may run through `sh -c` (eg. when
/// a compose command wrapper is set). Escape each one and terminate the
/// flag list with `--`, so a "service" cannot inject compose flags
/// (eg. `down -v`, `--rmi all`) or shell.
fn service_args(services: &[String]) -> String {
  if services.is_empty() {
    return String::new();
  }
  let services = services
    .iter()
    .map(|service| escape(service.into()))
    .collect::<Vec<_>>()
    .join(" ");
  format!(" -- {services}")
}

impl ExecuteCompose for StartStack {
  type Extras = ();
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    _: Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!("start{service_args}"),
      })
      .await
  }
}

impl ExecuteCompose for RestartStack {
  type Extras = ();
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    _: Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!("restart{service_args}"),
      })
      .await
  }
}

impl ExecuteCompose for PauseStack {
  type Extras = ();
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    _: Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!("pause{service_args}"),
      })
      .await
  }
}

impl ExecuteCompose for UnpauseStack {
  type Extras = ();
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    _: Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!("unpause{service_args}"),
      })
      .await
  }
}

impl ExecuteCompose for StopStack {
  type Extras = Option<i32>;
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    timeout: Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    let maybe_timeout = maybe_timeout(timeout);
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!("stop{maybe_timeout}{service_args}"),
      })
      .await
  }
}

impl ExecuteCompose for DestroyStack {
  type Extras = (Option<i32>, bool);
  async fn execute(
    periphery: PeripheryClient,
    stack: &Stack,
    services: &[String],
    (timeout, remove_orphans): Self::Extras,
  ) -> anyhow::Result<Log> {
    let service_args = service_args(services);
    let maybe_timeout = maybe_timeout(timeout);
    let maybe_remove_orphans = if remove_orphans {
      " --remove-orphans"
    } else {
      ""
    };
    periphery
      .request(ComposeExecution {
        project: stack.project_name(false),
        command: format!(
          "down{maybe_timeout}{maybe_remove_orphans}{service_args}"
        ),
      })
      .await
  }

  /// Nothing is left of the services its files no longer declare
  /// which the destroy took down: the given ones, and the ones
  /// depending on them. After the whole Stack, nothing of any: the
  /// monitor then reads it from its latest files
  /// (`current_stack_services`).
  async fn after_refresh(
    stack: &Stack,
    services: &[String],
    log: &Log,
  ) -> bool {
    if !log.success {
      return false;
    }
    crate::api::write::clear_stack_alert_sent_cache(
      &stack.id, services,
    )
    .await;
    !services.is_empty() && forget_removed_services(stack).await
  }
}

fn maybe_timeout(timeout: Option<i32>) -> String {
  if let Some(timeout) = timeout {
    format!(" --timeout {timeout}")
  } else {
    String::new()
  }
}
