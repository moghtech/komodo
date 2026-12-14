import { Types } from "komodo_client";
import { useRead } from "@/lib/hooks";
import { hexColorByIntention } from "mogh_ui";
import { InfoCard } from "mogh_ui";
import { Group, Progress, SimpleGrid, Stack, Text } from "@mantine/core";
import { useTranslation } from "react-i18next";
import { useIsServerAvailable } from "@/resources/server/hooks";

export function ServerLoadAverage({
  id,
  stats,
}: {
  id: string;
  stats: Types.SystemStats | undefined;
}) {
  if (!stats?.load_average) return null;
  return <LoadAverageCard id={id} loadAverage={stats.load_average} />;
}

function LoadAverageCard({
  id,
  loadAverage,
}: {
  id: string;
  loadAverage: Types.SystemLoadAverage;
}) {
  const { t } = useTranslation("resources");
  const isServerAvailable = useIsServerAvailable(id);
  const sysInfo = useRead(
    "GetSystemInformation",
    { server: id },
    { enabled: isServerAvailable },
  ).data;
  const { one = 0, five = 0, fifteen = 0 } = loadAverage;
  const cores = sysInfo?.logical_core_count || sysInfo?.core_count;

  const pct = (load: number) =>
    cores && cores > 0 ? Math.min((load / cores) * 100, 100) : undefined;
  const textColor = (load: number) => {
    const p = pct(load);
    if (p === undefined) return "text-muted-foreground";
    return p <= 50
      ? hexColorByIntention("Good")
      : p <= 80
        ? hexColorByIntention("Warning")
        : hexColorByIntention("Critical");
  };

  return (
    <InfoCard title={t("loadAverage")} w={{ base: "100%", lg: 300 }}>
      {/* CURRENT LOAD */}
      <Stack gap="0.4rem">
        <Group justify="space-between" align="end" gap="xs">
          <Text c={textColor(one)} fz="h2" fw="bold">
            {one.toFixed(2)}
          </Text>
          <Text c="dimmed">
            {cores && cores > 0
              ? t("percentOfCores", {
                  value: (pct(one) ?? 0).toFixed(0),
                  cores,
                })
              : t("notAvailable")}
          </Text>
        </Group>
        <Progress value={pct(one) ?? 0} color="bw" size="lg" />
      </Stack>

      {/* TIME INTERVALS */}
      <SimpleGrid cols={3}>
        {(
          [
            ["1m", one],
            ["5m", five],
            ["15m", fifteen],
          ] as const
        ).map(([label, value]) => (
          <Stack key={label} gap="0.1rem">
            <Group justify="space-between" gap="0">
              <Text c="dimmed">{label}</Text>
              <Text c={textColor(value)}>{value.toFixed(2)}</Text>
            </Group>
            <Progress value={pct(value) ?? 0} color="bw" />
          </Stack>
        ))}
      </SimpleGrid>
    </InfoCard>
  );
}
