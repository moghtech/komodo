// Which container actions a Stack's service page offers.
//
// No `@/` imports: `node --test src/lib/stack-actions.test.mjs` loads
// this file directly.

/**
 * The actions for one service, by its container's state alone: the
 * Stack's state says little about one service (one service stopped or
 * not deployed makes the whole Stack `Unhealthy`, which counts as up).
 * `undefined` / `""` (Docker's `Empty`) is a service without a
 * container (never deployed, or removed): only a deploy creates one.
 */
export function serviceContainerActions(containerState: string | undefined) {
  const exists = !!containerState;
  return {
    // Docker refuses to start a paused container: unpause it.
    start:
      exists && containerState !== "running" && containerState !== "paused",
    stop: exists && containerState !== "exited",
    pause: containerState === "running",
    unpause: containerState === "paused",
  };
}
