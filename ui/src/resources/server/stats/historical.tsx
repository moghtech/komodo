import { Section } from "mogh_ui";
import { useStatsGranularity } from "../hooks";
import { ReactNode, useMemo } from "react";
import { hexColorByIntention } from "mogh_ui";
import { useRead } from "@/lib/hooks";
import { ChartLine } from "lucide-react";
import { ShowHideButton } from "mogh_ui";
import {
  Center,
  Group,
  lighten,
  Loader,
  SimpleGrid,
  Stack,
  Text,
} from "@mantine/core";
import {
  AreaChart,
  Area,
  XAxis,
  YAxis,
  CartesianGrid,
  Tooltip,
  ResponsiveContainer,
  Legend,
} from "recharts";
import { useLocalStorage } from "@mantine/hooks";
import {
  fmtChartTime,
  historicalRefetchMs,
  StatType,
  statValue,
} from "@/lib/stat-charts";
import {
  CHART_TOOLTIP,
  fmtStatTick,
  fmtStatValue,
  GranularitySelect,
  isNetworkStat,
  STAT_TYPES,
} from "./charts";

type StatDatapoint = { date: number; value: number };

export default function ServerHistoricalStats({ id }: { id: string }) {
  const [show, setShow] = useLocalStorage({
    key: "server-stats-historical-show-v1",
    defaultValue: true,
  });
  return (
    <Section
      withBorder
      title="Historical"
      icon={<ChartLine size="1.3rem" />}
      titleRight={
        <Group ml={{ sm: "xl" }} onClick={(e) => e.stopPropagation()}>
          <GranularitySelect />
          <ShowHideButton show={show} setShow={setShow} />
        </Group>
      }
      onHeaderClick={() => setShow((s) => !s)}
    >
      {show && (
        <SimpleGrid cols={{ base: 1, xl: 2 }} spacing="xl">
          {STAT_TYPES.map(([type, icon]) => (
            <StatChart key={type} serverId={id} type={type} icon={icon} />
          ))}
        </SimpleGrid>
      )}
    </Section>
  );
}

