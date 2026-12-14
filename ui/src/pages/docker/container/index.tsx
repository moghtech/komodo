import { ContainerPort } from "@/components/docker/container-ports";
import DockerResourceLink from "@/components/docker/link";
import { containerStateIntention } from "@/lib/color";
import { fmtContainerState } from "@/lib/formatting";
import { useTranslation } from "react-i18next";
import {
  useContainerPortsMap,
  usePermissions,
  useRead,
  useSetTitle,
} from "@/lib/hooks";
import { UsableResource } from "@/resources";
import { useServer } from "@/resources/server";
import { ICONS } from "@/lib/icons";
import { Section } from "mogh_ui";
import { Center, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { useParams } from "react-router-dom";
import { ContainerExecutions } from "./executions";
import { DataTable } from "mogh_ui";
import DockerLabelsSection from "@/components/docker/labels-section";
import ContainerTabs from "./tabs";
import ResourceLink from "@/resources/link";
import ResourceSubPage from "@/resources/sub-page";

export default function Container() {
  const { t } = useTranslation(["common", "resources"]);
  const {
    type,
    id: serverId,
    container: containerName,
  } = useParams() as {
    type: string;
    id: string;
    container: string;
  };
  if (type !== "servers") {
    return (
      <Center h="50vh">
        <Text>{t("resources:noContainersOfType")}</Text>
      </Center>
    );
  }
  return <ContainerInner serverId={serverId} containerName={containerName} />;
}

function ContainerInner({
  serverId,
  containerName,
}: {
  serverId: string;
  containerName: string;
}) {
  const { t } = useTranslation(["common", "resources"]);
  const server = useServer(serverId);
  useSetTitle(
    `${server?.name} | ${t("resources:container")} | ${containerName}`,
  );
  const { specific } = usePermissions({
    type: "Server",
    id: serverId,
  });
  const listContainer = useRead(
    "ListContainers",
    {
      server: serverId,
    },
    { refetchInterval: 10_000 },
  ).data?.find((container) => container.name === containerName);
  const inspect = useRead(
    "InspectContainer",
    {
      server: serverId,
      container: containerName,
    },
    { enabled: specific.includes(Types.SpecificPermission.Inspect) },
  ).data;
  const { data: attached } = useRead(
    "GetResourceMatchingContainer",
    { server: serverId, container: containerName },
    { refetchInterval: 10_000 },
  );
  const portsMap = useContainerPortsMap(listContainer?.ports ?? []);

  const state = listContainer?.state ?? Types.ContainerStateStatusEnum.Empty;
  const health = listContainer?.health;
  const intention = containerStateIntention(state, health);

  return (
    <ResourceSubPage
      entityTypeName="Container"
      parentType="Server"
      parentId={serverId}
      name={listContainer?.name}
      icon={ICONS.Container}
      intent={intention}
      state={fmtContainerState(state, health)}
      status={listContainer?.status}
      info={
        <>
          {attached?.resource && (
            <ResourceLink
              type={attached.resource.type as UsableResource}
              id={attached.resource.id}
            />
          )}
          {listContainer?.image && (
            <DockerResourceLink
              type="Image"
              serverId={serverId}
              name={listContainer.image}
              id={listContainer.image_id}
            />
          )}
          {listContainer?.networks?.map((network) => (
            <DockerResourceLink
              key={network}
              type="Network"
              serverId={serverId}
              name={network}
            />
          ))}
          {listContainer?.volumes?.map((volume) => (
            <DockerResourceLink
              key={volume}
              type="Volume"
              serverId={serverId}
              name={volume}
            />
          ))}
          {Object.entries(portsMap).map(([hostPort, ports]) => (
            <ContainerPort
              key={hostPort}
              hostPort={hostPort}
              ports={ports}
              serverId={serverId}
            />
          ))}
        </>
      }
      executions={
        <>
          {Object.entries(ContainerExecutions).map(([key, Execution]) => (
            <Execution
              key={key}
              serverId={serverId}
              container={containerName}
            />
          ))}
        </>
      }
    >
      <ContainerTabs
        server={serverId}
        container={containerName}
        state={state}
        intent={intention}
        inspect={inspect}
      />

      {/* TOP LEVEL CONTAINER INFO */}
      {listContainer && (
        <Section
          title={t("common:details")}
          icon={<ICONS.Info size="1.3rem" />}
        >
          <DataTable
            tableKey="container-info"
            data={[listContainer]}
            columns={[
              {
                header: "ID",
                accessorKey: "id",
              },
              {
                header: t("resources:image"),
                accessorKey: "image",
              },
              {
                header: t("resources:networkMode"),
                accessorKey: "network_mode",
              },
              {
                header: t("resources:networks"),
                accessorKey: "networks",
              },
            ]}
          />
        </Section>
      )}

      <DockerLabelsSection labels={inspect?.Config?.Labels} />
    </ResourceSubPage>
  );
}
