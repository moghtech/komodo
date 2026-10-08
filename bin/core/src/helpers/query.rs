use std::{collections::HashMap, str::FromStr, time::Duration};

use anyhow::{Context, anyhow};
use database::mungos::{
  find::find_collect,
  mongodb::{
    bson::{Bson, Document, doc, oid::ObjectId},
    error::ErrorKind,
    options::{FindOneOptions, FindOptions},
  },
};
use komodo_client::{
  busy::Busy,
  entities::{
    Operation, ResourceTarget, ResourceTargetVariant, SwarmOrServer,
    action::{Action, ActionState},
    alerter::Alerter,
    build::Build,
    builder::Builder,
    deployment::{Deployment, DeploymentState},
    docker::container::{
      ContainerListItem, ContainerStateStatusEnum,
    },
    permission::{PermissionLevel, PermissionLevelAndSpecifics},
    procedure::{Procedure, ProcedureState},
    repo::Repo,
    server::{Server, ServerState},
    stack::{Stack, StackService, StackServiceNames, StackState},
    swarm::{Swarm, SwarmState},
    sync::ResourceSync,
    tag::Tag,
    update::Update,
    user::{User, admin_service_user},
    user_group::UserGroup,
    variable::Variable,
  },
};

use crate::{
  config::core_config,
  encryption::{self, VARIABLE_VALUE},
  helpers::{
    status::{
      NotFoundContext as _, bad_request, forbidden, unmark_not_found,
    },
    swarm::swarm_request,
  },
  permission::get_user_permission_on_resource,
  resource::{self, KomodoResource},
  stack::compose_container_match_regex,
  state::{
    action_state_cache, action_states, db_client,
    deployment_status_cache, procedure_state_cache,
    server_status_cache, stack_status_cache,
  },
};

/// The query operators a non admin's raw query (the `query` of
/// ListUpdates, ListAlerts and ListTags) may use: matching on values.
/// The others evaluate expressions (`$expr`, `$where`, `$function`,
/// ...), which MongoDB may run on documents the permission filter
/// excludes before it excludes them: one which fails to evaluate
/// aborts the query with an error carrying its contents.
const USER_QUERY_OPERATORS: &[&str] = &[
  "$and",
  "$or",
  "$nor",
  "$not",
  "$eq",
  "$ne",
  "$gt",
  "$gte",
  "$lt",
  "$lte",
  "$in",
  "$nin",
  "$exists",
  "$regex",
  "$options",
  "$elemMatch",
  "$all",
  "$size",
  "$type",
];

/// How long a list query with a non admin's raw query
/// ([check_user_query]) may run: a `$regex` can force a slow scan
/// of a large collection.
const USER_QUERY_MAX_TIME: Duration = Duration::from_secs(10);

/// The time limit of a list query which may carry the `user`'s raw
/// query: [USER_QUERY_MAX_TIME] for non admins, none for admins.
pub fn user_query_max_time(user: &User) -> Option<Duration> {
  (!user.admin).then_some(USER_QUERY_MAX_TIME)
}

/// The error of a list query given [user_query_max_time]: running
/// out of time is the query's fault (`400`), anything else is
/// `context`.
pub fn user_query_error(
  e: database::mungos::mongodb::error::Error,
  context: &'static str,
) -> anyhow::Error {
  // MaxTimeMSExpired
  if matches!(e.kind.as_ref(), ErrorKind::Command(e) if e.code == 50)
  {
    bad_request(
      "The query took too long. Narrow it down, eg. without a regex.",
    )
  } else {
    anyhow::Error::from(e).context(context)
  }
}

/// Refuses (`400`) a raw query from a non admin using an operator
/// outside [USER_QUERY_OPERATORS], or JavaScript.
pub fn check_user_query(query: &Document) -> anyhow::Result<()> {
  for (key, value) in query {
    // The driver can't send these (BSON keys end at NUL).
    if key.contains('\0') {
      return Err(bad_request("Query keys can't contain NUL"));
    }
    if key.starts_with('$')
      && !USER_QUERY_OPERATORS.contains(&key.as_str())
    {
      return Err(bad_request(format!(
        "Query operator '{key}' is not supported"
      )));
    }
    check_user_query_value(value)?;
  }
  Ok(())
}

