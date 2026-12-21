use std::{collections::HashMap, sync::OnceLock};

use anyhow::Context;
use bson::{Document, doc};
use derive_builder::Builder;
use derive_default_builder::DefaultBuilder;
use indexmap::IndexSet;
use partial_derive2::Partial;
use serde::{
  Deserialize, Serialize,
  de::{IntoDeserializer, Visitor, value::MapAccessDeserializer},
};
use strum::Display;
use typeshare::typeshare;

use crate::{
  deserializers::{
    env_vars_deserializer, file_contents_deserializer,
    option_env_vars_deserializer, option_file_contents_deserializer,
    option_maybe_string_i64_deserializer,
    option_string_list_deserializer, string_list_deserializer,
  },
  entities::{
    EnvironmentVar, ImageDigest,
    docker::{
      container::ContainerStateStatusEnum,
      service::SwarmServiceListItem,
    },
    environment_vars_from_str,
    swarm::SwarmState,
  },
};

use super::{
  FileContents, SystemCommand, default_branch, default_git_https,
  default_git_provider, default_webhook_enabled,
  docker::container::ContainerListItem,
  resource::{Resource, ResourceListItem, ResourceQuery},
};

mod inline;
pub use inline::{
  INLINE_MANIFEST, MAX_INLINE_BYTES, MAX_INLINE_FILES,
  validate_inline_path,
};

pub mod resolution;
pub use resolution::*;

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  StackSchema, "Stack", Stack,
  deps: [StackConfig, StackInfo]
);

#[typeshare]
pub type Stack = Resource<StackConfig, StackInfo>;

impl Stack {
  /// If fresh is passed, it will bypass the deployed project name.
  /// and get the most up to date one from just project_name field falling back to stack name.
  pub fn project_name(&self, fresh: bool) -> String {
    if !fresh
      && let Some(project_name) = &self.info.deployed_project_name
    {
      return project_name.clone();
    }
    if self.config.project_name.is_empty() {
      self.name.clone()
    } else {
      self.config.project_name.clone()
    }
  }

  pub fn compose_file_paths(&self) -> &[String] {
    if self.config.file_paths.is_empty() {
      default_stack_file_paths()
    } else {
      &self.config.file_paths
    }
  }

  pub fn is_compose_file(&self, path: &str) -> bool {
    // First make sure its not a config file, which *could* also include
    // other compose files not directly treated as compose.
    if self.is_config_file(path) {
      return false;
    }
    for compose_path in self.compose_file_paths() {
      if path.ends_with(compose_path) {
        return true;
      }
    }
    false
  }

  pub fn is_config_file(&self, path: &str) -> bool {
    for file in &self.config.config_files {
      if path.ends_with(&file.path) {
        return true;
      }
    }
    false
  }

  /// Get tracked additional env files (those that Komodo should manage)
  fn tracked_env_files(&self) -> impl Iterator<Item = &str> {
    self
      .config
      .additional_env_files
      .iter()
      .filter(|f| f.track)
      .map(|f| f.path.as_str())
  }

  pub fn all_tracked_file_paths(&self) -> Vec<String> {
    let mut res = self
      .compose_file_paths()
      .iter()
      .cloned()
      // Makes sure to dedup them, while maintaining ordering
      .collect::<IndexSet<_>>();
    res.extend(self.tracked_env_files().map(str::to_string));
    res.extend(
      self.config.config_files.iter().map(|f| f.path.clone()),
    );
    res.extend(
      self
        .config
        .inline_files
        .iter()
        .map(|file| file.path.clone()),
    );
    res.into_iter().collect()
  }

  pub fn all_file_dependencies(&self) -> Vec<StackFileDependency> {
    let mut res = self
      .compose_file_paths()
      .iter()
      .cloned()
      .map(StackFileDependency::full_redeploy)
      // Makes sure to dedup them, while maintaining ordering
      .collect::<IndexSet<_>>();
    res.extend(
      self
        .tracked_env_files()
        .map(|p| StackFileDependency::full_redeploy(p.to_string())),
    );
    res.extend(self.config.config_files.clone());
    for file in &self.config.inline_files {
      if !res.iter().any(|tracked| tracked.path == file.path) {
        res.insert(StackFileDependency::full_redeploy(
          file.path.clone(),
        ));
      }
    }
    res.into_iter().collect()
  }
}

fn default_stack_file_paths() -> &'static [String] {
  static DEFAULT_FILE_PATHS: OnceLock<Vec<String>> = OnceLock::new();
  DEFAULT_FILE_PATHS
    .get_or_init(|| vec![String::from("compose.yaml")])
}

