use std::{
  collections::{HashMap, HashSet},
  future::Future,
  str::FromStr as _,
  sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
  },
};

use anyhow::Context;
use database::{
  bson::{Document, oid::ObjectId},
  mongo_indexed::doc,
  mungos::find::find_collect,
};
use futures_util::{TryStreamExt, future::BoxFuture};
use indexmap::IndexSet;
use komodo_client::{
  api::read::GetPermission,
  entities::{
    Operation, ResourceTarget, ResourceTargetVariant,
    action::Action,
    alerter::Alerter,
    build::Build,
    builder::Builder,
    deployment::Deployment,
    komodo_timestamp,
    permission::SpecificPermission,
    permission::{
      Permission, PermissionLevel, PermissionLevelAndSpecifics,
    },
    procedure::Procedure,
    repo::Repo,
    resource::Resource,
    server::Server,
    stack::Stack,
    swarm::Swarm,
    sync::ResourceSync,
    user::User,
    user_group::UserGroup,
  },
};
use mogh_cache::CloneCache;
use mogh_resolver::Resolve;

use crate::{
  api::read::ReadArgs,
  config::core_config,
  helpers::{
    all_resources::AllResourcesById,
    query::{
      check_user_query, get_user_user_groups, user_target_query,
    },
    status::{NotFound, forbidden},
  },
  resource::{KomodoResource, get, list_all_resources},
  state::{all_resources_cache, db_client},
};

pub async fn get_check_permissions<T: KomodoResource>(
  id_or_name: &str,
  user: &User,
  required_permissions: PermissionLevelAndSpecifics,
) -> anyhow::Result<Resource<T::Config, T::Info>> {
  let resource = get::<T>(id_or_name).await?;

  // Allow all if admin
  if user.admin {
    return Ok(resource);
  }

  let user_permissions =
    user_permission_on_loaded::<T>(user, &resource).await?;

  if (
    // Allow if its just read or below, and transparent mode enabled
    (required_permissions.level <= PermissionLevel::Read && core_config().transparent_mode)
    // Allow if resource has base permission level greater than or equal to required permission level
    || resource.base_permission.level >= required_permissions.level
  ) && user_permissions
    .fulfills_specific(&required_permissions.specific)
  {
    return Ok(resource);
  }

  if user_permissions.fulfills(&required_permissions) {
    Ok(resource)
  } else {
    Err(forbidden(format!(
      "User does not have required permissions on this {}. Must have at least {} permissions{}",
      T::resource_type(),
      required_permissions.level,
      required_specifics_for_log(&required_permissions)
    )))
  }
}

/// Ends the `403` message listing what's required.
fn required_specifics_for_log(
  required: &PermissionLevelAndSpecifics,
) -> String {
  if required.specific.is_empty() {
    String::new()
  } else {
    format!(
      ", as well as these specific permissions: [{}]",
      required.specifics_for_log()
    )
  }
}

pub fn get_user_permission_on_resource<'a, T: KomodoResource>(
  user: &'a User,
  resource_id: &'a str,
) -> BoxFuture<'a, anyhow::Result<PermissionLevelAndSpecifics>> {
  Box::pin(async move {
    // Admin returns early with max permissions
    if user.admin {
      return Ok(PermissionLevel::Write.all());
    }
    let resource = get::<T>(resource_id).await?;
    user_permission_on_loaded::<T>(user, &resource).await
  })
}

/// [get_user_permission_on_resource] for a resource already loaded.
fn user_permission_on_loaded<'a, T: KomodoResource>(
  user: &'a User,
  resource: &'a Resource<T::Config, T::Info>,
) -> BoxFuture<'a, anyhow::Result<PermissionLevelAndSpecifics>> {
  Box::pin(async move {
    // Admin returns early with max permissions
    if user.admin {
      return Ok(PermissionLevel::Write.all());
    }

    let resource_type = T::resource_type();
    let resource_id = resource.id.as_str();
    let initial_specific = if let Some(additional_target) =
      T::inherit_specific_permissions_from(resource)
      // Ensure target is actually assigned
      && !additional_target.is_empty()
    {
      inherited_specific(user, additional_target).await?
    } else {
      IndexSet::new()
    };

    let mut permission = PermissionLevelAndSpecifics {
      level: if core_config().transparent_mode {
        PermissionLevel::Read
      } else {
        PermissionLevel::None
      },
      specific: initial_specific,
    };

    // Add in the resource level global base permissions
    if resource.base_permission.level > permission.level {
      permission.level = resource.base_permission.level;
    }
    permission
      .specific
      .extend(resource.base_permission.specific.iter().cloned());

    // Overlay users base on resource variant
    if let Some(user_permission) =
      user.all.get(&resource_type).cloned()
    {
      if user_permission.level > permission.level {
        permission.level = user_permission.level;
      }
      permission.specific.extend(user_permission.specific);
    }

    // Overlay any user groups base on resource variant
    let groups = get_user_user_groups(&user.id).await?;
    for group in &groups {
      if let Some(group_permission) =
        group.all.get(&resource_type).cloned()
      {
        if group_permission.level > permission.level {
          permission.level = group_permission.level;
        }
        permission.specific.extend(group_permission.specific);
      }
    }

    // Overlay any specific permissions
    let permission = find_collect(
      &db_client().permissions,
      doc! {
        "$or": user_target_query(&user.id, &groups)?,
        "resource_target.type": resource_type.as_ref(),
        "resource_target.id": resource_id
      },
      None,
    )
    .await
    .context("failed to query db for permissions")?
    .into_iter()
    // get the max resource permission user has between personal / any user groups
    .fold(permission, |mut permission, resource_permission| {
      permission.elevate(&resource_permission);
      permission
    });
    Ok(permission)
  })
}

