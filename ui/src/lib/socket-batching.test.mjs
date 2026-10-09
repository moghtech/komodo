// Run with: `npm test` (in `ui/`).

import { test, mock } from "node:test";
import assert from "node:assert/strict";
import {
  coalescedInvalidator,
  updateListItemChanged,
} from "./socket-batching.ts";

function fakeClient() {
  const calls = [];
  return {
    calls,
    invalidateQueries: ({ queryKey }) => calls.push(JSON.stringify(queryKey)),
  };
}

test("a burst of messages refetches each query twice at most", () => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  try {
    const qc = fakeClient();
    const invalidate = coalescedInvalidator(qc, 500);
    // The first message: its keys go out together, right after it.
    invalidate(["ListUpdates"], ["GetUpdate", { id: "a" }]);
    invalidate(["ListUpdates"]);
    assert.deepEqual(qc.calls, []);
    mock.timers.tick(0);
    assert.deepEqual(qc.calls, ['["ListUpdates"]', '["GetUpdate",{"id":"a"}]']);
    // 30 more messages within 300 ms: one trailing flush, 500 ms after
    // the first.
    for (let i = 0; i < 30; i++) {
      invalidate(["ListUpdates"], ["GetUpdate", { id: "a" }]);
      mock.timers.tick(10);
    }
    assert.equal(qc.calls.length, 2);
    mock.timers.tick(199);
    assert.equal(qc.calls.length, 2);
    mock.timers.tick(1);
    assert.deepEqual(qc.calls.slice(2), [
      '["ListUpdates"]',
      '["GetUpdate",{"id":"a"}]',
    ]);
    // Quiet for longer than the interval: the next message goes out
    // at once again.
    mock.timers.tick(2_000);
    invalidate(["ListAlerts"]);
    mock.timers.tick(0);
    assert.deepEqual(qc.calls.slice(4), ['["ListAlerts"]']);
  } finally {
    mock.timers.reset();
  }
});

test("only a new Update or a change of its list item refetches the lists", () => {
  const seen = new Map();
  const update = {
    id: "u1",
    status: "InProgress",
    success: true,
    version: undefined,
    other_data: undefined,
  };
  assert.equal(updateListItemChanged(seen, update), true);
  // Log lines only.
  assert.equal(updateListItemChanged(seen, { ...update }), false);
  assert.equal(updateListItemChanged(seen, { ...update }), false);
  // A failed stage shows in the list before the end.
  assert.equal(
    updateListItemChanged(seen, { ...update, success: false }),
    true,
  );
  assert.equal(
    updateListItemChanged(seen, {
      ...update,
      success: false,
      status: "Complete",
    }),
    true,
  );
  // Complete Updates aren't kept.
  assert.equal(seen.size, 0);
  // An Update seen first when complete (a quick write) refetches too.
  assert.equal(
    updateListItemChanged(seen, { ...update, id: "u2", status: "Complete" }),
    true,
  );
});
