use std::collections::HashSet;

use anyhow::{Context, anyhow};
use axum::{Extension, Router, extract::Path, routing::post};
use database::mungos::mongodb::{bson::doc, options::FindOptions};
use komodo_client::{
  api::read::*,
  entities::{
    Operation, ResourceTarget,
    action::{Action, ActionState},
    build::{Build, BuildState},
    builder::{Builder, BuilderConfig},
    config::{GitProvider, ImageRegistry, ProviderAccount},
    deployment::{Deployment, DeploymentState},
    permission::PermissionLevel,
    procedure::{Procedure, ProcedureState},
    provider::{GitProviderAccount, ImageRegistryAccount},
    repo::{Repo, RepoState},
    resource::ResourceQuery,
    server::Server,
    stack::{Stack, StackState},
    sync::ResourceSync,
    update::{UpdateListItem, UpdateStatus},
    user::User,
  },
};
use mogh_error::Response;
use mogh_error::{AddStatusCodeError, Json, Variant};
use mogh_resolver::Resolve;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use strum::{Display, EnumDiscriminants};
use typeshare::typeshare;
use uuid::Uuid;

use crate::{
  auth::authenticated,
  config::{core_config, core_keys},
  helpers::{
    query::{
      get_action_state, get_all_tags, get_cached_stack_state,
      get_deployment_state, get_procedure_state,
    },
    reachable_periphery_client,
    status::marked_status,
  },
  permission::get_check_permissions,
  resource::{self, KomodoResource, get_build_state, get_repo_state},
  state::all_resources_cache,
};

mod action;
mod alert;
mod alerter;
mod build;
mod builder;
mod deployment;
mod docker;
mod onboarding_key;
mod permission;
mod procedure;
mod provider;
mod repo;
mod schedule;
mod server;
mod stack;
mod swarm;
mod sync;
mod tag;
mod terminal;
pub mod toml;
mod update;
mod user;
mod user_group;
mod variable;

pub struct ReadArgs {
  pub user: User,
}

/// Resolve the page limit for List apis, falling back to the
/// configured `default_pagination_limit` when not provided.
fn list_limit(limit: Option<u64>) -> u64 {
  limit.unwrap_or(core_config().default_pagination_limit)
}

/// The distinct values of a list `field` of the configs of the
/// resources matching `query` the user can read, sorted
/// (the `ListCommon*ExtraArgs` suggestions).
async fn list_common_config_strings<T: KomodoResource>(
  query: ResourceQuery<T::QuerySpecifics>,
  user: &User,
  field: impl Fn(T::Config) -> Vec<String>,
) -> anyhow::Result<Vec<String>> {
  let all_tags = if query.tags.is_empty() {
    vec![]
  } else {
    get_all_tags(None).await?
  };
  let resources = resource::list_full_for_user::<T>(
    query,
    None,
    None,
    user,
    PermissionLevel::Read.into(),
    &all_tags,
  )
  .await
  .context("Failed to get resources matching query")?;
  Ok(common_strings(
    resources.into_iter().map(|resource| field(resource.config)),
  ))
}

/// Each string once, sorted.
fn common_strings(
  lists: impl IntoIterator<Item = Vec<String>>,
) -> Vec<String> {
  lists
    .into_iter()
    .flatten()
    .collect::<std::collections::BTreeSet<_>>()
    .into_iter()
    .collect()
}

