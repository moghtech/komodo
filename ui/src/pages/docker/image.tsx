import ContainersSection from "@/components/docker/containers-section";
import DockerLabelsSection from "@/components/docker/labels-section";
import InspectSection from "@/components/inspect-section";
import { useExecute, usePermissions, useRead, useSetTitle } from "@/lib/hooks";
import { useServer } from "@/resources/server";
import ResourceSubPage from "@/resources/sub-page";
import { ICONS } from "@/lib/icons";
import { ConfirmButton, fmtDateWithMinutes, fmtSizeBytes } from "mogh_ui";
import { DataTable } from "mogh_ui";
import { PageGuard } from "mogh_ui";
import { Section } from "mogh_ui";
import { ShowHideButton } from "mogh_ui";
import { Box, Center, Group, Text } from "@mantine/core";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate, useParams } from "react-router-dom";

export default function Image() {
  const { t } = useTranslation(["common", "resources"]);
  const { type, id, image } = useParams() as {
    type: string;
    id: string;
    image: string;
  };
  if (type !== "servers") {
    return (
      <Center h="50vh">
        <Text>{t("resources:noImagesOfType")}</Text>
      </Center>
    );
  }
  return <ImageInner serverId={id} imageName={image} />;
}

function ImageInner({
  serverId,
  imageName,
}: {
  serverId: string;
  imageName: string;
}) {
  const { t } = useTranslation(["common", "resources"]);
  const [showHistory, setShowHistory] = useState(false);
  const server = useServer(serverId);
  useSetTitle(`${server?.name} | ${t("resources:image")} | ${imageName}`);
  const nav = useNavigate();

  // Image inspect and history need the Inspect permission on the Server.
  // Without it, the page shows what the image list carries.
  const { specificInspect } = usePermissions({
    type: "Server",
    id: serverId,
  });

  const inspect = useRead(
    "InspectImage",
    { server: serverId, image: imageName },
    { enabled: specificInspect },
  );
  const list = useRead(
    "ListImages",
    { server: serverId },
    { enabled: !specificInspect },
  );
  const image = specificInspect ? inspect.data : undefined;
  const listItem = specificInspect
    ? undefined
    : list.data?.find((image) => image.name === imageName);
  const isPending = specificInspect ? inspect.isPending : list.isPending;
  const isError = specificInspect ? inspect.isError : list.isError;
  const found = specificInspect ? !!image : !!listItem;

  const imageId = image?.Id ?? listItem?.id;
  const containers = useRead(
    "ListContainers",
    {
      server: serverId,
    },
    { refetchInterval: 10_000 },
  ).data?.filter((container) =>
    !imageId ? false : container.image_id === imageId,
  );

  const history = useRead(
    "ListImageHistory",
    { server: serverId, image: imageName },
    { enabled: specificInspect },
  ).data;

  const { mutate: deleteImage, isPending: deletePending } = useExecute(
    "DeleteImage",
    {
      onSuccess: () => nav("/servers/" + serverId),
    },
  );

  const unused = containers && containers.length === 0 ? true : false;
  const intention = unused ? "Critical" : "Good";

  const details = {
    Architecture: image?.Architecture,
    Os: image?.Os,
    Size: image?.Size ?? listItem?.size,
  };

  return (
    <PageGuard
      isPending={isPending}
      error={
        isError
          ? t("resources:failedToInspectImage")
          : !found
            ? t("resources:noImageFoundWithName", { name: imageName })
            : undefined
      }
    >
      {found && (
        <ResourceSubPage
          entityTypeName={t("resources:image")}
          parentType="Server"
          parentId={serverId}
          name={imageName}
          icon={ICONS.Image}
          intent={intention}
          state={unused ? t("resources:unused") : t("resources:inUse")}
          info={
            imageId && (
              <Group gap="xs">
                <Text>{t("resources:idLabel")}</Text>
                <Text title={imageId} maw={150} className="text-ellipsis">
                  {imageId}
                </Text>
              </Group>
            )
          }
          executions={
            unused && (
              <ConfirmButton
                variant="filled"
                color="red"
                icon={<ICONS.Delete size="1rem" />}
                loading={deletePending}
                onClick={() =>
                  deleteImage({ server: serverId, name: imageName })
                }
              >
                {t("resources:deleteImage")}
              </ConfirmButton>
            )
          }
        >
          {containers && containers.length > 0 && (
            <ContainersSection serverId={serverId} containers={containers} />
          )}

          {/* TOP LEVEL IMAGE INFO */}
          <Section
            title={t("common:details")}
            icon={<ICONS.Info size="1.3rem" />}
          >
            <DataTable
              tableKey="image-info"
              data={[details]}
              columns={[
                ...(specificInspect
                  ? [
                      {
                        accessorKey: "Architecture",
                        header: t("resources:architecture"),
                      },
                      {
                        accessorKey: "Os",
                        header: t("resources:os"),
                      },
                    ]
                  : []),
                {
                  accessorKey: "Size",
                  header: t("resources:size"),
                  cell: ({ row }) =>
                    row.original.Size
                      ? fmtSizeBytes(row.original.Size)
                      : t("common:unknown"),
                },
              ]}
            />
          </Section>

          {history && history.length > 0 && (
            <Section
              title={t("resources:history")}
              icon={<ICONS.History size="1.3rem" />}
              titleRight={
                <Box pl="md">
                  <ShowHideButton show={showHistory} setShow={setShowHistory} />
                </Box>
              }
            >
              {showHistory && (
                <DataTable
                  tableKey="image-history"
                  data={history.toReversed()}
                  columns={[
                    {
                      accessorKey: "CreatedBy",
                      header: "Created By",
                    },
                    {
                      accessorKey: "Created",
                      header: "Timestamp",
                      cell: ({ row }) =>
                        fmtDateWithMinutes(
                          new Date(row.original.Created * 1000),
                        ),
                    },
                  ]}
                />
              )}
            </Section>
          )}

          {image && <InspectSection json={image} showToggle />}

          <DockerLabelsSection labels={image?.Config?.Labels} />
        </ResourceSubPage>
      )}
    </PageGuard>
  );
}
