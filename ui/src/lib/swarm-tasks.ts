// When a Stack service / a Deployment page offers the tasks of its
// Swarm service.
//
// No `@/` imports: `node --test src/lib/swarm-tasks.test.mjs` loads
// this file directly.

/** The Tasks tab as `TabsView` takes it. */
export interface SwarmTasksTab {
  hidden: boolean;
  disabled: boolean;
  /** Why the tab is disabled, when a permission is missing. */
  hint?: string;
}

export const SWARM_TASKS_HINT = "Tasks need Read on the Swarm.";

/**
 * The Tasks tab of a Stack service / a Deployment on a Swarm. Its
 * lists (the Swarm's tasks, nodes and services) are Swarm reads, which
 * Core refuses without Read on the Swarm, and Read on the Stack /
 * Deployment doesn't give that. Without it the tab showed no tasks (or
 * "Did not find Swarm Service") as if the deploy were broken, while
 * its three reads failed every 10 seconds: it is disabled with a hint
 * instead, so none of them is sent. While the permission is loading
 * (`swarmLevel` undefined) it is disabled without a hint.
 */
export function swarmTasksTab({
  onSwarm,
  down = false,
  swarmLevel,
}: {
  /** The page shows a Swarm service (a Swarm Stack's, a Swarm Deployment's). */
  onSwarm: boolean;
  /** Nothing to list yet (eg. a Deployment not deployed). */
  down?: boolean;
  /** The user's permission level on the Swarm (an admin's is Write). */
  swarmLevel: string | undefined;
}): SwarmTasksTab {
  if (!onSwarm) return { hidden: true, disabled: true };
  if (swarmLevel === undefined) return { hidden: false, disabled: true };
  if (swarmLevel === "None") {
    return { hidden: false, disabled: true, hint: SWARM_TASKS_HINT };
  }
  return { hidden: false, disabled: down };
}