#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Resolve, EnumDiscriminants,
)]
#[strum_discriminants(
  name(ReadRequestMethod),
  derive(Display, Deserialize)
)]
#[args(ReadArgs)]
#[response(Response)]
#[error(mogh_error::Error)]
#[serde(tag = "type", content = "params")]
enum ReadRequest {
  GetVersion(GetVersion),
  GetCoreInfo(GetCoreInfo),
  ListSecrets(ListSecrets),
  ListGitProvidersFromConfig(ListGitProvidersFromConfig),
  #[serde(alias = "ListDockerRegistriesFromConfig")]
  #[strum_discriminants(serde(
    alias = "ListDockerRegistriesFromConfig"
  ))]
  ListImageRegistriesFromConfig(ListImageRegistriesFromConfig),
  ListActiveResources(ListActiveResources),

  // ==== SWARM ====
  GetSwarmsSummary(GetSwarmsSummary),
  GetSwarm(GetSwarm),
  GetSwarmActionState(GetSwarmActionState),
  ListSwarms(ListSwarms),
  InspectSwarm(InspectSwarm),
  ListFullSwarms(ListFullSwarms),
  ListSwarmNodes(ListSwarmNodes),
  InspectSwarmNode(InspectSwarmNode),
  ListSwarmConfigs(ListSwarmConfigs),
  InspectSwarmConfig(InspectSwarmConfig),
  ListSwarmSecrets(ListSwarmSecrets),
  InspectSwarmSecret(InspectSwarmSecret),
  ListSwarmStacks(ListSwarmStacks),
  InspectSwarmStack(InspectSwarmStack),
  ListSwarmTasks(ListSwarmTasks),
  InspectSwarmTask(InspectSwarmTask),
  ListSwarmServices(ListSwarmServices),
  InspectSwarmService(InspectSwarmService),
  GetSwarmServiceLog(GetSwarmServiceLog),
  SearchSwarmServiceLog(SearchSwarmServiceLog),
  ListSwarmNetworks(ListSwarmNetworks),

  // ==== SERVER ====
  GetServersSummary(GetServersSummary),
  GetServerResourceCounts(GetServerResourceCounts),
  GetServer(GetServer),
  GetServerState(GetServerState),
  GetPeripheryInformation(GetPeripheryInformation),
  GetServerActionState(GetServerActionState),
  ListServers(ListServers),
  ListFullServers(ListFullServers),

  // ==== TERMINAL ====
  ListTerminals(ListTerminals),

  // ==== CONTAINER ====
  #[serde(alias = "GetDockerContainersSummary")]
  #[strum_discriminants(serde(alias = "GetDockerContainersSummary"))]
  GetContainersSummary(GetContainersSummary),
  #[serde(alias = "ListAllDockerContainers")]
  #[strum_discriminants(serde(alias = "ListAllDockerContainers"))]
  ListAllContainers(ListAllContainers),
  #[serde(alias = "ListDockerContainers")]
  #[strum_discriminants(serde(alias = "ListDockerContainers"))]
  ListContainers(ListContainers),
  #[serde(alias = "InspectDockerContainer")]
  #[strum_discriminants(serde(alias = "InspectDockerContainer"))]
  InspectContainer(InspectContainer),
  GetResourceMatchingContainer(GetResourceMatchingContainer),
  GetContainerLog(GetContainerLog),
  SearchContainerLog(SearchContainerLog),
  ListComposeProjects(ListComposeProjects),
  #[serde(alias = "ListDockerNetworks")]
  #[strum_discriminants(serde(alias = "ListDockerNetworks"))]
  ListNetworks(ListNetworks),
  #[serde(alias = "InspectDockerNetwork")]
  #[strum_discriminants(serde(alias = "InspectDockerNetwork"))]
  InspectNetwork(InspectNetwork),
  #[serde(alias = "ListDockerImages")]
  #[strum_discriminants(serde(alias = "ListDockerImages"))]
  ListImages(ListImages),
  #[serde(alias = "InspectDockerImage")]
  #[strum_discriminants(serde(alias = "InspectDockerImage"))]
  InspectImage(InspectImage),
  #[serde(alias = "ListDockerImageHistory")]
  #[strum_discriminants(serde(alias = "ListDockerImageHistory"))]
  ListImageHistory(ListImageHistory),
  #[serde(alias = "ListDockerVolumes")]
  #[strum_discriminants(serde(alias = "ListDockerVolumes"))]
  ListVolumes(ListVolumes),
  #[serde(alias = "InspectDockerVolume")]
  #[strum_discriminants(serde(alias = "InspectDockerVolume"))]
  InspectVolume(InspectVolume),

  // ==== SERVER STATS ====
  GetSystemInformation(GetSystemInformation),
  GetSystemStats(GetSystemStats),
  GetHistoricalServerStats(GetHistoricalServerStats),
  ListSystemProcesses(ListSystemProcesses),

  // ==== STACK ====
  GetStacksSummary(GetStacksSummary),
  GetStack(GetStack),
  GetStackActionState(GetStackActionState),
  GetStackLog(GetStackLog),
  SearchStackLog(SearchStackLog),
  InspectStackContainer(InspectStackContainer),
  InspectStackSwarmService(InspectStackSwarmService),
  InspectStackSwarmInfo(InspectStackSwarmInfo),
  ListStacks(ListStacks),
  ListFullStacks(ListFullStacks),
  ListStackServices(ListStackServices),
  ListAllStackServices(ListAllStackServices),
  ListCommonStackExtraArgs(ListCommonStackExtraArgs),
  ListCommonStackBuildExtraArgs(ListCommonStackBuildExtraArgs),

  // ==== DEPLOYMENT ====
  GetDeploymentsSummary(GetDeploymentsSummary),
  GetDeployment(GetDeployment),
  GetDeploymentContainer(GetDeploymentContainer),
  GetDeploymentActionState(GetDeploymentActionState),
  GetDeploymentStats(GetDeploymentStats),
  GetDeploymentLog(GetDeploymentLog),
  SearchDeploymentLog(SearchDeploymentLog),
  InspectDeploymentContainer(InspectDeploymentContainer),
  InspectDeploymentSwarmService(InspectDeploymentSwarmService),
  ListDeployments(ListDeployments),
  ListFullDeployments(ListFullDeployments),
  ListCommonDeploymentExtraArgs(ListCommonDeploymentExtraArgs),

  // ==== BUILD ====
  GetBuildsSummary(GetBuildsSummary),
  GetBuild(GetBuild),
  GetBuildActionState(GetBuildActionState),
  GetBuildMonthlyStats(GetBuildMonthlyStats),
  ListBuildVersions(ListBuildVersions),
  ListBuilds(ListBuilds),
  ListFullBuilds(ListFullBuilds),
  ListCommonBuildExtraArgs(ListCommonBuildExtraArgs),

  // ==== REPO ====
  GetReposSummary(GetReposSummary),
  GetRepo(GetRepo),
  GetRepoActionState(GetRepoActionState),
  ListRepos(ListRepos),
  ListFullRepos(ListFullRepos),

  // ==== PROCEDURE ====
  GetProceduresSummary(GetProceduresSummary),
  GetProcedure(GetProcedure),
  GetProcedureActionState(GetProcedureActionState),
  ListProcedures(ListProcedures),
  ListFullProcedures(ListFullProcedures),

  // ==== ACTION ====
  GetActionsSummary(GetActionsSummary),
  GetAction(GetAction),
  GetActionActionState(GetActionActionState),
  ListActions(ListActions),
  ListFullActions(ListFullActions),

  // ==== SCHEDULE ====
  ListSchedules(ListSchedules),

  // ==== SYNC ====
  GetResourceSyncsSummary(GetResourceSyncsSummary),
  GetResourceSync(GetResourceSync),
  GetResourceSyncActionState(GetResourceSyncActionState),
  ListResourceSyncs(ListResourceSyncs),
  ListFullResourceSyncs(ListFullResourceSyncs),

  // ==== BUILDER ====
  GetBuildersSummary(GetBuildersSummary),
  GetBuilder(GetBuilder),
  ListBuilders(ListBuilders),
  ListFullBuilders(ListFullBuilders),

  // ==== ALERTER ====
  GetAlertersSummary(GetAlertersSummary),
  GetAlerter(GetAlerter),
  ListAlerters(ListAlerters),
  ListFullAlerters(ListFullAlerters),

  // ==== TOML ====
  ExportAllResourcesToToml(ExportAllResourcesToToml),
  ExportResourcesToToml(ExportResourcesToToml),

  // ==== TAG ====
  GetTag(GetTag),
  ListTags(ListTags),

  // ==== USER ====
  GetUsername(GetUsername),
  GetPermission(GetPermission),
  FindUser(FindUser),
  ListUsers(ListUsers),
  ListApiKeys(ListApiKeys),
  ListApiKeysForServiceUser(ListApiKeysForServiceUser),
  ListSigningKeys(ListSigningKeys),
  ListSigningKeysForServiceUser(ListSigningKeysForServiceUser),
  ListLoginRecords(ListLoginRecords),
  ListPermissions(ListPermissions),
  ListUserTargetPermissions(ListUserTargetPermissions),

  // ==== USER GROUP ====
  GetUserGroup(GetUserGroup),
  ListUserGroups(ListUserGroups),

  // ==== UPDATE ====
  GetUpdate(GetUpdate),
  ListUpdates(ListUpdates),

  // ==== ALERT ====
  ListAlerts(ListAlerts),
  GetAlert(GetAlert),

  // ==== VARIABLE ====
  GetVariable(GetVariable),
  ListVariables(ListVariables),

  // ==== PROVIDER ====
  GetGitProviderAccount(GetGitProviderAccount),
  ListGitProviderAccounts(ListGitProviderAccounts),
  #[serde(alias = "GetDockerRegistryAccount")]
  #[strum_discriminants(serde(alias = "GetDockerRegistryAccount"))]
  GetImageRegistryAccount(GetImageRegistryAccount),
  #[serde(alias = "ListDockerRegistryAccounts")]
  #[strum_discriminants(serde(alias = "ListDockerRegistryAccounts"))]
  ListImageRegistryAccounts(ListImageRegistryAccounts),

  // ==== ONBOARDING KEY ====
  ListOnboardingKeys(ListOnboardingKeys),
}

