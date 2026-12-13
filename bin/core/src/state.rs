use std::sync::{Arc, OnceLock};

use anyhow::{Context, anyhow};
use arc_swap::ArcSwap;
use komodo_client::entities::{
  ImageDigest,
  action::ActionState,
  build::BuildState,
  deployment::DeploymentState,
  docker::{
    DockerLists, SwarmLists, container::ContainerListItem,
    service::SwarmServiceListItem, swarm::SwarmInspectInfo,
  },
  procedure::ProcedureState,
  repo::RepoState,
  server::{PeripheryInformation, ServerHealth, ServerState},
  stack::{StackService, StackState},
  stats::{SystemInformation, SystemStats},
  swarm::SwarmState,
};
use mogh_cache::CloneCache;
use tokio_util::sync::CancellationToken;

use crate::{
  config::core_config,
  connection::PeripheryConnections,
  helpers::{
    action_state::ActionStates, all_resources::AllResourcesById,
    builder::BuilderUsage, image_digest::ImageDigestCache,
  },
};

static DB_CLIENT: OnceLock<database::Client> = OnceLock::new();

pub fn db_client() -> &'static database::Client {
  DB_CLIENT.get().unwrap_or_else(|| {
    error!(
      "FATAL: db_client accessed before initialized | Ensure init_db_client() is called during startup | Exiting..."
    );
    std::process::exit(1)
  })
}

/// For an ignored test running Core's own code (which reads
/// [db_client]) against the throwaway MongoDB at
/// `KOMODO_TEST_MONGO_URI`: a database of its own (`name`, emptied
/// first) with Komodo's collections and indexes. The client is bound
/// to the runtime of the test which makes it (its connections end
/// with it), so one test of a run does this: it panics when the
/// client is set already.
#[cfg(test)]
pub async fn init_test_db_client(
  name: &str,
) -> &'static database::Client {
  let db = crate::helpers::index_use::live_database(name).await;
  let client = database::Client::from_database(db)
    .await
    .expect("Failed to create the collections");
  if DB_CLIENT.set(client).is_err() {
    panic!("db_client was set already: one test of a run sets it");
  }
  db_client()
}

/// Must be called in app startup sequence.
pub async fn init_db_client() {
  let init = async {
    let client = database::Client::new(&core_config().database)
      .await
      .context("failed to initialize database client")?;
    DB_CLIENT.set(client).map_err(|_| {
    anyhow!(
      "db_client initialized more than once - this should not happen"
    )
  })?;
    anyhow::Ok(())
  }
  .await;
  if let Err(e) = init {
    error!(
      "FATAL: Failed to initialize database::Client | {e:#} | Exiting..."
    );
    std::process::exit(1)
  }
}

/// server id => connection
pub fn periphery_connections() -> &'static PeripheryConnections {
  #[cfg(test)]
  if let Some(own) = own_periphery_connections::current() {
    return own;
  }
  static CONNECTIONS: OnceLock<PeripheryConnections> =
    OnceLock::new();
  CONNECTIONS.get_or_init(Default::default)
}

/// Periphery connections of a test's own, in place of the ones the
/// tests share ([periphery_connections]).
#[cfg(test)]
pub mod own_periphery_connections {
  use std::cell::Cell;

  use crate::connection::PeripheryConnections;

  thread_local! {
    static OWN: Cell<Option<&'static PeripheryConnections>> =
      const { Cell::new(None) };
  }

  /// While held, [super::periphery_connections] gives the test which
  /// took it Periphery connections of its own.
  #[must_use]
  pub struct Own;

  impl Drop for Own {
    fn drop(&mut self) {
      OWN.with(|own| own.set(None));
    }
  }

  /// Gives the test which calls it Periphery connections of its own,
  /// on its thread, where a `#[tokio::test]` runs all its tasks. A
  /// test with paused time needs them: while it waits a moment for
  /// the lock of the shared ones, which another test holds, its
  /// runtime is idle, so its time jumps ahead to its next timer.
  pub fn take() -> Own {
    let own: &'static PeripheryConnections =
      Box::leak(Box::default());
    OWN.with(|cell| cell.set(Some(own)));
    Own
  }

