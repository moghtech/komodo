import { ICONS } from "@/lib/icons";
import { StatBar } from "mogh_ui";
import { usagePercent } from "@/lib/stats";
import { Types } from "komodo_client";
import { Trans, useTranslation } from "react-i18next";
import { useFullServer } from "@/resources/server";
import { Group, Text } from "@mantine/core";

export function ServerRamUsage({
  id,
  stats,
}: {
  id: string;
  stats: Types.SystemStats | undefined;
}) {
  const { t } = useTranslation("resources");
  const server = useFullServer(id);
  const usedRam = stats?.mem_used_gb;
  const totalRam = stats?.mem_total_gb;
  const zfsArc = stats?.mem_zfs_arc_gb ?? 0;
  const buffCache = stats?.mem_buff_cache_gb ?? 0;
  // = free + reclaimable cache + ARC
  const availableRam =
    usedRam !== undefined && totalRam !== undefined
      ? Math.max(0, totalRam - usedRam)
      : undefined;
  return (
    <StatBar
      title={t("ramUsage")}
      icon={<ICONS.Memory size="1.3rem" />}
      description={
        usedRam !== undefined &&
        totalRam !== undefined && (
          <>
            <Text span fz="sm">
              <Trans
                t={t}
                i18nKey="ramUsedOf"
                values={{
                  used: usedRam.toFixed(1),
                  total: totalRam.toFixed(1),
                }}
                components={{ b: <b /> }}
              />
            </Text>
            <Group gap="xs" fz="xs" c="dimmed" mt={2}>
              <span>{t("gbAvailable", { value: availableRam?.toFixed(1) })}</span>
              {zfsArc > 0 && (
                <span>{t("zfsArcGb", { value: zfsArc.toFixed(1) })}</span>
              )}
              {buffCache > 0 && (
                <span>{t("cacheGb", { value: buffCache.toFixed(1) })}</span>
              )}
            </Group>
          </>
        )
      }
      percentage={usagePercent(usedRam, totalRam)}
      warning={server?.config?.mem_warning}
      critical={server?.config?.mem_critical}
      flex="1"
    />
  );
}
