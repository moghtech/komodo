use command::{CommandOptions, run_komodo_standard_command};
use encoding::{EncodedJsonMessage, EncodedResponse};
use komodo_client::entities::{
  NoData,
  config::{GitProvider, ImageRegistry},
  stats::SystemProcess,
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::{
  build::*, compose::*, container::*, docker::*, git::*, keys::*,
  poll::*, stats::*, swarm::*, terminal::*, *,
};
use serde::{Deserialize, Serialize};
use strum::EnumDiscriminants;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::{config::periphery_config, state::stats_client};

pub mod terminal;

mod build;
mod compose;
mod container;
mod docker;
mod git;
mod keys;
mod poll;
mod swarm;

#[derive(Debug)]
pub struct Args {
  pub core: String,
  /// The execution id.
  /// Unique for every /execute call.
  pub id: Uuid,
  /// Logs of running commands, sent to Core while the request
  /// is pending, when Core asks for them (`"live_log": true` next to
  /// the request). See [command::CommandOptions::live_log].
  pub live_log: Option<mpsc::Sender<Log>>,
}

#[derive(
  Serialize, Deserialize, Debug, Clone, Resolve, EnumDiscriminants,
)]
#[strum_discriminants(name(PeripheryRequestVariant))]
#[args(Args)]
#[response(EncodedResponse<EncodedJsonMessage>)]
#[error(anyhow::Error)]
#[serde(tag = "type", content = "params")]
#[allow(clippy::enum_variant_names, clippy::large_enum_variant)]
pub enum PeripheryRequest {
  // Stats / Info (Read)
  PollStatus(PollStatus),
  GetHealth(GetHealth),
  GetVersion(GetVersion),
  GetSystemProcesses(GetSystemProcesses),
  GetLatestCommit(GetLatestCommit),

  // Config (Read)
  ListGitProviders(ListGitProviders),
  ListImageRegistries(ListImageRegistries),
  ListSecrets(ListSecrets),

  // Repo (Write)
  CloneRepo(CloneRepo),
  PullRepo(PullRepo),
  PullOrCloneRepo(PullOrCloneRepo),
  RenameRepo(RenameRepo),
  DeleteRepo(DeleteRepo),

  // Build
  GetDockerfileContentsOnHost(GetDockerfileContentsOnHost),
  WriteDockerfileContentsToHost(WriteDockerfileContentsToHost),
  Build(Build),
  CancelBuild(CancelBuild),
  PruneBuilders(PruneBuilders),
  PruneBuildx(PruneBuildx),

  // Compose (Read)
  GetComposeContentsOnHost(GetComposeContentsOnHost),
  GetComposeLog(GetComposeLog),
  GetComposeLogSearch(GetComposeLogSearch),

  // Compose (Write)
  WriteComposeContentsToHost(WriteComposeContentsToHost),
  ComposePull(ComposePull),
  ComposeUp(ComposeUp),
  ComposeExecution(ComposeExecution),
  ComposeRun(ComposeRun),

  // Container (Read)
  InspectContainer(InspectContainer),
  GetContainerLog(GetContainerLog),
  GetContainerLogSearch(GetContainerLogSearch),
  GetContainerStats(GetContainerStats),

  // Container (Write)
  RunContainer(RunContainer),
  StartContainer(StartContainer),
  RestartContainer(RestartContainer),
  PauseContainer(PauseContainer),
  UnpauseContainer(UnpauseContainer),
  StopContainer(StopContainer),
  StartAllContainers(StartAllContainers),
  RestartAllContainers(RestartAllContainers),
  PauseAllContainers(PauseAllContainers),
  UnpauseAllContainers(UnpauseAllContainers),
  StopAllContainers(StopAllContainers),
  RemoveContainer(RemoveContainer),
  RenameContainer(RenameContainer),
  PruneContainers(PruneContainers),

  // Networks (Read)
  InspectNetwork(InspectNetwork),

  // Networks (Write)
  CreateNetwork(CreateNetwork),
  DeleteNetwork(DeleteNetwork),
  PruneNetworks(PruneNetworks),

  // Image (Read)
  InspectImage(InspectImage),
  ImageHistory(ImageHistory),
  GetLatestImageDigest(GetLatestImageDigest),

  // Image (Write)
  PullImage(PullImage),
  DeleteImage(DeleteImage),
  PruneImages(PruneImages),

  // Volume (Read)
  InspectVolume(InspectVolume),

  // Volume (Write)
  DeleteVolume(DeleteVolume),
  PruneVolumes(PruneVolumes),

  // All in one (Write)
  PruneSystem(PruneSystem),

