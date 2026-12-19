import { fmtUpperCamelcase } from "mogh_ui";
import {
  useExecute,
  useInvalidate,
  useRead,
  useSelectedResources,
  useWrite,
} from "@/lib/hooks";
import { batchFailed, batchPermissionNeeded } from "@/lib/batch";
import { usableResourceExecuteKey } from "@/lib/utils";
import { UsableResource } from "@/resources";
import { ICONS } from "@/lib/icons";
import {
  Button,
  Divider,
  Group,
  List,
  Menu,
  Stack,
  Text,
  useMatches,
} from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { ChevronDown } from "lucide-react";
import { FC, useState } from "react";
import BatchConfirmModal from "@/components/batch-confirm-modal";
import { useBatchPreview } from "@/resources/batch-preview";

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
  // `ui_write_disabled` locks the writes in the UI for everyone, an
  // admin too (usePermissions' `canWrite`): the menu offers none of
  // the requests which need Write (Delete, Commit Sync), as a
  // resource's own page shows neither button then.
  const writeDisabled =
    useRead("GetCoreInfo", {}).data?.ui_write_disabled ?? false;
  const offered = writeDisabled
    ? executions.filter(
        ([request]) => batchPermissionNeeded(request) !== "Write",
      )
    : executions;

  // Nothing left to offer (the Sync menu always has its Refresh).
  if (writeDisabled && !offered.length && type !== "ResourceSync") {
    return null;
  }

  return (
    <>
      <BatchExecutionsDropdownMenu
        type={type}
        executions={offered}
        canDelete={!writeDisabled}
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
  canDelete,
  onSelect,
  disabled,
}: {
  type: UsableResource;
  executions: [T, FC<{ size?: string | number }>][];
  canDelete: boolean;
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

          {canDelete && (
            <>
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
            </>
          )}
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
  const inv = useInvalidate();
  const { mutateAsync: execute } = useExecute(
    execution as Types.ExecuteRequest["type"],
  );
  const { mutateAsync: write } = useWrite(
    execution as Types.WriteRequest["type"],
  );
  // What Core would refuse, told before the requests are sent.
  const preview = useBatchPreview(type, execution, selected);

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

  // Also offered when every selected one is refused: a resource deleted
  // or renamed since it was selected has no row left in the table to
  // untick it with, so this is the one way to drop it. With nothing left
  // to run on, the dialog closes.
  const deselectRefused = () => {
    const rest = selected.filter((name) => !preview.refused.includes(name));
    setSelected(rest);
    if (!rest.length) onClose();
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
          {preview.lines[resource]}
        </List.Item>
      ))}
      requireText={!harmless}
      disabled={preview.blocked}
      onConfirm={async () => {
        const results = await Promise.allSettled(selected.map(run));
        const failed = batchFailed(selected, results);
        if (failed.length) {
          // Each failed request showed Core's error, without the
          // resource it was about.
          notifications.show({
            title: `${formatted} failed on ${failed.length} of ${selected.length}`,
            message: failed.join(", "),
            color: "red",
          });
        }
        if (isDelete) {
          // The deleted ones are gone, the others stay selected (every
          // one was deselected, also when its delete failed).
          setSelected(failed);
        } else if (harmless) {
          // Refresh / Check write no Update, so nothing comes in over
          // the websocket for them: the table (and the Run Sync
          // preview) kept the state of before until its next poll. Each
          // one's own button re-queries the same way.
          inv([`List${type}s`], [`ListFull${type}s`]);
        }
      }}
    >
      {!!preview.refused.length && (
        <Group gap="sm" wrap="nowrap" align="start">
          <Text c="red" flex={1}>
            {preview.refused.length === selected.length
              ? "This can't run on any of the selected."
              : `Deselect ${preview.refused.join(", ")} to continue with the others.`}
          </Text>
          <Button size="compact-sm" onClick={deselectRefused}>
            Deselect
          </Button>
        </Group>
      )}
    </BatchConfirmModal>
  );
}
