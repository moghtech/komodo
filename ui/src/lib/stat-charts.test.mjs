// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { fmtChartTime, historicalRefetchMs, statValue } from "./stat-charts.ts";

const record = {
  ts: 0,
  cpu_perc: 12.5,
  mem_used_gb: 2,
  mem_total_gb: 8,
  disk_used_gb: 0,
  disk_total_gb: 0,
  network_ingress_bytes: 100,
  network_egress_bytes: 0,
  load_average: { one: 0.5, five: 0.4, fifteen: 0.3 },
};

test("chart values, never NaN", () => {
  assert.equal(statValue(record, "Cpu"), 12.5);
  assert.equal(statValue(record, "Memory"), 25);
  // A total of 0 plotted NaN on the Server page.
  assert.equal(statValue(record, "Disk"), 0);
  assert.equal(statValue(record, "Network Ingress"), 100);
  assert.equal(statValue(record, "Load Average"), 0.5);
});

test("refetch by granularity", () => {
  assert.equal(historicalRefetchMs("5-sec"), 5_000);
  assert.equal(historicalRefetchMs("15-sec"), 10_000);
  assert.equal(historicalRefetchMs("1-hr"), 15_000);
});

test("time labels by the chart's span", () => {
  process.env.TZ = "UTC";
  const ts = Date.UTC(2026, 9, 8, 13, 5);
  assert.match(fmtChartTime(ts, 60 * 60 * 1000), /01:05|13:05/);
  assert.match(fmtChartTime(ts, 24 * 60 * 60 * 1000), /Oct/);
});