pub fn router() -> Router {
  authenticated::<true>(
    Router::new()
      .route("/", post(handler))
      .route("/{variant}", post(variant_handler)),
  )
}

async fn variant_handler(
  user: Extension<User>,
  Path(Variant { variant }): Path<Variant>,
  Json(params): Json<serde_json::Value>,
) -> mogh_error::Result<axum::response::Response> {
  // An unknown method (or alias of one) or params which don't
  // parse: 422, naming the field, never a value of the params.
  let req: ReadRequest =
    mogh_error::variant_request(&variant, params)?;
  handler(user, Json(req)).await
}

async fn handler(
  Extension(user): Extension<User>,
  Json(request): Json<ReadRequest>,
) -> mogh_error::Result<axum::response::Response> {
  let req_id = Uuid::new_v4();
  let method: ReadRequestMethod = (&request).into();

  let user_id = user.id.clone();
  let username = user.username.clone();

  trace!(
    req_id = req_id.to_string(),
    method = method.to_string(),
    user_id,
    username,
    "READ REQUEST",
  );

  let res = request.resolve(&ReadArgs { user }).await;

  if let Err(e) = &res {
    trace!(
      req_id = req_id.to_string(),
      method = method.to_string(),
      user_id,
      username,
      "READ REQUEST | ERROR: {:#}",
      e.error
    );
  }

  res.map(|res| res.0).map_err(marked_status)
}

impl Resolve<ReadArgs> for GetVersion {
  async fn resolve(
    self,
    _: &ReadArgs,
  ) -> mogh_error::Result<GetVersionResponse> {
    Ok(GetVersionResponse {
      version: env!("CARGO_PKG_VERSION").to_string(),
    })
  }
}

//

impl Resolve<ReadArgs> for GetCoreInfo {
  async fn resolve(
    self,
    _: &ReadArgs,
  ) -> mogh_error::Result<GetCoreInfoResponse> {
    let config = core_config();
    let info = GetCoreInfoResponse {
      title: config.title.clone(),
      monitoring_interval: config.monitoring_interval,
      webhook_base_url: if config.webhook_base_url.is_empty() {
        config.host.clone()
      } else {
        config.webhook_base_url.clone()
      },
      transparent_mode: config.transparent_mode,
      ui_write_disabled: config.ui_write_disabled,
      disable_confirm_dialog: config.disable_confirm_dialog,
      disable_non_admin_create: config.disable_non_admin_create,
      disable_websocket_reconnect: config.disable_websocket_reconnect,
      enable_fancy_toml: config.enable_fancy_toml,
      timezone: config.timezone.clone(),
      default_pagination_limit: config.default_pagination_limit,
      public_key: core_keys().load().public.to_string(),
    };
    Ok(info)
  }
}

