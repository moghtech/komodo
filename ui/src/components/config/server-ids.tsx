import { ICONS } from "@/lib/icons";
import ResourceSelector from "@/resources/selector";
import { ActionIcon, Button, Group } from "@mantine/core";
import { ConfigItem } from "mogh_ui";

/**
 * A list of Servers to pick (a Server Builder's servers, a Swarm's
 * manager nodes): a picker per row, each Server picked once, with
 * remove and "Add Server". One copy for both configs (it was copied).
 */
export default function ServerIdsField({
  label,
  description,
  serverIds,
  set,
  disabled,
}: {
  label: string;
  description: string;
  serverIds: string[] | undefined;
  set: (serverIds: string[]) => void;
  disabled: boolean;
}) {
  const ids = serverIds ?? [];
  return (
    <ConfigItem label={label} description={description} gap="sm">
      {ids.map((serverId, index) => (
        <Group
          key={index}
          gap="xs"
          w={{ base: "100%", lg: 400 }}
          justify="space-between"
          wrap="nowrap"
        >
          <ResourceSelector
            type="Server"
            excludeIds={ids}
            selected={serverId}
            onSelect={(server_id) =>
              set(ids.map((id, i) => (i === index ? server_id : id)))
            }
            disabled={disabled}
            targetProps={{ w: "90%", maw: "" }}
            clearable={false}
          />
          {!disabled && (
            <ActionIcon
              aria-label="Remove server"
              variant="filled"
              color="red"
              onClick={() => set(ids.filter((_, i) => i !== index))}
            >
              <ICONS.Remove size="1rem" />
            </ActionIcon>
          )}
        </Group>
      ))}
      {!disabled && (
        <Button
          onClick={() => set([...ids, ""])}
          leftSection={<ICONS.Add size="1rem" />}
          w={{ base: "100%", lg: 400 }}
        >
          Add Server
        </Button>
      )}
    </ConfigItem>
  );
}
