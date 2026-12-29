// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { timelengthMs } from "./timelength.ts";

test("timelengths in milliseconds", () => {
  assert.equal(timelengthMs("15-sec"), 15_000);
  assert.equal(timelengthMs("1-min"), 60_000);
  assert.equal(timelengthMs("12-hr"), 43_200_000);
  assert.equal(timelengthMs("30-day"), 2_592_000_000);
  assert.equal(timelengthMs("2-wk"), 1_209_600_000);
  assert.equal(timelengthMs(undefined), undefined);
  assert.equal(timelengthMs("15 sec"), undefined);
});
