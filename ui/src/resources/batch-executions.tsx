import { fmtUpperCamelcase } from "mogh_ui";
import { useExecute, useSelectedResources, useWrite } from "@/lib/hooks";
import { usableResourceExecuteKey } from "@/lib/utils";
import { UsableResource } from "@/resources";
import { ICONS } from "@/lib/icons";
import {
  Button,
  Divider,
  List,
  Menu,
  Stack,
  Text,
  useMatches,
} from "@mantine/core";
import { Types } from "komodo_client";
import { ChevronDown } from "lucide-react";
import { FC, useState } from "react";
import BatchConfirmModal from "@/components/batch-confirm-modal";
import {
  SyncRunPreviewLine,
  useSyncRunPreviews,
} from "@/resources/sync/run-preview";

type Request = Types.ExecuteRequest["type"] | Types.WriteRequest["type"];

export interface BatchExecutionsProps<T extends Request> {
  type: UsableResource;
  executions: [T, FC<{ size?: string | number }>][];
}

export default function BatchExecutions<T extends Request>({
  type,
  executions,
}: BatchExecutionsProps<T>) {
  // Also the Refresh / Delete writes added by the dropdown menu.
  const [execution, setExecution] = useState<Request>();
  const [selected] = useSelectedResources(type);

  return (
    <>
      <BatchExecutionsDropdownMenu
        type={type}
        executions={executions}
        onSelect={setExecution}
        disabled={!selected.length}
      />
      <BatchExecutionsModal
        type={type}
        execution={execution}
        icon={executions.find((e) => e[0] === execution)?.[1] ?? ICONS.Check}
        onClose={() => setExecution(undefined)}
      />
    </>
  );
}

function BatchExecutionsDropdownMenu<T extends Request>({
  type,
  executions,
  onSelect,
  disabled,
}: {
  type: UsableResource;
  executions: [T, FC<{ size?: string | number }>][];
  onSelect: (item: Request) => void;
  disabled: boolean;
}) {
  const width = useMatches({
    base: "target",
    xs: 250,
  });
  return (
    <Menu position="bottom-start" offset={16} disabled={disabled} width={width}>
      <Menu.Target>
        <Button
          leftSection={<ICONS.Execution size="1rem" />}
          rightSection={<ChevronDown size="1rem" />}
          disabled={disabled}
          w={{ base: "100%", sm: "fit-content" }}
        >
          Execute
        </Button>
      </Menu.Target>
      <Menu.Dropdown>
        <Stack gap="xs" p="sm">
          {type === "ResourceSync" && (
            <Menu.Item
              onClick={() => onSelect("RefreshResourceSyncPending")}
              renderRoot={(props) => <Button fullWidth {...props} />}
            >
              Refresh
            </Menu.Item>
          )}

          {executions.map(([execution, Icon]) => (
            <Menu.Item
              key={execution}
              leftSection={<Icon size="1rem" />}
              onClick={() => onSelect(execution)}
              renderRoot={(props) => <Button fullWidth {...props} />}
            >
              {fmtUpperCamelcase(
                execution.replaceAll("Batch", "").replaceAll(type, ""),
              )}
            </Menu.Item>
          ))}

          <Divider />

          <Menu.Item
            onClick={() => onSelect(`Delete${type}`)}
            renderRoot={(props) => (
              <Button
                variant="filled"
                color="red"
                leftSection={<ICONS.Delete size="1rem" />}
                fullWidth
                {...props}
              />
            )}
          >
            Delete
          </Menu.Item>
        </Stack>
      </Menu.Dropdown>
    </Menu>
  );
}

function BatchExecutionsModal({
  type,
  execution,
  icon: Icon,
  onClose,
}: {
  type: UsableResource;
  execution: Request | undefined;
  icon: FC<{ size?: string | number }>;
  onClose: () => void;
}) {
  const [selected, setSelected] = useSelectedResources(type);
  const { mutateAsync: execute } = useExecute(
    execution as Types.ExecuteRequest["type"],
  );
  const { mutateAsync: write } = useWrite(
    execution as Types.WriteRequest["type"],
  );
  // Each sync's pending changes, and a sync whose files declare
  // nothing refused, like its own Execute button.
  const syncPreviews = useSyncRunPreviews(
    type === "ResourceSync" && execution === "RunSync" ? selected : undefined,
  );

  if (!execution) return;

  const formatted = fmtUpperCamelcase(
    execution.replaceAll("Batch", "").replaceAll(type, ""),
  );
  const isDelete = execution.startsWith("Delete");
  const harmless =
    execution.startsWith("Refresh") || execution.startsWith("Check");

  const run = (resource: string) => {
    if (isDelete) {
      return write({ id: resource });
    } else if (
      harmless ||
      // A write request, Core's execute api doesn't take it.
      execution === "CommitSync"
    ) {
      return write({ [usableResourceExecuteKey(type)]: resource });
    } else {
      return execute({ [usableResourceExecuteKey(type)]: resource });
    }
  };

  return (
    <BatchConfirmModal
      opened={!!execution}
      onClose={onClose}
      action={formatted}
      icon={<Icon size="1rem" />}
      items={selected.map((resource) => (
        <List.Item key={resource}>
          {resource}
          {syncPreviews && (
            <SyncRunPreviewLine preview={syncPreviews.previews[resource]} />
          )}
        </List.Item>
      ))}
      requireText={!harmless}
      disabled={syncPreviews?.blocked}
      onConfirm={async () => {
        await Promise.allSettled(selected.map(run));
        if (isDelete) {
          setSelected([]);
        }
      }}
    >
      {!!syncPreviews?.refused.length && (
        <Text c="red">
          Deselect {syncPreviews.refused.join(", ")} to run the others.
        </Text>
      )}
    </BatchConfirmModal>
  );
}