#[typeshare]
pub type StackListItem = ResourceListItem<StackListItemInfo>;

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  StackListItemSchema, "StackListItem", StackListItem,
  deps: [StackListItemInfo]
);

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackListItemInfo {
  /// The swarm that stack is deployed on, when in Swarm mode.
  pub swarm_id: String,
  /// The name of the swarm that stack is deployed on, when in Swarm mode.
  #[serde(default)]
  pub swarm_name: String,
  /// The server that stack is deployed on, when in Server mode.
  pub server_id: String,
  /// The name of the server that stack is deployed on, when in Server mode.
  #[serde(default)]
  pub server_name: String,
  /// Whether stack is using files on host mode
  pub files_on_host: bool,
  /// Whether stack has file contents defined.
  pub file_contents: bool,
  /// Linked repo, if one is attached.
  pub linked_repo: String,
  /// The name of the linked repo, if one is attached.
  #[serde(default)]
  pub linked_repo_name: String,
  /// The git provider domain
  pub git_provider: String,
  /// The configured repo
  pub repo: String,
  /// The configured branch
  pub branch: String,
  /// Full link to the repo.
  pub repo_link: String,
  /// The stack state
  pub state: StackState,
  /// A string given by docker conveying the status of the stack.
  pub status: Option<String>,
  /// The services that are part of the stack: every service its
  /// latest files declare (`latest_services`), and the
  /// `deployed_services` they don't declare. With none of its
  /// deployed services on the host, only the `latest_services`.
  pub services: Vec<StackServiceWithUpdate>,
  /// Whether stack has auto_update_all_services enabled.
  pub auto_update_all_services: bool,
  /// Whether the compose project is missing on the host.
  /// Ie, it does not show up in `docker compose ls`.
  /// If true, and the stack is not Down, this is an unhealthy state.
  pub project_missing: bool,
  /// If any compose files are missing in the repo, the path will be here.
  /// If there are paths here, this is an unhealthy state, and deploying will fail.
  pub missing_files: Vec<String>,
  /// Deployed short commit hash, or null. Only for repo based stacks.
  pub deployed_hash: Option<String>,
  /// Latest short commit hash, or null. Only for repo based stacks
  pub latest_hash: Option<String>,
}