/// Combines the permission table rows of a user on resources of one
/// type into one per resource id, the way [user_permission_on_loaded]
/// does for a single resource: the highest level of the user's own
/// row, their groups' rows and the everyone groups' rows on it, with
/// the specifics of all of them. A user can have several rows on a
/// resource, eg. their own and their group's.
fn combine_permission_rows(
  rows: impl IntoIterator<Item = Permission>,
) -> HashMap<String, PermissionLevelAndSpecifics> {
  let mut combined =
    HashMap::<String, PermissionLevelAndSpecifics>::new();
  for row in rows {
    combined
      .entry(row.resource_target.extract_variant_id().1.to_string())
      .or_default()
      .elevate(&row);
  }
  combined
}

/// The user's specific permissions on the target a resource inherits
/// them from (see [KomodoResource::inherit_specific_permissions_from]).
/// A target which is gone (eg. a deleted Swarm still attached to a
/// Stack) passes on none.
async fn inherited_specific(
  user: &User,
  target: ResourceTarget,
) -> anyhow::Result<IndexSet<SpecificPermission>> {
  match (GetPermission { target })
    .resolve(&ReadArgs { user: user.clone() })
    .await
  {
    Ok(permission) => Ok(permission.specific),
    Err(e) if e.error.downcast_ref::<NotFound>().is_some() => {
      debug!("Inheriting no permissions | {:#}", e.error);
      Ok(IndexSet::new())
    }
    Err(e) => {
      Err(e.error.context(
        "failed to get user permission on additional target",
      ))
    }
  }
}

/// Precomputed user permissions for listing resources of a type.
/// Load with [load_list_permits], then check visibility of
/// each resource with [ListPermits::permitted].
pub enum ListPermits {
  /// The user can see all resources of the type,
  /// eg. admin, transparent mode, or 'all' access on the variant.
  Unrestricted,
  /// Visibility must be checked per-resource
  /// against the permissions table.
  Fine(Box<FineListPermits>),
}

pub struct FineListPermits {
  required: PermissionLevelAndSpecifics,
  base: PermissionLevelAndSpecifics,
  permission_by_resource_id:
    HashMap<String, PermissionLevelAndSpecifics>,
  additional_specific_cache:
    HashMap<ResourceTarget, IndexSet<SpecificPermission>>,
  user: User,
}

pub async fn load_list_permits<T: KomodoResource>(
  user: &User,
  required: PermissionLevelAndSpecifics,
) -> anyhow::Result<ListPermits> {
  load_list_permits_with_groups::<T>(user, required, None).await
}

/// [load_list_permits], with the user's groups when the caller
/// already has them (they are only queried when needed otherwise).
async fn load_list_permits_with_groups<T: KomodoResource>(
  user: &User,
  required: PermissionLevelAndSpecifics,
  groups: Option<&[UserGroup]>,
) -> anyhow::Result<ListPermits> {
  // Check admin
  if user.admin {
    return Ok(ListPermits::Unrestricted);
  }

  let mut base = PermissionLevelAndSpecifics {
    level: if core_config().transparent_mode {
      PermissionLevel::Read
    } else {
      PermissionLevel::None
    },
    specific: Default::default(),
  };

  // 'transparent_mode' early return.
  if base.fulfills(&required) {
    return Ok(ListPermits::Unrestricted);
  }

  let resource_type = T::resource_type();

  // Check user 'all' on variant
  if let Some(all_permission) = user.all.get(&resource_type) {
    base.elevate(all_permission);
    // 'user.all' early return.
    if base.fulfills(&required) {
      return Ok(ListPermits::Unrestricted);
    }
  }

  // Check user groups 'all' on variant
  let loaded;
  let groups = match groups {
    Some(groups) => groups,
    None => {
      loaded = get_user_user_groups(&user.id).await?;
      loaded.as_slice()
    }
  };
  for group in groups {
    if let Some(all_permission) = group.all.get(&resource_type) {
      base.elevate(all_permission);
      // 'group.all' early return.
      if base.fulfills(&required) {
        return Ok(ListPermits::Unrestricted);
      }
    }
  }

  // Pull any permissions on the variant using the permissions table
  let permissions = find_collect(
    &db_client().permissions,
    doc! {
      "$or": user_target_query(&user.id, groups)?,
      "resource_target.type": resource_type.as_ref(),
    },
    None,
  )
  .await
  .context("failed to query permissions on db")?;

  let permission_by_resource_id =
    combine_permission_rows(permissions);

  Ok(ListPermits::Fine(
    FineListPermits {
      required,
      base,
      permission_by_resource_id,
      additional_specific_cache: Default::default(),
      user: user.clone(),
    }
    .into(),
  ))
}