//

impl Resolve<ReadArgs> for ListSecrets {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSecretsResponse> {
    let mut secrets = core_config()
      .secrets
      .keys()
      .cloned()
      .collect::<HashSet<_>>();

    if let Some(target) = self.target {
      match target {
        ResourceTarget::Server(id) => {
          let server = get_check_permissions::<Server>(
            &id,
            user,
            PermissionLevel::Read.into(),
          )
          .await?;
          merge_server_secrets(&mut secrets, &server).await;
        }
        ResourceTarget::Builder(id) => match get_check_permissions::<
          Builder,
        >(
          &id,
          user,
          PermissionLevel::Read.into(),
        )
        .await?
        .config
        {
          BuilderConfig::Url(_) => {}
          BuilderConfig::Server(config) => {
            if let Some(server_id) = config.server_ids.first() {
              merge_secrets_for_server(&mut secrets, server_id).await;
            }
          }
          BuilderConfig::Aws(config) => {
            secrets.extend(config.secrets);
          }
        },
        _ => {
          return Err(
            anyhow!("target must be `Server` or `Builder`")
              .status_code(StatusCode::BAD_REQUEST),
          );
        }
      }
    }

    let mut secrets = secrets.into_iter().collect::<Vec<_>>();
    secrets.sort();

    Ok(secrets)
  }
}

//

impl Resolve<ReadArgs> for ListGitProvidersFromConfig {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListGitProvidersFromConfigResponse> {
    let mut providers = core_config().git_providers.clone();

    if let Some(target) = self.target {
      match target {
        ResourceTarget::Server(id) => {
          let server = get_check_permissions::<Server>(
            &id,
            user,
            PermissionLevel::Read.into(),
          )
          .await?;
          merge_server_git_providers(&mut providers, &server).await;
        }
        ResourceTarget::Builder(id) => match get_check_permissions::<
          Builder,
        >(
          &id,
          user,
          PermissionLevel::Read.into(),
        )
        .await?
        .config
        {
          BuilderConfig::Url(_) => {}
          BuilderConfig::Server(config) => {
            if let Some(server_id) = config.server_ids.first() {
              merge_git_providers_for_server(
                &mut providers,
                server_id,
              )
              .await;
            }
          }
          BuilderConfig::Aws(config) => {
            merge_git_providers(&mut providers, config.git_providers);
          }
        },
        _ => {
          return Err(
            anyhow!("target must be `Server` or `Builder`")
              .status_code(StatusCode::BAD_REQUEST),
          );
        }
      }
    }

    merge_stored_git_accounts(
      &mut providers,
      provider::stored_git_account_names().await?,
    );

    let (builds, repos, syncs) = tokio::try_join!(
      resource::list_full_for_user::<Build>(
        Default::default(),
        None,
        None,
        user,
        PermissionLevel::Read.into(),
        &[]
      ),
      resource::list_full_for_user::<Repo>(
        Default::default(),
        None,
        None,
        user,
        PermissionLevel::Read.into(),
        &[]
      ),
      resource::list_full_for_user::<ResourceSync>(
        Default::default(),
        None,
        None,
        user,
        PermissionLevel::Read.into(),
        &[]
      ),
    )?;

    for build in builds {
      if !providers
        .iter()
        .any(|provider| provider.domain == build.config.git_provider)
      {
        providers.push(GitProvider {
          domain: build.config.git_provider,
          https: build.config.git_https,
          accounts: Default::default(),
        });
      }
    }
    for repo in repos {
      if !providers
        .iter()
        .any(|provider| provider.domain == repo.config.git_provider)
      {
        providers.push(GitProvider {
          domain: repo.config.git_provider,
          https: repo.config.git_https,
          accounts: Default::default(),
        });
      }
    }
    for sync in syncs {
      if !providers
        .iter()
        .any(|provider| provider.domain == sync.config.git_provider)
      {
        providers.push(GitProvider {
          domain: sync.config.git_provider,
          https: sync.config.git_https,
          accounts: Default::default(),
        });
      }
    }

    providers.sort();

    Ok(providers)
  }
}

//

impl Resolve<ReadArgs> for ListImageRegistriesFromConfig {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListImageRegistriesFromConfigResponse> {
    let mut registries = core_config().image_registries.clone();

    if let Some(target) = self.target {
      match target {
        ResourceTarget::Server(id) => {
          let server = get_check_permissions::<Server>(
            &id,
            user,
            PermissionLevel::Read.into(),
          )
          .await?;
          merge_server_image_registries(&mut registries, &server)
            .await;
        }
        ResourceTarget::Builder(id) => {
          match get_check_permissions::<Builder>(
            &id,
            user,
            PermissionLevel::Read.into(),
          )
          .await?
          .config
          {
            BuilderConfig::Url(_) => {}
            BuilderConfig::Server(config) => {
              if let Some(server_id) = config.server_ids.first() {
                merge_image_registries_for_server(
                  &mut registries,
                  server_id,
                )
                .await;
              }
            }
            BuilderConfig::Aws(config) => {
              merge_image_registries(
                &mut registries,
                config.image_registries,
              );
            }
          }
        }
        _ => {
          return Err(
            anyhow!("target must be `Server` or `Builder`")
              .status_code(StatusCode::BAD_REQUEST),
          );
        }
      }
    }