impl StackListItemInfo {
  pub fn update_available(&self) -> bool {
    self.services.iter().any(|s| s.update_available)
  }
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackServiceWithUpdate {
  pub service: String,
  /// The service's (current) image
  pub image: String,
  /// The latest image (if different than current)
  pub latest_image: Option<String>,
  /// Whether there is a newer image available for this service
  pub update_available: bool,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Serialize,
  Deserialize,
  Display,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
// Do this one snake_case in line with DeploymentState.
// Also in line with docker terminology.
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum StackState {
  /// The stack is currently re/deploying
  Deploying,
  /// All containers are running.
  Running,
  /// All containers are paused
  Paused,
  /// All containers are stopped. In Swarm mode: the stack's
  /// services exist, but run no tasks (scaled to 0, or finished jobs).
  Stopped,
  /// All containers are created
  Created,
  /// All containers are restarting
  Restarting,
  /// All containers are dead
  Dead,
  /// All containers are removing
  Removing,
  /// The containers are in a mix of states, a service is missing its container,
  /// or a running container's healthcheck reports `unhealthy`.
  Unhealthy,
  /// The stack is not deployed
  Down,
  /// Server not reachable for status
  #[default]
  Unknown,
}

impl StackState {
  /// The stack is up: `Running`, or `Unhealthy`
  /// (containers running but failing healthchecks, in mixed states, or missing).
  pub fn is_up(&self) -> bool {
    matches!(self, StackState::Running | StackState::Unhealthy)
  }
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackInfo {
  /// If any of the expected compose / additional files are missing in the repo,
  /// they will be stored here.
  #[serde(default)]
  pub missing_files: Vec<String>,

  /// The deployed project name.
  /// This is updated whenever Komodo successfully deploys the stack.
  /// If it is present, Komodo will use it for actions over other options,
  /// to ensure control is maintained after changing the project name (there is no rename compose project api).
  pub deployed_project_name: Option<String>,

  /// Deployed short commit hash, or null. Only for repo based stacks.
  pub deployed_hash: Option<String>,
  /// Deployed commit message, or null. Only for repo based stacks
  pub deployed_message: Option<String>,
  /// The deployed compose / additional file contents.
  /// This is updated whenever Komodo successfully deploys the stack.
  /// Returned as is with Write on the Stack, masked with only the
  /// Inspect permission, null without either (see
  /// [GetStack][crate::api::read::GetStack]).
  pub deployed_contents: Option<Vec<FileContents>>,
  /// The deployed services: their names, container names and images
  /// as Komodo last deployed them.
  /// This is updated whenever Komodo successfully deploys the stack
  /// (a deploy of only some services updates those services and the
  /// ones they depend on), and when a destroy of some services takes
  /// down ones which were removed from its files (dropped; an empty
  /// list once none is left). Null until a deploy succeeds.
  pub deployed_services: Option<Vec<StackServiceNames>>,
  /// The output of `docker compose config`.
  /// This is updated whenever Komodo successfully deploys the stack.
  /// Returned as is with Write on the Stack, masked with only the
  /// Inspect permission, null without either (see
  /// [GetStack][crate::api::read::GetStack]).
  pub deployed_config: Option<String>,
  /// The latest service names.
  /// This is updated whenever the stack cache refreshes, using the latest file contents (either db defined or remote).
  #[serde(default)]
  pub latest_services: Vec<StackServiceNames>,

  /// The remote compose / additional file contents, whether on host or in repo.
  /// This is updated whenever Komodo refreshes the stack cache.
  /// It will be empty if the file is defined directly in the stack config.
  /// Returned as is with Write on the Stack, masked with only the
  /// Inspect permission, null without either (see
  /// [GetStack][crate::api::read::GetStack]).
  pub remote_contents: Option<Vec<StackRemoteFileContents>>,
  /// If there was an error in getting the remote contents, it will be here.
  /// Returned as is with Write on the Stack, masked with only the
  /// Inspect permission, null without either (see
  /// [GetStack][crate::api::read::GetStack]).
  pub remote_errors: Option<Vec<FileContents>>,

  /// Latest commit hash, or null
  pub latest_hash: Option<String>,
  /// Latest commit message, or null
  pub latest_message: Option<String>,

  /// Internal resolution identity and dependency fingerprints, excluded from public responses.
  #[serde(default, skip_serializing)]
  #[typeshare(skip)]
  #[cfg_attr(feature = "utoipa", schema(ignore))]
  pub resolution: Option<ComposeResolutionState>,

  /// Last discovery snapshot used as a comparison baseline, not deployment proof.
  #[serde(default, skip_serializing)]
  #[typeshare(skip)]
  #[cfg_attr(feature = "utoipa", schema(ignore))]
  pub comparison_resolution: Option<AcceptedComposeResolution>,
}

impl StackInfo {
  /// Persist private cache evidence without exposing it through normal API serialization.
  pub fn to_document(&self) -> bson::ser::Result<Document> {
    let mut document = bson::to_document(self)?;
    if let Some(resolution) = &self.resolution {
      document.insert("resolution", bson::to_bson(resolution)?);
    }
    if let Some(resolution) = &self.comparison_resolution {
      document
        .insert("comparison_resolution", bson::to_bson(resolution)?);
    }
    Ok(document)
  }
}

#[typeshare(serialized_as = "Partial<StackConfig>")]
pub type _PartialStackConfig = PartialStackConfig;

/// The compose file configuration.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, Builder, Partial)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[partial_derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(
  feature = "schemars",
  partial_derive(schemars::JsonSchema)
)]
#[diff_derive(Debug, Clone, Default, Serialize, Deserialize)]
#[partial(skip_serializing_none, from, diff)]
pub struct StackConfig {
  /// The Swarm to deploy the Stack on, setting the Stack into Swarm mode.
  ///
  /// Note. If both swarm_id and server_id are set,
  /// swarm_id overrides server_id and the Stack will be in Swarm mode.
  #[serde(default, alias = "swarm")]
  #[partial_attr(serde(alias = "swarm"))]
  #[cfg_attr(
    feature = "schemars",
    partial_attr(schemars(rename = "swarm"))
  )]
  #[builder(default)]
  pub swarm_id: String,

  /// The Server to deploy the Stack on, setting the Stack into Compose mode.
  ///
  /// Note. If both swarm_id and server_id are set,
  /// swarm_id overrides server_id and the Stack will be in Swarm mode.
  #[serde(default, alias = "server")]
  #[partial_attr(serde(alias = "server"))]
  #[cfg_attr(
    feature = "schemars",
    partial_attr(schemars(rename = "server"))
  )]
  #[builder(default)]
  pub server_id: String,

  /// Configure quick links that are displayed in the resource header
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub links: Vec<String>,

  /// Optionally specify a custom project name for the stack.
  /// If this is empty string, it will default to the stack name.
  /// Used with `docker compose -p {project_name}` / `docker stack deploy {project_name}`.
  ///
  /// Note. Can be used to import pre-existing stacks with names that do not match Stack name.
  #[serde(default)]
  #[builder(default)]
  pub project_name: String,

  /// Whether to automatically `compose pull` before redeploying stack.
  /// Ensures the latest images are deployed.
  ///
  /// The pull passes `--ignore-buildable`, so services with a `build`
  /// section are skipped rather than failing the pull. Note this also
  /// means a service declaring both `image` and `build` is not pulled.
  ///
  /// Note. Auto Update ignores this and always pulls. Without a pull
  /// `compose up` finds nothing to do, and the same image update
  /// would be rediscovered on every poll.
  ///
  /// Note. Not used in Swarm mode.
  #[serde(default = "default_auto_pull")]
  #[builder(default = "default_auto_pull()")]
  #[partial_default(default_auto_pull())]
  pub auto_pull: bool,

  /// Whether to `docker compose build` before `compose down` / `compose up`.
  /// Combine with build_extra_args for custom behaviors.
  ///
  /// Note. Not used in Swarm mode.
  #[serde(default)]
  #[builder(default)]
  pub run_build: bool,

  /// Whether to poll for any updates to the images.
  #[serde(default)]
  #[builder(default)]
  pub poll_for_updates: bool,

  /// Whether to automatically redeploy when
  /// newer images are found. Will implicitly
  /// enable `poll_for_updates`, you don't need to
  /// enable both.
  ///
  /// The redeploy always pulls, regardless of `auto_pull`.
  #[serde(default)]
  #[builder(default)]
  pub auto_update: bool,

  /// If auto update is enabled, Komodo will
  /// by default only update the specific services
  /// with image updates. If this parameter is set to true,
  /// Komodo will redeploy the whole Stack (all services).
  #[serde(default)]
  #[builder(default)]
  pub auto_update_all_services: bool,

  /// Ignore certain services during Global Auto Update polling.
  /// Services listed here are skipped only in the global auto-update flow.
  /// Manual checks still include all services.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub auto_update_skip_services: Vec<String>,

  /// Whether to pass `--force-recreate` to `docker compose up`.
  /// Recreates the containers even if the compose config and images
  /// are unchanged, eg. to pick up changes to a bind mounted config file.
  ///
  /// Unlike `destroy_before_deploy`, the project network and any
  /// anonymous volumes are preserved, and services are recreated
  /// one at a time rather than the whole Stack being taken down first.
  ///
  /// In Swarm mode, every service of the Stack is restarted after
  /// `docker stack deploy` with `docker service update --force`
  /// (rolling, following each service's update config).
  #[serde(default)]
  #[builder(default)]
  pub force_recreate: bool,

  /// Whether to run `docker compose down` before `compose up`.
  ///
  /// Note. A partial (per service) deploy removes just the given
  /// services (`compose rm -sf`) rather than taking down the whole
  /// project, so the project network and any services which
  /// `depends_on` them keep running.
  ///
  /// Note. In Swarm mode this runs `docker stack rm` instead.
  #[serde(default)]
  #[builder(default)]
  pub destroy_before_deploy: bool,

  /// Whether to skip secret interpolation into the stack environment variables.
  #[serde(default)]
  #[builder(default)]
  pub skip_secret_interp: bool,

  /// Choose a Komodo Repo (Resource) to source the compose files.
  #[serde(default)]
  #[builder(default)]
  pub linked_repo: String,

  /// The git provider domain. Default: github.com
  #[serde(default = "default_git_provider")]
  #[builder(default = "default_git_provider()")]
  #[partial_default(default_git_provider())]
  pub git_provider: String,

  /// Whether to use https to clone the repo (versus http). Default: true
  ///
  /// Note. Komodo does not currently support cloning repos via ssh.
  #[serde(default = "default_git_https")]
  #[builder(default = "default_git_https()")]
  #[partial_default(default_git_https())]
  pub git_https: bool,

  /// The git account used to access private repos.
  /// Passing empty string can only clone public repos.
  ///
  /// Note. A token for the account must be available in the core config or the builder server's periphery config
  /// for the configured git provider.
  #[serde(default)]
  #[builder(default)]
  pub git_account: String,

  /// The repo used as the source of the build.
  /// {namespace}/{repo_name}
  #[serde(default)]
  #[builder(default)]
  pub repo: String,

  /// The branch of the repo.
  #[serde(default = "default_branch")]
  #[builder(default = "default_branch()")]
  #[partial_default(default_branch())]
  pub branch: String,

  /// Optionally set a specific commit hash.
  #[serde(default)]
  #[builder(default)]
  pub commit: String,

  /// Optionally set a specific clone path
  #[serde(default)]
  #[builder(default)]
  pub clone_path: String,

  /// By default, the Stack will `git pull` the repo after it is first cloned.
  /// If this option is enabled, the repo folder will be deleted and recloned instead.
  #[serde(default)]
  #[builder(default)]
  pub reclone: bool,

  /// Whether incoming webhooks actually trigger action.
  #[serde(default = "default_webhook_enabled")]
  #[builder(default = "default_webhook_enabled()")]
  #[partial_default(default_webhook_enabled())]
  pub webhook_enabled: bool,

  /// Optionally provide an alternate webhook secret for this stack.
  /// If its an empty string, use the default secret from the config.
  #[serde(default)]
  #[builder(default)]
  pub webhook_secret: String,

  /// By default, the Stack will `DeployStackIfChanged`.
  /// If this option is enabled, will always run `DeployStack` without diffing.
  #[serde(default)]
  #[builder(default)]
  pub webhook_force_deploy: bool,

  /// If this is checked, the stack will source the files on the host.
  /// Use `run_directory` and `file_paths` to specify the path on the host.
  /// This is useful for those who wish to setup their files on the host,
  /// rather than defining the contents in UI or in a git repo.
  #[serde(default)]
  #[builder(default)]
  pub files_on_host: bool,

  /// Directory to change to (`cd`) before running `docker compose up -d`.
  #[serde(default)]
  #[builder(default)]
  pub run_directory: String,

  /// Add paths to compose files, relative to the run path.
  /// If this is empty, will use file `compose.yaml`.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub file_paths: Vec<String>,

  /// The name of the written environment file before `docker compose up`.
  /// Relative to the run directory root.
  /// Default: .env
  ///
  /// In Swarm mode, where `docker stack deploy` has no `--env-file`,
  /// the env files are read the way `docker compose --env-file` reads
  /// them, and passed as the environment of `docker stack deploy`.
  #[serde(default = "default_env_file_path")]
  #[builder(default = "default_env_file_path()")]
  #[partial_default(default_env_file_path())]
  pub env_file_path: String,

  /// Add additional env files to attach with `--env-file`.
  /// Relative to the run directory root. They come before the
  /// `env_file_path` file, which overrides them.
  ///
  /// In Swarm mode, they are read the way `docker compose --env-file`
  /// reads them, and passed as the environment of `docker stack deploy`.
  ///
  /// Note. It is already included as an `additional_file`.
  /// Don't add it again there.
  #[serde(default)]
  #[partial_attr(serde(default))]
  #[builder(default)]
  pub additional_env_files: Vec<AdditionalEnvFile>,

  /// Add additional config files either in repo or on host to track.
  /// Can add any files associated with the stack to enable editing them in the UI.
  /// Doing so will also include diffing these when deciding to deploy in `DeployStackIfChanged`.
  /// Relative to the run directory.
  ///
  /// Note. If the config file is .env and should be included in compose command
  /// using `--env-file`, add it to `additional_env_files` instead.
  #[serde(default)]
  #[partial_attr(serde(default))]
  #[builder(default)]
  pub config_files: Vec<StackFileDependency>,

  /// Whether to send StackStateChange alerts for this stack.
  #[serde(default = "default_send_alerts")]
  #[builder(default = "default_send_alerts()")]
  #[partial_default(default_send_alerts())]
  pub send_alerts: bool,

  /// Whether to send StackUnhealthy alerts for this stack,
  /// opened when a service's container is running but failing its healthcheck.
  #[serde(default = "default_send_alerts")]
  #[builder(default = "default_send_alerts()")]
  #[partial_default(default_send_alerts())]
  pub send_unhealthy_alerts: bool,

  /// Used with `registry_account` to login to a registry before docker compose up.
  #[serde(default)]
  #[builder(default)]
  pub registry_provider: String,

  /// Used with `registry_provider` to login to a registry before docker compose up.
  #[serde(default)]
  #[builder(default)]
  pub registry_account: String,

  /// The optional command to run before the Stack is deployed.
  #[serde(default)]
  #[builder(default)]
  pub pre_deploy: SystemCommand,

  /// The optional command to run after the Stack is deployed.
  #[serde(default)]
  #[builder(default)]
  pub post_deploy: SystemCommand,

  /// The extra arguments to pass to the deploy command.
  ///
  /// - For Compose stack, uses `docker compose up -d [EXTRA_ARGS]`.
  /// - For Swarm mode. `docker stack deploy [EXTRA_ARGS] STACK_NAME`
  ///
  /// If empty, no extra arguments will be passed.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub extra_args: Vec<String>,

  /// The extra arguments to pass after `docker compose build`.
  /// If empty, no extra build arguments will be passed.
  /// Only used if `run_build: true`
  ///
  /// Note. Not used in Swarm mode.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub build_extra_args: Vec<String>,

  /// Optional command wrapper for secrets management tools.
  /// Wraps the docker compose up command with a prefix command.
  /// Use [[COMPOSE_COMMAND]] as placeholder for the full compose command.
  ///
  /// Examples:
  /// - "op run -- [[COMPOSE_COMMAND]]" (1password CLI)
  /// - "sops exec-file --no-fifo /path/to/secret.env '[[COMPOSE_COMMAND]]'" (sops)
  #[serde(default)]
  #[builder(default)]
  pub compose_cmd_wrapper: String,

  /// Which compose subcommands should use the wrapper.
  /// Valid values for Compose: "config", "build", "pull", "up", "run"
  /// Valid values for Swarm: "config", "deploy"
  /// Default: [] (empty). If empty and wrapper is set, defaults to ["up"] (Compose) or ["deploy"] (Swarm).
  /// Set to ["config", "build", "pull", "up"] for sops exec-file with {} placeholder.
  #[serde(
    default = "default_wrapper_include",
    deserialize_with = "string_list_deserializer"
  )]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default = "default_wrapper_include()")]
  pub compose_cmd_wrapper_include: Vec<String>,

  /// Ignore certain services declared in the compose file when checking
  /// the stack status (container state and healthcheck results).
  /// For example, an init service might be exited, but the
  /// stack should be healthy. This init service should be in `ignore_services`
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub ignore_services: Vec<String>,

  /// The contents of the file directly, for management in the UI.
  /// If this is empty, it will fall back to checking git config for
  /// repo based compose file.
  /// Supports variable / secret interpolation.
  ///
  /// Returned as is to users with Write on the Stack, masked for
  /// everyone else (the secrets Komodo knows shown as `<NAME>`).
  #[serde(default, deserialize_with = "file_contents_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_file_contents_deserializer"
  ))]
  #[builder(default)]
  pub file_contents: String,

  /// UI companion sources, relative to the managed source directory.
  /// These are not additional Compose roots unless explicitly listed in file_paths.
  #[serde(default)]
  #[builder(default)]
  pub inline_files: Vec<FileContents>,

  /// The environment variables passed to the compose file.
  /// They will be written to path defined in env_file_path,
  /// which is given relative to the run directory.
  ///
  /// If it is empty, no file will be written.
  ///
  /// In Swarm mode they are used for interpolation the same way,
  /// see `env_file_path`.
  ///
  /// Returned as is to users with Write on the Stack, masked for
  /// everyone else (the secrets Komodo knows shown as `<NAME>`).
  #[serde(default, deserialize_with = "env_vars_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_env_vars_deserializer"
  ))]
  #[builder(default)]
  pub environment: String,
}