fn check_user_query_value(value: &Bson) -> anyhow::Result<()> {
  match value {
    Bson::Document(query) => check_user_query(query),
    Bson::Array(values) => {
      values.iter().try_for_each(check_user_query_value)
    }
    Bson::JavaScriptCode(_) | Bson::JavaScriptCodeWithScope(_) => {
      Err(bad_request("JavaScript is not supported in queries"))
    }
    _ => Ok(()),
  }
}

// user: Id or username
pub async fn get_user(user: &str) -> anyhow::Result<User> {
  find_user(user).await?.with_not_found_context(|| {
    format!("No user found matching '{user}'")
  })
}

/// [get_user], `None` when there is no such user.
pub async fn find_user(user: &str) -> anyhow::Result<Option<User>> {
  if let Some(user) = admin_service_user(user) {
    return Ok(Some(user));
  }
  db_client()
    .users
    .find_one(id_or_username_filter(user))
    .await
    .context("Failed to query mongo for user")
}

pub async fn get_swarm_reachability(
  swarm: &Swarm,
) -> anyhow::Result<()> {
  swarm_request(
    &swarm.config.server_ids,
    periphery_client::api::GetVersion {},
  )
  .await
  .map(|_| ())
}

pub async fn get_server_with_state(
  server_id_or_name: &str,
) -> anyhow::Result<(Server, ServerState)> {
  let server = resource::get::<Server>(server_id_or_name).await?;
  let state = get_server_state(&server).await;
  Ok((server, state))
}

pub async fn get_server_state(server: &Server) -> ServerState {
  if !server.config.enabled {
    return ServerState::Disabled;
  }
  let Ok(periphery) = super::periphery_client(server).await else {
    return ServerState::NotOk;
  };
  match periphery
    .request(periphery_client::api::GetVersion {})
    .await
  {
    Ok(_) => ServerState::Ok,
    Err(_) => ServerState::NotOk,
  }
}

/// The Server state as computed for the server list items,
/// from the in memory status cache.
pub async fn get_cached_server_state(id: &String) -> ServerState {
  server_status_cache()
    .get(id)
    .await
    .map(|status| status.state)
    .unwrap_or_default()
}

/// The Stack state as computed for the stack list items,
/// from the in memory action states / status cache.
pub async fn get_cached_stack_state(stack: &Stack) -> StackState {
  if action_states()
    .stack
    .get(&stack.id)
    .await
    .map(|s| s.get().map(|s| s.deploying))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
  {
    return StackState::Deploying;
  }
  // Nothing updates the status cache without a target,
  // so the last known state would stick around.
  if stack.config.swarm_id.is_empty()
    && stack.config.server_id.is_empty()
  {
    return StackState::Down;
  }
  stack_status_cache()
    .get(&stack.id)
    .await
    .map(|status| status.curr.state)
    .unwrap_or_default()
}

pub async fn get_deployment_state(
  deployment: &Deployment,
) -> anyhow::Result<DeploymentState> {
  let id = &deployment.id;
  if action_states()
    .deployment
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.deploying))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
  {
    return Ok(DeploymentState::Deploying);
  }
  // Nothing updates the status cache without a target,
  // so the last known state would stick around.
  if deployment.config.swarm_id.is_empty()
    && deployment.config.server_id.is_empty()
  {
    return Ok(DeploymentState::NotDeployed);
  }
  let state = deployment_status_cache()
    .get(id)
    .await
    .unwrap_or_default()
    .curr
    .state;
  Ok(state)
}

/// The states of a Stack, derived from its containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StackStates {
  /// The state considering healthcheck results.
  /// A running container whose healthcheck reports `unhealthy`
  /// makes the stack `Unhealthy`.
  pub state: StackState,
  /// The state derived from the container lifecycle states only,
  /// ignoring healthcheck results. Used to decide whether
  /// a redeploy / update would change anything.
  pub lifecycle_state: StackState,
}

impl StackStates {
  fn both(state: StackState) -> Self {
    Self {
      state,
      lifecycle_state: state,
    }
  }
}

