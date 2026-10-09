import SwarmTasksSection, {
  SwarmTasksSectionProps,
} from "@/components/swarm/tasks-section";
import { useRead } from "@/lib/hooks";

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
