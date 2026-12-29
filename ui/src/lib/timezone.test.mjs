// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  fmtTimeOfDay,
  localDate,
  parseTimeOfDay,
  utcOffsetLabel,
} from "./timezone.ts";

test("the date default is the local day, not the UTC one", () => {
  // Node runs each test file in its own process.
  process.env.TZ = "America/Los_Angeles";
  // 18:00 on Oct 8 in Los Angeles is already Oct 9 in UTC.
  const evening = new Date(Date.UTC(2026, 9, 9, 1, 0));
  assert.equal(evening.toISOString().split("T")[0], "2026-10-09");
  assert.equal(localDate(evening), "2026-10-08");
  process.env.TZ = "Asia/Tokyo";
  // 07:00 on Oct 9 in Tokyo is still Oct 8 in UTC.
  const morning = new Date(Date.UTC(2026, 9, 8, 22, 0));
  assert.equal(localDate(morning), "2026-10-09");
});

test("timezone labels follow daylight saving time", () => {
  const winter = new Date(Date.UTC(2026, 0, 15, 12));
  const summer = new Date(Date.UTC(2026, 6, 15, 12));
  assert.equal(utcOffsetLabel("Europe/Berlin", winter), "UTC+01:00");
  assert.equal(utcOffsetLabel("Europe/Berlin", summer), "UTC+02:00");
  assert.equal(utcOffsetLabel("America/Los_Angeles", winter), "UTC-08:00");
  assert.equal(utcOffsetLabel("America/Los_Angeles", summer), "UTC-07:00");
  // Southern hemisphere: summer in January.
  assert.equal(utcOffsetLabel("Australia/Sydney", winter), "UTC+11:00");
  assert.equal(utcOffsetLabel("Asia/Kathmandu", summer), "UTC+05:45");
  assert.equal(utcOffsetLabel("Etc/UTC", summer), "UTC+00:00");
  assert.equal(utcOffsetLabel("Etc/GMT+12", summer), "UTC-12:00");
  assert.equal(utcOffsetLabel("Not/AZone", summer), undefined);
});

test("an incomplete time input is no time", () => {
  assert.deepEqual(parseTimeOfDay("05:30"), { hour: 5, minute: 30 });
  assert.deepEqual(parseTimeOfDay("23:59"), { hour: 23, minute: 59 });
  // One segment cleared: the input reports "".
  assert.equal(parseTimeOfDay(""), undefined);
  assert.equal(parseTimeOfDay("5:30"), undefined);
  assert.equal(parseTimeOfDay("24:00"), undefined);
  assert.equal(fmtTimeOfDay(5, 0), "05:00");
});
