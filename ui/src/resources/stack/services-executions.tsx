import { fmtUpperCamelcase } from "mogh_ui";
import { useExecute, useInvalidateActionStateAfter } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Button, Divider, List, Menu, Stack, useMatches } from "@mantine/core";
import { ChevronDown } from "lucide-react";
import { FC, useState } from "react";
import BatchConfirmModal from "@/components/batch-confirm-modal";

/**
 * The compose executions on some of a Stack's services. One request
 * names every selected service (`docker compose up svc1 svc2`), as a
 * service page's buttons name their one service.
 */
type StackServicesExecution =
  | "DeployStack"
  | "PullStack"
  | "RestartStack"
  | "StartStack"
  | "StopStack"
  | "PauseStack"
  | "UnpauseStack"
  | "DestroyStack";

const EXECUTIONS: [StackServicesExecution, FC<{ size?: string | number }>][] = [
  ["DeployStack", ICONS.Deploy],
  ["PullStack", ICONS.Pull],
  ["RestartStack", ICONS.Restart],
  ["StartStack", ICONS.Start],
  ["StopStack", ICONS.Stop],
  ["PauseStack", ICONS.Pause],
  ["UnpauseStack", ICONS.Start],
];

const DESTROY: StackServicesExecution = "DestroyStack";

function fmtExecution(execution: StackServicesExecution) {
  return fmtUpperCamelcase(execution.replace("Stack", ""));
}

export interface StackServicesExecutionsProps {
  stackId: string;
  /** The selected services' names. */
  selected: string[];
}

/** The Execute menu of a (compose) Stack's services table. Core takes
 * no services list in Swarm mode, it runs only on whole Stacks there. */
export default function StackServicesExecutions({
  stackId,
  selected,
}: StackServicesExecutionsProps) {
  const [execution, setExecution] = useState<StackServicesExecution>();
  return (
    <>
      <StackServicesExecutionsMenu
        onSelect={setExecution}
        disabled={!selected.length}
      />
      <StackServicesExecutionsModal
        stackId={stackId}
        selected={selected}
        execution={execution}
        onClose={() => setExecution(undefined)}
      />
    </>
  );
}

function StackServicesExecutionsMenu({
  onSelect,
  disabled,
}: {
  onSelect: (execution: StackServicesExecution) => void;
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
          {EXECUTIONS.map(([execution, Icon]) => (
            <Menu.Item
              key={execution}
              leftSection={<Icon size="1rem" />}
              onClick={() => onSelect(execution)}
              renderRoot={(props) => <Button fullWidth {...props} />}
            >
              {fmtExecution(execution)}
            </Menu.Item>
          ))}

          <Divider />

          <Menu.Item
            onClick={() => onSelect(DESTROY)}
            renderRoot={(props) => (
              <Button
                variant="filled"
                color="red"
                leftSection={<ICONS.Destroy size="1rem" />}
                fullWidth
                {...props}
              />
            )}
          >
            {fmtExecution(DESTROY)}
          </Menu.Item>
        </Stack>
      </Menu.Dropdown>
    </Menu>
  );
}

function StackServicesExecutionsModal({
  stackId,
  selected,
  execution,
  onClose,
}: {
  stackId: string;
  selected: string[];
  execution: StackServicesExecution | undefined;
  onClose: () => void;
}) {
  const { mutateAsync: execute } = useExecute(
    execution!,
    useInvalidateActionStateAfter("GetStackActionState"),
  );

  if (!execution) return;

  const Icon =
    execution === DESTROY
      ? ICONS.Destroy
      : (EXECUTIONS.find(([e]) => e === execution)?.[1] ?? ICONS.Execution);
  const action = fmtExecution(execution);

  return (
    <BatchConfirmModal
      opened={!!execution}
      onClose={onClose}
      action={action}
      icon={<Icon size="1rem" />}
      items={selected.map((service) => (
        <List.Item key={service}>{service}</List.Item>
      ))}
      disabled={!selected.length}
      onConfirm={async () => {
        // An empty list is every service of the Stack to Core: never
        // sent from here (the selected services went meanwhile).
        if (!selected.length) return;
        // A failure was notified by the request itself.
        await execute({ stack: stackId, services: selected }).catch(
          () => undefined,
        );
      }}
    />
  );
}