  pub(super) fn current() -> Option<&'static PeripheryConnections> {
    OWN.with(|own| own.get())
  }
}

pub fn action_states() -> &'static ActionStates {
  static ACTION_STATES: OnceLock<ActionStates> = OnceLock::new();
  ACTION_STATES.get_or_init(ActionStates::default)
}

#[derive(Default, Debug)]
pub struct History<Curr: Default, Prev> {
  pub curr: Curr,
  /// For the Stack / Deployment status caches,
  /// this is the previous lifecycle state.
  pub prev: Option<Prev>,
}

#[derive(Default, Clone, Debug)]
pub struct CachedSwarmStatus {
  pub id: String,
  pub state: SwarmState,
  pub inspect: Option<SwarmInspectInfo>,
  pub lists: Option<SwarmLists>,
  /// Store the error in communicating with Swarm
  pub err: Option<mogh_error::Serror>,
}

pub type SwarmStatusCache =
  CloneCache<String, Arc<CachedSwarmStatus>>;

pub fn swarm_status_cache() -> &'static SwarmStatusCache {
  static SWARM_STATUS_CACHE: OnceLock<SwarmStatusCache> =
    OnceLock::new();
  SWARM_STATUS_CACHE.get_or_init(Default::default)
}

#[derive(Default, Clone, Debug)]
pub struct CachedServerStatus {
  pub id: String,
  pub state: ServerState,
  pub health: Option<ServerHealth>,
  pub periphery_info: Option<PeripheryInformation>,
  pub system_info: Option<SystemInformation>,
  pub system_stats: Option<SystemStats>,
  pub docker: Option<DockerLists>,
  /// Store the error in reaching periphery
  pub err: Option<mogh_error::Serror>,
  /// How many Stacks and Deployments on the Server (not in Swarm mode)
  /// the status refresh left Unknown because Periphery answered
  /// without Docker lists (its Docker didn't list the containers, or
  /// it has no Docker client). 0 otherwise. The
  /// ServerDockerUnavailable alert is about them: a Server with none
  /// opens no alert.
  pub docker_unknown: usize,
}

pub type ServerStatusCache =
  CloneCache<String, Arc<CachedServerStatus>>;

pub fn server_status_cache() -> &'static ServerStatusCache {
  static SERVER_STATUS_CACHE: OnceLock<ServerStatusCache> =
    OnceLock::new();
  SERVER_STATUS_CACHE.get_or_init(Default::default)
}

#[derive(Default, Clone, Debug)]
pub struct CachedStackStatus {
  /// The stack id
  pub id: String,
  /// The stack state, considering healthcheck results.
  pub state: StackState,
  /// The stack state, ignoring healthcheck results.
  /// Used to decide whether a redeploy / update would change anything.
  pub lifecycle_state: StackState,
  /// The services connected to the stack
  pub services: Vec<StackService>,
}

pub type StackStatusCache =
  CloneCache<String, Arc<History<CachedStackStatus, StackState>>>;

pub fn stack_status_cache() -> &'static StackStatusCache {
  static STACK_STATUS_CACHE: OnceLock<StackStatusCache> =
    OnceLock::new();
  STACK_STATUS_CACHE.get_or_init(Default::default)
}

#[derive(Default, Clone, Debug)]
pub struct CachedDeploymentStatus {
  /// The deployment id
  pub id: String,
  /// The deployment state, considering healthcheck results.
  pub state: DeploymentState,
  /// The deployment state, ignoring healthcheck results.
  /// Used to decide whether a redeploy / update would change anything.
  pub lifecycle_state: DeploymentState,
  pub container: Option<ContainerListItem>,
  pub service: Option<SwarmServiceListItem>,
  pub image_digests: Option<Vec<ImageDigest>>,
}

/// Cache of ids to status
pub type DeploymentStatusCache = CloneCache<
  String,
  Arc<History<CachedDeploymentStatus, DeploymentState>>,
>;

/// Cache of ids to status
pub fn deployment_status_cache() -> &'static DeploymentStatusCache {
  static DEPLOYMENT_STATUS_CACHE: OnceLock<DeploymentStatusCache> =
    OnceLock::new();
  DEPLOYMENT_STATUS_CACHE.get_or_init(Default::default)
}