impl ListPermits {
  /// Check whether the user can see the given resource.
  pub async fn permitted<T: KomodoResource>(
    &mut self,
    resource: &Resource<T::Config, T::Info>,
  ) -> anyhow::Result<bool> {
    let ListPermits::Fine(fine) = self else {
      return Ok(true);
    };

    let mut perm = if let Some(perm) =
      fine.permission_by_resource_id.get(&resource.id)
    {
      fine.base.join(perm)
    } else {
      fine.base.clone()
    };
    // Add in the resource level base permissions,
    // matching [get_user_permission_on_resource].
    perm.elevate(&resource.base_permission);
    // Check if already fulfils
    if perm.fulfills(&fine.required) {
      return Ok(true);
    }
    // Inherited permissions only add specifics,
    // they can't make up for a missing level.
    if perm.level < fine.required.level {
      return Ok(false);
    }

    // Also check if fulfills with inherited specific
    let additional_target = if let Some(additional_target) =
      T::inherit_specific_permissions_from(resource)
      && !additional_target.is_empty()
    {
      additional_target
    } else {
      return Ok(false);
    };
    let additional_specific = match fine
      .additional_specific_cache
      .get(&additional_target)
      .cloned()
    {
      Some(specific) => specific,
      None => {
        let specific =
          inherited_specific(&fine.user, additional_target.clone())
            .await?;
        fine
          .additional_specific_cache
          .insert(additional_target, specific.clone());
        specific
      }
    };
    perm.specific.extend(additional_specific);
    Ok(perm.fulfills(&fine.required))
  }
}

