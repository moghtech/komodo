use std::{collections::HashMap, str::FromStr, time::Duration};

use anyhow::Context;
use database::mungos::{
  find::find_collect,
  mongodb::{
    bson::{Bson, Document, doc, oid::ObjectId},
    error::ErrorKind,
    options::FindOptions,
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
    permission::{PermissionLevel, PermissionLevelAndSpecifics},
    procedure::{Procedure, ProcedureState},
    repo::Repo,
    server::{Server, ServerState},
    stack::{Stack, StackState},
    swarm::Swarm,
    sync::ResourceSync,
    tag::{Tag, TagColor},
    update::UpdateStatus,
    user::{User, admin_service_user},
    user_group::UserGroup,
  },
};

use crate::{
  config::core_config,
  helpers::{
    status::{
      NotFoundContext as _, bad_request, conflict,
      conflict_on_duplicate, forbidden, unmark_not_found,
    },
    swarm::swarm_request,
    update::UpdateRun,
  },
  permission::get_user_permission_on_resource,
  resource,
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

/// The texts of an Update besides its logs', which a non admin's
/// ListUpdates query may not name ([check_update_query]): the tomls
/// in their own places, and the texts sealed together (`sealed`:
/// ciphertext, but a comparison tells its length, and with it how
/// well the texts compress).
const UPDATE_TEXT_FIELDS: &[&str] =
  &["prev_toml", "current_toml", "sealed"];

/// The fields of a log a non admin's ListUpdates query may name: all
/// but its texts (`command`, `stdout`, `stderr`).
const LOG_QUERY_FIELDS: &[&str] =
  &["stage", "success", "start_ts", "end_ts"];

/// Refuses (`400`) a non admin's ListUpdates query which names a text
/// of the Updates: `prev_toml`, `current_toml`, `sealed` (where they
/// are stored encrypted, or anything below it), the `logs` as a whole,
/// or a log's `command`, `stdout` or `stderr`, at any depth of `$and`
/// / `$or` / `$nor`, under `$not`, and inside an `$elemMatch` (or an
/// `$all` of them) on the logs. GetUpdate masks those texts for users
/// without Write (and hides the ones quoting files without Inspect),
/// while a query matching on them (eg. a `$regex` on `logs.stdout`)
/// tells, by which Updates it lists, what they hold character by
/// character: of the texts stored in plaintext (Updates from before
/// v2.4 until the pass of a start encrypts them). A query may still
/// match the logs on their [LOG_QUERY_FIELDS].
///
/// Run besides [check_user_query], which already refuses the
/// operators evaluating expressions (`$expr`, `$where`, `$function`,
/// ...): of the operators left, only the logical ones, `$not`,
/// `$elemMatch` and `$all` can name a field below a key, and they are
/// followed here.
pub fn check_update_query(query: &Document) -> anyhow::Result<()> {
  check_update_query_in(query, false)
}

/// [check_update_query] on `query`, which matches a log of an Update
/// when `in_log` (the inside of an `$elemMatch` on the logs), else the
/// Update.
fn check_update_query_in(
  query: &Document,
  in_log: bool,
) -> anyhow::Result<()> {
  for (key, value) in query {
    match key.as_str() {
      "$and" | "$or" | "$nor" => {
        let Bson::Array(queries) = value else {
          continue;
        };
        for query in queries {
          if let Bson::Document(query) = query {
            check_update_query_in(query, in_log)?;
          }
        }
      }
      // An operator inside `$elemMatch` applies to the log as a whole
      // (eg. `$eq` with a log's every field).
      operator if in_log && operator.starts_with('$') => {
        return Err(update_text_refused(&format!(
          "logs ({operator})"
        )));
      }
      // No other operator names a field at the top of a query (MongoDB
      // refuses them there, and check_user_query the expressions).
      operator if operator.starts_with('$') => {}
      field if in_log => {
        if !LOG_QUERY_FIELDS.contains(&field) {
          return Err(update_text_refused(&format!("logs.{field}")));
        }
      }
      "logs" => check_logs_condition(value)?,
      field => check_update_field(field)?,
    }
  }
  Ok(())
}

/// A dotted path of an Update in a query: none of its texts. A path
/// into the logs (`logs.<field>`, also through an index, eg.
/// `logs.0.stage`) must end on one of the [LOG_QUERY_FIELDS].
fn check_update_field(field: &str) -> anyhow::Result<()> {
  let root = field.split('.').next().unwrap_or(field);
  if UPDATE_TEXT_FIELDS.contains(&root) {
    return Err(update_text_refused(field));
  }
  let Some(path) = field.strip_prefix("logs.") else {
    return Ok(());
  };
  let path = path
    .split('.')
    .skip_while(|part| {
      !part.is_empty()
        && part.bytes().all(|byte| byte.is_ascii_digit())
    })
    .collect::<Vec<_>>();
  match path.as_slice() {
    [name] if LOG_QUERY_FIELDS.contains(name) => Ok(()),
    _ => Err(update_text_refused(field)),
  }
}

/// A condition on `logs`: only operators which match on a log's
/// [LOG_QUERY_FIELDS] (`$elemMatch`, an `$all` of them, their `$not`)
/// or on none of its texts (`$size`, `$exists`, `$type`). Equality,
/// `$in`, `$regex`, ... compare whole logs, texts included.
fn check_logs_condition(condition: &Bson) -> anyhow::Result<()> {
  let Bson::Document(condition) = condition else {
    return Err(update_text_refused("logs"));
  };
  if condition.is_empty()
    || !condition.keys().all(|key| key.starts_with('$'))
  {
    return Err(update_text_refused("logs"));
  }
  for (operator, value) in condition {
    match operator.as_str() {
      "$elemMatch" => {
        let Bson::Document(log) = value else {
          return Err(update_text_refused("logs ($elemMatch)"));
        };
        check_update_query_in(log, true)?;
      }
      "$not" => check_logs_condition(value)?,
      "$all" => {
        let Bson::Array(items) = value else {
          return Err(update_text_refused("logs ($all)"));
        };
        for item in items {
          match item {
            Bson::Document(item)
              if item.len() == 1
                && item.contains_key("$elemMatch") =>
            {
              check_logs_condition(&Bson::Document(item.clone()))?
            }
            _ => return Err(update_text_refused("logs ($all)")),
          }
        }
      }
      "$size" | "$exists" | "$type" => {}
      operator => {
        return Err(update_text_refused(&format!(
          "logs ({operator})"
        )));
      }
    }
  }
  Ok(())
}

fn update_text_refused(field: &str) -> anyhow::Error {
  bad_request(format!(
    "The query can't name '{field}': the texts of an Update (its tomls, and \
    the command and output of its logs) are read through GetUpdate, which \
    masks them for users without Write. The logs can be matched on \
    'logs.stage', 'logs.success', 'logs.start_ts' and 'logs.end_ts'."
  ))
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
  get_stack_state(stack).await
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
  Ok(get_cached_deployment_state(deployment).await)
}

/// The Deployment's state from its cached status, the deploy in
/// progress aside (see [get_deployment_state]): NotDeployed without
/// a Swarm / Server, as nothing updates the status without one, and
/// the last known state would stick around. For the lists and the
/// summary to count the same.
pub async fn get_cached_deployment_state(
  deployment: &Deployment,
) -> DeploymentState {
  if deployment.config.swarm_id.is_empty()
    && deployment.config.server_id.is_empty()
  {
    return DeploymentState::NotDeployed;
  }
  deployment_status_cache()
    .get(&deployment.id)
    .await
    .unwrap_or_default()
    .curr
    .state
}

/// The Stack's state from its cached status, the deploy in progress
/// aside (see [get_cached_stack_state]): Down without a Swarm /
/// Server, as nothing updates the status without one, and the last
/// known state would stick around. For the lists and the summary to
/// count the same.
pub async fn get_stack_state(stack: &Stack) -> StackState {
  if stack.config.swarm_id.is_empty()
    && stack.config.server_id.is_empty()
  {
    return StackState::Down;
  }
  stack_status_cache()
    .get(&stack.id)
    .await
    .unwrap_or_default()
    .curr
    .state
}

/// Creates a tag owned by `user`. Refused for a non admin while
/// `disable_non_admin_create` is set (`403`), and for a name which
/// is an ObjectId (`400`): tags are looked up by id or name.
pub async fn create_tag(
  name: String,
  color: Option<TagColor>,
  user: &User,
) -> anyhow::Result<Tag> {
  if core_config().disable_non_admin_create && !user.admin {
    return Err(forbidden("Non admins cannot create tags"));
  }

  if ObjectId::from_str(&name).is_ok() {
    return Err(bad_request("Tag name cannot be ObjectId"));
  }

  let mut tag = Tag {
    id: Default::default(),
    name,
    color: color.unwrap_or_default(),
    owner: user.id.clone(),
  };

  tag.id = db_client()
    .tags
    .insert_one(&tag)
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!("Tag '{}' already exists", tag.name)
      })
    })
    .context("failed to create tag on db")?
    .inserted_id
    .as_object_id()
    .context("inserted_id is not ObjectId")?
    .to_string();

  Ok(tag)
}

