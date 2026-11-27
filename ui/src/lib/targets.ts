// What each Operation and each alert type targets, for the Updates /
// Alerts filters and the Alerter's alert type filter. The maps are
// checked against the generated types (`satisfies` a Record over every
// Operation / AlertData variant): a new variant fails the type check
// until it is placed here, where the hand kept lists drifted (Actions
// had no operations at all, ProcedureFailed was no alert type).
//
// No `@/` imports: `node --test src/lib/targets.test.mjs` loads this
// file directly.

import type { Types } from "komodo_client";

export type TargetType = Types.ResourceTarget["type"];

/** The target types which are resources: every one but System. */
export type ResourceType = Exclude<TargetType, "System">;

/**
 * Every resource type, in the order the sidebar lists them. The test
 * checks it against the generated `ResourceTarget`.
 */
export const RESOURCE_TARGETS = [
  "Server",
  "Swarm",
  "Stack",
  "Deployment",
  "Build",
  "Repo",
  "Procedure",
  "Action",
  "Builder",
  "Alerter",
  "ResourceSync",
] as const satisfies readonly ResourceType[];

/**
 * Whether `type` names a resource type. A type from a url (or the
 * System target of an alert / update) is any string, and looking up
 * the resource components of no resource type crashed the page.
 */
export function isResourceType(
  type: string | null | undefined,
): type is ResourceType {
  return !!type && (RESOURCE_TARGETS as readonly string[]).includes(type);
}

/**
 * The resource type of a url's type segment (`stacks`,
 * `resource-syncs`), undefined for a segment naming none (eg.
 * `/settings/login-providers` gave "Setting", which crashed the
 * resource page instead of showing Not Found).
 */
export function resourceTypeOfPath(
  segment: string | undefined,
): ResourceType | undefined {
  if (!segment) return undefined;
  const type =
    segment === "resource-syncs"
      ? "ResourceSync"
      : segment[0].toUpperCase() + segment.slice(1, -1);
  return isResourceType(type) ? type : undefined;
}

/**
 * The `type` filter of the Updates / Alerts pages, undefined for none
 * and for a param naming no resource type (eg. `System`, a typo): the
 * filter's resource selector looks the components up by it.
 */
export function resourceTypeParam(
  params: URLSearchParams,
): ResourceType | undefined {
  const type = params.get("type");
  return isResourceType(type) ? type : undefined;
}

/** Each Operation by the target type of its Updates. */
export const OPERATION_TARGETS = {
  None: "System",
  // Swarm
  CreateSwarm: "Swarm",
  UpdateSwarm: "Swarm",
  RenameSwarm: "Swarm",
  DeleteSwarm: "Swarm",
  RemoveSwarmNodes: "Swarm",
  UpdateSwarmNode: "Swarm",
  RemoveSwarmStacks: "Swarm",
  RemoveSwarmServices: "Swarm",
  CreateSwarmConfig: "Swarm",
  RotateSwarmConfig: "Swarm",
  RemoveSwarmConfigs: "Swarm",
  CreateSwarmSecret: "Swarm",
  RotateSwarmSecret: "Swarm",
  RemoveSwarmSecrets: "Swarm",
  // Server
  CreateServer: "Server",
  UpdateServer: "Server",
  UpdateServerKey: "Server",
  DeleteServer: "Server",
  RenameServer: "Server",
  StartContainer: "Server",
  RestartContainer: "Server",
  PauseContainer: "Server",
  UnpauseContainer: "Server",
  StopContainer: "Server",
  DestroyContainer: "Server",
  StartAllContainers: "Server",
  RestartAllContainers: "Server",
  PauseAllContainers: "Server",
  UnpauseAllContainers: "Server",
  StopAllContainers: "Server",
  PruneContainers: "Server",
  CreateNetwork: "Server",
  DeleteNetwork: "Server",
  PruneNetworks: "Server",
  DeleteImage: "Server",
  PruneImages: "Server",
  DeleteVolume: "Server",
  PruneVolumes: "Server",
  PruneDockerBuilders: "Server",
  PruneBuildx: "Server",
  PruneSystem: "Server",
  // Stack
  CreateStack: "Stack",
  UpdateStack: "Stack",
  RenameStack: "Stack",
  DeleteStack: "Stack",
  WriteStackContents: "Stack",
  RefreshStackCache: "Stack",
  PullStack: "Stack",
  DeployStack: "Stack",
  CancelStackDeploy: "Stack",
  StartStack: "Stack",
  RestartStack: "Stack",
  PauseStack: "Stack",
  UnpauseStack: "Stack",
  StopStack: "Stack",
  DestroyStack: "Stack",
  RunStackService: "Stack",
  CheckStackForUpdate: "Stack",
  DeployStackService: "Stack",
  PullStackService: "Stack",
  StartStackService: "Stack",
  RestartStackService: "Stack",
  PauseStackService: "Stack",
  UnpauseStackService: "Stack",
  StopStackService: "Stack",
  DestroyStackService: "Stack",
  // Deployment
  CreateDeployment: "Deployment",
  UpdateDeployment: "Deployment",
  RenameDeployment: "Deployment",
  DeleteDeployment: "Deployment",
  Deploy: "Deployment",
  CancelDeploy: "Deployment",
  PullDeployment: "Deployment",
  StartDeployment: "Deployment",
  RestartDeployment: "Deployment",
  PauseDeployment: "Deployment",
  UnpauseDeployment: "Deployment",
  StopDeployment: "Deployment",
  DestroyDeployment: "Deployment",
  CheckDeploymentForUpdate: "Deployment",
  // Build
  CreateBuild: "Build",
  UpdateBuild: "Build",
  RenameBuild: "Build",
  DeleteBuild: "Build",
  RunBuild: "Build",
  CancelBuild: "Build",
  WriteDockerfile: "Build",
  // Repo
  CreateRepo: "Repo",
  UpdateRepo: "Repo",
  RenameRepo: "Repo",
  DeleteRepo: "Repo",
  CloneRepo: "Repo",
  PullRepo: "Repo",
  BuildRepo: "Repo",
  CancelRepoBuild: "Repo",
  // Procedure
  CreateProcedure: "Procedure",
  UpdateProcedure: "Procedure",
  RenameProcedure: "Procedure",
  DeleteProcedure: "Procedure",
  RunProcedure: "Procedure",
  CancelProcedure: "Procedure",
  // Action
  CreateAction: "Action",
  UpdateAction: "Action",
  RenameAction: "Action",
  DeleteAction: "Action",
  RunAction: "Action",
  CancelAction: "Action",
  // Resource Sync
  CreateResourceSync: "ResourceSync",
  UpdateResourceSync: "ResourceSync",
  RenameResourceSync: "ResourceSync",
  DeleteResourceSync: "ResourceSync",
  WriteSyncContents: "ResourceSync",
  CommitSync: "ResourceSync",
  RunSync: "ResourceSync",
  // Builder
  CreateBuilder: "Builder",
  UpdateBuilder: "Builder",
  RenameBuilder: "Builder",
  DeleteBuilder: "Builder",
  // Alerter
  CreateAlerter: "Alerter",
  UpdateAlerter: "Alerter",
  RenameAlerter: "Alerter",
  DeleteAlerter: "Alerter",
  TestAlerter: "Alerter",
  // System
  SendAlert: "System",
  ClearRepoCache: "System",
  BackupCoreDatabase: "System",
  GlobalAutoUpdate: "System",
  RotateAllServerKeys: "System",
  RotateCoreKeys: "System",
  RotateEncryptionKey: "System",
  CreateVariable: "System",
  UpdateVariableValue: "System",
  UpdateVariableIsSecret: "System",
  DeleteVariable: "System",
  CreateGitProviderAccount: "System",
  UpdateGitProviderAccount: "System",
  DeleteGitProviderAccount: "System",
  CreateDockerRegistryAccount: "System",
  UpdateDockerRegistryAccount: "System",
  DeleteDockerRegistryAccount: "System",
  CreateLoginProvider: "System",
  UpdateLoginProvider: "System",
  DeleteLoginProvider: "System",
  CreateTrustedIssuer: "System",
  UpdateTrustedIssuer: "System",
  DeleteTrustedIssuer: "System",
} as const satisfies Record<`${Types.Operation}`, TargetType>;

