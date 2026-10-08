import { Types } from "komodo_client";
import { ActionComponents } from "./action";
import { PieChartItem } from "@/components/dashboard-summary";
import React from "react";
import { ServerComponents } from "./server";
import { StackComponents } from "./stack";
import { SwarmComponents } from "./swarm";
import { DeploymentComponents } from "./deployment";
import { BuildComponents } from "./build";
import { RepoComponents } from "./repo";
import { ProcedureComponents } from "./procedure";
import { ResourceSyncComponents } from "./sync";
import { BuilderComponents } from "./builder";
import { AlerterComponents } from "./alerter";
import { BoxProps, TableProps } from "@mantine/core";

export type UsableResourceTarget = Exclude<
  Types.ResourceTarget,
  { type: "System" }
>;
export type UsableResource = Exclude<Types.ResourceTarget["type"], "System">;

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
] as const;

export const SETTINGS_RESOURCES: UsableResource[] = ["Builder", "Alerter"];

export const SIDEBAR_RESOURCES: UsableResource[] = RESOURCE_TARGETS.filter(
  (target) => !SETTINGS_RESOURCES.includes(target),
);

export const ResourceComponents: {
  [key in UsableResource]: RequiredResourceComponents;
} = {
  Server: ServerComponents,
  Swarm: SwarmComponents,
  Stack: StackComponents,
  Deployment: DeploymentComponents,
  Build: BuildComponents,
  Repo: RepoComponents,
  Procedure: ProcedureComponents,
  Action: ActionComponents,
  ResourceSync: ResourceSyncComponents,
  Builder: BuilderComponents,
  Alerter: AlerterComponents,
};

type IdComponent = React.FC<{ id: string }>;

/**
 * A type depending on the resource type (its config, info, list item
 * info, query specifics or sort field), where the resource type is only
 * known at runtime: the `ResourceComponents` map, `List${type}s` requests.
 * TypeScript can't pair these with a resource type known at runtime.
 */
// eslint-disable-next-line @typescript-eslint/no-explicit-any -- the per resource type types can't be paired with a resource type only known at runtime
export type ResourceTypeDependent = any;

/** The `List<Type>s` query of any resource type. */
export type AnyResourceQuery = Types.ResourceQuery<ResourceTypeDependent>;

export interface RequiredResourceComponents<
  Config = ResourceTypeDependent,
  Info = ResourceTypeDependent,
  ListItemInfo = ResourceTypeDependent,
  ResourceQuerySpecifics = ResourceTypeDependent,
> {
  useList: (
    query?: Types.ResourceQuery<ResourceQuerySpecifics>,
    limit?: number,
    page?: number,
  ) => Types.ResourceListItem<ListItemInfo>[] | undefined;
  useListItem: (
    id: string | undefined,
    useName?: boolean,
  ) => Types.ResourceListItem<ListItemInfo> | undefined;
  useFull: (id: string) => Types.Resource<Config, Info> | undefined;
  useResourceLinks: (
    resource: Types.Resource<Config, Info> | undefined,
  ) => Array<string> | undefined;
  useDashboardSummaryData?: () => Array<PieChartItem | false | undefined>;

  Description: React.FC;

  /** Header for individual resource pages */
  ResourcePageHeader: IdComponent;

  /** Alternate summary card for use in dashboard */
  DashboardSummary?: React.FC;

  /** New resource button / dialog */
  New: React.FC<{
    swarmId?: string;
    serverId?: string;
    builderId?: string;
    buildId?: string;
    repoId?: string;
  }>;

  /** A table component to view resource list */
  Table: React.FC<
    {
      resources: Types.ResourceListItem<ListItemInfo>[];
      /** When provided, sorting is handled server side,
       * and sort updates are passed to this callback. */
      onServerSort?: (sort: { sort_by?: string; sort_desc?: boolean }) => void;
      tableProps?: TableProps;
    } & BoxProps
  >;

  /** Dropdown menu to trigger batch executions for selected resources */
  BatchExecutions: React.FC;

  /** Icon for the resource */
  Icon: React.FC<{
    id?: string;
    size?: string | number;
    noColor?: boolean;
  }>;

  State: IdComponent;

  /** Config component for resource */
  Config: IdComponent;

  /**
   * Some config items shown in header, like deployment server /image
   * or build repo / branch, or status metrics, like deployment state / status
   */
  Info: { [info: string]: IdComponent };

  /** Execution buttons */
  Executions: { [action: string]: IdComponent };

  /** Resource specific sections */
  Page: { [section: string]: IdComponent };
}
