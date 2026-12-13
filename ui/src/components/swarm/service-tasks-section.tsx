import SwarmTasksSection, {
  SwarmTasksSectionProps,
} from "@/components/swarm/tasks-section";
import { usePermissionLevel, useRead } from "@/lib/hooks";
import { swarmTasksTab } from "@/lib/swarm-tasks";

export interface SwarmServiceTasksSectionProps extends Omit<
  SwarmTasksSectionProps,
  "tasks"
> {
  serviceId: string | undefined;
}

/**
 * The tasks of one Swarm service (a Swarm service page, a Stack
 * service, a Swarm Deployment). A component, not a page module: the
 * resource pages imported it from pages/.
 */
export default function SwarmServiceTasksSection({
  id,
  serviceId,
  ...props
}: SwarmServiceTasksSectionProps) {
  // Polled like the other Swarm lists: a redeploy replaces the service's
  // tasks (and a Deployment's service), which no Swarm Update announces.
  const tasks =
    useRead(
      "ListSwarmTasks",
      { swarm: id },
      { enabled: !!serviceId, refetchInterval: 10_000 },
    ).data?.filter((task) => serviceId && task.ServiceID === serviceId) ?? [];
  return <SwarmTasksSection id={id} tasks={tasks} {...props} />;
}

/**
 * The Tasks tab of a Stack service / a Deployment ([swarmTasksTab]):
 * its lists need Read on the Swarm, which Read on the page's own
 * resource doesn't give. The permission is only asked on a Swarm.
 */
export function useSwarmTasksTab({
  swarmId,
  onSwarm,
  down,
}: {
  swarmId: string | undefined;
  onSwarm: boolean;
  down?: boolean;
}) {
  const shown = onSwarm && !!swarmId;
  const swarmLevel = usePermissionLevel(
    shown ? { type: "Swarm", id: swarmId } : undefined,
  );
  return swarmTasksTab({ onSwarm: shown, down, swarmLevel });
}