impl StackConfig {
  pub fn builder() -> StackConfigBuilder {
    StackConfigBuilder::default()
  }

  pub fn env_vars(&self) -> anyhow::Result<Vec<EnvironmentVar>> {
    environment_vars_from_str(&self.environment)
      .context("Invalid environment")
  }
}

fn default_env_file_path() -> String {
  String::from(".env")
}

fn default_auto_pull() -> bool {
  true
}

fn default_send_alerts() -> bool {
  true
}

fn default_wrapper_include() -> Vec<String> {
  vec![]
}

impl Default for StackConfig {
  fn default() -> Self {
    Self {
      swarm_id: Default::default(),
      server_id: Default::default(),
      project_name: Default::default(),
      run_directory: Default::default(),
      file_paths: Default::default(),
      files_on_host: Default::default(),
      registry_provider: Default::default(),
      registry_account: Default::default(),
      file_contents: Default::default(),
      inline_files: Default::default(),
      auto_pull: default_auto_pull(),
      poll_for_updates: Default::default(),
      auto_update: Default::default(),
      auto_update_all_services: Default::default(),
      auto_update_skip_services: Default::default(),
      ignore_services: Default::default(),
      pre_deploy: Default::default(),
      post_deploy: Default::default(),
      extra_args: Default::default(),
      environment: Default::default(),
      env_file_path: default_env_file_path(),
      additional_env_files: Default::default(),
      config_files: Default::default(),
      run_build: Default::default(),
      force_recreate: Default::default(),
      destroy_before_deploy: Default::default(),
      build_extra_args: Default::default(),
      compose_cmd_wrapper: Default::default(),
      compose_cmd_wrapper_include: default_wrapper_include(),
      skip_secret_interp: Default::default(),
      linked_repo: Default::default(),
      git_provider: default_git_provider(),
      git_https: default_git_https(),
      repo: Default::default(),
      branch: default_branch(),
      commit: Default::default(),
      clone_path: Default::default(),
      reclone: Default::default(),
      git_account: Default::default(),
      webhook_enabled: default_webhook_enabled(),
      webhook_secret: Default::default(),
      webhook_force_deploy: Default::default(),
      send_alerts: default_send_alerts(),
      send_unhealthy_alerts: default_send_alerts(),
      links: Default::default(),
    }
  }
}

