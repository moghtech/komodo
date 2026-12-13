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

/**
 * The services the Stack header's "Update Available" redeploy names:
 * none, the whole Stack, in Swarm mode (Core deploys only whole Swarm
 * Stacks: it refuses a service list there, and its own auto update
 * redeploys the whole Stack too) or with `auto_update_all_services`;
 * else the services with an update.
 */
export function updateRedeployServices(info: {
  swarm_id?: string;
  auto_update_all_services?: boolean;
  services: { service: string; update_available: boolean }[];
}): string[] {
  if (info.swarm_id || info.auto_update_all_services) return [];
  return info.services
    .filter((service) => service.update_available)
    .map((service) => service.service);
}
