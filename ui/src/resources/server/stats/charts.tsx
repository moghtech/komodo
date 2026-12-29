// What the historical stats charts of a Server page and of the Stats
// page share: the chart list with icons, the granularity picker, the
// value formats and the tooltip style. The data side is in
// lib/stat-charts.ts.

import { ICONS } from "@/lib/icons";
import { StatType, STAT_TYPE_ORDER } from "@/lib/stat-charts";
import { useStatsGranularity } from "@/resources/server/hooks";
import { Select } from "@mantine/core";
import { Types } from "komodo_client";
import { Download, Upload } from "lucide-react";
import { fmtSizeBytes } from "mogh_ui";
import { ReactNode } from "react";

const STAT_ICONS: Record<StatType, ReactNode> = {
  "Load Average": <ICONS.LoadAvg size="1.1rem" />,
  Cpu: <ICONS.Cpu size="1.1rem" />,
  Memory: <ICONS.Memory size="1.1rem" />,
  Disk: <ICONS.Disk size="1.1rem" />,
  "Network Ingress": <Download size="1.1rem" />,
  "Network Egress": <Upload size="1.1rem" />,
};

/** The charts, in the order shown, with their icons. */
export const STAT_TYPES: [StatType, ReactNode][] = STAT_TYPE_ORDER.map(
  (type) => [type, STAT_ICONS[type]],
);

const GRANULARITIES = [
  Types.Timelength.FiveSeconds,
  Types.Timelength.FifteenSeconds,
  Types.Timelength.ThirtySeconds,
  Types.Timelength.OneMinute,
  Types.Timelength.FiveMinutes,
  Types.Timelength.FifteenMinutes,
  Types.Timelength.ThirtyMinutes,
  Types.Timelength.OneHour,
  Types.Timelength.SixHours,
  Types.Timelength.OneDay,
];

/** The granularity of the historical charts, shared by both pages. */
export function GranularitySelect() {
  const [granularity, setGranularity] = useStatsGranularity();
  return (
    <Select
      value={granularity}
      onChange={(granularity) =>
        granularity && setGranularity(granularity as Types.Timelength)
      }
      data={GRANULARITIES}
      w={120}
      aria-label="Granularity"
    />
  );
}

export function isNetworkStat(type: StatType) {
  return type === "Network Ingress" || type === "Network Egress";
}

/** A value on a chart's Y axis. */
export function fmtStatTick(type: StatType, value: number) {
  if (isNetworkStat(type)) return fmtSizeBytes(value);
  if (type === "Load Average") return value.toFixed(1);
  return `${value.toFixed(0)}%`;
}

/** A value in a chart's tooltip. */
export function fmtStatValue(type: StatType, value: number) {
  if (isNetworkStat(type)) return fmtSizeBytes(value);
  if (type === "Load Average") return value.toFixed(2);
  return `${value.toFixed(1)}%`;
}

/** The tooltip look of the charts (recharts `Tooltip` props). */
export const CHART_TOOLTIP = {
  contentStyle: {
    backgroundColor: "var(--mantine-color-dark-7)",
    border: "1px solid var(--mantine-color-dark-4)",
    borderRadius: "var(--mantine-radius-sm)",
    fontSize: 12,
  },
  labelStyle: { color: "var(--mantine-color-dimmed)" },
  labelFormatter: (label: unknown) => new Date(Number(label)).toLocaleString(),
};