/// Can pass all the containers from the same server.
/// Services in `ignore_services` are excluded.
pub fn get_stack_state_from_containers(
  ignore_services: &[String],
  services: &[StackServiceNames],
  containers: &[ContainerListItem],
) -> StackStates {
  // Collect the containers matching each service. A service can have
  // multiple containers (replicas), so they can't just be counted.
  let mut matched_containers = Vec::<&ContainerListItem>::new();
  // A service with no containers isn't deployed.
  let mut any_missing = false;
  for StackServiceNames {
    service_name,
    container_name,
    ..
  } in services.iter().filter(|service| {
    !ignore_services.contains(&service.service_name)
  }) {
    let regex = match compose_container_match_regex(container_name)
      .with_context(|| format!("failed to construct container name matching regex for service {service_name}"))
    {
      Ok(regex) => regex,
      Err(e) => {
        warn!("{e:#}");
        any_missing = true;
        continue;
      }
    };
    let before = matched_containers.len();
    matched_containers.extend(
      containers
        .iter()
        .filter(|container| regex.is_match(&container.name)),
    );
    if matched_containers.len() == before {
      any_missing = true;
    }
  }
  if matched_containers.is_empty() {
    return StackStates::both(StackState::Down);
  }
  if any_missing {
    // Some, but not all, of the services are deployed.
    return StackStates::both(StackState::Unhealthy);
  }
  let lifecycle_state = stack_lifecycle_state(&matched_containers);
  let state = if lifecycle_state == StackState::Running
    && matched_containers
      .iter()
      .any(|container| container.is_unhealthy())
  {
    StackState::Unhealthy
  } else {
    lifecycle_state
  };
  StackStates {
    state,
    lifecycle_state,
  }
}

/// The stack state from the container lifecycle states only.
fn stack_lifecycle_state(
  containers: &[&ContainerListItem],
) -> StackState {
  let all = |state: ContainerStateStatusEnum| {
    containers.iter().all(|container| container.state == state)
  };
  if all(ContainerStateStatusEnum::Running) {
    StackState::Running
  } else if all(ContainerStateStatusEnum::Paused) {
    StackState::Paused
  } else if all(ContainerStateStatusEnum::Exited) {
    StackState::Stopped
  } else if all(ContainerStateStatusEnum::Restarting) {
    StackState::Restarting
  } else if all(ContainerStateStatusEnum::Dead) {
    StackState::Dead
  } else if all(ContainerStateStatusEnum::Removing) {
    StackState::Removing
  } else {
    // Mix of states
    StackState::Unhealthy
  }
}

/// Pass the Stack services with their matched Swarm services attached.
/// Services in `ignore_services` are excluded.
///
/// Mirrors Periphery's `state_from_services`, which computes the state of every
/// service in the Stack's Swarm namespace, and so can't account for
/// `ignore_services` (Core side config).
pub fn get_stack_state_from_swarm_services(
  ignore_services: &[String],
  services: &[StackService],
) -> StackStates {
  let mut state = None::<SwarmState>;
  // A declared service with no Swarm service isn't deployed.
  let mut any_missing = false;
  let mut unhealthy = false;
  for service in services
    .iter()
    .filter(|service| !ignore_services.contains(&service.service))
  {
    let Some(swarm_service) = &service.swarm_service else {
      any_missing = true;
      continue;
    };
    if matches!(swarm_service.state, SwarmState::Unhealthy) {
      unhealthy = true;
    }
    match state {
      None => state = Some(swarm_service.state),
      // Mix of states
      Some(state) if state != swarm_service.state => unhealthy = true,
      _ => {}
    }
  }
  // None of the services are deployed, ie down.
  let Some(swarm_state) = state else {
    return StackStates::both(StackState::Down);
  };
  if any_missing {
    // Some, but not all, of the services are deployed.
    // A redeploy would fix it, so the lifecycle state is Unhealthy too.
    return StackStates::both(StackState::Unhealthy);
  }
  let state = if unhealthy {
    StackState::Unhealthy
  } else {
    match swarm_state {
      SwarmState::Healthy => StackState::Running,
      SwarmState::Unhealthy => StackState::Unhealthy,
      // The services exist, but want no tasks (eg. scaled to 0, or jobs
      // which completed). Still deployed, so not Down.
      SwarmState::Down => StackState::Stopped,
      SwarmState::Unknown => StackState::Unknown,
    }
  };
  StackStates {
    state,
    // Unhealthy (tasks not matching desired state) is the Swarm
    // equivalent of a failing healthcheck, so the lifecycle state is Running.
    lifecycle_state: match state {
      StackState::Unhealthy => StackState::Running,
      state => state,
    },
  }
}