#[cfg(feature = "utoipa")]
impl utoipa::PartialSchema for PartialStackConfig {
  fn schema()
  -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    utoipa::schema!(#[inline] std::collections::HashMap<String, serde_json::Value>).into()
  }
}

#[cfg(feature = "utoipa")]
impl utoipa::ToSchema for PartialStackConfig {}

#[typeshare]
#[derive(
  Debug, Clone, Default, PartialEq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ComposeProject {
  /// The compose project name.
  pub name: String,
  /// The status of the project, as returned by docker.
  pub status: Option<String>,
  /// The compose files included in the project.
  pub compose_files: Vec<String>,
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackServiceNames {
  /// The name of the service
  pub service_name: String,
  /// Will either be the declared container_name in the compose file,
  /// or a pattern to match auto named containers.
  ///
  /// Auto named containers are composed of three parts:
  ///
  /// 1. The name of the compose project (top level name field of compose file).
  ///    This defaults to the name of the parent folder of the compose file.
  ///    Komodo will always set it to be the name of the stack, but imported stacks
  ///    will have a different name.
  /// 2. The service name
  /// 3. The replica number
  ///
  /// Example: stacko-mongo-1.
  ///
  /// This stores only 1. and 2., ie stacko-mongo.
  /// Containers will be matched via regex like `^container_name-?[0-9]*$``
  ///
  /// Note. Setting container_name is not supported by Swarm. In Swarm
  /// mode this is the Swarm service name, `{stack}_{service}`.
  pub container_name: String,
  /// The services image.
  #[serde(default)]
  pub image: String,
  /// Store the associated image digest.
  /// This includes both the image name / tag, and the specific digest hash.
  pub image_digest: Option<ImageDigest>,
}

/// A stack service, whether server or swarm based.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackService {
  /// The stack which the service is a part of.
  pub stack_id: String,
  /// The name of the stack which the service is a part of.
  #[serde(default)]
  pub stack_name: String,
  /// The service name
  pub service: String,
  /// The service image
  pub image: String,
  /// The container (Server mode)
  pub container: Option<ContainerListItem>,
  /// The service (Swarm mode)
  pub swarm_service: Option<SwarmServiceListItem>,
  /// The service state
  pub state: StackServiceState,
  /// The service image digests
  pub image_digests: Option<Vec<ImageDigest>>,
  /// Whether the latest files declare the service, but no deploy of
  /// the Stack brought it up (eg. it was just added to the files, or
  /// is of an inactive profile). Such a service is listed without
  /// counting for the state of the Stack, shows no image update, and
  /// auto update doesn't deploy it: Komodo's deploys don't touch it.
  /// False for the services of a Stack Komodo never deployed (eg. an
  /// imported one), which are all taken as deployed.
  #[serde(default)]
  pub not_deployed: bool,
}