export type OperationName = keyof typeof OPERATION_TARGETS;

/** The Operations of a target type's Updates, every one without a type. */
export function operationsOf(type: TargetType | undefined): OperationName[] {
  return (Object.keys(OPERATION_TARGETS) as OperationName[]).filter(
    (operation) =>
      operation !== "None" &&
      (type === undefined || OPERATION_TARGETS[operation] === type),
  );
}

/**
 * Each alert type by the target types of its alerts (in the order the
 * Alerter's filter lists them).
 */
export const ALERT_TYPE_TARGETS = {
  None: [],
  Test: ["Alerter"],
  // Server
  ServerVersionMismatch: ["Server"],
  ServerUnreachable: ["Server"],
  ServerDockerUnavailable: ["Server"],
  ServerCpu: ["Server"],
  ServerMem: ["Server"],
  ServerDisk: ["Server"],
  // Swarm
  SwarmUnhealthy: ["Swarm"],
  // Stack
  StackStateChange: ["Stack"],
  StackUnhealthy: ["Stack"],
  StackImageUpdateAvailable: ["Stack"],
  StackAutoUpdated: ["Stack"],
  // Deployment
  ContainerStateChange: ["Deployment"],
  ContainerUnhealthy: ["Deployment"],
  DeploymentImageUpdateAvailable: ["Deployment"],
  DeploymentAutoUpdated: ["Deployment"],
  // Misc
  ScheduleRun: ["Action", "Procedure"],
  BuildFailed: ["Build"],
  ResourceSyncPendingUpdates: ["ResourceSync"],
  RepoBuildFailed: ["Repo"],
  ActionFailed: ["Action"],
  ProcedureFailed: ["Procedure"],
  AwsBuilderTerminationFailed: ["System"],
  Custom: ["System"],
} as const satisfies Record<Types.AlertData["type"], readonly TargetType[]>;

export type AlertTypeName = keyof typeof ALERT_TYPE_TARGETS;

/** The alert types targeting a target type, every one without a type. */
export function alertTypesOf(type: TargetType | undefined): AlertTypeName[] {
  return (Object.keys(ALERT_TYPE_TARGETS) as AlertTypeName[]).filter(
    (alertType) =>
      alertType !== "None" &&
      (type === undefined ||
        (ALERT_TYPE_TARGETS[alertType] as readonly TargetType[]).includes(
          type,
        )),
  );
}