pub async fn list_resources_for_user<T: KomodoResource>(
  filters: impl Into<Option<Document>>,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>> {
  let mut permits = load_list_permits::<T>(user, permission).await?;

  if let ListPermits::Unrestricted = permits {
    return list_all_resources::<T>(filters, limit, skip).await;
  }

  list_resources_with_permits::<T, _>(
    &mut permits,
    filters.into(),
    limit.into(),
    skip.into(),
    |resource| async move { Some(resource) },
  )
  .await
}

/// Drive the cursor directly, checking each resource against the
/// user permissions and the additional `filter` (eg. by state
/// computed from the in memory caches), with limit / skip applied
/// in memory after the filters. Stops pulling from the cursor as
/// soon as the limit is reached, and avoids collecting resources
/// the user cannot see.
///
/// `filter` receives each resource by value, and returns
/// `Some(resource)` to keep it in the results, or `None` to drop it.
pub async fn list_resources_with_permits<T: KomodoResource, F>(
  permits: &mut ListPermits,
  filters: Option<Document>,
  limit: Option<i64>,
  skip: Option<u64>,
  filter: impl Fn(Resource<T::Config, T::Info>) -> F,
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>>
where
  F: Future<Output = Option<Resource<T::Config, T::Info>>> + Send,
{
  let mut cursor = T::coll()
    .find(filters.unwrap_or_default())
    .sort(doc! { "name": 1 })
    .await
    .with_context(|| {
      format!("Failed to query db for {}s", T::resource_type())
    })?;

  let limit = limit.unwrap_or_default().max(0) as usize;
  let skip = skip.unwrap_or_default();
  let mut skipped = 0;
  let mut resources = Vec::new();

  while let Some(mut resource) = cursor
    .try_next()
    .await
    .context("Failed to pull next resource from db cursor")?
  {
    if !permits.permitted::<T>(&resource).await? {
      continue;
    }
    crate::resource::contents::open_config::<T>(
      &resource.id,
      &mut resource.config,
    );
    let Some(resource) = filter(resource).await else {
      continue;
    };
    if skipped < skip {
      skipped += 1;
      continue;
    }
    resources.push(resource);
    if limit != 0 && resources.len() >= limit {
      break;
    }
  }

  Ok(resources)
}

/// The ids of the resources of type `T` (matching `filters`) the user
/// has `permission` on. None when no id filter is needed: the user
/// has it on every `T` (eg. transparent mode, or a group with access
/// to all of the type).
///
/// Without `filters` the resources are checked on the all resources
/// cache (reloaded after every write and every 15 s), rather than
/// every document of the collection streamed from the database.
pub async fn list_resource_ids_for_user<T: KomodoResource>(
  filters: Option<Document>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
) -> anyhow::Result<Option<Vec<String>>> {
  let mut permits = load_list_permits::<T>(user, permission).await?;

  if let ListPermits::Unrestricted = permits {
    return Ok(None);
  }

  let Some(filters) = filters else {
    let all = all_resources_cache().load_full();
    return readable_ids::<T>(&mut permits, T::cached(&all))
      .await
      .map(Some);
  };

  let ids = list_resources_with_permits::<T, _>(
    &mut permits,
    Some(filters),
    None,
    None,
    |resource| async move { Some(resource) },
  )
  .await?
  .into_iter()
  .map(|resource| resource.id)
  .collect();

  Ok(Some(ids))
}

/// Whether the Update is of a `SendAlert` the user ran. It is the
/// only execution on `System` open to non admins, who can follow its
/// Update (eg. `km execute send-alert` polls it). The other Updates
/// of `System` stay admin only.
pub fn is_own_send_alert(
  target: &ResourceTarget,
  operation: Operation,
  operator: &str,
  user: &User,
) -> bool {
  matches!(target, ResourceTarget::System(_))
    && operation == Operation::SendAlert
    && operator == user.id
}

/// Matches the Updates [is_own_send_alert] allows. Never matches
/// an Alert (they have no operation).
fn own_send_alert_query(user: &User) -> Document {
  doc! {
    "target.type": "System",
    "operation": Operation::SendAlert.to_string(),
    "operator": &user.id,
  }
}

/// Usable for Update and Alert queries. A target which was deleted
/// matches only by a permission on every resource of its type, as
/// with [check_user_target_access]. System targets (maintenance,
/// variables, providers, users...) only match for admins, also in
/// transparent mode, which covers the resources, except the user's
/// own `SendAlert` Updates ([is_own_send_alert]). A non admin's
/// `incoming_query` may only match on values ([check_user_query]).
pub async fn user_resource_target_query(
  user: &User,
  incoming_query: Option<Document>,
) -> anyhow::Result<Option<Document>> {
  if user.admin {
    return Ok(incoming_query);
  }
  if let Some(query) = &incoming_query {
    check_user_query(query)?;
  }
  if core_config().transparent_mode {
    let visible = doc! {
      "$or": [
        { "target.type": { "$ne": "System" } },
        own_send_alert_query(user),
      ]
    };
    Ok(Some(match incoming_query {
      Some(query) => doc! { "$and": [visible, query] },
      None => visible,
    }))
  } else {
    // The groups are shared by the eleven lookups.
    let groups = get_user_user_groups(&user.id).await?;
    let groups = groups.as_slice();
    let (
      swarm_query,
      server_query,
      stack_query,
      deployment_query,
      build_query,
      repo_query,
      procedure_query,
      action_query,
      builder_query,
      alerter_query,
      resource_sync_query,
    ) = tokio::try_join!(
      readable_target_query::<Swarm>(user, groups),
      readable_target_query::<Server>(user, groups),
      readable_target_query::<Stack>(user, groups),
      readable_target_query::<Deployment>(user, groups),
      readable_target_query::<Build>(user, groups),
      readable_target_query::<Repo>(user, groups),
      readable_target_query::<Procedure>(user, groups),
      readable_target_query::<Action>(user, groups),
      readable_target_query::<Builder>(user, groups),
      readable_target_query::<Alerter>(user, groups),
      readable_target_query::<ResourceSync>(user, groups),
    )?;

    let visible = doc! {
      "$or": [
        swarm_query,
        server_query,
        stack_query,
        deployment_query,
        build_query,
        repo_query,
        procedure_query,
        action_query,
        builder_query,
        alerter_query,
        resource_sync_query,
        own_send_alert_query(user),
      ]
    };
    let query = match incoming_query {
      Some(query) => doc! { "$and": [visible, query] },
      None => visible,
    };

    Ok(Some(query))
  }
}

/// Matches the Update / Alert targets of type `T` the user can read:
/// all of them when the user can read every `T` (eg. a user group
/// with Read on the type), else those with the ids of the readable ones.
///
/// The readable ones are checked on the all resources cache
/// (reloaded after every write and every 15 s), not read from the
/// database: every non admin's ListUpdates / ListAlerts (refetched
/// on each update the UI's socket gets) streamed every document of
/// the 11 resource collections, configs included, for their ids.
async fn readable_target_query<T: KomodoResource>(
  user: &User,
  groups: &[UserGroup],
) -> anyhow::Result<Document> {
  let resource_type = T::resource_type();
  let mut permits = load_list_permits_with_groups::<T>(
    user,
    PermissionLevel::Read.into(),
    Some(groups),
  )
  .await?;
  if let ListPermits::Unrestricted = permits {
    return Ok(doc! { "target.type": resource_type.as_ref() });
  }
  let all = all_resources_cache().load_full();
  let ids = readable_ids::<T>(&mut permits, T::cached(&all)).await?;
  Ok(doc! {
    "target.type": resource_type.as_ref(),
    "target.id": { "$in": ids },
  })
}

/// The resources of type `T` in the all resources cache `all` which
/// the user has `permission` on, without reading their collection:
/// for the counts and lists the UI polls every few seconds (eg. the
/// dashboard summaries). Only a non admin's groups and permission
/// rows are read (small, indexed). The cache is reloaded after every
/// resource write and every 15 s.
pub async fn cached_resources_for_user<'a, T: KomodoResource>(
  all: &'a AllResourcesById,
  user: &User,
  permission: PermissionLevelAndSpecifics,
) -> anyhow::Result<Vec<&'a Resource<T::Config, T::Info>>> {
  let mut permits = load_list_permits::<T>(user, permission).await?;
  let mut resources = Vec::new();
  for resource in T::cached(all).values() {
    if permits.permitted::<T>(resource).await? {
      resources.push(resource);
    }
  }
  Ok(resources)
}

/// The ids of the `resources` the permits allow.
async fn readable_ids<T: KomodoResource>(
  permits: &mut ListPermits,
  resources: &HashMap<String, Resource<T::Config, T::Info>>,
) -> anyhow::Result<Vec<String>> {
  let mut ids = Vec::new();
  for resource in resources.values() {
    if permits.permitted::<T>(resource).await? {
      ids.push(resource.id.clone());
    }
  }
  Ok(ids)
}

