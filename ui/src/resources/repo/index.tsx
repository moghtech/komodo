import { repoStateIntention } from "@/lib/color";
import { useListItem, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { RequiredResourceComponents } from "@/resources";
import { Types } from "komodo_client";
import { StatusBadge } from "mogh_ui";
import RepoTable from "./table";
import NewResource from "@/resources/new";
import ResourceHeader from "@/resources/header";
import RepoTabs from "./tabs";
import BatchExecutions from "@/resources/batch-executions";
import { BuildRepo, CloneRepo, PullRepo } from "./executions";
import { useServer } from "../server";
import { useBuilder } from "../builder";
import { Box, Group } from "@mantine/core";
import ResourceLink from "../link";
import RepoLink from "@/components/repo-link";
import { hexColorByIntention } from "mogh_ui";

export function useRepo(
  id: string | undefined,
  useName?: boolean,
  refetchInterval?: number | false,
) {
  return useListItem("Repo", id, useName, refetchInterval);
}

export function useFullRepo(id: string) {
  return useRead("GetRepo", { repo: id }, { refetchInterval: 30_000 }).data;
}

export const RepoComponents: RequiredResourceComponents<
  Types.RepoConfig,
  Types.RepoInfo,
  Types.RepoListItemInfo,
  Types.RepoQuerySpecifics
> = {
  useList: (query, limit, page) =>
    useRead("ListRepos", { query, limit, page }).data,
  useListItem: useRepo,
  useFull: useFullRepo,

  useResourceLinks: (repo) => repo?.config?.links,

  useDashboardSummaryData: () => {
    const summary = useRead(
      "GetReposSummary",
      {},
      { refetchInterval: 10_000 },
    ).data;
    return [
      { intention: "Good", value: summary?.ok ?? 0, title: "Ok" },
      {
        intention: "Warning",
        value: (summary?.cloning ?? 0) + (summary?.pulling ?? 0),
        title: "Pulling",
      },
      {
        intention: "Critical",
        value: summary?.failed ?? 0,
        title: "Failed",
      },
      {
        intention: "Unknown",
        value: summary?.unknown ?? 0,
        title: "Unknown",
      },
    ];
  },

  Description: () => <>Configure git repositories.</>,

  New: ({ serverId }) => (
    <NewResource<Types.RepoConfig>
      type="Repo"
      config={() => ({ server_id: serverId })}
      copyConfig={() => (serverId ? { server_id: serverId } : {})}
    />
  ),

  BatchExecutions: () => (
    <BatchExecutions
      type="Repo"
      executions={[
        ["PullRepo", ICONS.PullRepo],
        ["CloneRepo", ICONS.CloneRepo],
        ["BuildRepo", ICONS.Build],
      ]}
    />
  ),

  Table: RepoTable,

  Icon: ({ id, size = "1rem", noColor }) => {
    const state = useRepo(id)?.info.state;
    const color = noColor
      ? undefined
      : state && hexColorByIntention(repoStateIntention(state));
    return <ICONS.Repo size={size} color={color} />;
  },

  ResourcePageHeader: ({ id }) => {
    const repo = useRepo(id);
    return (
      <ResourceHeader
        type="Repo"
        id={id}
        resource={repo}
        intent={repoStateIntention(repo?.info.state)}
        icon={ICONS.Repo}
        name={repo?.name}
        state={repo?.info.state}
      />
    );
  },

  State: ({ id }) => {
    const state = useRepo(id)?.info.state;
    return <StatusBadge text={state} intent={repoStateIntention(state)} />;
  },
  Info: {
    Target: ({ id }) => {
      const info = useRepo(id)?.info;
      const server = useServer(info?.server_id);
      const builder = useBuilder(info?.builder_id);

      if (!info?.server_id && !info?.builder_id) return null;

      return (
        <>
          {server?.id && (
            <Box>
              <ResourceLink type="Server" id={server.id} />
            </Box>
          )}
          {builder?.id && (
            <Box>
              <ResourceLink type="Builder" id={builder.id} />
            </Box>
          )}
        </>
      );
    },
    Source: ({ id }) => {
      const info = useRepo(id)?.info;

      if (!info?.repo || !info?.repo_link) return null;

      return <RepoLink repo={info?.repo} link={info?.repo_link} />;
    },
    Branch: ({ id }) => {
      const branch = useRepo(id)?.info.branch;
      return (
        <Group gap="xs" wrap="nowrap">
          <ICONS.Branch size="1rem" />
          {branch}
        </Group>
      );
    },
  },

  Executions: {
    CloneRepo,
    PullRepo,
    BuildRepo,
  },

  Config: RepoTabs,

  Page: {},
};