/// Combined state options for
/// both Server and Swarm based Stacks.
#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Default,
  Serialize,
  Deserialize,
  Display,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum StackServiceState {
  /// (Swarm) All tasks OK
  Healthy,
  /// (Swarm) Some tasks don't match desired state.
  /// (Container) Container is running, but its healthcheck reports `unhealthy`.
  Unhealthy,
  /// (Swarm) All tasks down.
  Down,
  /// (Container) Container is running
  Running,
  /// (Container) Container is created
  Created,
  /// (Container) Container is paused
  Paused,
  /// (Container) Container is restarting
  Restarting,
  /// (Container) Container is exited
  Exited,
  /// (Container) Container is stopping
  Stopping,
  /// (Container) Container is removing
  Removing,
  /// (Container) Container is dead
  Dead,
  /// Unknown case
  #[default]
  Unknown,
}

impl From<SwarmState> for StackServiceState {
  fn from(value: SwarmState) -> Self {
    match value {
      SwarmState::Healthy => StackServiceState::Healthy,
      SwarmState::Unhealthy => StackServiceState::Unhealthy,
      SwarmState::Down => StackServiceState::Down,
      SwarmState::Unknown => StackServiceState::Unknown,
    }
  }
}

impl From<ContainerStateStatusEnum> for StackServiceState {
  fn from(value: ContainerStateStatusEnum) -> Self {
    match value {
      ContainerStateStatusEnum::Running => StackServiceState::Running,
      ContainerStateStatusEnum::Created => StackServiceState::Created,
      ContainerStateStatusEnum::Paused => StackServiceState::Paused,
      ContainerStateStatusEnum::Restarting => {
        StackServiceState::Restarting
      }
      ContainerStateStatusEnum::Exited => StackServiceState::Exited,
      ContainerStateStatusEnum::Stopping => {
        StackServiceState::Stopping
      }
      ContainerStateStatusEnum::Removing => {
        StackServiceState::Removing
      }
      ContainerStateStatusEnum::Dead => StackServiceState::Dead,
      ContainerStateStatusEnum::Empty => StackServiceState::Unknown,
    }
  }
}

