// Run with: `npm test` (in `ui/`).

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  serviceContainerActions,
  updateRedeployServices,
} from "./stack-actions.ts";

test("a service without a container is offered nothing", () => {
  // It was offered Pause, and Start + Stop at once.
  for (const state of [undefined, ""]) {
    assert.deepEqual(serviceContainerActions(state), {
      start: false,
      stop: false,
      pause: false,
      unpause: false,
    });
  }
});

test("a service's actions follow its container", () => {
  assert.deepEqual(serviceContainerActions("running"), {
    start: false,
    stop: true,
    pause: true,
    unpause: false,
  });
  // An exited service of an Unhealthy (up) Stack: no Pause.
  assert.deepEqual(serviceContainerActions("exited"), {
    start: true,
    stop: false,
    pause: false,
    unpause: false,
  });
  assert.deepEqual(serviceContainerActions("paused"), {
    start: false,
    stop: true,
    pause: false,
    unpause: true,
  });
  assert.equal(serviceContainerActions("created").start, true);
});

test("the update redeploy of a Swarm Stack names no services", () => {
  const services = [
    { service: "web", update_available: true },
    { service: "db", update_available: false },
  ];
  // Core refused the service list with a 400 in Swarm mode.
  assert.deepEqual(
    updateRedeployServices({ swarm_id: "swarm-1", services }),
    [],
  );
  assert.deepEqual(
    updateRedeployServices({ auto_update_all_services: true, services }),
    [],
  );
  assert.deepEqual(updateRedeployServices({ swarm_id: "", services }), [
    "web",
  ]);
});