pub async fn get_stack_state(
  stack: &Stack,
) -> anyhow::Result<StackState> {
  if stack.config.swarm_id.is_empty()
    && stack.config.server_id.is_empty()
  {
    return Ok(StackState::Down);
  }
  let state = stack_status_cache()
    .get(&stack.id)
    .await
    .unwrap_or_default()
    .curr
    .state;
  Ok(state)
}

pub async fn get_tag(id_or_name: &str) -> anyhow::Result<Tag> {
  let query = match ObjectId::from_str(id_or_name) {
    Ok(id) => doc! { "_id": id },
    Err(_) => doc! { "name": id_or_name },
  };
  db_client()
    .tags
    .find_one(query)
    .await
    .context("failed to query mongo for tag")?
    .with_not_found_context(|| {
      format!("no tag found matching {id_or_name}")
    })
}

pub async fn get_tag_check_owner(
  id_or_name: &str,
  user: &User,
) -> anyhow::Result<Tag> {
  let tag = get_tag(id_or_name).await?;
  if user.admin || tag.owner == user.id {
    return Ok(tag);
  }
  Err(forbidden("User must be tag owner or admin"))
}

pub async fn get_all_tags(
  filter: impl Into<Option<Document>>,
) -> anyhow::Result<Vec<Tag>> {
  find_collect(&db_client().tags, filter, None)
    .await
    .context("failed to query db for tags")
}

pub async fn get_id_to_tags(
  filter: impl Into<Option<Document>>,
) -> anyhow::Result<HashMap<String, Tag>> {
  let res = find_collect(&db_client().tags, filter, None)
    .await
    .context("failed to query db for tags")?
    .into_iter()
    .map(|tag| (tag.id.clone(), tag))
    .collect();
  Ok(res)
}

pub async fn get_user_user_groups(
  user_id: &str,
) -> anyhow::Result<Vec<UserGroup>> {
  find_collect(
    &db_client().user_groups,
    doc! {
      "$or": [
        { "everyone": true },
        { "users": user_id },
      ]
    },
    None,
  )
  .await
  .context("failed to query db for user groups")
}

pub async fn get_user_user_group_ids(
  user_id: &str,
) -> anyhow::Result<Vec<String>> {
  let res = get_user_user_groups(user_id)
    .await?
    .into_iter()
    .map(|ug| ug.id)
    .collect();
  Ok(res)
}

pub fn user_target_query(
  user_id: &str,
  user_groups: &[UserGroup],
) -> anyhow::Result<Vec<Document>> {
  let mut user_target_query = vec![
    doc! { "user_target.type": "User", "user_target.id": user_id },
  ];
  let user_groups = user_groups.iter().map(|ug| {
    doc! {
      "user_target.type": "UserGroup", "user_target.id": &ug.id,
    }
  });
  user_target_query.extend(user_groups);
  Ok(user_target_query)
}

pub async fn get_user_permission_on_target(
  user: &User,
  target: &ResourceTarget,
) -> anyhow::Result<PermissionLevelAndSpecifics> {
  match target {
    ResourceTarget::System(_) => Ok(PermissionLevel::None.into()),
    ResourceTarget::Swarm(id) => {
      get_user_permission_on_resource::<Swarm>(user, id).await
    }
    ResourceTarget::Server(id) => {
      get_user_permission_on_resource::<Server>(user, id).await
    }
    ResourceTarget::Stack(id) => {
      get_user_permission_on_resource::<Stack>(user, id).await
    }
    ResourceTarget::Deployment(id) => {
      get_user_permission_on_resource::<Deployment>(user, id).await
    }
    ResourceTarget::Build(id) => {
      get_user_permission_on_resource::<Build>(user, id).await
    }
    ResourceTarget::Repo(id) => {
      get_user_permission_on_resource::<Repo>(user, id).await
    }
    ResourceTarget::Procedure(id) => {
      get_user_permission_on_resource::<Procedure>(user, id).await
    }
    ResourceTarget::Action(id) => {
      get_user_permission_on_resource::<Action>(user, id).await
    }
    ResourceTarget::ResourceSync(id) => {
      get_user_permission_on_resource::<ResourceSync>(user, id).await
    }
    ResourceTarget::Builder(id) => {
      get_user_permission_on_resource::<Builder>(user, id).await
    }
    ResourceTarget::Alerter(id) => {
      get_user_permission_on_resource::<Alerter>(user, id).await
    }
  }
}

