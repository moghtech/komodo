import { useListItem, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { RequiredResourceComponents } from "..";
import { Types } from "komodo_client";
import ResourceLink from "@/resources/link";
import NewResource from "@/resources/new";
import BuilderTable from "./table";
import { serverStateIntention } from "@/lib/color";
import ResourceHeader from "../header";
import BuilderConfig from "./config";
import BatchExecutions from "@/resources/batch-executions";
import { useState } from "react";
import { Group, Select } from "@mantine/core";

export function useBuilder(
  id: string | undefined,
  useName?: boolean,
  refetchInterval?: number | false,
) {
  return useListItem("Builder", id, useName, refetchInterval);
}

export function useFullBuilder(id: string) {
  return useRead("GetBuilder", { builder: id }, { refetchInterval: 30_000 })
    .data;
}

export const BuilderComponents: RequiredResourceComponents<
  Types.BuilderConfig,
  undefined,
  Types.BuilderListItemInfo,
  Types.BuilderQuerySpecifics
> = {
  useList: (query, limit, page) =>
    useRead("ListBuilders", { query, limit, page }).data,
  useListItem: useBuilder,
  useFull: useFullBuilder,

  useResourceLinks: () => undefined,

  useDashboardSummaryData: () => {
    const summary = useRead(
      "GetBuildersSummary",
      {},
      { refetchInterval: 10_000 },
    ).data;
    return [{ intention: "Good", value: summary?.total ?? 0, title: "Total" }];
  },

  Description: () => <>Build on your servers, or single-use AWS instances.</>,

  New: () => {
    const [type, setType] = useState<Types.BuilderConfig["type"]>("Server");
    return (
      // Empty params: Core fills in the defaults of the builder type.
      <NewResource<{
        type: Types.BuilderConfig["type"];
        params: Record<string, never>;
      }>
        type="Builder"
        config={() => ({ type, params: {} })}
        extraInputs={
          <Select
            w="100%"
            label="Builder Type"
            value={type}
            onChange={(type) =>
              type && setType(type as Types.BuilderConfig["type"])
            }
            data={["Server", "Url", "Aws"]}
          />
        }
      />
    );
  },

  BatchExecutions: () => <BatchExecutions type="Builder" executions={[]} />,

  Table: BuilderTable,

  Icon: ({ size = "1rem" }) => {
    return <ICONS.Builder size={size} />;
  },

  ResourcePageHeader: ({ id }) => {
    const builder = useBuilder(id);
    const configured =
      (builder?.info.builder_type === "Server" &&
        builder.info.instance_type?.split(",").map((id) => id.trim())) ||
      [];
    const servers = useRead(
      "ListServers",
      {
        query: { names: configured },
      },
      { refetchInterval: 15_000 },
    ).data?.filter((s) => configured.includes(s.id));
    const coreVersion = useRead("GetVersion", {}).data?.version;
    const intent = !servers?.length
      ? "Neutral"
      : servers.length === 1
        ? serverStateIntention(
            servers[0].info.state,
            !!coreVersion &&
              !!servers[0].info.version &&
              coreVersion !== servers[0].info.version,
          )
        : // All servers connected
          servers.every((s) => s.info.state === Types.ServerState.Ok)
          ? "Good"
          : // No servers connected
            servers.every((s) => s.info.state !== Types.ServerState.Ok)
            ? "Critical"
            : // Some servers connected
              "Warning";
    return (
      <ResourceHeader
        type="Builder"
        id={id}
        resource={builder}
        intent={intent}
        icon={ICONS.Builder}
        name={builder?.name}
        state={builder?.info.builder_type}
        status={
          builder?.info.builder_type === "Aws" ? (
            builder?.info.instance_type
          ) : builder?.info.builder_type === "Server" ? (
            <Group gap="xs">
              {builder?.info.instance_type
                ?.split(",")
                .slice(0, 3)
                .map((id) => (
                  <ResourceLink key={id} type="Server" id={id.trim()} />
                ))}
            </Group>
          ) : undefined
        }
      />
    );
  },

  State: () => null,
  Info: {},

  Executions: {},

  Config: BuilderConfig,

  Page: {},
};
