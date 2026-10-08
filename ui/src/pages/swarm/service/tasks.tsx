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