/// Check the user's access to the target stored on an Update or
/// Alert, agreeing with what the Update and Alert lists show
/// ([user_resource_target_query]), including for a target which was
/// deleted since ([check_target]).
pub async fn check_user_target_access(
  target: &ResourceTarget,
  user: &User,
  required: PermissionLevelAndSpecifics,
) -> anyhow::Result<()> {
  match target {
    ResourceTarget::System(_) => Err(forbidden(
      "User must be admin to view System updates and alerts",
    )),
    ResourceTarget::Swarm(id) => {
      check_target::<Swarm>(id, user, required).await
    }
    ResourceTarget::Server(id) => {
      check_target::<Server>(id, user, required).await
    }
    ResourceTarget::Stack(id) => {
      check_target::<Stack>(id, user, required).await
    }
    ResourceTarget::Deployment(id) => {
      check_target::<Deployment>(id, user, required).await
    }
    ResourceTarget::Build(id) => {
      check_target::<Build>(id, user, required).await
    }
    ResourceTarget::Repo(id) => {
      check_target::<Repo>(id, user, required).await
    }
    ResourceTarget::Procedure(id) => {
      check_target::<Procedure>(id, user, required).await
    }
    ResourceTarget::Action(id) => {
      check_target::<Action>(id, user, required).await
    }
    ResourceTarget::ResourceSync(id) => {
      check_target::<ResourceSync>(id, user, required).await
    }
    ResourceTarget::Builder(id) => {
      check_target::<Builder>(id, user, required).await
    }
    ResourceTarget::Alerter(id) => {
      check_target::<Alerter>(id, user, required).await
    }
  }
}

/// [get_check_permissions] on a target id stored on an Update or
/// Alert. A target which is gone took the permissions on it with
/// it, so only those on every resource of its type can still allow
/// the request: exactly when the lists show its history
/// ([ListPermits::Unrestricted]). Otherwise it's a `403`, not a
/// `404`: the Update or Alert the request names was found.
async fn check_target<T: KomodoResource>(
  id: &str,
  user: &User,
  required: PermissionLevelAndSpecifics,
) -> anyhow::Result<()> {
  // Transparent mode gives Read on every resource of the type,
  // existing or deleted: no need to look them up.
  if core_config().transparent_mode
    && required.level <= PermissionLevel::Read
    && required.specific.is_empty()
  {
    return Ok(());
  }
  match get_check_permissions::<T>(id, user, required.clone()).await {
    Ok(_) => return Ok(()),
    Err(e) if e.downcast_ref::<NotFound>().is_some() => {}
    Err(e) => return Err(e),
  }
  if let ListPermits::Unrestricted =
    load_list_permits::<T>(user, required.clone()).await?
  {
    return Ok(());
  }
  Err(forbidden(format!(
    "User does not have required permissions on this {}, which was deleted. Must have at least {} permissions on every {}{}",
    T::resource_type(),
    required.level,
    T::resource_type(),
    required_specifics_for_log(&required)
  )))
}

macro_rules! for_each_resource_collection {
  ($all:expr, |$variant:ident, $map:ident| $body:block) => {{
    for_each_resource_collection!(@one $all, Swarm, swarms, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Server, servers, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Stack, stacks, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Deployment, deployments, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Build, builds, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Repo, repos, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Procedure, procedures, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Action, actions, $variant, $map, $body);
    for_each_resource_collection!(@one $all, ResourceSync, syncs, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Builder, builders, $variant, $map, $body);
    for_each_resource_collection!(@one $all, Alerter, alerters, $variant, $map, $body);
  }};
  (@one $all:expr, $ty:ident, $field:ident, $variant:ident, $map:ident, $body:block) => {{
    let $variant = ResourceTargetVariant::$ty;
    let $map = &$all.$field;
    $body
  }};
}

fn base_read_level_for_variant(
  user: &User,
  groups: &[UserGroup],
  resource_type: ResourceTargetVariant,
  transparent_mode: bool,
) -> PermissionLevel {
  let mut level = if transparent_mode {
    PermissionLevel::Read
  } else {
    PermissionLevel::None
  };
  if let Some(all_permission) = user.all.get(&resource_type)
    && all_permission.level > level
  {
    level = all_permission.level;
  }
  for group in groups {
    if let Some(all_permission) = group.all.get(&resource_type)
      && all_permission.level > level
    {
      level = all_permission.level;
    }
  }
  level
}

fn combine_read_levels_by_type(
  rows: impl IntoIterator<Item = Permission>,
) -> HashMap<ResourceTargetVariant, HashMap<String, PermissionLevel>>
{
  let mut combined: HashMap<
    ResourceTargetVariant,
    HashMap<String, PermissionLevel>,
  > = HashMap::new();
  for row in rows {
    let (variant, id) = row.resource_target.extract_variant_id();
    let entry = combined
      .entry(variant)
      .or_default()
      .entry(id.to_string())
      .or_insert(PermissionLevel::None);
    if row.level > *entry {
      *entry = row.level;
    }
  }
  combined
}