pub fn id_or_name_filter(id_or_name: &str) -> Document {
  match ObjectId::from_str(id_or_name) {
    Ok(id) => doc! { "_id": id },
    Err(_) => doc! { "name": id_or_name },
  }
}

pub fn id_or_username_filter(id_or_username: &str) -> Document {
  match ObjectId::from_str(id_or_username) {
    Ok(id) => doc! { "_id": id },
    Err(_) => doc! { "username": id_or_username },
  }
}

/// The variable as stored, with a secret value encrypted.
pub async fn get_stored_variable(
  name: &str,
) -> anyhow::Result<Variable> {
  db_client()
    .variables
    .find_one(doc! { "name": &name })
    .await
    .context("failed at call to db")?
    .with_not_found_context(|| {
      format!("no variable found with given name: {name}")
    })
}

/// The variable with its value decrypted. A secret value which
/// can't be decrypted is shown as the redacted placeholder
/// (see [open_variable_or_redact]).
pub async fn get_variable(name: &str) -> anyhow::Result<Variable> {
  let mut variable = get_stored_variable(name).await?;
  open_variable_or_redact(&mut variable);
  Ok(variable)
}

/// All variables with their values decrypted. Secret values which
/// can't be decrypted are shown as the redacted placeholder
/// (see [open_variable_or_redact]).
pub async fn list_variables(
  options: impl Into<Option<FindOptions>>,
) -> anyhow::Result<Vec<Variable>> {
  let mut variables =
    find_collect(&db_client().variables, None, options)
      .await
      .context("Failed to query database for variables")?;
  for variable in &mut variables {
    open_variable_or_redact(variable);
  }
  Ok(variables)
}

/// Decrypts the value of a variable read from the database.
/// A secret value which can't be decrypted (corrupt, or edited
/// directly on the database) is logged and replaced by the
/// redacted placeholder, rather than failing every read of the
/// variables with it. It can then be fixed by setting a new value.
/// Returns whether the value was decrypted.
pub fn open_variable_or_redact(variable: &mut Variable) -> bool {
  match open_variable(variable) {
    Ok(()) => true,
    Err(e) => {
      error!(
        "Secret Variable '{}' can't be decrypted, set a new value for it | {e:#}",
        variable.name
      );
      variable.value = database::encryption::REDACTED.to_string();
      false
    }
  }
}

/// Decrypts the value of a variable read from the database.
pub fn open_variable(variable: &mut Variable) -> anyhow::Result<()> {
  match encryption::open(
    &variable.value,
    VARIABLE_VALUE,
    &variable.name,
  ) {
    Ok(value) => variable.value = value.to_string(),
    Err(e) if variable.is_secret => return Err(e),
    // A non secret value which only looks encrypted.
    Err(_) => {}
  }
  Ok(())
}

/// The value of the variable as stored:
/// encrypted if the variable is secret.
pub fn stored_variable_value(
  name: &str,
  value: &str,
  is_secret: bool,
) -> anyhow::Result<String> {
  if is_secret {
    encryption::seal(value, VARIABLE_VALUE, name)
  } else {
    Ok(value.to_string())
  }
}

pub async fn get_latest_update(
  resource_type: ResourceTargetVariant,
  id: &str,
  operation: Operation,
) -> anyhow::Result<Option<Update>> {
  db_client()
    .updates
    .find_one(doc! {
      "target.type": resource_type.as_ref(),
      "target.id": id,
      "operation": operation.as_ref()
    })
    .with_options(
      FindOneOptions::builder()
        .sort(doc! { "start_ts": -1 })
        .build(),
    )
    .await
    .context("failed to query db for latest update")
}

pub struct VariablesAndSecrets {
  pub variables: HashMap<String, String>,
  pub secrets: HashMap<String, String>,
}