    merge_stored_registry_accounts(
      &mut registries,
      provider::stored_registry_account_names().await?,
    );

    registries.sort();

    Ok(registries)
  }
}

impl Resolve<ReadArgs> for ListActiveResources {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListActiveResourcesResponse> {
    let (
      stacks,
      deployments,
      builds,
      repos,
      procedures,
      actions,
      global_auto_updates,
    ) = tokio::join!(
      list_active_items::<Stack>(
        user,
        async |stack| active_stack(
          get_cached_stack_state(stack).await
        ),
        |stack| active_stack(stack.info.state),
      ),
      list_active_items::<Deployment>(
        user,
        async |deployment| {
          get_deployment_state(deployment)
            .await
            .is_ok_and(active_deployment)
        },
        |deployment| active_deployment(deployment.info.state),
      ),
      list_active_items::<Build>(
        user,
        async |build| active_build(get_build_state(&build.id).await),
        |build| active_build(build.info.state),
      ),
      list_active_items::<Repo>(
        user,
        async |repo| active_repo(get_repo_state(&repo.id).await),
        |repo| active_repo(repo.info.state),
      ),
      list_active_items::<Procedure>(
        user,
        async |procedure| {
          active_procedure(get_procedure_state(&procedure.id).await)
        },
        |procedure| active_procedure(procedure.info.state),
      ),
      list_active_items::<Action>(
        user,
        async |action| {
          active_action(get_action_state(&action.id).await)
        },
        |action| active_action(action.info.state),
      ),
      list_active_global_auto_updates(user),
    );
    Ok(ListActiveResourcesResponse {
      stacks,
      deployments,
      builds,
      repos,
      procedures,
      actions,
      global_auto_updates,
    })
  }
}

fn active_stack(state: StackState) -> bool {
  matches!(
    state,
    StackState::Deploying
      | StackState::Restarting
      | StackState::Removing
  )
}

fn active_deployment(state: DeploymentState) -> bool {
  matches!(
    state,
    DeploymentState::Deploying
      | DeploymentState::Restarting
      | DeploymentState::Removing
  )
}

fn active_build(state: BuildState) -> bool {
  matches!(state, BuildState::Building)
}

fn active_repo(state: RepoState) -> bool {
  matches!(
    state,
    RepoState::Cloning | RepoState::Pulling | RepoState::Building
  )
}

fn active_procedure(state: ProcedureState) -> bool {
  matches!(state, ProcedureState::Running)
}

fn active_action(state: ActionState) -> bool {
  matches!(state, ActionState::Running)
}

/// The resources of the given type which are `active` (their state,
/// from the in-memory caches the list items read), readable by the
/// user, as list items still passing `filter` (the active states
/// again, as the item was built).
///
/// The dashboard polls this every 10 s, and refetches it on every
/// update its socket gets: listing every resource of the six types
/// (whole documents, and an Updates query per Action and Procedure
/// for its last run) to keep the handful in progress was the bulk of
/// it. The active ones are found on the all resources cache, and only
/// those (usually none) are listed.
///
/// Best effort: a failure listing this type is logged
/// and returns an empty list, so the other types in
/// [ListActiveResources] still come through.
async fn list_active_items<T: KomodoResource>(
  user: &User,
  active: impl AsyncFn(&resource::CachedResource<T>) -> bool,
  filter: impl Fn(&T::ListItem) -> bool,
) -> Vec<T::ListItem> {
  let all = all_resources_cache().load_full();
  let ids = active_ids::<T>(T::cached(&all), active).await;
  if ids.is_empty() {
    return Vec::new();
  }
  resource::list_items_for_user::<T>(
    // By id (`names` matches ids too).
    ResourceQuery {
      names: ids,
      ..Default::default()
    },
    resource::ListItemsQueryOptions {
      // Unlimited
      limit: 0,
      page: 0,
      sort_desc: false,
      sort_by: resource::ListItemSort::Name,
    },
    user,
    PermissionLevel::Read.into(),
    &[],
    filter,
  )
  .await
  .inspect_err(|e| {
    warn!(
      "Failed to list active {}s for {} | {e:#}",
      T::resource_type(),
      user.username
    )
  })
  .unwrap_or_default()
}

/// The ids of the `resources` which are `active`.
async fn active_ids<T: KomodoResource>(
  resources: &std::collections::HashMap<
    String,
    resource::CachedResource<T>,
  >,
  active: impl AsyncFn(&resource::CachedResource<T>) -> bool,
) -> Vec<String> {
  let mut ids = Vec::new();
  for resource in resources.values() {
    if active(resource).await {
      ids.push(resource.id.clone());
    }
  }
  ids
}

/// `GlobalAutoUpdate` targets `System`, which only admins
/// can see updates for, also in transparent mode.
/// Matches the visibility rules of `ListUpdates`.
///
/// Best effort, same as [list_active_items].
async fn list_active_global_auto_updates(
  user: &User,
) -> Vec<UpdateListItem> {
  if !user.admin {
    return Vec::new();
  }
  async {
    update::find_update_list_items(
      doc! {
        "operation": Operation::GlobalAutoUpdate.to_string(),
        "status": UpdateStatus::InProgress.to_string(),
      },
      FindOptions::builder().sort(doc! { "start_ts": -1 }).build(),
    )
    .await
    .context("failed to pull global auto updates from db")
  }
  .await
  .inspect_err(|e: &anyhow::Error| {
    warn!(
      "Failed to list active global auto updates for {} | {e:#}",
      user.username
    )
  })
  .unwrap_or_default()
}

