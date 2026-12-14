import ContainersSection from "@/components/docker/containers-section";
import DockerLabelsSection from "@/components/docker/labels-section";
import DockerOptions from "@/components/docker/options";
import InspectSection from "@/components/inspect-section";
import { useExecute, usePermissions, useRead, useSetTitle } from "@/lib/hooks";
import { useServer } from "@/resources/server";
import ResourceSubPage from "@/resources/sub-page";
import { ICONS } from "@/lib/icons";
import { ConfirmButton } from "mogh_ui";
import { DataTable } from "mogh_ui";
import { Section } from "mogh_ui";
import { Center, Group, Loader, Text } from "@mantine/core";
import { useTranslation } from "react-i18next";
import { useNavigate, useParams } from "react-router-dom";

export default function Volume() {
  const { t } = useTranslation("resources");
  const { type, id, volume } = useParams() as {
    type: string;
    id: string;
    volume: string;
  };
  if (type !== "servers") {
    return (
      <Center h="50vh">
        <Text>{t("noVolumesOfType")}</Text>
      </Center>
    );
  }
  return <VolumeInner serverId={id} volumeName={volume} />;
}

function VolumeInner({
  serverId,
  volumeName,
}: {
  serverId: string;
  volumeName: string;
}) {
  const { t } = useTranslation(["common", "resources"]);
  const server = useServer(serverId);
  useSetTitle(`${server?.name} | ${t("resources:volume")} | ${volumeName}`);
  const nav = useNavigate();

  // Volume inspect needs the Inspect permission on the Server.
  // Without it, the page shows what the volume list carries.
  const { specificInspect } = usePermissions({
    type: "Server",
    id: serverId,
  });

  const inspect = useRead(
    "InspectVolume",
    { server: serverId, volume: volumeName },
    { enabled: specificInspect },
  );
  const list = useRead(
    "ListVolumes",
    { server: serverId },
    { enabled: !specificInspect },
  );
  const volume = specificInspect ? inspect.data : undefined;
  const listItem = specificInspect
    ? undefined
    : list.data?.find((volume) => volume.name === volumeName);
  const isPending = specificInspect ? inspect.isPending : list.isPending;
  const isError = specificInspect ? inspect.isError : list.isError;

  const { mutate: deleteVolume, isPending: deletePending } = useExecute(
    "DeleteVolume",
    {
      onSuccess: () => nav("/servers/" + serverId),
    },
  );

  const containers = useRead(
    "ListContainers",
    {
      server: serverId,
    },
    { refetchInterval: 10_000 },
  ).data?.filter((container) => container.volumes?.includes(volumeName));

  if (isPending) {
    return (
      <Center h="30vh">
        <Loader size="xl" />
      </Center>
    );
  }

  if (isError) {
    return (
      <Center h="30vh">
        <Text>{t("resources:failedToInspectVolume")}</Text>
      </Center>
    );
  }

  if (!volume && !listItem) {
    return (
      <Center h="30vh">
        <Text>
          {t("resources:noVolumeFoundWithName", { name: volumeName })}
        </Text>
      </Center>
    );
  }

  const unused = containers && containers.length === 0 ? true : false;

  const intention = unused ? "Critical" : "Good";

  const scope = volume?.Scope ?? listItem?.scope;
  const details = {
    Driver: volume?.Driver ?? listItem?.driver,
    Scope: scope,
    CreatedAt: volume?.CreatedAt ?? listItem?.created,
    Size: volume?.UsageData?.Size ?? listItem?.size,
  };

  return (
    <ResourceSubPage
      entityTypeName={t("resources:volume")}
      parentType="Server"
      parentId={serverId}
      name={volumeName}
      icon={ICONS.Volume}
      intent={intention}
      state={unused ? t("resources:unused") : t("resources:inUse")}
      info={
        scope && (
          <Group gap="xs">
            <Text c="dimmed">{t("resources:scopeLabel")}</Text>
            <Text>{scope}</Text>
          </Group>
        )
      }
      executions={
        unused && (
          <ConfirmButton
            color="red"
            icon={<ICONS.Delete size="1rem" />}
            loading={deletePending}
            onClick={() => deleteVolume({ server: serverId, name: volumeName })}
          >
            {t("resources:deleteVolume")}
          </ConfirmButton>
        )
      }
    >
      {containers && containers.length > 0 && (
        <ContainersSection serverId={serverId} containers={containers} />
      )}

      {/* TOP LEVEL VOLUME INFO */}
      <Section
        title={t("common:details")}
        icon={<ICONS.Info size="1.3rem" />}
      >
        <DataTable
          tableKey="volume-info"
          data={[details]}
          columns={[
            {
              accessorKey: "Driver",
              header: t("resources:driver"),
            },
            {
              accessorKey: "Scope",
              header: t("resources:scope"),
            },
            {
              accessorKey: "CreatedAt",
              header: t("resources:createdAt"),
            },
            {
              accessorKey: "Size",
              header: t("resources:usedSize"),
            },
          ]}
        />
        {volume?.Options && (
          <DockerOptions options={Object.entries(volume.Options)} />
        )}
      </Section>

      {volume && <InspectSection json={volume} showToggle />}

      <DockerLabelsSection labels={volume?.Labels} />
    </ResourceSubPage>
  );
}