/// Phase 1 of [readable_tag_object_ids_for_user]: collects tags from
/// every resource readable via `user.admin`, `transparent_mode`,
/// `user.all`, `group.all`, or `resource.base_permission`, and returns
/// the resource types that still have tagged resources with unseen tags.
fn collect_unrestricted_tag_ids<'a>(
  all: &'a AllResourcesById,
  user: &User,
  groups: &[UserGroup],
  transparent_mode: bool,
  tag_ids: &mut HashSet<&'a str>,
) -> Vec<ResourceTargetVariant> {
  let mut needed_types = Vec::new();
  for_each_resource_collection!(all, |variant, map| {
    let unrestricted = user.admin
      || base_read_level_for_variant(
        user,
        groups,
        variant,
        transparent_mode,
      ) >= PermissionLevel::Read;
    for resource in map.values() {
      if resource.tags.is_empty() {
        continue;
      }
      if unrestricted
        || resource.base_permission.level >= PermissionLevel::Read
      {
        for tag in &resource.tags {
          tag_ids.insert(tag.as_str());
        }
      }
    }
    if !unrestricted
      && map.values().any(|resource| {
        resource.base_permission.level < PermissionLevel::Read
          && resource
            .tags
            .iter()
            .any(|tag| !tag_ids.contains(tag.as_str()))
      })
    {
      needed_types.push(variant);
    }
  });
  needed_types
}

/// Phase 2 of [readable_tag_object_ids_for_user]: adds tags from
/// resources granted `Read`+ by permission rows.
fn collect_permitted_tag_ids<'a>(
  all: &'a AllResourcesById,
  levels_by_type: &HashMap<
    ResourceTargetVariant,
    HashMap<String, PermissionLevel>,
  >,
  tag_ids: &mut HashSet<&'a str>,
) {
  for_each_resource_collection!(all, |variant, map| {
    if let Some(levels) = levels_by_type.get(&variant) {
      for (resource_id, &level) in levels {
        if level < PermissionLevel::Read {
          continue;
        }
        let Some(resource) = map.get(resource_id) else {
          continue;
        };
        for tag in &resource.tags {
          tag_ids.insert(tag.as_str());
        }
      }
    }
  });
}

/// How long a cached readable tag list stays valid before being
/// recomputed (matches the `all_resources_cache` 15s refresh loop,
/// bounding any out-of-band permission or group edits).
const READABLE_TAGS_CACHE_TTL_MS: i64 = 15_000;

static READABLE_TAGS_CACHE_EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ReadableTagsCacheKey {
  Transparent,
  User(String),
}

#[derive(Clone)]
struct CachedReadableTags {
  epoch: u64,
  valid_until: i64,
  ids: Arc<Vec<ObjectId>>,
}

fn readable_tags_cache()
-> &'static CloneCache<ReadableTagsCacheKey, CachedReadableTags> {
  static CACHE: OnceLock<
    CloneCache<ReadableTagsCacheKey, CachedReadableTags>,
  > = OnceLock::new();
  CACHE.get_or_init(Default::default)
}

