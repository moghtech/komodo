use std::{
  collections::{HashMap, HashSet},
  future::Future,
  str::FromStr,
};

use anyhow::{Context, anyhow};
use database::{
  bson::to_bson,
  encryption::FieldId,
  mungos::{
    by_id::{delete_one_by_id, update_one_by_id},
    find::find_collect,
    mongodb::{
      Collection,
      bson::{
        Document, RawDocument, RawDocumentBuf, doc, oid::ObjectId,
        to_document,
      },
      options::FindOptions,
    },
  },
};
use formatting::format_serror;
use futures_util::{TryStreamExt, future::join_all};
use indexmap::IndexSet;
use komodo_client::{
  api::read::ExportResourcesToToml,
  entities::{
    Operation, ResourceTarget, ResourceTargetVariant,
    komodo_timestamp,
    permission::{
      PermissionLevel, PermissionLevelAndSpecifics,
      SpecificPermission,
    },
    resource::{AddFilters, Resource, ResourceQuery},
    tag::Tag,
    to_general_name,
    update::Update,
    user::{User, system_user},
  },
  parsers::parse_string_list,
};
use mogh_error::AddStatusCodeError;
use partial_derive2::{Diff, MaybeNone, PartialDiff};
use reqwest::StatusCode;
use serde::{Serialize, de::DeserializeOwned};

use self::toml_export::{
  ExportSecrets, export_resources_toml_string,
};
use crate::{
  helpers::{
    create_permission, flatten_document,
    matcher::Matcher,
    query::{StateRuns, create_tag, get_tag, id_or_name_filter},
    status::{
      NotFound, NotFoundContext as _, bad_request, conflict,
      conflict_on_duplicate, is_duplicate_key, unmark_not_found,
    },
    update::{add_update, make_update},
  },
  permission::{get_check_permissions, list_resources_for_user},
  state::{db_client, deployment_status_cache, stack_status_cache},
  sync::include_resource_by_tags,
};

pub mod contents;
pub mod secrets;
pub mod toml_export;

mod action;
mod alerter;
mod build;
mod builder;
mod deployment;
mod git_source;
mod host;
mod procedure;
mod refresh;
mod repo;
mod server;
mod stack;
mod swarm;
mod sync;

pub use action::{
  ACTION_LAST_RUNS, set_action_state, spawn_action_state_refresh_loop,
};
pub use build::{
  detach_build_update, get_build_state, set_build_state,
  spawn_build_state_refresh_loop,
};
pub use deployment::setup_deployment_execution;
pub use procedure::{
  PROCEDURE_LAST_RUNS, refused_stage, set_procedure_state,
  spawn_procedure_state_refresh_loop,
};
pub use refresh::{
  get_on_host_periphery, refresh_all_resources_cache,
  refresh_build_cache, refresh_repo_cache, refresh_stack_cache,
  refresh_sync_pending, spawn_all_resources_cache_refresh_loop,
  spawn_resource_refresh_loop,
};
pub use repo::{
  detach_linked_repo, get_repo_state, set_repo_state,
  spawn_repo_state_refresh_loop,
};
pub use server::{
  ServerKeyRotation, key_rotation_lock, promote_pending_public_key,
  rotate_server_keys, update_server_public_key,
};

/// Every resource's [StateRuns]: the Updates which the resource
/// states and last run times are read from. Update pruning keeps
/// these ([crate::helpers::prune]).
pub const STATE_RUNS: [&StateRuns; 8] = [
  &build::BUILD_RUNS,
  &build::BUILD_CANCELS,
  &repo::REPO_RUNS,
  &repo::REPO_CANCELS,
  &action::ACTION_RUNS,
  &action::ACTION_LAST_RUNS,
  &procedure::PROCEDURE_RUNS,
  &procedure::PROCEDURE_LAST_RUNS,
];

/// Implement on each Komodo resource for common methods
/// A resource of type `T`, as the database and the caches hold it.
pub type CachedResource<T> = Resource<
  <T as KomodoResource>::Config,
  <T as KomodoResource>::Info,
>;

pub trait KomodoResource {
  type ListItem: Serialize + Send;
  type Config: Clone
    + Default
    + Send
    + Sync
    + Unpin
    + Serialize
    + DeserializeOwned
    + From<Self::PartialConfig>
    + PartialDiff<Self::PartialConfig, Self::ConfigDiff>
    + 'static;
  type PartialConfig: Clone
    + Default
    + From<Self::Config>
    + Serialize
    + MaybeNone;
  type ConfigDiff: Into<Self::PartialConfig>
    + Serialize
    + Diff
    + MaybeNone;
  type Info: Clone
    + Send
    + Sync
    + Unpin
    + Default
    + Serialize
    + DeserializeOwned
    + 'static;
  type QuerySpecifics: AddFilters + Default + std::fmt::Debug;

  fn resource_type() -> ResourceTargetVariant;
  fn resource_target(id: impl Into<String>) -> ResourceTarget;

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>;

  /// The resources of this type in the all resources cache
  /// ([crate::state::all_resources_cache]), reloaded after every
  /// write and every 15 s: to read many of them without the database.
  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &HashMap<String, Resource<Self::Config, Self::Info>>;

  async fn to_list_item(
    resource: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem;

  #[allow(clippy::ptr_arg)]
  async fn busy(id: &String) -> anyhow::Result<bool>;

  /// Some resource types have restrictions on the allowed formatting for names.
  /// Stacks, Builds, and Deployments all require names to be "docker compatible",
  /// which means all lowercase, and no spaces or dots.
  fn validated_name(name: &str) -> String {
    to_general_name(name)
  }

  /// These permissions go to the creator of the resource,
  /// and include full access to the resource.
  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    IndexSet::new()
  }

  /// For Stacks / Deployments, they should inherit specific
  /// permissions like `Logs`, `Inspect`, and `Terminal`
  /// from their attached Server.
  fn inherit_specific_permissions_from(
    _self: &Resource<Self::Config, Self::Info>,
  ) -> Option<ResourceTarget> {
    None
  }

  /// The secrets of the config which are stored encrypted,
  /// each with its encrypted field (for the associated data).
  /// See [secrets].
  fn config_secrets(
    _config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    Vec::new()
  }

  /// The secrets present (`Some`) in a partial config,
  /// as [KomodoResource::config_secrets].
  fn partial_config_secrets(
    _config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    Vec::new()
  }

  /// The file contents cached on the info which are stored
  /// encrypted, each with its encrypted field (for the associated
  /// data). See [contents].
  fn info_contents(
    _info: &mut Self::Info,
  ) -> Vec<(FieldId, &mut String)> {
    Vec::new()
  }

