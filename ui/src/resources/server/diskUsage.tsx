import { Group, Stack, Text } from "@mantine/core";
import { Trans, useTranslation } from "react-i18next";
import { Types } from "komodo_client";
import { useServerThresholds } from "@/resources/server/hooks";
import { hexColorByIntention } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import { usagePercent } from "@/lib/stats";

export default function ServerDiskUsage({
  id,
  stats,
  withHeader,
}: {
  id: string;
  stats: Types.SystemStats | undefined;
  withHeader?: boolean;
}) {
  const { t } = useTranslation("resources");
  const used = stats?.disks?.reduce((acc, d) => acc + (d.used_gb || 0), 0) ?? 0;
  const total =
    stats?.disks?.reduce((acc, d) => acc + (d.total_gb || 0), 0) ?? 0;
  // Unknown without stats (eg. the server unreachable): N/A, not 0 %.
  const perc = usagePercent(used, total);
  const { diskWarning: warning, diskCritical: critical } =
    useServerThresholds(id);
  const intent: "Good" | "Warning" | "Critical" =
    perc === undefined || perc < warning
      ? "Good"
      : perc < critical
        ? "Warning"
        : "Critical";
  return (
    <Stack
      gap="sm"
      className={withHeader ? "bordered-light" : undefined}
      p={withHeader ? "md" : undefined}
      bdrs="md"
    >
      {withHeader && (
        <Group justify="space-between">
          <Text fz="lg">{t("diskUsage")}</Text>
          <Group gap="xs">
            <Text c="dimmed">{t("combinedUsage")}</Text>
            {perc === undefined ? (
              <Text c="dimmed" fz="lg">
                {t("notAvailable")}
              </Text>
            ) : (
              <Text c={hexColorByIntention(intent)} fz="lg">
                {perc.toFixed(2)}%
              </Text>
            )}
            <ICONS.Disk size="1.3rem" />
          </Group>
        </Group>
      )}
      {stats?.disks.map((disk) => (
        <Group
          key={disk.mount}
          justify="space-between"
          className="bordered-light"
          p="sm"
          bdrs="sm"
        >
          <Group>
            <Text c="dimmed">{t("mount")}</Text>{" "}
            <Text ff="monospace" bg="accent.6" px="xs" bdrs="sm">
              {disk.mount}
            </Text>
          </Group>
          <Text>-</Text>
          <Group gap="0.4rem">
            <Trans
              t={t}
              i18nKey="diskInUse"
              values={{
                used: disk.used_gb.toFixed(1),
                total: disk.total_gb.toFixed(1),
              }}
              components={{ b: <b /> }}
            />{" "}
            (
            {usagePercent(disk.used_gb, disk.total_gb)?.toFixed(1) ??
              t("notAvailable")}
            %)
          </Group>
        </Group>
      ))}
    </Stack>
  );
}