/// [merge_server_secrets] for the Server `server_id` (a Server
/// Builder's first Server), which contributes nothing when it is
/// gone either.
async fn merge_secrets_for_server(
  secrets: &mut HashSet<String>,
  server_id: &str,
) {
  match resource::get_stored::<Server>(server_id).await {
    Ok(server) => merge_server_secrets(secrets, &server).await,
    Err(e) => debug!(
      "Secrets of the Server {server_id} left out of the list | {e:#}"
    ),
  }
}

/// Adds the names of the secrets configured on the Periphery of
/// `server` (a target the secret pickers name). Best effort, as for
/// the accounts ([merge_server_git_providers]): a Server which can't
/// be reached now contributes nothing, rather than failing the whole
/// list, whose Core secrets need no Periphery.
async fn merge_server_secrets(
  secrets: &mut HashSet<String>,
  server: &Server,
) {
  let more = async {
    reachable_periphery_client(server, "list secrets")
      .await?
      .request(periphery_client::api::ListSecrets {})
      .await
  }
  .await;
  match more {
    Ok(more) => secrets.extend(more),
    Err(e) => debug!(
      "Secrets of the Server {} left out of the list | {e:#}",
      server.name
    ),
  }
}

/// [merge_server_git_providers] for the Server `server_id` (a Server
/// Builder's first Server), which contributes nothing when it is
/// gone either.
async fn merge_git_providers_for_server(
  providers: &mut Vec<GitProvider>,
  server_id: &str,
) {
  match resource::get_stored::<Server>(server_id).await {
    Ok(server) => {
      merge_server_git_providers(providers, &server).await
    }
    Err(e) => debug!(
      "Git providers of the Server {server_id} left out of the list | {e:#}"
    ),
  }
}

/// Adds the git providers configured on the Periphery of `server` (a
/// target the account selectors name). Best effort (K-D-1): a Server
/// which can't be reached now (NotOk or Disabled, or failing the
/// request) contributes nothing, rather than failing the whole list:
/// the Core config and the stored accounts need no Periphery, and the
/// selectors read only this list, so a resource on a Server which
/// isn't connected yet could otherwise pick no account at all.
async fn merge_server_git_providers(
  providers: &mut Vec<GitProvider>,
  server: &Server,
) {
  let more = async {
    reachable_periphery_client(server, "list git providers")
      .await?
      .request(periphery_client::api::ListGitProviders {})
      .await
  }
  .await;
  match more {
    Ok(more) => merge_git_providers(providers, more),
    Err(e) => debug!(
      "Git providers of the Server {} left out of the list | {e:#}",
      server.name
    ),
  }
}

fn merge_git_providers(
  providers: &mut Vec<GitProvider>,
  more: Vec<GitProvider>,
) {
  for incoming_provider in more {
    if let Some(provider) = providers
      .iter_mut()
      .find(|provider| provider.domain == incoming_provider.domain)
    {
      for account in incoming_provider.accounts {
        push_account(&mut provider.accounts, account);
      }
    } else {
      providers.push(incoming_provider);
    }
  }
}

/// Adds the stored git provider accounts (Settings > Providers) to
/// the providers the config files give, for every user who picks a
/// git account (D-K17, K7-7): a domain not listed yet becomes a
/// provider (with the account's `https`), and each account a username
/// its provider doesn't list yet. Names only: the token is never
/// read ([provider::stored_git_account_names]), and an account's
/// token is never serialized ([ProviderAccount]).
fn merge_stored_git_accounts(
  providers: &mut Vec<GitProvider>,
  stored: Vec<GitProviderAccount>,
) {
  for account in stored {
    let name = account_name(account.username);
    match providers
      .iter_mut()
      .find(|provider| provider.domain == account.domain)
    {
      Some(provider) => push_account(&mut provider.accounts, name),
      None => providers.push(GitProvider {
        domain: account.domain,
        https: account.https,
        accounts: vec![name],
      }),
    }
  }
}

/// [merge_stored_git_accounts] for the image registries.
fn merge_stored_registry_accounts(
  registries: &mut Vec<ImageRegistry>,
  stored: Vec<ImageRegistryAccount>,
) {
  for account in stored {
    let name = account_name(account.username);
    match registries
      .iter_mut()
      .find(|registry| registry.domain == account.domain)
    {
      Some(registry) => push_account(&mut registry.accounts, name),
      None => registries.push(ImageRegistry {
        domain: account.domain,
        accounts: vec![name],
        organizations: Vec::new(),
      }),
    }
  }
}

fn account_name(username: String) -> ProviderAccount {
  ProviderAccount {
    username,
    token: String::new(),
  }
}

/// Adds the account unless its provider lists the username already
/// (from a config file, a Periphery, or the database): the lists
/// name accounts to pick, whatever token each source holds.
fn push_account(
  accounts: &mut Vec<ProviderAccount>,
  account: ProviderAccount,
) {
  if !accounts
    .iter()
    .any(|listed| listed.username == account.username)
  {
    accounts.push(account);
  }
}