  // Deploys (ComposeUp, DeploySwarmStack, RunContainer, CreateSwarmService)
  CancelDeploy(CancelDeploy),

  // Swarm (Read)
  PollSwarmStatus(PollSwarmStatus),
  InspectSwarmNode(InspectSwarmNode),
  InspectSwarmStack(InspectSwarmStack),
  InspectSwarmService(InspectSwarmService),
  GetSwarmServiceLog(GetSwarmServiceLog),
  GetSwarmServiceLogSearch(GetSwarmServiceLogSearch),
  InspectSwarmTask(InspectSwarmTask),
  InspectSwarmConfig(InspectSwarmConfig),
  InspectSwarmSecret(InspectSwarmSecret),

  // Swarm (Write)
  UpdateSwarmNode(UpdateSwarmNode),
  RemoveSwarmNodes(RemoveSwarmNodes),
  DeploySwarmStack(DeploySwarmStack),
  RemoveSwarmStacks(RemoveSwarmStacks),
  CreateSwarmService(CreateSwarmService),
  RemoveSwarmServices(RemoveSwarmServices),
  CreateSwarmConfig(CreateSwarmConfig),
  RotateSwarmConfig(RotateSwarmConfig),
  RemoveSwarmConfigs(RemoveSwarmConfigs),
  CreateSwarmSecret(CreateSwarmSecret),
  RotateSwarmSecret(RotateSwarmSecret),
  RemoveSwarmSecrets(RemoveSwarmSecrets),

  // Terminal
  ListTerminals(ListTerminals),
  CreateServerTerminal(CreateServerTerminal),
  CreateContainerExecTerminal(CreateContainerExecTerminal),
  CreateContainerAttachTerminal(CreateContainerAttachTerminal),
  DeleteTerminal(DeleteTerminal),
  DeleteAllTerminals(DeleteAllTerminals),
  ConnectTerminal(ConnectTerminal),
  DisconnectTerminal(DisconnectTerminal),
  ExecuteTerminal(ExecuteTerminal),

  // Keys
  BeginPrivateKeyRotation(BeginPrivateKeyRotation),
  CommitPrivateKeyRotation(CommitPrivateKeyRotation),
  RotateCorePublicKey(RotateCorePublicKey),
  PrepareCorePublicKeyRotation(PrepareCorePublicKeyRotation),
  CommitCorePublicKeyRotation(CommitCorePublicKeyRotation),
  AbortCorePublicKeyRotation(AbortCorePublicKeyRotation),
}

//

impl Resolve<Args> for GetHealth {
  async fn resolve(
    self,
    _: &Args,
  ) -> anyhow::Result<GetHealthResponse> {
    Ok(GetHealthResponse {})
  }
}

//

impl Resolve<Args> for GetVersion {
  async fn resolve(
    self,
    _: &Args,
  ) -> anyhow::Result<GetVersionResponse> {
    Ok(GetVersionResponse {
      version: env!("CARGO_PKG_VERSION").to_string(),
    })
  }
}

//

impl Resolve<Args> for GetSystemProcesses {
  async fn resolve(
    self,
    _: &Args,
  ) -> anyhow::Result<Vec<SystemProcess>> {
    Ok(stats_client().read().await.get_processes())
  }
}

//

impl Resolve<Args> for ListGitProviders {
  async fn resolve(
    self,
    _: &Args,
  ) -> anyhow::Result<Vec<GitProvider>> {
    Ok(periphery_config().git_providers.clone())
  }
}

impl Resolve<Args> for ListImageRegistries {
  async fn resolve(
    self,
    _: &Args,
  ) -> anyhow::Result<Vec<ImageRegistry>> {
    Ok(periphery_config().image_registries.clone())
  }
}

//

impl Resolve<Args> for ListSecrets {
  async fn resolve(self, _: &Args) -> anyhow::Result<Vec<String>> {
    Ok(
      periphery_config()
        .secrets
        .keys()
        .cloned()
        .collect::<Vec<_>>(),
    )
  }
}

impl Resolve<Args> for CancelDeploy {
  #[instrument(
    "CancelDeploy",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      target_id = self.id,
      request = self.request.map(|request| request.to_string()),
    )
  )]
  async fn resolve(self, args: &Args) -> anyhow::Result<NoData> {
    crate::deploy::cancel(&self.id, self.request).await?;
    Ok(NoData {})
  }
}

//

impl Resolve<Args> for PruneSystem {
  #[instrument(
    "PruneSystem",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core
    )
  )]
  async fn resolve(self, args: &Args) -> anyhow::Result<Log> {
    let command = String::from("docker system prune -a -f --volumes");
    Ok(
      run_komodo_standard_command(
        "Prune System",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}
