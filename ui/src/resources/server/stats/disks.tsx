import { ICONS } from "@/lib/icons";
import { DataTable, SortableHeader } from "mogh_ui";
import { Section } from "mogh_ui";
import { ShowHideButton } from "mogh_ui";
import { Group, Text } from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { useTranslation } from "react-i18next";
import { Types } from "komodo_client";

export default function ServerDisks({
  stats,
}: {
  stats: Types.SystemStats | undefined;
}) {
  const { t } = useTranslation("resources");
  const [show, setShow] = useLocalStorage({
    key: "server-stats-disks-show-v2",
    defaultValue: true,
  });
  const diskUsed = stats?.disks.reduce((acc, curr) => acc + curr.used_gb, 0);
  const diskTotal = stats?.disks.reduce((acc, curr) => acc + curr.total_gb, 0);

  return (
    <Section
      withBorder
      title={t("disks")}
      icon={<ICONS.Disk size="1.3rem" />}
      titleRight={
        <Group ml={{ md: "xl" }} gap="md">
          <Group gap="xs" wrap="nowrap">
            <Text c="dimmed">{t("usedLabel")}</Text>
            <Text>{diskUsed?.toFixed(2)} GB</Text>
          </Group>
          <Group gap="xs" wrap="nowrap">
            <Text c="dimmed">{t("totalLabel")}</Text>
            <Text>{diskTotal?.toFixed(2)} GB</Text>
          </Group>
          <ShowHideButton show={show} setShow={setShow} />
        </Group>
      }
      onHeaderClick={() => setShow((s) => !s)}
    >
      {show && (
        <DataTable
          sortDescFirst
          tableKey="server-disks"
          data={
            stats?.disks.map((disk) => ({
              ...disk,
              percentage: 100 * (disk.used_gb / disk.total_gb),
            })) ?? []
          }
          columns={[
            {
              header: t("path"),
              cell: ({ row }) => (
                <div className="overflow-hidden overflow-ellipsis">
                  {row.original.mount}
                </div>
              ),
            },
            {
              accessorKey: "used_gb",
              header: ({ column }) => (
                <SortableHeader
                  column={column}
                  title={t("used")}
                  sortDescFirst
                />
              ),
              cell: ({ row }) => <>{row.original.used_gb.toFixed(2)} GB</>,
            },
            {
              accessorKey: "total_gb",
              header: ({ column }) => (
                <SortableHeader
                  column={column}
                  title={t("total")}
                  sortDescFirst
                />
              ),
              cell: ({ row }) => <>{row.original.total_gb.toFixed(2)} GB</>,
            },
            {
              accessorKey: "percentage",
              header: ({ column }) => (
                <SortableHeader
                  column={column}
                  title={t("percentage")}
                  sortDescFirst
                />
              ),
              cell: ({ row }) => (
                <>{t("percentFull", { value: row.original.percentage.toFixed(2) })}</>
              ),
            },
          ]}
        />
      )}
    </Section>
  );
}