pub async fn get_variables_and_secrets()
-> anyhow::Result<VariablesAndSecrets> {
  // A secret which can't be decrypted is left out, so it is never
  // interpolated as the placeholder. Its '[[NAME]]' stays unresolved.
  let variables = find_collect(&db_client().variables, None, None)
    .await
    .context("Failed to query database for variables")?
    .into_iter()
    .filter_map(|mut variable| {
      open_variable_or_redact(&mut variable).then_some(variable)
    })
    .collect::<Vec<_>>();
  let mut secrets = core_config().secrets.clone();

  // extend secrets with secret variables
  secrets.extend(
    variables.iter().filter(|variable| variable.is_secret).map(
      |variable| (variable.name.clone(), variable.value.clone()),
    ),
  );

  // collect non secret variables
  let variables = variables
    .into_iter()
    .filter(|variable| !variable.is_secret)
    .map(|variable| (variable.name, variable.value))
    .collect();

  Ok(VariablesAndSecrets { variables, secrets })
}

/// Get last time procedure / action was run using Update query.
/// Ignored whether run was successful.
pub async fn get_last_run_at<R: KomodoResource>(
  id: &String,
) -> anyhow::Result<Option<i64>> {
  let resource_type = R::resource_type();
  let res = db_client()
    .updates
    .find_one(doc! {
      "target.type": resource_type.as_ref(),
      "target.id": id,
      "operation": format!("Run{resource_type}"),
      "status": "Complete"
    })
    .sort(doc! { "start_ts": -1 })
    .await
    .context("Failed to query updates collection for last run time")?
    .map(|u| u.start_ts);
  Ok(res)
}

pub async fn get_action_state(id: &String) -> ActionState {
  if action_states()
    .action
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.busy()))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
  {
    return ActionState::Running;
  }
  action_state_cache().get(id).await.unwrap_or_default()
}

pub async fn get_procedure_state(id: &String) -> ProcedureState {
  if action_states()
    .procedure
    .get(id)
    .await
    .map(|s| s.get().map(|s| s.busy()))
    .transpose()
    .ok()
    .flatten()
    .unwrap_or_default()
  {
    return ProcedureState::Running;
  }
  procedure_state_cache().get(id).await.unwrap_or_default()
}

/// Get's a resource's assigned swarm or server, with swarm taking precedence.
/// Makes sure the target is reachable before passing along for commands.
/// The ids are stored on the resource, so a missing one is no `404`.
pub async fn get_swarm_or_server(
  swarm_id: &str,
  server_id: &str,
) -> anyhow::Result<SwarmOrServer> {
  if !swarm_id.is_empty() {
    let swarm = resource::get_stored::<Swarm>(swarm_id).await?;

    // Errors if not reachable, and returns the error
    get_swarm_reachability(&swarm).await?;

    return Ok(SwarmOrServer::Swarm(swarm));
  }

  if server_id.is_empty() {
    return Ok(SwarmOrServer::None);
  }

  let (server, state) = get_server_with_state(server_id)
    .await
    .map_err(unmark_not_found)?;

  if state != ServerState::Ok {
    return Err(anyhow!(
      "Cannot send command when Server is unreachable or disabled"
    ));
  }

  Ok(SwarmOrServer::Server(server))
}