function StatChart({
  serverId,
  type,
  icon,
}: {
  serverId: string;
  type: StatType;
  icon: ReactNode;
}) {
  const [granularity] = useStatsGranularity();

  const { data, isPending } = useRead(
    "GetHistoricalServerStats",
    {
      server: serverId,
      granularity,
    },
    { refetchInterval: historicalRefetchMs(granularity) },
  );

  const seriesData = useMemo(() => {
    if (!data?.stats) return [] as { label: string; data: StatDatapoint[] }[];
    const records = [...data.stats].reverse();
    if (type === "Load Average") {
      const one = records.map((s) => ({
        date: s.ts,
        value: s.load_average?.one ?? 0,
      }));
      const five = records.map((s) => ({
        date: s.ts,
        value: s.load_average?.five ?? 0,
      }));
      const fifteen = records.map((s) => ({
        date: s.ts,
        value: s.load_average?.fifteen ?? 0,
      }));
      return [
        { label: "1m", data: one },
        { label: "5m", data: five },
        { label: "15m", data: fifteen },
      ];
    }
    if (type === "Memory") {
      // Stacked GB composition, bottom -> top: Used, then reclaimable bands.
      const series: { label: string; data: StatDatapoint[] }[] = [
        {
          label: "Used",
          data: records.map((s) => ({ date: s.ts, value: s.mem_used_gb ?? 0 })),
        },
      ];
      if (records.some((s) => (s.mem_buff_cache_gb ?? 0) > 0)) {
        series.push({
          label: "Cache/Buffers",
          data: records.map((s) => ({
            date: s.ts,
            value: s.mem_buff_cache_gb ?? 0,
          })),
        });
      }
      if (records.some((s) => (s.mem_zfs_arc_gb ?? 0) > 0)) {
        series.push({
          label: "ZFS ARC",
          data: records.map((s) => ({
            date: s.ts,
            value: s.mem_zfs_arc_gb ?? 0,
          })),
        });
      }
      return series;
    }
    const single = records.map((stat) => ({
      date: stat.ts,
      value: statValue(stat, type),
    }));
    return [{ label: type, data: single }];
  }, [data, type]);

  const stats = seriesData.flatMap((s) => s.data);

  const minTime = stats?.[0]?.date ?? 0;
  const maxTime = stats?.[stats.length - 1]?.date ?? 0;
  const timeDiff = maxTime - minTime;

  const colors = useMemo((): Record<string, string> => {
    if (type === "Load Average") {
      return {
        "1m": hexColorByIntention("Good")!,
        "5m": hexColorByIntention("Neutral")!,
        "15m": hexColorByIntention("Warning")!,
      };
    }
    if (type === "Memory") {
      // Yellow ramp: base for Used, lighter for the reclaimable bands.
      const base = hexColorByIntention("Warning")!;
      return {
        Used: base,
        "Cache/Buffers": lighten(base, 0.3),
        "ZFS ARC": lighten(base, 0.55),
      };
    }
    return { [type]: getColor(type) };
  }, [type]);

  const chartData = useMemo(() => {
    if (!seriesData.length) return [];
    return seriesData[0].data.map((point, i) => {
      const record: Record<string, number> = { date: point.date };
      seriesData.forEach((series) => {
        record[series.label] = series.data[i]?.value ?? 0;
      });
      return record;
    });
  }, [seriesData]);

  const isNetwork = isNetworkStat(type);
  const isLoadAvg = type === "Load Average";
  // In GB, stacked: used, then the reclaimable bands.
  const isMemory = type === "Memory";

  // Cap Y axis at total RAM so the gap above the stack reads as free.
  const memTotal = useMemo(
    () =>
      isMemory
        ? (data?.stats ?? []).reduce(
            (max, s) => Math.max(max, s.mem_total_gb ?? 0),
            0,
          )
        : 0,
    [data, isMemory],
  );

  const yTickFormatter = (value: number) =>
    isMemory ? `${value.toFixed(0)} GB` : fmtStatTick(type, value);

  const gradientId = (label: string) =>
    `grad-${serverId}-${type.replace(/\s+/g, "-")}-${label.replace(/\s+/g, "-")}`;

  return (
    <Stack gap={4} className="bordered-light" p="md" bdrs="md">
      <Group gap="xs">
        {icon}
        <Text fz="xl" fw={500}>
          {type}
        </Text>
      </Group>
      {isPending ? (
        <Center h={200}>
          <Loader size="xl" />
        </Center>
      ) : (
        <ResponsiveContainer width="100%" height={200}>
          <AreaChart
            data={chartData}
            margin={{ top: 5, right: 5, bottom: 0, left: 0 }}
          >
            <defs>
              {seriesData.map((series) => (
                <linearGradient
                  key={series.label}
                  id={gradientId(series.label)}
                  x1="0"
                  y1="0"
                  x2="0"
                  y2="1"
                >
                  <stop
                    offset="5%"
                    stopColor={colors[series.label]}
                    stopOpacity={0.25}
                  />
                  <stop
                    offset="95%"
                    stopColor={colors[series.label]}
                    stopOpacity={0}
                  />
                </linearGradient>
              ))}
            </defs>
            <CartesianGrid
              strokeDasharray="3 3"
              stroke="rgba(255,255,255,0.07)"
              vertical={false}
            />
            <XAxis
              dataKey="date"
              tickFormatter={(ts: number) => fmtChartTime(ts, timeDiff)}
              tick={{ fontSize: 10, fill: "var(--mantine-color-dimmed)" }}
              axisLine={false}
              tickLine={false}
              minTickGap={60}
            />
            <YAxis
              tickFormatter={yTickFormatter}
              tick={{ fontSize: 10, fill: "var(--mantine-color-dimmed)" }}
              axisLine={false}
              tickLine={false}
              width={isNetwork ? 70 : isMemory ? 52 : 42}
              domain={
                isNetwork || isLoadAvg
                  ? ["auto", "auto"]
                  : isMemory
                    ? [0, memTotal > 0 ? memTotal : "auto"]
                    : [0, 100]
              }
            />
            <Tooltip
              {...CHART_TOOLTIP}
              // Recharts sorts tooltip items by name by default, so sort by
              // series order instead. Memory is reversed to list top-of-stack
              // first, matching the chart.
              itemSorter={(item) => {
                const index = seriesData.findIndex(
                  (s) => s.label === item.dataKey,
                );
                return isMemory ? -index : index;
              }}
              formatter={(value, name) => {
                const v = Number(value);
                return [
                  isMemory ? `${v.toFixed(2)} GB` : fmtStatValue(type, v),
                  name,
                ];
              }}
            />
            {(isLoadAvg || isMemory) && (
              <Legend
                iconType="line"
                wrapperStyle={{ fontSize: 11, paddingTop: 4 }}
                // Recharts sorts legend items by label by default, which puts
                // 15m ahead of 1m. Null keeps the series order.
                itemSorter={null}
                // Reversed so the legend reads top-of-stack first, like the chart.
                content={
                  isMemory
                    ? ({ payload }) => (
                        <Group justify="center" gap="lg" pt={4}>
                          {[...(payload ?? [])].reverse().map((entry) => (
                            <Group
                              key={String(entry.value)}
                              gap={6}
                              wrap="nowrap"
                            >
                              <span
                                style={{
                                  display: "inline-block",
                                  width: 14,
                                  borderTop: `2px solid ${entry.color}`,
                                }}
                              />
                              <Text fz={11} c="dimmed">
                                {entry.value}
                              </Text>
                            </Group>
                          ))}
                        </Group>
                      )
                    : undefined
                }
              />
            )}
            {seriesData.map((series) => (
              <Area
                key={series.label}
                type="monotone"
                dataKey={series.label}
                // Stack only for Memory; other charts overlay.
                stackId={isMemory ? "mem" : undefined}
                stroke={colors[series.label]}
                fill={
                  isMemory
                    ? colors[series.label]
                    : `url(#${gradientId(series.label)})`
                }
                fillOpacity={isMemory ? 0.45 : undefined}
                strokeWidth={2}
                dot={false}
                activeDot={{ r: 3 }}
                isAnimationActive={false}
              />
            ))}
          </AreaChart>
        </ResponsiveContainer>
      )}
    </Stack>
  );
}

function getColor(type: StatType) {
  if (type === "Cpu") return hexColorByIntention("Good")!;
  if (type === "Disk") return hexColorByIntention("Neutral")!;
  if (type === "Network Ingress") return hexColorByIntention("Good")!;
  if (type === "Network Egress") return hexColorByIntention("Critical")!;
  return hexColorByIntention("Unknown")!;
}