  /// The environments, secret args and file contents written in
  /// the UI on the config, which are stored encrypted, each with
  /// its encrypted field (for the associated data). Unlike the
  /// [KomodoResource::config_secrets], they are opened on every
  /// read, see [contents].
  fn config_contents(
    _config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    Vec::new()
  }

  /// The config contents present (`Some`) in a partial config,
  /// as [KomodoResource::config_contents].
  fn partial_config_contents(
    _config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    Vec::new()
  }

  // =======
  // CREATE
  // =======

  fn create_operation() -> Operation;

  fn user_can_create(user: &User) -> bool;

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()>;

  async fn default_info() -> anyhow::Result<Self::Info> {
    Ok(Default::default())
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()>;

  // =======
  // UPDATE
  // =======

  fn update_operation() -> Operation;

  async fn validate_update_config(
    id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()>;

  /// Should be overridden for enum configs, eg Alerter, Builder, ...
  fn update_document(
    _original: Resource<Self::Config, Self::Info>,
    config: Self::PartialConfig,
  ) -> Result<Document, database::mungos::mongodb::bson::ser::Error>
  {
    to_document(&config)
  }

  /// Run any required task after resource updated in database but
  /// before the request resolves.
  async fn post_update(
    updated: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()>;

  // =======
  // RENAME
  // =======

  fn rename_operation() -> Operation;

  // =======
  // DELETE
  // =======

  fn delete_operation() -> Operation;

  /// Clean up all links to this resource before deleting it.
  async fn pre_delete(
    resource: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()>;

  /// Run any required task after resource deleted from database but
  /// before the request resolves.
  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()>;
}

tokio::task_local! {
  /// Set (see [with_deferred_cache_refresh]) around a bulk writer's
  /// writes, eg. one RunSync pass.
  static DEFERRED_CACHE_REFRESH: ();
}

/// Runs `writes` with the all resources cache reload which each
/// create / update / rename / delete otherwise ends with deferred, and
/// reloads the cache once after them. A bulk writer such as RunSync
/// writes resources one by one, and a full reload of every resource
/// collection per write made it quadratic in the number of resources.
/// The single writes resolve the names they need from the database,
/// so they don't depend on the cache being fresh in between.
pub async fn with_deferred_cache_refresh<F: Future>(
  writes: F,
) -> F::Output {
  let res = DEFERRED_CACHE_REFRESH.scope((), writes).await;
  refresh_all_resources_cache().await;
  res
}

/// Ends a single resource write: reloads the all resources cache,
/// unless a bulk writer deferred it.
async fn refresh_cache_after_write() {
  if !cache_refresh_deferred() {
    refresh_all_resources_cache().await;
  }
}

/// Whether the current task runs inside [with_deferred_cache_refresh].
fn cache_refresh_deferred() -> bool {
  DEFERRED_CACHE_REFRESH.try_with(|_| ()).is_ok()
}

// Methods

// ======
// GET
// ======

/// The resource the request names by its id or name: `404` when
/// there is none, `400` for an empty name / id (which names nothing).
/// Its config contents are opened ([contents::open_config]), as in
/// every resource the functions here hand out.
pub async fn get<T: KomodoResource>(
  id_or_name: &str,
) -> anyhow::Result<Resource<T::Config, T::Info>> {
  if id_or_name.is_empty() {
    return Err(bad_request(empty_name_or_id::<T>()));
  }
  let mut resource = T::coll()
    .find_one(id_or_name_filter(id_or_name))
    .await
    .context("Failed to query db for resource")?
    .with_not_found_context(|| {
      format!(
        "Did not find any {} matching {id_or_name}",
        T::resource_type()
      )
    })?;
  contents::open_config::<T>(&resource.id, &mut resource.config);
  Ok(resource)
}

/// [get] for an id stored on another resource, eg. a Stack's
/// `linked_repo`, rather than one the request names: a missing one
/// is no `404` ([unmark_not_found]), an empty one no `400`.
pub async fn get_stored<T: KomodoResource>(
  id: &str,
) -> anyhow::Result<Resource<T::Config, T::Info>> {
  if id.is_empty() {
    return Err(anyhow!(empty_name_or_id::<T>()));
  }
  get::<T>(id).await.map_err(unmark_not_found)
}

fn empty_name_or_id<T: KomodoResource>() -> String {
  format!("Cannot find {} with empty name / id", T::resource_type())
}

// ======
// LIST
// ======

/// Get full resource list with no permissions check.
pub async fn list_all_resources<T: KomodoResource>(
  filters: impl Into<Option<Document>>,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>> {
  let options = FindOptions::builder()
    .sort(doc! { "name": 1 })
    .limit(limit)
    .skip(skip);
  let mut resources =
    find_collect(T::coll(), filters, options.build())
      .await
      .with_context(|| {
        format!("Failed to pull {}s from mongo", T::resource_type())
      })?;
  contents::open_config_list::<T>(&mut resources);
  Ok(resources)
}

pub struct ListItemsQueryOptions<T: KomodoResource> {
  pub limit: u64,
  pub page: u64,
  pub sort_desc: bool,
  pub sort_by: ListItemSort<T::ListItem>,
}

/// List item pagination for the `List<Resource>` apis, driving the
/// mongo cursor directly instead of collecting the full resource
/// list in memory. Each resource pulled from the cursor is checked
/// against the user permissions and converted to its list item, and
/// `filter` is applied before the item counts toward `limit` / `page`.
/// This is required because some list item fields (eg. state,
/// update available) are computed from in-memory caches rather than
/// stored on the database, so they cannot be part of the db query.
/// Stops pulling from the cursor as soon as the page is full.
pub async fn list_items_for_user<T: KomodoResource>(
  mut query: ResourceQuery<T::QuerySpecifics>,
  ListItemsQueryOptions {
    limit,
    page,
    sort_desc,
    sort_by,
  }: ListItemsQueryOptions<T>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
  all_tags: &[Tag],
  filter: impl Fn(&T::ListItem) -> bool,
) -> anyhow::Result<Vec<T::ListItem>> {
  validate_resource_query_tags(&mut query, all_tags)?;
  let mut filters = Document::new();
  query.add_filters(&mut filters);

  let mut permits =
    crate::permission::load_list_permits::<T>(user, permission)
      .await?;

  let direction = if sort_desc { -1 } else { 1 };
  let sort = match &sort_by {
    ListItemSort::Name => doc! { "name": direction },
    // Db field sorts use ascending name as the secondary sort.
    ListItemSort::DbField(field) => {
      doc! { *field: direction, "name": 1 }
    }
    // In-memory sorts pull items in ascending name db order,
    // keeping name as the stable tiebreak for equal sort keys.
    ListItemSort::InMemory(_) => doc! { "name": 1 },
  };

  let mut cursor =
    T::coll().find(filters).sort(sort).await.with_context(|| {
      format!("Failed to query db for {}s", T::resource_type())
    })?;

  let skip = page.saturating_mul(limit) as usize;
  let take = if limit == 0 {
    usize::MAX
  } else {
    limit as usize
  };
  let mut items = Vec::new();

  if let ListItemSort::InMemory(compare) = sort_by {
    // The sort can only be applied after all matching items
    // are collected, so pagination also happens after the sort.
    while let Some(mut resource) = cursor
      .try_next()
      .await
      .context("Failed to pull next resource from db cursor")?
    {
      if !permits.permitted::<T>(&resource).await? {
        continue;
      }
      contents::open_config::<T>(&resource.id, &mut resource.config);
      let item = T::to_list_item(resource).await;
      if !filter(&item) {
        continue;
      }
      items.push(item);
    }
    // Stable sort keeps equal sort keys in ascending
    // name order for both directions.
    if sort_desc {
      items.sort_by(|a, b| compare(b, a));
    } else {
      items.sort_by(|a, b| compare(a, b));
    }
    Ok(items.into_iter().skip(skip).take(take).collect())
  } else {
    let mut skipped = 0;
    while let Some(mut resource) = cursor
      .try_next()
      .await
      .context("Failed to pull next resource from db cursor")?
    {
      if !permits.permitted::<T>(&resource).await? {
        continue;
      }
      contents::open_config::<T>(&resource.id, &mut resource.config);
      let item = T::to_list_item(resource).await;
      if !filter(&item) {
        continue;
      }
      if skipped < skip {
        skipped += 1;
        continue;
      }
      items.push(item);
      if take != usize::MAX && items.len() >= take {
        break;
      }
    }
    Ok(items)
  }
}

/// How the `List<Resource>` apis sort the list items.
pub enum ListItemSort<I> {
  /// Sort by name at the db level. Default.
  Name,
  /// Sort on a db stored field, keeping db level sort
  /// and streaming pagination. Only usable when the db field
  /// exactly matches the displayed list item field.
  DbField(&'static str),
  /// Compare list items in memory, required for fields computed
  /// from the in memory caches (eg. state), or which diverge
  /// from the db field (eg. linked repo sources).
  /// Collects all matching items before applying pagination.
  InMemory(InMemoryListItemSortFn<I>),
}

pub type InMemoryListItemSortFn<I> =
  Box<dyn Fn(&I, &I) -> std::cmp::Ordering + Send>;

pub async fn list_for_user<T: KomodoResource>(
  mut query: ResourceQuery<T::QuerySpecifics>,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
  all_tags: &[Tag],
) -> anyhow::Result<Vec<T::ListItem>> {
  validate_resource_query_tags(&mut query, all_tags)?;
  let mut filters = Document::new();
  query.add_filters(&mut filters);
  list_for_user_using_document::<T>(
    filters, limit, skip, user, permission,
  )
  .await
}

pub async fn list_for_user_using_document<T: KomodoResource>(
  filters: Document,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
) -> anyhow::Result<Vec<T::ListItem>> {
  let list = list_resources_for_user::<T>(
    filters, limit, skip, user, permission,
  )
  .await?
  .into_iter()
  .map(|resource| T::to_list_item(resource));
  Ok(join_all(list).await)
}

/// Lists full resource matching wildcard syntax,
/// or regex if wrapped with "\\"
///
/// ## Example
/// ```
/// let items = list_full_for_user_using_match_string::<Build>("foo-*", Default::default(), user, all_tags).await?;
/// let items = list_full_for_user_using_match_string::<Build>("\\^foo-.*$\\", Default::default(), user, all_tags).await?;
/// ```
pub async fn list_full_for_user_using_pattern<T: KomodoResource>(
  pattern: &str,
  query: ResourceQuery<T::QuerySpecifics>,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
  user: &User,
  permission: PermissionLevelAndSpecifics,
  all_tags: &[Tag],
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>> {
  let resources = list_full_for_user::<T>(
    query, limit, skip, user, permission, all_tags,
  )
  .await?;

  let patterns = parse_string_list(pattern);
  let mut names = HashSet::<String>::new();

  for pattern in &patterns {
    let matcher = Matcher::new(pattern)?;
    names.extend(
      resources
        .iter()
        .filter(|resource| matcher.is_match(&resource.name))
        .map(|resource| resource.name.clone()),
    );
  }

  Ok(
    resources
      .into_iter()
      .filter(|resource| names.contains(resource.name.as_str()))
      .collect(),
  )
}

/// Same as [list_full_for_user], but applies an additional in-memory
/// `filter` (eg. by state computed from the in memory caches), with
/// limit / page applied after the filter. Required because such
/// filters cannot be expressed in the db level query.
///
/// `filter` receives each resource by value, and returns
/// `Some(resource)` to keep it in the results, or `None` to drop it.
pub async fn list_full_for_user_filtered<T: KomodoResource, F>(
  mut query: ResourceQuery<T::QuerySpecifics>,
  limit: u64,
  page: u64,
  user: &User,
  permission: PermissionLevelAndSpecifics,
  all_tags: &[Tag],
  filter: impl Fn(Resource<T::Config, T::Info>) -> F,
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>>
where
  F: Future<Output = Option<Resource<T::Config, T::Info>>> + Send,
{
  validate_resource_query_tags(&mut query, all_tags)?;
  let mut filters = Document::new();
  query.add_filters(&mut filters);
  let mut permits =
    crate::permission::load_list_permits::<T>(user, permission)
      .await?;
  crate::permission::list_resources_with_permits::<T, _>(
    &mut permits,
    Some(filters),
    Some(limit as i64),
    Some(page.saturating_mul(limit)),
    filter,
  )
  .await
}

pub async fn list_full_for_user<T: KomodoResource>(
  mut query: ResourceQuery<T::QuerySpecifics>,
  limit: impl Into<Option<i64>>,
  skip: impl Into<Option<u64>>,
  user: &User,
  permissions: PermissionLevelAndSpecifics,
  all_tags: &[Tag],
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>> {
  validate_resource_query_tags(&mut query, all_tags)?;
  let mut filters = Document::new();
  query.add_filters(&mut filters);
  list_resources_for_user::<T>(
    filters,
    limit,
    skip,
    user,
    permissions,
  )
  .await
}

pub type IdResourceMap<T> = HashMap<
  String,
  Resource<
    <T as KomodoResource>::Config,
    <T as KomodoResource>::Info,
  >,
>;

pub async fn get_id_to_resource_map<T: KomodoResource>(
  id_to_tags: &HashMap<String, Tag>,
  match_tags: &[String],
) -> anyhow::Result<IdResourceMap<T>> {
  let res = list_all_resources_skipping_invalid::<T>(None)
    .await?
    .into_iter()
    .filter(|resource| {
      include_resource_by_tags(&resource.tags, id_to_tags, match_tags)
    })
    .map(|r| (r.id.clone(), r))
    .collect();
  Ok(res)
}

/// Every resource of the type matching `filter`, for the background
/// loops which go through a whole collection (monitoring, alert
/// sends, the all resources cache, the refresh polling). A document
/// which fails to deserialize (hand edited, or written by a newer
/// Core before a downgrade) is logged and skipped: failing the whole
/// read would stop the loop for every resource of the type, on every
/// tick.
pub async fn list_all_resources_skipping_invalid<
  T: KomodoResource,
>(
  filter: impl Into<Option<Document>>,
) -> anyhow::Result<Vec<Resource<T::Config, T::Info>>> {
  let mut resources =
    find_skipping_invalid::<T, _>(filter, None).await?;
  contents::open_config_list::<T>(&mut resources);
  Ok(resources)
}

/// [list_all_resources_skipping_invalid], each resource read as `D`
/// with the `projection`: the fields `D` reads (eg. what the status
/// refresh needs of a Stack, not its compose files). Reads the
/// documents as stored: a projection must leave out the encrypted
/// config contents ([contents]), which aren't opened here.
pub async fn find_skipping_invalid<
  T: KomodoResource,
  D: DeserializeOwned,
>(
  filter: impl Into<Option<Document>>,
  projection: impl Into<Option<Document>>,
) -> anyhow::Result<Vec<D>> {
  let mut cursor = T::coll()
    .clone_with_type::<RawDocumentBuf>()
    .find(filter.into().unwrap_or_default())
    .with_options(
      FindOptions::builder().projection(projection.into()).build(),
    )
    .await
    .with_context(|| {
      format!("Failed to query {}s on db", T::resource_type())
    })?;
  let mut resources = Vec::new();
  while let Some(document) =
    cursor.try_next().await.with_context(|| {
      format!("Failed to read {}s from db", T::resource_type())
    })?
  {
    if let Some(resource) =
      deserialize_or_skip(&document, T::resource_type().as_ref())
    {
      resources.push(resource);
    }
  }
  Ok(resources)
}

/// The document, or None with an error log naming it when it fails to
/// deserialize. See [list_all_resources_skipping_invalid].
fn deserialize_or_skip<T: DeserializeOwned>(
  document: &RawDocument,
  what: &str,
) -> Option<T> {
  match database::bson::from_slice(document.as_bytes()) {
    Ok(resource) => Some(resource),
    Err(e) => {
      let id = document
        .get_object_id("_id")
        .map(|id| id.to_hex())
        .unwrap_or_default();
      error!(
        "Skipping {what} {id}, which failed to deserialize. Fix or remove it on the database | {e:#}"
      );
      None
    }
  }
}

// =======
// CREATE
// =======

pub async fn create<T: KomodoResource>(
  name: &str,
  mut config: T::PartialConfig,
  info: Option<T::Info>,
  user: &User,
) -> mogh_error::Result<Resource<T::Config, T::Info>> {
  if !T::user_can_create(user) {
    return Err(
      anyhow!(
        "User does not have permissions to create {}.",
        T::resource_type()
      )
      .status_code(StatusCode::FORBIDDEN),
    );
  }

  if name.is_empty() {
    return Err(
      anyhow!("Must provide non-empty name for resource")
        .status_code(StatusCode::BAD_REQUEST),
    );
  }

  let name = T::validated_name(name);

  check_new_name(&name)
    .map_err(|e| e.status_code(StatusCode::BAD_REQUEST))?;

  // Ensure an existing resource with same name doesn't already exist
  // The database indexing also ensures this but doesn't give a good error message.
  if T::coll()
    .find_one(doc! { "name": &name })
    .await
    .context(
      "Failed to check existing resources for duplicate name check",
    )?
    .is_some()
  {
    return Err(
      anyhow!("Resource with name '{}' already exists", name)
        .status_code(StatusCode::CONFLICT),
    );
  }

  let start_ts = komodo_timestamp();

  // Redacted secrets (eg. from a copied or exported config)
  // carry no value to create with.
  secrets::clear_redacted_partial::<T>(&mut config);

  T::validate_create_config(&mut config, user).await?;

  let mut resource = Resource::<T::Config, T::Info> {
    // Generated up front: the secrets are
    // encrypted with it as associated data.
    id: ObjectId::new().to_hex(),
    name,
    description: Default::default(),
    template: Default::default(),
    tags: Default::default(),
    config: config.into(),
    info: if let Some(info) = info {
      info
    } else {
      T::default_info().await?
    },
    base_permission: PermissionLevel::None.into(),
    updated_at: start_ts,
  };

  secrets::seal_config::<T>(&resource.id, &mut resource.config)?;
  contents::seal_config::<T>(&resource.id, &mut resource.config)?;

  T::coll()
    .insert_one(&resource)
    .await
    // Taken by a create racing this one, since the check above.
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!(
          "Resource with name '{}' already exists",
          resource.name
        )
      })
    })
    .with_context(|| {
      format!("Failed to add {} to db", T::resource_type())
    })?;

  let resource_id = resource.id;
  let mut resource = get::<T>(&resource_id).await?;
  let target = resource_target::<T>(resource_id);

  create_permission(
    user,
    target.clone(),
    PermissionLevel::Write,
    T::creator_specific_permissions(),
  )
  .await;

  let mut update = make_update(target, T::create_operation(), user);
  update.start_ts = start_ts;
  update.push_simple_log(
    &format!("Create {}", T::resource_type()),
    format!(
      "Created {}\nid: {}\nname: {}",
      T::resource_type(),
      resource.id,
      resource.name
    ),
  );
  let mut logged_config = resource.config.clone();
  secrets::redact_config::<T>(&mut logged_config);
  crate::sync::mask::mask_config_file_contents_for_log(
    &mut logged_config,
  )
  .await;
  update.push_simple_log(
    "Config",
    serde_json::to_string_pretty(&logged_config)
      .context("Failed to serialize resource config to JSON")?,
  );

  T::post_create(&resource, &mut update).await?;

  refresh_cache_after_write().await;

  update.finalize();
  add_update(update).await?;

  // The creator has write permissions.
  secrets::open_or_redact_config::<T>(
    &resource.id,
    &mut resource.config,
    true,
  );

  Ok(resource)
}

// =======
// UPDATE
// =======

pub async fn update<T: KomodoResource>(
  id_or_name: &str,
  mut config: T::PartialConfig,
  user: &User,
) -> anyhow::Result<Resource<T::Config, T::Info>> {
  let resource = get_check_permissions::<T>(
    id_or_name,
    user,
    PermissionLevel::Write.into(),
  )
  .await?;

  if T::busy(&resource.id).await? {
    return Err(busy::<T>());
  }

  // The current config with its secrets decrypted (the config
  // contents already are), for the diff and to restore redacted
  // secrets from.
  let mut current = resource.config.clone();
  secrets::open_config::<T>(&resource.id, &mut current);
  secrets::restore_redacted_partial::<T>(&mut config, &current);

  T::validate_update_config(&resource.id, &mut config, user).await?;

  // Gets a diff object.
  let diff = current.partial_diff(config);

  if diff.is_none() {
    let mut resource = resource;
    secrets::open_or_redact_config::<T>(
      &resource.id,
      &mut resource.config,
      true,
    );
    return Ok(resource);
  }

  // Leave this Result unhandled for now
  let prev_toml = export_resource_toml::<T>(&resource.id)
    .await
    .context("Failed to export resource toml before update");

  // This minimizes the update against the existing config
  let mut config: T::PartialConfig = diff.into();

  // The redacted tomls don't show secret changes.
  let secrets_updated =
    secrets::changed_secrets::<T>(&mut config, &current);
  drop(current);

  let id = resource.id.clone();
  let resource_id = id.clone();

  secrets::seal_partial_config::<T>(&id, &mut config)?;
  contents::seal_partial_config::<T>(&id, &mut config)?;

  let config_doc = T::update_document(resource, config)
    .context("failed to serialize config to bson document")?;

  let update_doc = flatten_document(doc! { "config": config_doc });

  update_one_by_id(T::coll(), &id, doc! { "$set": update_doc }, None)
    .await
    .context("failed to update resource on database")?;

  let curr_toml = export_resource_toml::<T>(&id)
    .await
    .context("Failed to export resource toml after update");

  let mut update = make_update(
    resource_target::<T>(id),
    T::update_operation(),
    user,
  );

  match prev_toml {
    Ok(toml) => update.prev_toml = toml,
    Err(e) => update
      // These logs are pushed with success == true, so user still knows the update was succesful.
      .push_simple_log("Failed export", format_serror(&e.into())),
  }
  match curr_toml {
    Ok(toml) => update.current_toml = toml,
    Err(e) => update
      // These logs are pushed with success == true, so user still knows the update was succesful.
      .push_simple_log("Failed export", format_serror(&e.into())),
  }
  if !secrets_updated.is_empty() {
    update
      .push_simple_log("Secrets updated", secrets_updated.join(", "));
  }

  // By the id checked above: by the name again, a rename meanwhile
  // (another resource now named it) would hand out that one's config,
  // its secrets opened below.
  let mut updated = get::<T>(&resource_id).await?;

  T::post_update(&updated, &mut update).await?;

  refresh_cache_after_write().await;

  update.finalize();
  add_update(update).await?;

  // The updater has write permissions.
  secrets::open_or_redact_config::<T>(
    &updated.id,
    &mut updated.config,
    true,
  );
  contents::open_info::<T>(&updated.id, &mut updated.info);

  Ok(updated)
}

/// The resource exported to toml with its secrets redacted,
/// for the update logs.
async fn export_resource_toml<T: KomodoResource>(
  id: &str,
) -> anyhow::Result<String> {
  export_resources_toml_string(
    ExportResourcesToToml {
      targets: vec![T::resource_target(id)],
      ..Default::default()
    },
    system_user(),
    ExportSecrets::Redact,
  )
  .await
}

fn resource_target<T: KomodoResource>(id: String) -> ResourceTarget {
  match T::resource_type() {
    ResourceTargetVariant::System => ResourceTarget::System(id),
    ResourceTargetVariant::Swarm => ResourceTarget::Swarm(id),
    ResourceTargetVariant::Server => ResourceTarget::Server(id),
    ResourceTargetVariant::Stack => ResourceTarget::Stack(id),
    ResourceTargetVariant::Deployment => {
      ResourceTarget::Deployment(id)
    }
    ResourceTargetVariant::Build => ResourceTarget::Build(id),
    ResourceTargetVariant::Repo => ResourceTarget::Repo(id),
    ResourceTargetVariant::Procedure => ResourceTarget::Procedure(id),
    ResourceTargetVariant::Action => ResourceTarget::Action(id),
    ResourceTargetVariant::ResourceSync => {
      ResourceTarget::ResourceSync(id)
    }
    ResourceTargetVariant::Builder => ResourceTarget::Builder(id),
    ResourceTargetVariant::Alerter => ResourceTarget::Alerter(id),
  }
}

pub struct ResourceMetaUpdate {
  pub description: Option<String>,
  pub template: Option<bool>,
  pub tags: Option<Vec<String>>,
}

impl ResourceMetaUpdate {
  pub fn is_none(&self) -> bool {
    self.description.is_none()
      && self.template.is_none()
      && self.tags.is_none()
  }
}

pub async fn update_meta<T: KomodoResource>(
  id_or_name: &str,
  meta: ResourceMetaUpdate,
  user: &User,
) -> anyhow::Result<()> {
  let resource = get_check_permissions::<T>(
    id_or_name,
    user,
    PermissionLevel::Write.into(),
  )
  .await?;
  // Nothing to write, nor to reload the cache for.
  if meta.is_none() {
    return Ok(());
  }
  let tags = match &meta.tags {
    Some(tags) => Some(resolve_tag_ids(tags, user).await?),
    None => None,
  };
  let set = meta_set(meta.description, meta.template, tags);
  // By the id of the resource the permission was checked on, so a
  // rename meanwhile can't move the write to another resource.
  T::coll()
    .update_one(
      doc! { "_id": ObjectId::from_str(&resource.id)? },
      doc! { "$set": set },
    )
    .await?;
  // No all resources cache reload: its readers go by the names,
  // ids and configs, never the description, template or tags.
  Ok(())
}

/// The `$set` of a meta update with the tags resolved to ids.
fn meta_set(
  description: Option<String>,
  template: Option<bool>,
  tag_ids: Option<Vec<String>>,
) -> Document {
  let mut set = Document::new();
  if let Some(description) = description {
    set.insert("description", description);
  }
  if let Some(template) = template {
    set.insert("template", template);
  }
  if let Some(tag_ids) = tag_ids {
    set.insert("tags", tag_ids);
  }
  set
}

/// The ids of the tags given by id or name, creating the ones which
/// don't exist yet. Fails, with the first error (eg. a non admin may
/// not create tags while `disable_non_admin_create` is set, `403`),
/// rather than tagging the resource with the others and answering
/// success.
async fn resolve_tag_ids(
  tags: &[String],
  user: &User,
) -> anyhow::Result<Vec<String>> {
  let mut unique = HashSet::new();
  let tags = tags
    .iter()
    .filter(|tag| unique.insert(tag.as_str()))
    .collect::<Vec<_>>();
  join_all(tags.into_iter().map(|tag| async move {
    match get_tag(tag).await {
      Ok(tag) => Ok(tag.id),
      Err(e) if e.downcast_ref::<NotFound>().is_some() => {
        match create_tag(tag.clone(), None, user).await {
          Ok(tag) => Ok(tag.id),
          // Created by another request meanwhile.
          Err(e) => {
            get_tag(tag).await.map(|tag| tag.id).map_err(|_| e)
          }
        }
      }
      Err(e) => Err(e),
    }
    .with_context(|| format!("Failed to add tag '{tag}'"))
  }))
  .await
  .into_iter()
  .collect()
}

/// Replaces the whole `info` document.
///
/// Only use this when every field of `info` was computed by the caller.
/// If some fields are carried over from an earlier read of the resource,
/// use [update_info_fields] so a concurrent writer of those fields
/// is not clobbered with a stale snapshot.
pub async fn update_info<T: KomodoResource>(
  id_or_name: &str,
  info: &T::Info,
) -> anyhow::Result<()> {
  let info = to_bson(info)
    .context("Failed to serialize resource info to BSON")?;
  T::coll()
    .update_one(
      id_or_name_filter(id_or_name),
      doc! { "$set": { "info": info } },
    )
    .await
    .context("Failed to update resource info on database")?;
  Ok(())
}

/// Writes only the given `fields` of `info`, as `info.<field>` paths.
///
/// The cache refreshers read the resource, do seconds of network I/O,
/// and then write back what they computed. Writing the whole `info`
/// document there would overwrite the fields an execution finished
/// in the meantime (`deployed_*`, `built_*`, `last_*`) with the
/// snapshot read before the I/O started.
pub async fn update_info_fields<T: KomodoResource>(
  id_or_name: &str,
  info: &T::Info,
  fields: &[&str],
) -> anyhow::Result<()> {
  let update = partial_info_update(info, fields)?;
  T::coll()
    .update_one(id_or_name_filter(id_or_name), update)
    .await
    .context("Failed to update resource info on database")?;
  Ok(())
}

/// [update_info_fields] for the cache refreshers, which recompute
/// the same info every poll: writes only the `fields` whose value
/// differs from `previous` (the info read before computing `info`),
/// and nothing when none do. Rewriting unchanged fields (eg. whole
/// compose files) every poll is a constant write load on Postgres
/// based databases (FerretDB, DocumentDB).
pub async fn update_changed_info_fields<T: KomodoResource>(
  id_or_name: &str,
  previous: &T::Info,
  info: &T::Info,
  fields: &[&str],
) -> anyhow::Result<()> {
  let changed = changed_info_fields(previous, info, fields)?;
  if changed.is_empty() {
    return Ok(());
  }
  update_info_fields::<T>(id_or_name, info, &changed).await
}

/// The `fields` whose serialized value differs
/// between `previous` and `info`.
pub fn changed_info_fields<'a, I: Serialize>(
  previous: &I,
  info: &I,
  fields: &[&'a str],
) -> anyhow::Result<Vec<&'a str>> {
  let previous = to_document(previous)
    .context("Failed to serialize resource info to BSON")?;
  let info = to_document(info)
    .context("Failed to serialize resource info to BSON")?;
  Ok(
    fields
      .iter()
      .copied()
      .filter(|field| previous.get(field) != info.get(field))
      .collect(),
  )
}

/// Builds the update document for [update_info_fields]:
/// `$set` for every requested field present in the serialized `info`,
/// `$unset` for requested fields the serializer omitted.
pub fn partial_info_update<I: Serialize>(
  info: &I,
  fields: &[&str],
) -> anyhow::Result<Document> {
  let mut info = to_document(info)
    .context("Failed to serialize resource info to BSON")?;
  let mut set = Document::new();
  let mut unset = Document::new();
  for field in fields {
    match info.remove(field) {
      Some(value) => set.insert(format!("info.{field}"), value),
      None => unset.insert(format!("info.{field}"), ""),
    };
  }
  let mut update = Document::new();
  if !set.is_empty() {
    update.insert("$set", set);
  }
  if !unset.is_empty() {
    update.insert("$unset", unset);
  }
  Ok(update)
}

pub async fn remove_tag_from_all<T: KomodoResource>(
  tag_id: &str,
) -> anyhow::Result<()> {
  T::coll()
    .update_many(
      doc! { "tags": tag_id },
      doc! { "$pull": { "tags": tag_id } },
    )
    .await
    .context("Failed to remove tag from resources")?;
  Ok(())
}

// =======
// RENAME
// =======

pub async fn rename<T: KomodoResource>(
  id_or_name: &str,
  name: &str,
  user: &User,
) -> anyhow::Result<Update> {
  let resource = get_check_permissions::<T>(
    id_or_name,
    user,
    PermissionLevel::Write.into(),
  )
  .await?;

  let mut update = make_update(
    resource_target::<T>(resource.id.clone()),
    T::rename_operation(),
    user,
  );

  let name = T::validated_name(name);
  check_new_name(&name)?;

  let id = ObjectId::from_str(&resource.id)?;
  let taken = || {
    conflict(format!(
      "{} with name '{name}' already exists",
      T::resource_type()
    ))
  };
  // Like create: the unique index refuses a taken name too,
  // but with the index error.
  if T::coll()
    .find_one(doc! { "name": &name, "_id": { "$ne": id } })
    .await
    .context(
      "Failed to check existing resources for duplicate name check",
    )?
    .is_some()
  {
    return Err(taken());
  }

  T::coll()
    .update_one(
      doc! { "_id": id },
      doc! { "$set": { "name": &name, "updated_at": komodo_timestamp() } },
    )
    .await
    .map_err(|e| {
      // Taken meanwhile.
      if is_duplicate_key(&e) {
        taken()
      } else {
        anyhow::Error::from(e).context(format!(
          "Failed to update {} on db",
          T::resource_type()
        ))
      }
    })?;

  update.push_simple_log(
    &format!("Rename {}", T::resource_type()),
    format!(
      "Renamed {ty} {id} from {prev_name} to {name}",
      ty = T::resource_type(),
      id = resource.id,
      prev_name = resource.name
    ),
  );

  refresh_cache_after_write().await;

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

/// The error of a write refused as the resource is busy: an action
/// Komodo runs on it is in progress (eg. a deploy). `409`, a retry
/// once it finishes goes through.
fn busy<T: KomodoResource>() -> anyhow::Error {
  conflict(format!(
    "{} busy: an action on it is in progress, try again once it finishes",
    T::resource_type()
  ))
}

/// The name a resource is created or renamed with, after
/// [KomodoResource::validated_name], can't be empty (eg. only spaces),
/// or a valid ObjectId: the id or name lookups would take it for an id.
pub fn check_new_name(name: &str) -> anyhow::Result<()> {
  if name.is_empty() {
    return Err(bad_request(
      "Must provide non-empty name for resource",
    ));
  }
  if ObjectId::from_str(name).is_ok() {
    return Err(bad_request(
      "Valid ObjectIds cannot be used as names",
    ));
  }
  Ok(())
}

// =======
// DELETE
// =======

pub async fn delete<T: KomodoResource>(
  id_or_name: &str,
  user: &User,
) -> anyhow::Result<Resource<T::Config, T::Info>> {
  let resource = get_check_permissions::<T>(
    id_or_name,
    user,
    PermissionLevel::Write.into(),
  )
  .await?;

  if T::busy(&resource.id).await? {
    return Err(busy::<T>());
  }

  let target = resource_target::<T>(resource.id.clone());
  let toml = export_resources_toml_string(
    ExportResourcesToToml {
      targets: vec![target.clone()],
      ..Default::default()
    },
    user,
    ExportSecrets::Redact,
  )
  .await?;

  let mut update =
    make_update(target.clone(), T::delete_operation(), user);

  T::pre_delete(&resource, &mut update).await?;

  delete_one_by_id(T::coll(), &resource.id, None)
    .await
    .with_context(|| {
      format!("Failed to delete {} from database", T::resource_type())
    })?;

  // Only once the resource is gone: should the delete fail, the users
  // keep their permissions on the resource, to see it and try again.
  delete_all_permissions_on_resource(target.clone()).await;
  remove_from_recently_viewed(target.clone()).await;

  update.push_simple_log(
    &format!("Delete {}", T::resource_type()),
    format!("Deleted {} {}", T::resource_type(), resource.name),
  );
  update.push_simple_log("Deleted Toml", toml);

  tokio::join!(
    async {
      if let Err(e) = T::post_delete(&resource, &mut update).await {
        update
          .push_error_log("Post delete", format_serror(&e.into()));
      }
    },
    delete_from_alerters::<T>(&resource.id)
  );

  refresh_cache_after_write().await;

  update.finalize();
  add_update(update).await?;

  // The deleter has write permissions.
  let mut resource = resource;
  secrets::open_or_redact_config::<T>(
    &resource.id,
    &mut resource.config,
    true,
  );
  contents::open_info::<T>(&resource.id, &mut resource.info);

  Ok(resource)
}

async fn delete_from_alerters<T: KomodoResource>(id: &str) {
  let target_bson = doc! {
    "type": T::resource_type().as_ref(),
    "id": id,
  };
  if let Err(e) = db_client()
    .alerters
    .update_many(
      doc! { "$or": [
        { "config.resources": { "$elemMatch": &target_bson } },
        { "config.except_resources": { "$elemMatch": &target_bson } },
      ] },
      doc! {
        "$pull": {
          "config.resources": &target_bson,
          "config.except_resources": target_bson,
        }
      },
    )
    .await
    .context("Failed to clear deleted resource from alerter whitelist / blacklist")
  {
    warn!("{e:#}");
  }
}

// =======

pub fn validate_resource_query_tags<T: Default + std::fmt::Debug>(
  query: &mut ResourceQuery<T>,
  all_tags: &[Tag],
) -> anyhow::Result<()> {
  query.tags = query
    .tags
    .iter()
    .map(|tag| {
      all_tags
        .iter()
        .find(|t| t.name == *tag || t.id == *tag)
        .map(|tag| tag.id.clone())
        .with_not_found_context(|| {
          format!("No tag found matching name or id: {tag}")
        })
    })
    .collect::<anyhow::Result<Vec<_>>>()?;
  Ok(())
}

/// A Stack / Deployment detached from its Server or Swarm (deleted,
/// or cleared from its config) is reached by no monitoring loop any
/// more: its cached status would stay as last seen (eg. Running), and
/// its open alerts (eg. unhealthy) would never resolve. This clears
/// the cached status, and resolves the open alerts.
pub async fn clear_detached_status(target: ResourceTarget) {
  match &target {
    ResourceTarget::Stack(id) => {
      stack_status_cache().remove(id).await;
    }
    ResourceTarget::Deployment(id) => {
      deployment_status_cache().remove(id).await;
    }
    _ => return,
  }
  let (variant, id) = target.extract_variant_id();
  if let Err(e) = db_client()
    .alerts
    .update_many(
      doc! {
        "target.type": variant.as_ref(),
        "target.id": id,
        "resolved": false,
      },
      doc! { "$set": {
        "resolved": true,
        "resolved_ts": komodo_timestamp()
      } },
    )
    .await
  {
    warn!(
      "Failed to resolve the alerts of detached {variant} {id} | {e:#}"
    );
  }
}

/// The ids of the Stacks / Deployments matching `filter`,
/// eg. those a delete is about to detach.
pub async fn stack_and_deployment_targets(
  filter: Document,
) -> anyhow::Result<Vec<ResourceTarget>> {
  let ids = |values: Vec<database::bson::Bson>| {
    values
      .into_iter()
      .filter_map(|id| id.as_object_id().map(|id| id.to_hex()))
  };
  let (stacks, deployments) = tokio::try_join!(
    db_client().stacks.distinct("_id", filter.clone()),
    db_client().deployments.distinct("_id", filter),
  )
  .context("Failed to query the Stacks / Deployments to detach")?;
  Ok(
    ids(stacks)
      .map(ResourceTarget::Stack)
      .chain(ids(deployments).map(ResourceTarget::Deployment))
      .collect(),
  )
}

#[instrument("DeleteAllPermissionsOnResource")]
pub async fn delete_all_permissions_on_resource<T>(target: T)
where
  T: Into<ResourceTarget> + std::fmt::Debug,
{
  let target: ResourceTarget = target.into();
  let (variant, id) = target.extract_variant_id();
  if let Err(e) = db_client()
    .permissions
    .delete_many(doc! {
      "resource_target.type": variant.as_ref(),
      "resource_target.id": &id
    })
    .await
  {
    warn!(
      "Failed to delete_many permissions matching target {target:?} | {e:#}"
    );
  }
}

#[instrument("RemoveFromRecentlyViewed")]
pub async fn remove_from_recently_viewed<T>(resource: T)
where
  T: Into<ResourceTarget> + std::fmt::Debug,
{
  let resource: ResourceTarget = resource.into();
  let (recent_field, id) = match resource {
    ResourceTarget::Swarm(id) => ("recents.Swarm", id),
    ResourceTarget::Server(id) => ("recents.Server", id),
    ResourceTarget::Stack(id) => ("recents.Stack", id),
    ResourceTarget::Deployment(id) => ("recents.Deployment", id),
    ResourceTarget::Build(id) => ("recents.Build", id),
    ResourceTarget::Repo(id) => ("recents.Repo", id),
    ResourceTarget::Procedure(id) => ("recents.Procedure", id),
    ResourceTarget::Action(id) => ("recents.Action", id),
    ResourceTarget::ResourceSync(id) => ("recents.ResourceSync", id),
    ResourceTarget::Builder(id) => ("recents.Builder", id),
    ResourceTarget::Alerter(id) => ("recents.Alerter", id),
    ResourceTarget::System(_) => return,
  };
  if let Err(e) = db_client()
    .users
    .update_many(
      doc! { recent_field: &id },
      doc! {
        "$pull": {
          recent_field: &id
        }
      },
    )
    .await
    .context("Failed to remove resource from users recently viewed")
  {
    warn!("{e:#}");
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::stack::StackInfo;

  use super::*;

  #[tokio::test]
  async fn bulk_writes_defer_the_cache_reload() {
    assert!(!cache_refresh_deferred());
    DEFERRED_CACHE_REFRESH
      .scope((), async {
        assert!(cache_refresh_deferred());
        // A task a write spawns is not part of the bulk writer.
        let spawned =
          tokio::spawn(async { cache_refresh_deferred() });
        assert!(!spawned.await.unwrap());
      })
      .await;
    assert!(!cache_refresh_deferred());
  }

  #[test]
  fn documents_which_do_not_deserialize_are_skipped() {
    use komodo_client::entities::alerter::Alerter;
    let alerter = Alerter {
      id: ObjectId::new().to_hex(),
      name: String::from("ops"),
      ..Default::default()
    };
    let mut document = to_document(&alerter).unwrap();
    let raw = RawDocumentBuf::from_document(&document).unwrap();
    let read =
      deserialize_or_skip::<Alerter>(&raw, "Alerter").unwrap();
    assert_eq!(read.name, "ops");
    // Eg. an alert type which a newer Core wrote, before a downgrade.
    document
      .get_document_mut("config")
      .unwrap()
      .insert("alert_types", vec!["NewAlertType"]);
    let raw = RawDocumentBuf::from_document(&document).unwrap();
    assert!(
      deserialize_or_skip::<Alerter>(&raw, "Alerter").is_none()
    );
  }

  /// An empty name / id the request gives names nothing: `400`. One
  /// stored on another resource is Core's data: `500`. Neither is
  /// queried.
  #[tokio::test]
  async fn empty_names_are_bad_requests() {
    use komodo_client::entities::server::Server;
    let status = |e: anyhow::Error| {
      crate::helpers::status::marked_status(e.into()).status
    };
    let e = get::<Server>("").await.unwrap_err();
    assert_eq!(
      e.to_string(),
      "Cannot find Server with empty name / id"
    );
    assert_eq!(status(e), StatusCode::BAD_REQUEST);
    let e = get_stored::<Server>("").await.unwrap_err();
    assert_eq!(
      e.to_string(),
      "Cannot find Server with empty name / id"
    );
    assert_eq!(status(e), StatusCode::INTERNAL_SERVER_ERROR);
  }

  #[test]
  fn a_busy_resource_is_a_conflict() {
    use komodo_client::entities::stack::Stack;
    let e = crate::helpers::status::marked_status(
      busy::<Stack>().context("Failed to update Stack").into(),
    );
    assert_eq!(e.status, StatusCode::CONFLICT);
    assert!(format!("{:#}", e.error).contains("Stack busy"));
  }

  #[test]
  fn meta_updates_set_only_the_given_fields() {
    assert_eq!(meta_set(None, None, None), Document::new());
    assert_eq!(
      meta_set(
        Some(String::from("web")),
        None,
        Some(vec![String::from("tag-id")])
      ),
      doc! { "description": "web", "tags": ["tag-id"] }
    );
    // Clearing every tag is an update too.
    assert_eq!(
      meta_set(None, Some(false), Some(Vec::new())),
      doc! { "template": false, "tags": [] }
    );
  }

  #[test]
  fn only_changed_info_fields_are_written() {
    let previous = StackInfo {
      latest_hash: Some(String::from("a")),
      latest_message: Some(String::from("first")),
      ..Default::default()
    };
    let fields = ["latest_hash", "latest_message", "remote_errors"];
    // A poll which found nothing new writes nothing.
    assert!(
      changed_info_fields(&previous, &previous.clone(), &fields)
        .unwrap()
        .is_empty()
    );
    let info = StackInfo {
      latest_hash: Some(String::from("b")),
      ..previous.clone()
    };
    assert_eq!(
      changed_info_fields(&previous, &info, &fields).unwrap(),
      ["latest_hash"]
    );
    // A field going away (eg. hash back to None) is a change too.
    let info = StackInfo {
      latest_message: None,
      ..previous.clone()
    };
    assert_eq!(
      changed_info_fields(&previous, &info, &fields).unwrap(),
      ["latest_message"]
    );
  }
}