pub type BuildStateCache = CloneCache<String, BuildState>;

pub fn build_state_cache() -> &'static BuildStateCache {
  static BUILD_STATE_CACHE: OnceLock<BuildStateCache> =
    OnceLock::new();
  BUILD_STATE_CACHE.get_or_init(Default::default)
}

#[derive(Default, Clone, Debug)]
pub struct CachedRepoStatus {
  pub latest_hash: Option<String>,
  pub latest_message: Option<String>,
  /// When the commit was read from Periphery (ms), 0 if never.
  pub checked_at: i64,
  /// The Repo's `info.last_pulled_at` when the commit was read: a
  /// Clone / Pull run by Komodo since changes it.
  pub pulled_at: i64,
}

pub type RepoStatusCache = CloneCache<String, Arc<CachedRepoStatus>>;

pub fn repo_status_cache() -> &'static RepoStatusCache {
  static REPO_STATUS_CACHE: OnceLock<RepoStatusCache> =
    OnceLock::new();
  REPO_STATUS_CACHE.get_or_init(Default::default)
}

pub type RepoStateCache = CloneCache<String, RepoState>;

pub fn repo_state_cache() -> &'static RepoStateCache {
  static REPO_STATE_CACHE: OnceLock<RepoStateCache> = OnceLock::new();
  REPO_STATE_CACHE.get_or_init(Default::default)
}

pub type ProcedureStateCache = CloneCache<String, ProcedureState>;

pub fn procedure_state_cache() -> &'static ProcedureStateCache {
  static PROCEDURE_STATE_CACHE: OnceLock<ProcedureStateCache> =
    OnceLock::new();
  PROCEDURE_STATE_CACHE.get_or_init(Default::default)
}

pub type ActionStateCache = CloneCache<String, ActionState>;

pub fn action_state_cache() -> &'static ActionStateCache {
  static ACTION_STATE_CACHE: OnceLock<ActionStateCache> =
    OnceLock::new();
  ACTION_STATE_CACHE.get_or_init(Default::default)
}

/// Store all resources in local cache for fast lookup
pub fn all_resources_cache() -> &'static ArcSwap<AllResourcesById> {
  static ALL_RESOURCES: OnceLock<ArcSwap<AllResourcesById>> =
    OnceLock::new();
  ALL_RESOURCES.get_or_init(Default::default)
}

/// Maps Image name => (Digest, valid until ms).
/// Cache the latest queried image digests in order
/// to infer whether deployments / stacks have updates available.
pub fn image_digest_cache() -> &'static ImageDigestCache {
  static IMAGE_DIGEST_CACHE: OnceLock<Arc<ImageDigestCache>> =
    OnceLock::new();
  IMAGE_DIGEST_CACHE.get_or_init(ImageDigestCache::new)
}

/// Maps Builder id => downstream count map (eg server id => active count)
type BuilderUsageCache = CloneCache<String, Arc<BuilderUsage>>;

/// For builders with multiple downstream machines to choose.
/// Stores active build count for each downstream.
/// Maps Builder id => downstream count map
pub fn builder_usage_cache() -> &'static BuilderUsageCache {
  static BUILDER_USAGE_CACHE: OnceLock<BuilderUsageCache> =
    OnceLock::new();
  BUILDER_USAGE_CACHE.get_or_init(Default::default)
}

type CancelCache = CloneCache<String, CancellationToken>;

/// Maps procedure id => CancellationToken
pub fn procedure_cancel_cache() -> &'static CancelCache {
  static PROCEDURE_CANCEL_CACHE: OnceLock<CancelCache> =
    OnceLock::new();
  PROCEDURE_CANCEL_CACHE.get_or_init(Default::default)
}

/// Maps update id => CancellationToken
pub fn action_cancel_cache() -> &'static CancelCache {
  static ACTION_CANCEL_CACHE: OnceLock<CancelCache> = OnceLock::new();
  ACTION_CANCEL_CACHE.get_or_init(Default::default)
}
