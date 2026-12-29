// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_KEY_EXPIRY_DAYS,
  ONBOARDING_KEY_EXPIRY_DAYS,
  expiresAt,
  expiryLabel,
} from "./expiry.ts";

const DAY = 24 * 60 * 60 * 1000;
const NOW = Date.UTC(2026, 9, 8);

test("an expiry option sends what its label says", () => {
  // The onboarding key's "30 days" sent 90 days.
  const labels = ONBOARDING_KEY_EXPIRY_DAYS.map(expiryLabel);
  assert.deepEqual(labels, ["1 day", "7 days", "30 days", "Never"]);
  const sent = ONBOARDING_KEY_EXPIRY_DAYS.map((days) => expiresAt(days, NOW));
  assert.deepEqual(sent, [NOW + DAY, NOW + 7 * DAY, NOW + 30 * DAY, 0]);
});

test("api key expiry options", () => {
  assert.deepEqual(API_KEY_EXPIRY_DAYS.map(expiryLabel), [
    "90 days",
    "180 days",
    "1 year",
    "Never",
  ]);
  assert.equal(expiresAt(365, NOW), NOW + 365 * DAY);
  assert.equal(expiryLabel(730), "2 years");
});