/// [merge_server_image_registries] for the Server `server_id` (a
/// Server Builder's first Server), which contributes nothing when it
/// is gone either.
async fn merge_image_registries_for_server(
  registries: &mut Vec<ImageRegistry>,
  server_id: &str,
) {
  match resource::get_stored::<Server>(server_id).await {
    Ok(server) => {
      merge_server_image_registries(registries, &server).await
    }
    Err(e) => debug!(
      "Image registries of the Server {server_id} left out of the list | {e:#}"
    ),
  }
}

/// [merge_server_git_providers] for the image registries: a Server
/// which can't be reached now contributes nothing.
async fn merge_server_image_registries(
  registries: &mut Vec<ImageRegistry>,
  server: &Server,
) {
  let more = async {
    reachable_periphery_client(server, "list image registries")
      .await?
      .request(periphery_client::api::ListImageRegistries {})
      .await
  }
  .await;
  match more {
    Ok(more) => merge_image_registries(registries, more),
    Err(e) => debug!(
      "Image registries of the Server {} left out of the list | {e:#}",
      server.name
    ),
  }
}

fn merge_image_registries(
  registries: &mut Vec<ImageRegistry>,
  more: Vec<ImageRegistry>,
) {
  for incoming_registry in more {
    if let Some(registry) = registries
      .iter_mut()
      .find(|registry| registry.domain == incoming_registry.domain)
    {
      for account in incoming_registry.accounts {
        push_account(&mut registry.accounts, account);
      }
    } else {
      registries.push(incoming_registry);
    }
  }
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::*;

  fn account(username: &str, token: &str) -> ProviderAccount {
    ProviderAccount {
      username: username.to_string(),
      token: token.to_string(),
    }
  }

  /// The stored accounts (Settings > Providers) are listed by name
  /// next to the config files' and a Periphery's, once per username
  /// (a Periphery naming a config account added it again), so the
  /// account selectors of every user offer them (D-K17, K7-7). No
  /// token reaches the answer: the config's are never serialized,
  /// the stored ones never copied (nor read: the projection).
  #[test]
  fn stored_accounts_are_listed_by_name_without_tokens() {
    let mut providers = vec![GitProvider {
      domain: String::from("github.com"),
      https: true,
      accounts: vec![account("alice", "config-token")],
    }];
    merge_git_providers(
      &mut providers,
      vec![GitProvider {
        domain: String::from("github.com"),
        https: true,
        accounts: vec![account("alice", ""), account("dave", "")],
      }],
    );
    let stored =
      |domain: &str, https, username: &str| GitProviderAccount {
        domain: domain.to_string(),
        https,
        username: username.to_string(),
        token: format!("stored-{username}"),
        ..Default::default()
      };
    merge_stored_git_accounts(
      &mut providers,
      vec![
        stored("github.com", true, "alice"),
        stored("github.com", true, "bob"),
        stored("git.example.com", false, "carol"),
      ],
    );
    providers.sort();
    let listed = providers
      .iter()
      .map(|provider| {
        (
          provider.domain.as_str(),
          provider.https,
          provider
            .accounts
            .iter()
            .map(|account| account.username.as_str())
            .collect::<Vec<_>>(),
        )
      })
      .collect::<Vec<_>>();
    assert_eq!(
      listed,
      [
        ("git.example.com", false, vec!["carol"]),
        ("github.com", true, vec!["alice", "dave", "bob"]),
      ]
    );
    let answer = serde_json::to_string(&providers).unwrap();
    assert!(!answer.contains("token"), "{answer}");
    for account in providers.iter().flat_map(|p| &p.accounts) {
      if account.username != "alice" {
        assert!(account.token.is_empty(), "{account:?}");
      }
    }

    let mut registries = vec![ImageRegistry {
      domain: String::from("docker.io"),
      accounts: vec![account("alice", "config-token")],
      organizations: vec![String::from("acme")],
    }];
    let stored =
      |domain: &str, username: &str| ImageRegistryAccount {
        domain: domain.to_string(),
        username: username.to_string(),
        token: format!("stored-{username}"),
        ..Default::default()
      };
    merge_stored_registry_accounts(
      &mut registries,
      vec![
        stored("docker.io", "alice"),
        stored("docker.io", "bob"),
        stored("ghcr.io", "carol"),
      ],
    );
    registries.sort();
    let answer = serde_json::to_value(&registries).unwrap();
    assert_eq!(
      answer,
      json!([
        {
          "domain": "docker.io",
          "accounts": [{ "username": "alice" }, { "username": "bob" }],
          "organizations": ["acme"],
        },
        {
          "domain": "ghcr.io",
          "accounts": [{ "username": "carol" }],
          "organizations": [],
        },
      ])
    );
  }

  /// A target Server which can't be reached (NotOk, also before its
  /// first poll, or Disabled) adds nothing to the account lists and
  /// fails nothing (K-D-1): the Core config's accounts stay listed
  /// (and the stored ones, merged after), where the whole read failed
  /// with the 409 of D-K15.
  #[tokio::test]
  async fn unreachable_target_servers_add_nothing() {
    use crate::state::{CachedServerStatus, server_status_cache};
    use komodo_client::entities::server::ServerState;

    let config_providers = vec![GitProvider {
      domain: String::from("github.com"),
      https: true,
      accounts: vec![account("alice", "config-token")],
    }];
    let config_registries = vec![ImageRegistry {
      domain: String::from("docker.io"),
      accounts: vec![account("alice", "config-token")],
      organizations: Vec::new(),
    }];
    let server = |id: &str, enabled: bool| {
      let mut server = Server {
        id: format!("account-lists-{id}"),
        name: id.to_string(),
        ..Default::default()
      };
      server.config.enabled = enabled;
      server
    };
    let down = server("down", true);
    let off = server("off", false);
    for (server, state) in
      [(&down, ServerState::NotOk), (&off, ServerState::Disabled)]
    {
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
    let unpolled = server("unpolled", true);

    let core_secrets = HashSet::from([String::from("GITHUB_TOKEN")]);
    for server in [&down, &off, &unpolled] {
      let mut providers = config_providers.clone();
      merge_server_git_providers(&mut providers, server).await;
      assert_eq!(providers, config_providers, "{}", server.name);
      let mut registries = config_registries.clone();
      merge_server_image_registries(&mut registries, server).await;
      assert_eq!(registries, config_registries, "{}", server.name);
      // The secret pickers likewise keep Core's own secrets.
      let mut secrets = core_secrets.clone();
      merge_server_secrets(&mut secrets, server).await;
      assert_eq!(secrets, core_secrets, "{}", server.name);
    }
  }

  /// The `ListCommon*ExtraArgs` answers.
  #[test]
  fn common_strings_are_distinct_and_sorted() {
    let lists = [
      vec![String::from("--pull"), String::from("--build")],
      vec![],
      vec![String::from("--build"), String::from("--attach")],
    ];
    assert_eq!(
      common_strings(lists),
      ["--attach", "--build", "--pull"]
    );
  }

  /// The active resources are found on the cached ones, by their
  /// in-memory state.
  #[tokio::test]
  async fn active_resources_are_found_on_the_cache() {
    let stacks = std::collections::HashMap::from(
      ["deploying", "running"].map(|id| {
        (
          id.to_string(),
          Stack {
            id: id.to_string(),
            ..Default::default()
          },
        )
      }),
    );
    let ids = active_ids::<Stack>(&stacks, async |stack| {
      stack.id == "deploying"
    })
    .await;
    assert_eq!(ids, ["deploying"]);
    assert!(
      active_ids::<Stack>(&stacks, async |_| false)
        .await
        .is_empty()
    );
  }

  /// With nothing in progress the dashboard's poll reads nothing:
  /// the database (not set up in tests, its client exits the process)
  /// isn't touched.
  #[tokio::test]
  async fn nothing_active_reads_nothing() {
    let user = User::default();
    let stacks =
      list_active_items::<Stack>(&user, async |_| true, |_| true)
        .await;
    assert!(stacks.is_empty());
  }

  async fn variant_error(
    variant: &str,
    params: serde_json::Value,
  ) -> mogh_error::Error {
    variant_handler(
      Extension(User::default()),
      Path(Variant {
        variant: variant.to_string(),
      }),
      Json(params),
    )
    .await
    .unwrap_err()
  }

  /// An unknown method and params which don't parse are both the
  /// caller's error, 422 (mogh_error::variant_request): it was
  /// 404 / 400 here.
  #[tokio::test]
  async fn malformed_requests_are_422() {
    let e = variant_error("GetNothing", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    let e = variant_error("GetUpdate", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
    // Aliases are methods too.
    let e = variant_error("ListDockerContainers", json!({})).await;
    assert_eq!(e.status, StatusCode::UNPROCESSABLE_ENTITY);
  }

  /// Every request gated on the Inspect permission which answers what
  /// Docker holds (a container, image, network, volume or Swarm
  /// object) masks its answer for users without Write on the resource
  /// the permission is on ([resource::contents::inspect_for_user]):
  /// the environments hold the secrets interpolated. One answering
  /// without the mask shows them to every user with Inspect, whatever
  /// the other requests do, so a new request has to be added here.
  #[test]
  fn every_inspect_request_masks_its_answer() {
    let mut masked = Vec::new();
    for source in [
      include_str!("docker.rs"),
      include_str!("swarm.rs"),
      include_str!("stack.rs"),
      include_str!("deployment.rs"),
      include_str!("../write/deployment.rs"),
    ] {
      for handler in source.split("\nimpl Resolve<").skip(1) {
        // Up to the end of the impl block.
        let handler = handler.split("\n}\n").next().unwrap();
        if !handler.contains(".inspect()") {
          continue;
        }
        let name = handler
          .split_once(" for ")
          .and_then(|(_, rest)| rest.split_whitespace().next())
          .unwrap();
        assert!(
          handler.contains("contents::inspect_for_"),
          "{name} needs the Inspect permission, but doesn't mask its answer"
        );
        masked.push(name);
      }
    }
    assert_eq!(
      masked,
      [
        // A Server's.
        "InspectContainer",
        "InspectNetwork",
        "InspectImage",
        "ListImageHistory",
        "InspectVolume",
        // A Swarm's.
        "InspectSwarm",
        "InspectSwarmNode",
        "InspectSwarmService",
        "InspectSwarmTask",
        "InspectSwarmSecret",
        "InspectSwarmConfig",
        "InspectSwarmStack",
        // A Stack's and a Deployment's.
        "InspectStackContainer",
        "InspectStackSwarmService",
        "InspectStackSwarmInfo",
        "InspectDeploymentContainer",
        "InspectDeploymentSwarmService",
        // Copies the container it inspects.
        "CreateDeploymentFromContainer",
      ]
    );
  }
}