pub async fn get_tag(id_or_name: &str) -> anyhow::Result<Tag> {
  db_client()
    .tags
    .find_one(id_or_name_filter(id_or_name))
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

/// The UserGroups the user may list (ListUserGroups): every one for
/// an admin, else the ones the user is in. Sorted by name.
pub async fn list_user_groups_for(
  user: &User,
) -> anyhow::Result<Vec<UserGroup>> {
  let mut filter = Document::new();
  if !user.admin {
    filter.insert("users", &user.id);
  }
  find_collect(
    &db_client().user_groups,
    filter,
    FindOptions::builder().sort(doc! { "name": 1 }).build(),
  )
  .await
  .context("failed to query db for UserGroups")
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

/// The latest `limit` Updates of the `operations` on the resource,
/// newest first, also matching `filter` (eg. a `status`), read as
/// [UpdateRun]s: how and when each run went, without its logs. The
/// callers (the resource states, last run times, cancels) need no
/// more, and a run's logs hold its output: megabytes for a build.
/// The `{target.type, target.id, operation, start_ts}` index serves
/// it ([latest_runs_query]).
pub async fn latest_runs(
  target_type: ResourceTargetVariant,
  id: &str,
  operations: &[Operation],
  filter: Document,
  limit: i64,
) -> anyhow::Result<Vec<UpdateRun>> {
  let (filter, sort) =
    latest_runs_query(target_type, id, operations, filter);
  find_collect(
    &db_client().updates.clone_with_type::<UpdateRun>(),
    filter,
    FindOptions::builder()
      .sort(sort)
      .limit(limit)
      .projection(UpdateRun::projection())
      .build(),
  )
  .await
  .with_context(|| {
    format!("Failed to query the latest runs of {target_type} {id}")
  })
}

/// The latest Update of the `operation` on the resource matching
/// `filter`, see [latest_runs].
pub async fn latest_run(
  target_type: ResourceTargetVariant,
  id: &str,
  operation: Operation,
  filter: Document,
) -> anyhow::Result<Option<UpdateRun>> {
  latest_runs(target_type, id, &[operation], filter, 1)
    .await
    .map(|runs| runs.into_iter().next())
}

/// The filter and sort of [latest_runs].
fn latest_runs_query(
  target_type: ResourceTargetVariant,
  id: &str,
  operations: &[Operation],
  filter: Document,
) -> (Document, Document) {
  let mut query = doc! {
    "target.type": target_type.as_ref(),
    "target.id": id,
  };
  match operations {
    [operation] => query.insert("operation", operation.as_ref()),
    operations => query.insert(
      "operation",
      doc! {
        "$in": operations
          .iter()
          .map(|operation| operation.as_ref())
          .collect::<Vec<_>>()
      },
    ),
  };
  query.extend(filter);
  (query, doc! { "start_ts": -1 })
}

/// Which of a resource's Updates its state (or its last run time) is
/// read from: the latest `latest` runs of the `operations` on it, of
/// the completed ones only when `complete_only`. The state refreshes
/// read them with [StateRuns::read], and Update pruning keeps them
/// however old (`crate::resource::STATE_RUNS`), so that pruning never
/// changes what a resource shows.
#[derive(Debug, PartialEq)]
pub struct StateRuns {
  pub target: ResourceTargetVariant,
  pub operations: &'static [Operation],
  pub latest: i64,
  pub complete_only: bool,
}

impl StateRuns {
  /// These runs of the resource, newest first.
  pub async fn read(
    &self,
    id: &str,
  ) -> anyhow::Result<Vec<UpdateRun>> {
    latest_runs(
      self.target,
      id,
      self.operations,
      self.filter(),
      self.latest,
    )
    .await
  }

  /// What [StateRuns::read] matches besides the resource and the
  /// operations.
  pub fn filter(&self) -> Document {
    if self.complete_only {
      doc! { "status": UpdateStatus::Complete.as_ref() }
    } else {
      Document::new()
    }
  }
}

#[cfg(test)]
impl StateRuns {
  /// What [StateRuns::read] reads, of a resource's `updates` held in
  /// memory (newest first).
  pub fn read_from(&self, updates: &[UpdateRun]) -> Vec<UpdateRun> {
    updates
      .iter()
      .filter(|update| {
        self.operations.contains(&update.operation)
          && (!self.complete_only
            || update.status == UpdateStatus::Complete)
      })
      .take(self.latest as usize)
      .cloned()
      .collect()
  }
}

/// When the Action / Procedure last ran, by its `last_runs` (the
/// latest completed run, whatever its result): when it started.
pub async fn get_last_run_at(
  last_runs: &StateRuns,
  id: &str,
) -> anyhow::Result<Option<i64>> {
  let latest = last_runs
    .read(id)
    .await
    .context("Failed to query the last run time")?;
  Ok(latest.first().map(|run| run.start_ts))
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
    return Err(server_unavailable(
      "send command",
      &server.name,
      state,
    ));
  }

  Ok(SwarmOrServer::Server(server))
}

/// The refusal of a request which needs the Server reachable, while
/// it is NotOk or Disabled: a `409` (a state the Server is in, which
/// a retry once it is reachable doesn't meet), not a failure of Core
/// (`500`). `what` names the request, eg. "inspect container". The
/// one form of this refusal: [check_server_reachable] and the other
/// state checks build it here.
pub fn server_unavailable(
  what: &str,
  server_name: &str,
  state: ServerState,
) -> anyhow::Error {
  let state = match state {
    ServerState::Ok => "reachable",
    ServerState::NotOk => "not reachable",
    ServerState::Disabled => "disabled",
  };
  conflict(format!(
    "Cannot {what}: Server '{server_name}' is {state}"
  ))
}

/// Refuses `what` on `server` ([server_unavailable], `409`) unless its
/// state in the status cache (as the Server list shows it) is Ok.
pub async fn check_server_reachable(
  server: &Server,
  what: &str,
) -> anyhow::Result<()> {
  match get_cached_server_state(&server.id).await {
    ServerState::Ok => Ok(()),
    state => Err(server_unavailable(what, &server.name, state)),
  }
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
  use komodo_client::entities::update::Update;

  use crate::helpers::index_use;

  use super::*;

  /// [latest_runs_are_read_along_an_index], by a real MongoDB's
  /// query planner: along an index of the resource's Updates, no sort
  /// in memory.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn latest_runs_use_the_run_index_on_mongodb() {
    let db = index_use::live_updates("latest_runs").await;
    let queries = [
      latest_runs_query(
        ResourceTargetVariant::Build,
        "b2",
        &[Operation::RunBuild],
        doc! {},
      ),
      latest_runs_query(
        ResourceTargetVariant::Build,
        "b2",
        &[Operation::CancelBuild],
        doc! { "success": true },
      ),
      latest_runs_query(
        ResourceTargetVariant::Repo,
        "r3",
        &[
          Operation::CloneRepo,
          Operation::PullRepo,
          Operation::BuildRepo,
        ],
        doc! {},
      ),
      latest_runs_query(
        ResourceTargetVariant::Action,
        "a1",
        &[Operation::RunAction],
        doc! { "status": UpdateStatus::Complete.as_ref() },
      ),
    ];
    for (filter, sort) in queries {
      let index =
        index_use::planned_index(&db, "Update", filter.clone(), sort)
          .await;
      // The run index, or (for several operations) the resource's
      // Updates in order, the operations filtered while reading: no
      // other resource's Updates read either way.
      assert!(
        [
          index_use::RUN_INDEX,
          "target.type_1_target.id_1_start_ts_-1"
        ]
        .contains(&index.as_deref().unwrap_or_default()),
        "{filter} | {index:?}"
      );
    }
    db.drop().await.unwrap();
  }

  /// The latest run lookups (of one operation or several, with or
  /// without a status) are read along an index of the Updates.
  #[test]
  fn latest_runs_are_read_along_an_index() {
    for (operations, filter) in [
      (&[Operation::RunAction][..], doc! {}),
      (
        &[Operation::RunProcedure],
        doc! { "status": UpdateStatus::Complete.as_ref() },
      ),
      (&[Operation::CancelBuild], doc! { "success": true }),
      (
        &[
          Operation::CloneRepo,
          Operation::PullRepo,
          Operation::BuildRepo,
        ],
        doc! {},
      ),
      // The run a cancel is for (validate_cancel_run).
      (
        &[Operation::DeployStack, Operation::DeployStackService],
        doc! { "status": UpdateStatus::InProgress.as_ref() },
      ),
    ] {
      let (filter, sort) = latest_runs_query(
        ResourceTargetVariant::Build,
        "id",
        operations,
        filter,
      );
      assert!(
        index_use::serves::<Update>(&filter, &sort),
        "{filter}"
      );
    }
  }

  /// What every by id or name lookup (user groups, users,
  /// permission targets, tags) filters with.
  #[test]
  fn ids_and_names_are_told_apart() {
    let id = ObjectId::new();
    assert_eq!(id_or_name_filter(&id.to_hex()), doc! { "_id": id });
    assert_eq!(id_or_name_filter("group"), doc! { "name": "group" });
    assert_eq!(
      id_or_username_filter(&id.to_hex()),
      doc! { "_id": id }
    );
    assert_eq!(
      id_or_username_filter("admin"),
      doc! { "username": "admin" }
    );
    // Not 24 hex digits: a name, whatever it looks like.
    assert_eq!(
      id_or_name_filter(&id.to_hex()[1..]),
      doc! { "name": &id.to_hex()[1..] }
    );
  }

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

  /// K-A-2: a non admin's ListUpdates query can't name the texts of
  /// the Updates, whichever operator it goes through, and keeps
  /// matching on everything else (what the UI sends among it).
  #[test]
  fn update_queries_name_no_texts() {
    use crate::helpers::status::BadRequest;
    for query in [
      // What the UI sends (getUpdateQuery, NOT_NO_OP_QUERY, the
      // Updates page, the Build / Repo / Action pages).
      doc! { "target.type": "Stack", "target.id": "a" },
      doc! { "no_op": { "$in": [false, null] } },
      doc! {
        "target.type": "Build",
        "target.id": "b",
        "operation": "RunBuild",
        "no_op": { "$in": [false, null] },
      },
      doc! { "$or": [
        { "target.type": "Deployment", "target.id": "d" },
        {
          "target.type": "Build",
          "target.id": "b",
          "operation": { "$in": ["RunBuild", "CancelBuild"] },
        },
      ] },
      // The logs by what isn't a text.
      doc! { "logs.stage": { "$regex": "^Deploy" } },
      doc! { "logs.0.success": false, "logs.12.end_ts": { "$gt": 1 } },
      doc! { "logs": { "$elemMatch": {
        "stage": "Compose Config",
        "success": false,
        "$or": [{ "start_ts": { "$gt": 1 } }, { "end_ts": null }],
      } } },
      doc! { "logs": { "$size": 0 } },
      doc! { "logs": { "$exists": true, "$type": "array" } },
      doc! { "logs": { "$not": { "$elemMatch": { "success": false } } } },
      doc! { "logs": { "$all": [
        { "$elemMatch": { "stage": "Pull" } },
        { "$elemMatch": { "stage": "Deploy" } },
      ] } },
      doc! { "$nor": [{ "status": "InProgress" }], "version.major": 1 },
      // Fields which only start like a text field.
      doc! { "prev_tomlx": 1, "logsx.stdout": 1, "sealedx": 1 },
    ] {
      check_update_query(&query).unwrap_or_else(|e| {
        panic!("{query} | {e:#}");
      });
      check_user_query(&query).unwrap();
    }
    for (query, field) in [
      (doc! { "prev_toml": { "$regex": "^a" } }, "prev_toml"),
      (doc! { "current_toml": { "$exists": true } }, "current_toml"),
      (doc! { "current_toml.x": 1 }, "current_toml.x"),
      // The sealed texts: a comparison would tell their length.
      (doc! { "sealed": { "$exists": true } }, "sealed"),
      (doc! { "sealed.data": { "$gt": "x" } }, "sealed.data"),
      (doc! { "sealed.kid": "0123456789abcdef" }, "sealed.kid"),
      (doc! { "logs.stdout": { "$regex": "^a" } }, "logs.stdout"),
      (doc! { "logs.command": "docker run" }, "logs.command"),
      (doc! { "logs.3.stderr": { "$ne": "" } }, "logs.3.stderr"),
      (doc! { "logs.0": { "stage": "x", "stdout": "y" } }, "logs.0"),
      (doc! { "logs.$.stdout": "x" }, "logs.$.stdout"),
      (doc! { "logs..stage": "x" }, "logs..stage"),
      (doc! { "logs.stage.x": "x" }, "logs.stage.x"),
      (doc! { "logs": [] }, "logs"),
      (doc! { "logs": { "stage": "x", "stdout": "y" } }, "logs"),
      (doc! { "logs": { "$eq": [] } }, "logs ($eq)"),
      (
        doc! { "logs": { "$in": [{ "stdout": "y" }] } },
        "logs ($in)",
      ),
      (doc! { "logs": { "$regex": "x" } }, "logs ($regex)"),
      (
        doc! { "logs": { "$not": Bson::RegularExpression(
          database::mungos::mongodb::bson::Regex {
            pattern: String::from("x"),
            options: String::new(),
          },
        ) } },
        "logs",
      ),
      (
        doc! { "logs": { "$elemMatch": { "stdout": { "$regex": "^a" } } } },
        "logs.stdout",
      ),
      (
        doc! { "logs": { "$elemMatch": { "stage": "x", "$and": [
          { "$or": [{ "command": "x" }] },
        ] } } },
        "logs.command",
      ),
      (
        doc! { "logs": { "$elemMatch": { "$eq": {
          "stage": "x", "command": "", "stdout": "y", "stderr": "",
        } } } },
        "logs ($eq)",
      ),
      (
        doc! { "logs": { "$not": { "$elemMatch": { "stderr": "" } } } },
        "logs.stderr",
      ),
      (
        doc! { "logs": { "$all": [{ "$elemMatch": { "stdout": "y" } }] } },
        "logs.stdout",
      ),
      (
        doc! { "logs": { "$all": [{ "stage": "x", "stdout": "y" }] } },
        "logs ($all)",
      ),
      (
        doc! { "$or": [
          { "target.type": "Stack" },
          { "$and": [{ "$nor": [{ "prev_toml": "x" }] }] },
        ] },
        "prev_toml",
      ),
    ] {
      let e = check_update_query(&query).unwrap_err();
      assert!(e.downcast_ref::<BadRequest>().is_some(), "{query}");
      let text = e.to_string();
      assert!(
        text.starts_with(&format!("The query can't name '{field}'")),
        "{query} | {text}"
      );
    }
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

  /// D-K15: a request which needs a reachable Server, refused as the
  /// Server is NotOk / Disabled (also before its first poll), answers
  /// `409`, with one message form; an Ok one goes on. A disabled
  /// Server's Periphery is refused the same way.
  #[tokio::test]
  async fn unreachable_servers_are_conflicts() {
    use crate::{
      helpers::status::marked_status, state::CachedServerStatus,
    };
    use mogh_error::StatusCode;
    let server = |id: &str| Server {
      id: format!("reachability-{id}"),
      name: id.to_string(),
      ..Default::default()
    };
    for (id, state) in [
      ("ok", ServerState::Ok),
      ("down", ServerState::NotOk),
      ("off", ServerState::Disabled),
    ] {
      let server = server(id);
      server_status_cache()
        .insert(
          server.id.clone(),
          CachedServerStatus {
            id: server.id.clone(),
            state,
            ..Default::default()
          }
          .into(),
        )
        .await;
    }
    check_server_reachable(&server("ok"), "inspect container")
      .await
      .unwrap();
    for (id, message) in [
      (
        "down",
        "Cannot inspect container: Server 'down' is not reachable",
      ),
      ("off", "Cannot inspect container: Server 'off' is disabled"),
      (
        "unpolled",
        "Cannot inspect container: Server 'unpolled' is not reachable",
      ),
    ] {
      let e =
        check_server_reachable(&server(id), "inspect container")
          .await
          .unwrap_err();
      assert_eq!(e.to_string(), message);
      assert_eq!(
        marked_status(e.into()).status,
        StatusCode::CONFLICT
      );
    }

    let mut disabled = server("periphery-off");
    disabled.config.enabled = false;
    let e = crate::helpers::periphery_client(&disabled)
      .await
      .err()
      .unwrap();
    assert_eq!(
      e.to_string(),
      "Cannot reach Periphery: Server 'periphery-off' is disabled"
    );
    assert_eq!(marked_status(e.into()).status, StatusCode::CONFLICT);
  }

  /// D-K15, the rest: the requests a user makes of a Server which
  /// called `periphery_client` without a state check (container logs,
  /// processes, terminals, the secrets / providers / registries of a
  /// Server, CreateNetwork, RenameRepo) refuse a NotOk Server with
  /// the `409`, before any connection is tried: it was the connection
  /// error, a `500` (as `periphery_client` still answers, for Core's
  /// own polling).
  #[tokio::test]
  async fn requests_of_an_unreachable_server_are_conflicts() {
    use crate::{
      helpers::{
        periphery_client, reachable_periphery_client,
        status::marked_status,
      },
      state::CachedServerStatus,
    };
    use mogh_error::StatusCode;
    // An enabled inbound Server (no address) whose Periphery isn't
    // connected.
    let mut server = Server {
      id: String::from("reachable-client-down"),
      name: String::from("edge-1"),
      ..Default::default()
    };
    server.config.enabled = true;
    server_status_cache()
      .insert(
        server.id.clone(),
        CachedServerStatus {
          id: server.id.clone(),
          state: ServerState::NotOk,
          ..Default::default()
        }
        .into(),
      )
      .await;
    let e = periphery_client(&server).await.err().unwrap();
    assert!(e.to_string().contains("is not connected"), "{e:#}");
    assert_eq!(
      marked_status(e.into()).status,
      StatusCode::INTERNAL_SERVER_ERROR
    );
    let e = reachable_periphery_client(&server, "get container log")
      .await
      .err()
      .unwrap();
    assert_eq!(
      e.to_string(),
      "Cannot get container log: Server 'edge-1' is not reachable"
    );
    assert_eq!(marked_status(e.into()).status, StatusCode::CONFLICT);
  }

  #[tokio::test]
  async fn states_without_a_target_are_down_and_not_deployed() {
    use crate::state::{CachedStackStatus, History};
    use komodo_client::entities::deployment::DeploymentConfig;

    let stack = Stack {
      id: String::from("detached-stack"),
      ..Default::default()
    };
    // The status left from before the Stack was detached.
    stack_status_cache()
      .insert(
        stack.id.clone(),
        History {
          curr: CachedStackStatus {
            id: stack.id.clone(),
            state: StackState::Running,
            ..Default::default()
          },
          prev: None,
        }
        .into(),
      )
      .await;
    assert_eq!(get_stack_state(&stack).await, StackState::Down);

    let deployment = Deployment {
      id: String::from("detached-deployment"),
      ..Default::default()
    };
    assert_eq!(
      get_cached_deployment_state(&deployment).await,
      DeploymentState::NotDeployed
    );
    // On a Server: the cached status, Unknown before the first poll.
    let deployment = Deployment {
      config: DeploymentConfig {
        server_id: String::from("server-id"),
        ..Default::default()
      },
      ..deployment
    };
    assert_eq!(
      get_cached_deployment_state(&deployment).await,
      DeploymentState::Unknown
    );
  }
}
