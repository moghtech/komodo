import ResourceLink from "@/resources/link";
import ResourceSelector from "@/resources/selector";
import { Group } from "@mantine/core";
import { ConfigGroupArgs, ConfigItem } from "mogh_ui";

type Target = "Swarm" | "Server";

/** The picker of a deploy target (a Swarm or a Server). */
function targetField<T extends { swarm_id?: string; server_id?: string }>(
  target: Target,
  disabled: boolean,
) {
  return (id: string | undefined, set: (value: Partial<T>) => void) => (
    <ConfigItem
      label={
        id ? (
          <Group fz="h3" fw="bold">
            {target}:
            <ResourceLink type={target} id={id} fz="h3" iconSize="1.2rem" />
          </Group>
        ) : (
          `Select ${target}`
        )
      }
      description={`Select the ${target} to deploy on.`}
    >
      <ResourceSelector
        type={target}
        selected={id}
        // A Stack / Deployment runs on a Swarm or a Server, not both.
        onSelect={(id) =>
          set(
            (target === "Swarm"
              ? { swarm_id: id, server_id: "" }
              : { server_id: id, swarm_id: "" }) as Partial<T>,
          )
        }
        disabled={disabled}
        clearable
      />
    </ConfigItem>
  );
}

/**
 * The Swarm / Server groups of a Stack or Deployment config: the Swarm
 * picker while no Server is picked (and Swarms exist), the Server
 * picker while no Swarm is. Shared by both configs (it was copied).
 */
export function deployTargetGroups<
  T extends { swarm_id?: string; server_id?: string },
>({
  disabled,
  swarmsExist,
  swarmId,
  serverId,
}: {
  disabled: boolean;
  swarmsExist: boolean;
  /** The picked Swarm / Server, the draft's over the config's. */
  swarmId: string | undefined;
  serverId: string | undefined;
}): ConfigGroupArgs<T>[] {
  return [
    {
      label: "Swarm",
      labelHidden: true,
      hidden: !swarmsExist || !!serverId,
      fields: {
        swarm_id: targetField<T>("Swarm", disabled),
      } as ConfigGroupArgs<T>["fields"],
    },
    {
      label: "Server",
      labelHidden: true,
      hidden: swarmsExist && !!swarmId,
      fields: {
        server_id: targetField<T>("Server", disabled),
      } as ConfigGroupArgs<T>["fields"],
    },
  ];
}