/// The effective state of a container, considering healthcheck results.
impl From<&ContainerListItem> for StackServiceState {
  fn from(container: &ContainerListItem) -> Self {
    if container.is_unhealthy() {
      StackServiceState::Unhealthy
    } else {
      container.state.into()
    }
  }
}

#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackActionState {
  pub pulling: bool,
  pub deploying: bool,
  pub starting: bool,
  pub restarting: bool,
  pub pausing: bool,
  pub unpausing: bool,
  pub stopping: bool,
  pub destroying: bool,
  /// The RunStackService runs in progress. They don't make the Stack
  /// busy: a run may last as long as its command, and Stop / Destroy
  /// must still be able to end it.
  #[serde(default)]
  pub running_services: u32,
}

#[typeshare]
pub type StackQuery = ResourceQuery<StackQuerySpecifics>;

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  StackQuerySchema, "StackQuery", StackQuery,
  deps: [StackQuerySpecifics]
);

#[typeshare]
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum StackSortBy {
  /// Sort by name. Default.
  #[default]
  Name,
  /// Sort by source repo.
  Source,
  /// Sort by host Server / Swarm name.
  Host,
  /// Sort by state.
  State,
}

#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Default, DefaultBuilder,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackQuerySpecifics {
  /// Query only for Stacks on these Servers.
  /// If empty, does not filter by Server.
  /// Only accepts Server id (not name).
  #[serde(default)]
  pub server_ids: Vec<String>,
  /// Query only for Stacks on these Swarms.
  /// If empty, does not filter by Swarm.
  /// Only accepts Swarm id (not name).
  #[serde(default)]
  pub swarm_ids: Vec<String>,
  /// Query only for Stacks with these linked repos.
  /// Only accepts Repo id (not name).
  #[serde(default)]
  pub linked_repos: Vec<String>,
  /// Filter syncs by their repo.
  #[serde(default)]
  pub repos: Vec<String>,
  /// Query only for Stack with available image updates.
  #[serde(default)]
  pub update_available: bool,
  /// Query only for Stacks matching these states.
  /// If empty, does not filter by state.
  #[serde(default)]
  pub states: Vec<StackState>,
}

impl super::resource::AddFilters for StackQuerySpecifics {
  fn add_filters(&self, filters: &mut Document) {
    if !self.server_ids.is_empty() {
      filters
        .insert("config.server_id", doc! { "$in": &self.server_ids });
    }
    if !self.swarm_ids.is_empty() {
      filters
        .insert("config.swarm_id", doc! { "$in": &self.swarm_ids });
    }
    if !self.linked_repos.is_empty() {
      filters.insert(
        "config.linked_repo",
        doc! { "$in": &self.linked_repos },
      );
    }
    if !self.repos.is_empty() {
      filters.insert("config.repo", doc! { "$in": &self.repos });
    }
  }
}

/// Keeping this minimal for now as its only needed to parse the service names / container names,
/// and replica count. Not a typeshared type.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComposeFile {
  /// If not provided, will default to the parent folder holding the compose file.
  pub name: Option<String>,
  #[serde(default)]
  pub services: HashMap<String, ComposeService>,
}

impl ComposeFile {
  /// Preserve the source-only refresh merge rules without expanding replicas.
  pub fn append_source_services(
    self,
    project: &str,
    digests: &HashMap<String, ImageDigest>,
    services: &mut Vec<StackServiceNames>,
  ) {
    for (name, service) in self.services {
      if let Some(existing) =
        services.iter_mut().find(|s| s.service_name == name)
      {
        if let Some(container) = service.container_name {
          existing.container_name = container;
        }
        if let Some(image) = service.image {
          existing.image = image;
        }
      } else {
        services.push(StackServiceNames {
          container_name: service
            .container_name
            .unwrap_or_else(|| format!("{project}-{name}")),
          image_digest: digests.get(&name).cloned(),
          image: service.image.unwrap_or_default(),
          service_name: name,
        });
      }
    }
  }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComposeService {
  pub image: Option<String>,
  pub container_name: Option<String>,
  pub deploy: Option<ComposeServiceDeploy>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComposeServiceDeploy {
  #[serde(
    default,
    deserialize_with = "option_maybe_string_i64_deserializer"
  )]
  pub replicas: Option<i64>,
}

