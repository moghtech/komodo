import TagsFilter from "@/components/tags/filter";
import {
  readQueryOptions,
  useDebouncedTermSearch,
  useIsAuthenticated,
  useRead,
  useSetTitle,
  useTagsFilter,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import ResourceMultiSelector from "@/resources/multi-selector";
import { useStatsGranularity } from "@/resources/server/hooks";
import StatsServerTable from "@/resources/server/table/stats";
import {
  Center,
  Group,
  Loader,
  Select,
  SimpleGrid,
  Stack,
  Text,
} from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { keepPreviousData, useQueries } from "@tanstack/react-query";
import { Types } from "komodo_client";
import { ChartLine } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";
import {
  fmtUpperCamelcase,
  InfoCard,
  Page,
  SearchInput,
  Section,
} from "mogh_ui";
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
} from "@/resources/server/stats/charts";
import { StatBar } from "mogh_ui";
import { usagePercent } from "@/lib/stats";
import { ReactNode, useMemo } from "react";
import {
  CartesianGrid,
  Legend,
  Line,
  LineChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

/**
 * Fixed categorical palette for per-server chart series (Mantine hues,
 * CVD-separation and contrast validated on light and dark surfaces).
 * Colors are assigned by position in the full server list, so filtering
 * never repaints the remaining servers.
 */
const SERVER_COLORS = [
  "#1c7ed6", // blue.7
  "#e8590c", // orange.8
  "#0ca678", // teal.7
  "#be4bdb", // grape.6
  "#f03e3e", // red.7
  "#1098ad", // cyan.7
  "#7950f2", // violet.6
  "#d6336c", // pink.7
];

/** Beyond this many series, lines become unreadable and colors would repeat. */
const MAX_CHART_SERVERS = SERVER_COLORS.length;

export default function Stats() {
  const { t } = useTranslation(["common", "resources"]);
  useSetTitle(t("resources:statsTitle"));

  // Server ids
  const [selectedServers, setSelectedServers] = useLocalStorage<string[]>({
    key: "stats.selected-servers.v1",
    defaultValue: [],
  });

  const { search, setSearch, terms } = useDebouncedTermSearch({
    localStorageKey: "stats.search.v1",
  });
  const tags = useTagsFilter();

  // Server side sort, passed up from the table.
  const [sortBy, setSortBy] = useLocalStorage<Types.ServerSortBy>({
    key: "stats.sort.v1",
    defaultValue: Types.ServerSortBy.LoadAverage,
  });

  const serversData = useRead(
    "ListServers",
    {
      query: { terms, tags },
      limit: 0,
      sort_by: sortBy,
      sort_desc: true,
    },
    { refetchInterval: 30_000, placeholderData: keepPreviousData },
  ).data;
  // A stable empty list while loading, for the memos below.
  const servers = useMemo(() => serversData ?? [], [serversData]);

  // Stable color per server, keyed on the full (unfiltered) list
  // so the assignment survives filtering.
  const serverColors = useMemo(() => {
    const colors = new Map<string, string>();
    servers.forEach((server, i) =>
      colors.set(server.id, SERVER_COLORS[i % SERVER_COLORS.length]),
    );
    return colors;
  }, [servers]);

  const filteredServers = useMemo(
    () =>
      selectedServers.length
        ? servers.filter((server) => selectedServers.includes(server.name))
        : servers,
    [servers, selectedServers],
  );

  const Content = useMemo(
    () =>
      servers.length === 0 ? (
        <Text c="dimmed">{t("resources:noServersFound")}</Text>
      ) : (
        <>
          <CurrentStatsSummary servers={filteredServers} />
          <HistoricalStats
            servers={filteredServers}
            serverColors={serverColors}
          />
          <Section
            title={t("resources:servers")}
            icon={<ICONS.Server size="1.3rem" />}
          >
            <StatsServerTable resources={filteredServers} disableSorting />
          </Section>
        </>
      ),
    [servers, filteredServers, serverColors, t],
  );

  return (
    <Page
      title={t("resources:statsTitle")}
      icon={ICONS.Stats}
      description={t("resources:statsDescription")}
      mb="30vh"
    >
      <Stack gap="xl">
        <Group w={{ base: "100%", xs: "fit-content" }}>
          <ResourceMultiSelector
            type="Server"
            value={selectedServers}
            onChange={setSelectedServers}
          />
          <Select
            value={sortBy}
            onChange={(s) => setSortBy(s ?? Types.ServerSortBy.LoadAverage)}
            data={[
              Types.ServerSortBy.LoadAverage,
              Types.ServerSortBy.Cpu,
              Types.ServerSortBy.Memory,
              Types.ServerSortBy.Disk,
              Types.ServerSortBy.Network,
            ].map((s) => ({ value: s, label: fmtUpperCamelcase(s) }))}
            allowDeselect={false}
            leftSection={
              <Text c="dimmed" size="sm" ml="2">
                {t("resources:sortBy")}
              </Text>
            }
            leftSectionWidth={64}
            leftSectionPointerEvents="none"
          />
          <SearchInput value={search} onSearch={setSearch} />
          <TagsFilter />
        </Group>

        {Content}
      </Stack>
    </Page>
  );
}

function CurrentStatsSummary({ servers }: { servers: Types.ServerListItem[] }) {
  const { t } = useTranslation("resources");
  const okCount = servers.filter(
    (server) => server.info.state === Types.ServerState.Ok,
  ).length;
  const disabledCount = servers.filter(
    (server) => server.info.state === Types.ServerState.Disabled,
  ).length;
  const unreachableCount = servers.length - okCount - disabledCount;

  // The list items already carry the latest stats,
  // no per server stats queries needed.
  const stats = servers.flatMap((server) => server.info.stats ?? []);
  // Unknown (N/A) without a reachable server, not a healthy 0 %.
  const cpu =
    stats.length > 0
      ? stats.reduce((acc, s) => acc + s.cpu_perc, 0) / stats.length
      : undefined;
  const memUsed = stats.reduce((acc, s) => acc + s.mem_used_gb, 0);
  const memTotal = stats.reduce((acc, s) => acc + s.mem_total_gb, 0);
  const diskUsed = stats.reduce((acc, s) => acc + s.disk_used_gb, 0);
  const diskTotal = stats.reduce((acc, s) => acc + s.disk_total_gb, 0);

  return (
    <Section>
      <Group align="stretch">
        <InfoCard
          title={t("servers")}
          info={<ICONS.Server size="1.3rem" />}
          w={{ base: "100%", lg: 300 }}
          gap="0.2rem"
          justify="space-between"
        >
          <Text c="dimmed" size="sm">
            <Trans
              t={t}
              i18nKey="reachableCount"
              values={{ ok: okCount, total: servers.length }}
              components={{ b: <b /> }}
            />
          </Text>
          <Group gap="md">
            {unreachableCount > 0 && (
              <Text c="red" size="sm">
                {t("unreachableCount", { count: unreachableCount })}
              </Text>
            )}
            {disabledCount > 0 && (
              <Text c="dimmed" size="sm">
                {t("disabledCount", { count: disabledCount })}
              </Text>
            )}
          </Group>
        </InfoCard>
        <StatBar
          title={t("cpuUsage")}
          icon={<ICONS.Cpu size="1.3rem" />}
          description={
            <Trans
              t={t}
              i18nKey="averageAcrossReachable"
              count={stats.length}
              components={{ b: <b /> }}
            />
          }
          percentage={cpu}
          warning={75}
          critical={90}
        />
        <StatBar
          title={t("memoryUsage")}
          icon={<ICONS.Memory size="1.3rem" />}
          description={
            memTotal > 0 && (
              <Trans
                t={t}
                i18nKey="diskInUse"
                values={{
                  used: memUsed.toFixed(1),
                  total: memTotal.toFixed(1),
                }}
                components={{ b: <b /> }}
              />
            )
          }
          percentage={usagePercent(memUsed, memTotal)}
          warning={75}
          critical={90}
        />
        <StatBar
          title={t("diskUsage")}
          icon={<ICONS.Disk size="1.3rem" />}
          description={
            diskTotal > 0 && (
              <Trans
                t={t}
                i18nKey="diskInUse"
                values={{
                  used: diskUsed.toFixed(1),
                  total: diskTotal.toFixed(1),
                }}
                components={{ b: <b /> }}
              />
            )
          }
          percentage={usagePercent(diskUsed, diskTotal)}
          warning={75}
          critical={90}
        />
      </Group>
    </Section>
  );
}

function HistoricalStats({
  servers,
  serverColors,
}: {
  servers: Types.ServerListItem[];
  serverColors: Map<string, string>;
}) {
  const { t } = useTranslation("resources");
  const [granularity] = useStatsGranularity();
  const authenticated = useIsAuthenticated();

  const chartServers = servers
    .filter((server) => server.info.state === Types.ServerState.Ok)
    .slice(0, MAX_CHART_SERVERS);

  // Each like `useRead`: held while the token is doubted, and a 401
  // doubts it for the others (they were sent with the dead token every
  // few seconds, counting against Core's auth rate limit).
  const historicalQueries = useQueries({
    queries: chartServers.map((server) =>
      readQueryOptions(
        "GetHistoricalServerStats",
        { server: server.id, granularity },
        authenticated,
        { refetchInterval: historicalRefetchMs(granularity) },
      ),
    ),
  });

  const series = chartServers.map((server, i) => ({
    name: server.name,
    color: serverColors.get(server.id) ?? SERVER_COLORS[0],
    stats: historicalQueries[i].data?.stats ?? [],
  }));
  const isPending = historicalQueries.some((query) => query.isPending);

  return (
    <Section
      withBorder
      title={t("historical")}
      icon={<ChartLine size="1.3rem" />}
      titleRight={
        <Group ml={{ sm: "xl" }}>
          <GranularitySelect />
        </Group>
      }
    >
      <Stack>
        {servers.length > MAX_CHART_SERVERS && (
          <Text c="dimmed" size="sm">
            {t("chartingFirst", {
              max: MAX_CHART_SERVERS,
              total: servers.length,
            })}
          </Text>
        )}
        <SimpleGrid cols={{ base: 1, xl: 2 }} spacing="xl">
          {STAT_TYPES.map(([type, icon]) => (
            <MultiServerStatChart
              key={type}
              type={type}
              icon={icon}
              series={series}
              isPending={isPending}
            />
          ))}
        </SimpleGrid>
      </Stack>
    </Section>
  );
}

function MultiServerStatChart({
  type,
  icon,
  series,
  isPending,
}: {
  type: StatType;
  icon: ReactNode;
  series: { name: string; color: string; stats: Types.SystemStatsRecord[] }[];
  isPending: boolean;
}) {
  // Timestamps are bucket-aligned to the granularity server side,
  // so records merge across servers by exact ts.
  const chartData = useMemo(() => {
    const byTs = new Map<number, Record<string, number>>();
    for (const { name, stats } of series) {
      for (const record of stats) {
        const entry = byTs.get(record.ts) ?? { date: record.ts };
        entry[name] = statValue(record, type);
        byTs.set(record.ts, entry);
      }
    }
    return [...byTs.values()].sort((a, b) => a.date - b.date);
  }, [series, type]);

  const minTime = chartData[0]?.date ?? 0;
  const maxTime = chartData[chartData.length - 1]?.date ?? 0;
  const timeDiff = maxTime - minTime;

  const isNetwork = isNetworkStat(type);
  const isLoadAvg = type === "Load Average";
  const isPercent = !isNetwork && !isLoadAvg;
  const { t } = useTranslation("resources");

  return (
    <Stack gap={4} className="bordered-light" p="md" bdrs="md">
      <Group gap="xs">
        {icon}
        <Text fz="xl" fw={500}>
          {isLoadAvg ? t("loadAverage1m") : type}
        </Text>
      </Group>
      {isPending ? (
        <Center h={200}>
          <Loader size="xl" />
        </Center>
      ) : (
        <ResponsiveContainer width="100%" height={200}>
          <LineChart
            data={chartData}
            margin={{ top: 5, right: 5, bottom: 0, left: 0 }}
          >
            <CartesianGrid
              strokeDasharray="3 3"
              stroke="rgba(255,255,255,0.07)"
              vertical={false}
            />
            <XAxis
              dataKey="date"
              type="number"
              domain={["dataMin", "dataMax"]}
              tickFormatter={(ts: number) => fmtChartTime(ts, timeDiff)}
              tick={{ fontSize: 10, fill: "var(--mantine-color-dimmed)" }}
              axisLine={false}
              tickLine={false}
              minTickGap={60}
            />
            <YAxis
              tickFormatter={(value: number) => fmtStatTick(type, value)}
              tick={{ fontSize: 10, fill: "var(--mantine-color-dimmed)" }}
              axisLine={false}
              tickLine={false}
              width={isNetwork ? 70 : 42}
              domain={isPercent ? [0, 100] : ["auto", "auto"]}
            />
            <Legend
              iconType="line"
              wrapperStyle={{ fontSize: 11, paddingTop: 4 }}
            />
            <Tooltip
              {...CHART_TOOLTIP}
              // List the busiest server first.
              itemSorter={(item) => -Number(item.value)}
              formatter={(value, name) => [
                fmtStatValue(type, Number(value)),
                name,
              ]}
            />
            {series.map(({ name, color }) => (
              <Line
                key={name}
                type="monotone"
                dataKey={name}
                stroke={color}
                strokeWidth={2}
                dot={false}
                activeDot={{ r: 3 }}
                connectNulls
                isAnimationActive={false}
              />
            ))}
          </LineChart>
        </ResponsiveContainer>
      )}
    </Stack>
  );
}
