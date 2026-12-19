// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { usagePercent } from "./stats.ts";

test("usage of an unknown or zero total is unknown, not NaN or 0", () => {
  assert.equal(usagePercent(undefined, undefined), undefined);
  assert.equal(usagePercent(0, 0), undefined);
  assert.equal(usagePercent(5, 0), undefined);
  assert.equal(usagePercent(undefined, 10), 0);
  assert.equal(usagePercent(2.5, 10), 25);
});
