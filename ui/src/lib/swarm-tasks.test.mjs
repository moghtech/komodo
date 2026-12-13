// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import { SWARM_TASKS_HINT, swarmTasksTab } from "./swarm-tasks.ts";

test("the Tasks tab needs Read on the Swarm, and says so", () => {
  // Read on the Stack / Deployment only: disabled, so none of the
  // Swarm reads is sent, with the hint where the tab is.
  assert.deepEqual(swarmTasksTab({ onSwarm: true, swarmLevel: "None" }), {
    hidden: false,
    disabled: true,
    hint: SWARM_TASKS_HINT,
  });
  // Also on a Deployment which isn't deployed: the permission is what
  // the user can ask for.
  assert.deepEqual(
    swarmTasksTab({ onSwarm: true, down: true, swarmLevel: "None" }),
    { hidden: false, disabled: true, hint: SWARM_TASKS_HINT },
  );
  for (const swarmLevel of ["Read", "Execute", "Write"]) {
    assert.deepEqual(swarmTasksTab({ onSwarm: true, swarmLevel }), {
      hidden: false,
      disabled: false,
    });
    assert.deepEqual(swarmTasksTab({ onSwarm: true, down: true, swarmLevel }), {
      hidden: false,
      disabled: true,
    });
  }
});

test("nothing is sent while the permission loads, and no hint shows", () => {
  assert.deepEqual(swarmTasksTab({ onSwarm: true, swarmLevel: undefined }), {
    hidden: false,
    disabled: true,
  });
});

test("a page which shows no Swarm service has no Tasks tab", () => {
  for (const swarmLevel of [undefined, "None", "Write"]) {
    assert.deepEqual(swarmTasksTab({ onSwarm: false, swarmLevel }), {
      hidden: true,
      disabled: true,
    });
  }
});