/// Invalidates all cached non-admin readable tag lists.
/// Call whenever resource tags, permissions, or user group
/// memberships change.
pub fn invalidate_readable_tags_cache() {
  READABLE_TAGS_CACHE_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// Invalidates the readable tags cache and drops stale or expired
/// entries. Called by [crate::resource::refresh_all_resources_cache]
/// after storing a new snapshot.
pub async fn refresh_readable_tags_cache() {
  let epoch =
    READABLE_TAGS_CACHE_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
  let now = komodo_timestamp();
  readable_tags_cache()
    .retain(|_, entry| {
      entry.epoch == epoch && entry.valid_until > now
    })
    .await;
}

async fn get_or_compute_readable_tag_ids<F>(
  cache: &CloneCache<ReadableTagsCacheKey, CachedReadableTags>,
  epoch_counter: &AtomicU64,
  key: ReadableTagsCacheKey,
  ttl_ms: i64,
  compute: impl FnOnce() -> F,
) -> anyhow::Result<Arc<Vec<ObjectId>>>
where
  F: Future<Output = anyhow::Result<Vec<ObjectId>>>,
{
  let epoch_before = epoch_counter.load(Ordering::SeqCst);
  let now = komodo_timestamp();
  if let Some(entry) = cache.get(&key).await
    && entry.epoch == epoch_before
    && entry.valid_until > now
  {
    return Ok(entry.ids);
  }

  let mut ids = compute().await?;
  ids.sort_unstable();
  ids.dedup();
  let ids = Arc::new(ids);

  let epoch_after = epoch_counter.load(Ordering::SeqCst);
  if epoch_after == epoch_before {
    cache
      .insert(
        key,
        CachedReadableTags {
          epoch: epoch_before,
          valid_until: komodo_timestamp() + ttl_ms,
          ids: ids.clone(),
        },
      )
      .await;
  }

  Ok(ids)
}

/// Sorted, deduplicated ObjectIds of the tags used on resources
/// `user` can read. Cached per user (or shared in `transparent_mode`)
/// and invalidated on resource cache refreshes and permission/group
/// mutations, avoiding repeated resource-cache scans and permissions
/// queries on frequent `ListTags` / `GetTag` requests.
pub async fn readable_tag_object_ids_for_user(
  user: &User,
) -> anyhow::Result<Arc<Vec<ObjectId>>> {
  let transparent_mode = core_config().transparent_mode;
  let key = if user.admin || transparent_mode {
    ReadableTagsCacheKey::Transparent
  } else {
    ReadableTagsCacheKey::User(user.id.clone())
  };
  get_or_compute_readable_tag_ids(
    readable_tags_cache(),
    &READABLE_TAGS_CACHE_EPOCH,
    key,
    READABLE_TAGS_CACHE_TTL_MS,
    || {
      compute_readable_tag_object_ids_for_user(user, transparent_mode)
    },
  )
  .await
}

async fn compute_readable_tag_object_ids_for_user(
  user: &User,
  transparent_mode: bool,
) -> anyhow::Result<Vec<ObjectId>> {
  let all = all_resources_cache().load_full();
  let mut tag_ids = HashSet::<&str>::new();

  if user.admin || transparent_mode {
    collect_unrestricted_tag_ids(
      &all,
      user,
      &[],
      transparent_mode,
      &mut tag_ids,
    );
  } else {
    let groups = get_user_user_groups(&user.id).await?;
    let needed_types = collect_unrestricted_tag_ids(
      &all,
      user,
      &groups,
      false,
      &mut tag_ids,
    );
    if !needed_types.is_empty() {
      let type_names = needed_types
        .iter()
        .map(ResourceTargetVariant::as_ref)
        .collect::<Vec<_>>();
      let permissions = find_collect(
        &db_client().permissions,
        doc! {
          "$or": user_target_query(&user.id, &groups)?,
          "resource_target.type": { "$in": type_names },
        },
        None,
      )
      .await
      .context("failed to query permissions on db")?;
      let levels_by_type = combine_read_levels_by_type(permissions);
      collect_permitted_tag_ids(&all, &levels_by_type, &mut tag_ids);
    }
  }

  Ok(
    tag_ids
      .into_iter()
      .filter_map(|id| ObjectId::from_str(id).ok())
      .collect(),
  )
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::permission::UserTarget;

  use super::*;

  fn row(
    user_target: UserTarget,
    stack: &str,
    level: PermissionLevel,
    specific: &[SpecificPermission],
  ) -> Permission {
    Permission {
      id: Default::default(),
      user_target,
      resource_target: ResourceTarget::Stack(stack.to_string()),
      level,
      specific: specific.iter().cloned().collect(),
    }
  }

  /// The readable ids come from the cached resources: a permission
  /// row, or the resource's own base permission, makes one readable.
  #[tokio::test]
  async fn readable_ids_are_checked_on_the_cached_resources() {
    let stack = |id: &str, base: PermissionLevel| Stack {
      id: id.to_string(),
      name: id.to_string(),
      base_permission: base.into(),
      ..Default::default()
    };
    let cached = HashMap::from(
      [
        stack("granted", PermissionLevel::None),
        stack("hidden", PermissionLevel::None),
        stack("public", PermissionLevel::Read),
      ]
      .map(|stack| (stack.id.clone(), stack)),
    );
    let mut permits = ListPermits::Fine(
      FineListPermits {
        required: PermissionLevel::Read.into(),
        base: PermissionLevel::None.into(),
        permission_by_resource_id: combine_permission_rows([row(
          UserTarget::User(String::from("alice")),
          "granted",
          PermissionLevel::Read,
          &[],
        )]),
        additional_specific_cache: Default::default(),
        user: User::default(),
      }
      .into(),
    );
    let mut ids =
      readable_ids::<Stack>(&mut permits, &cached).await.unwrap();
    ids.sort();
    assert_eq!(ids, ["granted", "public"]);
    // Unrestricted lists need no ids at all.
    let mut all = ListPermits::Unrestricted;
    assert_eq!(
      readable_ids::<Stack>(&mut all, &cached)
        .await
        .unwrap()
        .len(),
      3
    );
  }

  #[test]
  fn list_permissions_combine_every_row_of_a_resource() {
    let user = || UserTarget::User(String::from("alice"));
    let group = || UserTarget::UserGroup(String::from("everyone"));
    // Whichever row comes last, the highest level and all the
    // specifics of the user's own and group rows count.
    for rows in [
      vec![
        row(user(), "x", PermissionLevel::Execute, &[]),
        row(
          group(),
          "x",
          PermissionLevel::Read,
          &[SpecificPermission::Logs],
        ),
      ],
      vec![
        row(
          group(),
          "x",
          PermissionLevel::Read,
          &[SpecificPermission::Logs],
        ),
        row(user(), "x", PermissionLevel::Execute, &[]),
      ],
    ] {
      let combined = combine_permission_rows(rows);
      let x = &combined["x"];
      assert_eq!(x.level, PermissionLevel::Execute);
      assert!(x.specific.contains(&SpecificPermission::Logs));
    }

    // A None row of the user's own doesn't hide a group's Write.
    let combined = combine_permission_rows([
      row(group(), "y", PermissionLevel::Write, &[]),
      row(user(), "y", PermissionLevel::None, &[]),
      row(user(), "z", PermissionLevel::Read, &[]),
    ]);
    assert_eq!(combined["y"].level, PermissionLevel::Write);
    assert_eq!(combined["z"].level, PermissionLevel::Read);
    assert_eq!(combined.len(), 2);
  }

  #[test]
  fn readable_tag_collection_respects_permissions_and_skips_unneeded_types()
   {
    let stack =
      |id: &str, base: PermissionLevel, tags: &[&str]| Stack {
        id: id.to_string(),
        name: id.to_string(),
        base_permission: base.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
      };
    let server =
      |id: &str, base: PermissionLevel, tags: &[&str]| Server {
        id: id.to_string(),
        name: id.to_string(),
        base_permission: base.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
      };
    let build =
      |id: &str, base: PermissionLevel, tags: &[&str]| Build {
        id: id.to_string(),
        name: id.to_string(),
        base_permission: base.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        ..Default::default()
      };

    let all = AllResourcesById {
      stacks: HashMap::from([
        (
          "s-public".into(),
          stack("s-public", PermissionLevel::Read, &["t-public"]),
        ),
        (
          "s-granted".into(),
          stack(
            "s-granted",
            PermissionLevel::None,
            &["t-granted", "t-shared"],
          ),
        ),
        (
          "s-hidden".into(),
          stack("s-hidden", PermissionLevel::None, &["t-secret"]),
        ),
      ]),
      servers: HashMap::from([
        (
          "srv-group".into(),
          server("srv-group", PermissionLevel::None, &["t-group"]),
        ),
        (
          "srv-untagged".into(),
          server("srv-untagged", PermissionLevel::None, &[]),
        ),
      ]),
      builds: HashMap::from([(
        "b-dup".into(),
        // Only carries a tag already granted via s-public.
        build("b-dup", PermissionLevel::None, &["t-public"]),
      )]),
      ..Default::default()
    };

    let user = User {
      id: String::from("alice"),
      ..Default::default()
    };
    let groups = [UserGroup {
      id: String::from("g1"),
      all: [(
        ResourceTargetVariant::Server,
        PermissionLevel::Read.into(),
      )]
      .into_iter()
      .collect(),
      ..Default::default()
    }];

    let mut tag_ids = HashSet::new();
    let needed = collect_unrestricted_tag_ids(
      &all,
      &user,
      &groups,
      false,
      &mut tag_ids,
    );
    // Servers covered by group.all, Builds only had t-public (already seen).
    assert_eq!(needed, [ResourceTargetVariant::Stack]);
    assert_eq!(tag_ids, HashSet::from(["t-public", "t-group"]));

    let levels_by_type = combine_read_levels_by_type([
      row(
        UserTarget::User(String::from("alice")),
        "s-granted",
        PermissionLevel::Read,
        &[],
      ),
      row(
        UserTarget::User(String::from("alice")),
        "s-hidden",
        PermissionLevel::None,
        &[],
      ),
    ]);
    collect_permitted_tag_ids(&all, &levels_by_type, &mut tag_ids);
    assert_eq!(
      tag_ids,
      HashSet::from(["t-public", "t-group", "t-granted", "t-shared"])
    );

    // Transparent mode collects every tag (including t-secret) without needed types.
    let mut transparent_tags = HashSet::new();
    let needed_transparent = collect_unrestricted_tag_ids(
      &all,
      &user,
      &[],
      true,
      &mut transparent_tags,
    );
    assert!(needed_transparent.is_empty());
    assert!(transparent_tags.contains("t-secret"));
  }

  #[tokio::test]
  async fn readable_tag_cache_reuses_sorted_entries_and_honors_invalidation()
   {
    use std::sync::atomic::AtomicUsize;

    let cache = CloneCache::default();
    let epoch = AtomicU64::new(0);
    let calls = AtomicUsize::new(0);
    let id1 = ObjectId::from_str("6630f0c2a1b2c3d4e5f60719").unwrap();
    let id2 = ObjectId::from_str("6630f0c2a1b2c3d4e5f60718").unwrap();
    let key = ReadableTagsCacheKey::User(String::from("alice"));

    let load = || async {
      calls.fetch_add(1, Ordering::SeqCst);
      // Unsorted + duplicate to verify canonical sorting & dedup.
      Ok(vec![id1, id2, id1])
    };

    let first = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      15_000,
      load,
    )
    .await
    .unwrap();
    assert_eq!(first.as_slice(), &[id2, id1]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Second call hits cache without calling compute.
    let second = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      15_000,
      load,
    )
    .await
    .unwrap();
    assert_eq!(second.as_slice(), &[id2, id1]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Epoch bump invalidates entry and triggers recomputation.
    // Store with negative TTL so the next call sees it expired.
    epoch.fetch_add(1, Ordering::SeqCst);
    let third = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      -1,
      || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![id2])
      },
    )
    .await
    .unwrap();
    assert_eq!(third.as_slice(), &[id2]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Expired TTL recomputes even with the same epoch.
    let fourth = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      15_000,
      || async {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![id1])
      },
    )
    .await
    .unwrap();
    assert_eq!(fourth.as_slice(), &[id1]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Subsequent call hits fourth's fresh cache entry.
    let fifth = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      15_000,
      load,
    )
    .await
    .unwrap();
    assert_eq!(fifth.as_slice(), &[id1]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    // Concurrent invalidation during compute must not poison cache.
    epoch.fetch_add(1, Ordering::SeqCst);
    let sixth = get_or_compute_readable_tag_ids(
      &cache,
      &epoch,
      key.clone(),
      15_000,
      || async {
        calls.fetch_add(1, Ordering::SeqCst);
        epoch.fetch_add(1, Ordering::SeqCst);
        Ok(vec![])
      },
    )
    .await
    .unwrap();
    assert!(sixth.is_empty());
    let seventh = get_or_compute_readable_tag_ids(
      &cache, &epoch, key, 15_000, load,
    )
    .await
    .unwrap();
    assert_eq!(seventh.as_slice(), &[id2, id1]);
    assert_eq!(calls.load(Ordering::SeqCst), 5);
  }
}