// PRE-1.19.1 BACKWARD COMPAT NOTE
// This was split from general FileContents in 1.19.1,
// and must maintain 2 way de/ser backward compatibility
// with the mentioned struct.
/// Same as [FileContents] with some extra
/// info specific to Stacks.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct StackRemoteFileContents {
  /// The path to the file
  pub path: String,
  /// The contents of the file
  pub contents: String,
  /// The services depending on this file,
  /// or empty for global requirement (eg all compose files and env files).
  #[serde(default)]
  pub services: Vec<String>,
  /// Whether diff requires Redeploy / Restart / None
  #[serde(default)]
  pub requires: StackFileRequires,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Hash,
  Default,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum StackFileRequires {
  /// Diff requires service redeploy.
  ///
  /// A config file lives outside the compose config, so its contents
  /// do not change `docker compose config` and a plain `compose up`
  /// would find nothing to do. The redeploy therefore passes
  /// `--force-recreate` to actually replace the running containers.
  #[serde(alias = "redeploy")]
  Redeploy,
  /// Diff requires service restart
  #[serde(alias = "restart")]
  Restart,
  /// Diff requires no action. Default.
  #[default]
  #[serde(alias = "none")]
  None,
}

/// Additional env file configuration for Stack.
/// Supports backward compatibility with string-only format.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct AdditionalEnvFile {
  /// File path relative to run directory
  pub path: String,
  /// Whether Komodo should track this file's contents.
  /// If true (default), Komodo will read, display, diff, and validate.
  /// If false, only passed to docker compose via --env-file.
  /// Useful for externally managed files (e.g., sops decrypted files).
  #[serde(default = "default_true")]
  pub track: bool,
}

fn default_true() -> bool {
  true
}

/// Used with custom de/serializer for [AdditionalEnvFile]
#[derive(Deserialize)]
struct __AdditionalEnvFile {
  path: String,
  #[serde(default = "default_true")]
  track: bool,
}

impl<'de> Deserialize<'de> for AdditionalEnvFile {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: serde::Deserializer<'de>,
  {
    struct AdditionalEnvFileVisitor;

    impl<'de> Visitor<'de> for AdditionalEnvFileVisitor {
      type Value = AdditionalEnvFile;

      fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter,
      ) -> std::fmt::Result {
        write!(formatter, "string or AdditionalEnvFile (object)")
      }

      fn visit_string<E>(self, path: String) -> Result<Self::Value, E>
      where
        E: serde::de::Error,
      {
        Ok(AdditionalEnvFile {
          path,
          track: default_true(),
        })
      }

      fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
      where
        E: serde::de::Error,
      {
        Self::visit_string(self, v.to_string())
      }

      fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
      where
        A: serde::de::MapAccess<'de>,
      {
        __AdditionalEnvFile::deserialize(
          MapAccessDeserializer::new(map).into_deserializer(),
        )
        .map(|v| AdditionalEnvFile {
          path: v.path,
          track: v.track,
        })
      }
    }

    deserializer.deserialize_any(AdditionalEnvFileVisitor)
  }
}

/// Configure additional file dependencies of the Stack.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct StackFileDependency {
  /// Specify the file
  pub path: String,
  /// Specify specific service/s
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub services: Vec<String>,
  /// Specify
  #[serde(default, skip_serializing_if = "is_none")]
  pub requires: StackFileRequires,
}

impl StackFileDependency {
  pub fn full_redeploy(path: String) -> StackFileDependency {
    StackFileDependency {
      path,
      services: Vec::new(),
      requires: StackFileRequires::Redeploy,
    }
  }
}

fn is_none(requires: &StackFileRequires) -> bool {
  matches!(requires, StackFileRequires::None)
}

/// Used with custom de/serializer for [StackFileDependency]
#[derive(Deserialize)]
struct __StackFileDependency {
  path: String,
  #[serde(
    default,
    alias = "service",
    deserialize_with = "string_list_deserializer"
  )]
  services: Vec<String>,
  #[serde(default, alias = "req")]
  requires: StackFileRequires,
}

impl<'de> Deserialize<'de> for StackFileDependency {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: serde::Deserializer<'de>,
  {
    struct StackFileDependencyVisitor;

    impl<'de> Visitor<'de> for StackFileDependencyVisitor {
      type Value = StackFileDependency;

      fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter,
      ) -> std::fmt::Result {
        write!(formatter, "string or StackFileDependency (object)")
      }

      fn visit_string<E>(self, path: String) -> Result<Self::Value, E>
      where
        E: serde::de::Error,
      {
        Ok(StackFileDependency {
          path,
          services: Vec::new(),
          requires: StackFileRequires::None,
        })
      }

      fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
      where
        E: serde::de::Error,
      {
        Self::visit_string(self, v.to_string())
      }

      fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
      where
        A: serde::de::MapAccess<'de>,
      {
        __StackFileDependency::deserialize(
          MapAccessDeserializer::new(map).into_deserializer(),
        )
        .map(|v| StackFileDependency {
          path: v.path,
          services: v.services,
          requires: v.requires,
        })
      }
    }

    deserializer.deserialize_any(StackFileDependencyVisitor)
  }
}

// // This one is nice for TOML, but annoying to use in UI
// impl Serialize for StackFileDependency {
//   fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
//   where
//     S: serde::Serializer,
//   {
//     // Serialize to string in default case
//     if is_redeploy(&self.requires) && self.services.is_empty() {
//       return serializer.serialize_str(&self.path);
//     }
//     __StackFileDependency {
//       path: self.path.clone(),
//       services: self.services.clone(),
//       requires: self.requires,
//     }
//     .serialize(serializer)
//   }
// }