pub fn find_swarm_or_server(
  swarm_id: &str,
  swarms: &[Swarm],
  server_id: &str,
  servers: &[Server],
) -> anyhow::Result<SwarmOrServer> {
  if !swarm_id.is_empty() {
    let swarm = swarms
      .iter()
      .find(|swarm| swarm.id == swarm_id)
      .cloned()
      .with_context(|| {
        format!("Could not find swarm matching id {swarm_id}")
      })?;
    return Ok(SwarmOrServer::Swarm(swarm));
  }

  if server_id.is_empty() {
    return Ok(SwarmOrServer::None);
  }

  let server = servers
    .iter()
    .find(|server| server.id == server_id)
    .cloned()
    .with_context(|| {
      format!("Could not find server matching id {server_id}")
    })?;
  Ok(SwarmOrServer::Server(server))
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::docker::{
    container::HealthStatusEnum, service::SwarmServiceListItem,
  };

  use super::*;

  #[test]
  fn user_queries_only_match_values() {
    // What the UI sends.
    check_user_query(&doc! {
      "$or": [
        { "target.type": "Stack", "target.id": "a" },
        {
          "target.type": "Build",
          "operation": { "$in": ["RunBuild", "CancelBuild"] },
        },
      ]
    })
    .unwrap();
    check_user_query(&doc! {
      "logs": { "$elemMatch": { "stage": { "$regex": "^dep", "$options": "i" } } },
      "end_ts": { "$exists": true, "$gte": 1 },
    })
    .unwrap();
    for query in [
      doc! { "$expr": { "$eq": ["$target.type", "System"] } },
      doc! { "$or": [{ "_id": null }, { "$where": "sleep(1)" }] },
      doc! { "target": { "$not": { "$expr": true } } },
      doc! { "$and": [{ "logs": [{ "$function": {} }] }] },
      doc! { "$jsonSchema": {} },
      doc! { "$comment": "x" },
    ] {
      let e = check_user_query(&query).unwrap_err();
      assert!(
        e.downcast_ref::<crate::helpers::status::BadRequest>()
          .is_some(),
        "{query}"
      );
    }
    let e = check_user_query(&doc! {
      "operator": Bson::JavaScriptCode(String::from("1")),
    })
    .unwrap_err();
    assert_eq!(
      e.to_string(),
      "JavaScript is not supported in queries"
    );
    let e = check_user_query(&doc! { "a\0b": 1 }).unwrap_err();
    assert_eq!(e.to_string(), "Query keys can't contain NUL");
  }

  #[test]
  fn user_queries_out_of_time_are_bad_requests() {
    use database::mungos::mongodb::{bson, error::CommandError};
    let command_error = |code: i32| {
      let e: CommandError = bson::from_document(doc! {
        "code": code,
        "codeName": "x",
        "errmsg": "x",
      })
      .unwrap();
      database::mungos::mongodb::error::Error::from(
        ErrorKind::Command(e),
      )
    };
    let e = user_query_error(command_error(50), "listing");
    assert!(
      e.downcast_ref::<crate::helpers::status::BadRequest>()
        .is_some()
    );
    let e = user_query_error(command_error(2), "listing");
    assert!(
      e.downcast_ref::<crate::helpers::status::BadRequest>()
        .is_none()
    );
    assert_eq!(e.to_string(), "listing");
    let admin = User {
      admin: true,
      ..Default::default()
    };
    assert_eq!(user_query_max_time(&admin), None);
    assert_eq!(
      user_query_max_time(&User::default()),
      Some(USER_QUERY_MAX_TIME)
    );
  }

  fn service(name: &str) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("stack-{name}"),
      ..Default::default()
    }
  }

  fn container(
    name: &str,
    state: ContainerStateStatusEnum,
    health: HealthStatusEnum,
  ) -> ContainerListItem {
    ContainerListItem {
      name: name.to_string(),
      state,
      health,
      ..Default::default()
    }
  }

  fn states(
    ignore_services: &[String],
    services: &[StackServiceNames],
    containers: &[ContainerListItem],
  ) -> (StackState, StackState) {
    let StackStates {
      state,
      lifecycle_state,
    } = get_stack_state_from_containers(
      ignore_services,
      services,
      containers,
    );
    (state, lifecycle_state)
  }

  #[test]
  fn all_running_healthy_is_running() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      // No healthcheck configured
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn running_unhealthy_container_is_unhealthy_but_lifecycle_running()
  {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Unhealthy,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_ignored_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [service("web"), service("init")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-init-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Unhealthy,
      ),
    ];
    assert_eq!(
      states(&ignore_services, &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  /// Existing behavior: ignored services' container state is also excluded.
  #[test]
  fn exited_ignored_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [service("web"), service("init")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-init-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&ignore_services, &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn starting_health_is_running() {
    let services = [service("web")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Starting,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn empty_health_from_older_periphery_is_running() {
    let services = [service("web")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Empty,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn missing_service_container_is_unhealthy() {
    let services = [service("web"), service("db")];
    let containers = [container(
      "stack-web-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Healthy,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn mixed_states_is_unhealthy_in_both() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn all_exited_is_stopped() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
      container(
        "stack-db-1",
        ContainerStateStatusEnum::Exited,
        HealthStatusEnum::None,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Stopped, StackState::Stopped)
    );
  }

  /// The service container counts can't just be compared,
  /// a scaled service has multiple containers.
  #[test]
  fn scaled_service_doesnt_mask_a_missing_service() {
    let services = [service("web"), service("db")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-web-2",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn all_scaled_service_containers_running_is_running() {
    let services = [service("web")];
    let containers = [
      container(
        "stack-web-1",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
      container(
        "stack-web-2",
        ContainerStateStatusEnum::Running,
        HealthStatusEnum::Healthy,
      ),
    ];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Running, StackState::Running)
    );
  }

  /// Container names can contain regex special characters.
  #[test]
  fn container_name_special_characters_dont_match_other_containers() {
    let services = [StackServiceNames {
      service_name: String::from("web"),
      container_name: String::from("my.app"),
      ..Default::default()
    }];
    let containers = [container(
      "myXapp-1",
      ContainerStateStatusEnum::Running,
      HealthStatusEnum::Healthy,
    )];
    assert_eq!(
      states(&[], &services, &containers),
      (StackState::Down, StackState::Down)
    );
  }

  #[test]
  fn no_containers_is_down() {
    let services = [service("web")];
    assert_eq!(
      states(&[], &services, &[]),
      (StackState::Down, StackState::Down)
    );
  }

  fn swarm_service(name: &str, state: SwarmState) -> StackService {
    StackService {
      service: name.to_string(),
      swarm_service: Some(SwarmServiceListItem {
        name: Some(format!("stack_{name}")),
        state,
        ..Default::default()
      }),
      ..Default::default()
    }
  }

  /// A declared service which isn't deployed to the Swarm.
  fn missing_swarm_service(name: &str) -> StackService {
    StackService {
      service: name.to_string(),
      swarm_service: None,
      ..Default::default()
    }
  }

  fn swarm_states(
    ignore_services: &[String],
    services: &[StackService],
  ) -> (StackState, StackState) {
    let StackStates {
      state,
      lifecycle_state,
    } =
      get_stack_state_from_swarm_services(ignore_services, services);
    (state, lifecycle_state)
  }

  #[test]
  fn all_swarm_services_healthy_is_running() {
    let services = [
      swarm_service("web", SwarmState::Healthy),
      swarm_service("db", SwarmState::Healthy),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Running, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_swarm_service_is_unhealthy_but_lifecycle_running() {
    let services = [
      swarm_service("web", SwarmState::Unhealthy),
      swarm_service("db", SwarmState::Healthy),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Unhealthy, StackState::Running)
    );
  }

  #[test]
  fn unhealthy_ignored_swarm_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Healthy),
      swarm_service("init", SwarmState::Unhealthy),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Running, StackState::Running)
    );
  }

  /// An init service which ran to completion is removed from the Swarm.
  #[test]
  fn missing_ignored_swarm_service_is_running() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Healthy),
      missing_swarm_service("init"),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Running, StackState::Running)
    );
  }

  /// A redeploy would fix it, so the lifecycle state is Unhealthy too.
  #[test]
  fn missing_swarm_service_is_unhealthy() {
    let services = [
      swarm_service("web", SwarmState::Healthy),
      missing_swarm_service("db"),
    ];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Unhealthy, StackState::Unhealthy)
    );
  }

  #[test]
  fn no_swarm_services_is_down() {
    let services = [missing_swarm_service("web")];
    assert_eq!(
      swarm_states(&[], &services),
      (StackState::Down, StackState::Down)
    );
    assert_eq!(
      swarm_states(&[], &[]),
      (StackState::Down, StackState::Down)
    );
  }

  /// All the non-ignored services exist, but want no tasks (eg. scaled
  /// to 0). The Stack is still deployed, so it's Stopped, not Down.
  #[test]
  fn down_swarm_services_with_ignored_service_is_stopped() {
    let ignore_services = [String::from("init")];
    let services = [
      swarm_service("web", SwarmState::Down),
      swarm_service("init", SwarmState::Unhealthy),
    ];
    assert_eq!(
      swarm_states(&ignore_services, &services),
      (StackState::Stopped, StackState::Stopped)
    );
  }
}
