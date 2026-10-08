import ContainerSelector from "@/components/docker/container-selector";
import { fmtUpperCamelcase, MonacoEditor } from "mogh_ui";
import StackServiceSelector from "@/components/stack-service-selector";
import { useRead } from "@/lib/hooks";
import { multiSelectStyles } from "@/lib/utils";
import { envToText, parseCommandArgs, textToEnv } from "@/lib/parse";
import ResourceSelector from "@/resources/selector";
import ResourceMultiSelector from "@/resources/multi-selector";
import { ICONS } from "@/lib/icons";
import { EnableSwitch } from "mogh_ui";
import { TextUpdateModal } from "mogh_ui";
import {
  Button,
  Code,
  Group,
  Modal,
  MultiSelect,
  Select,
  SimpleGrid,
  Stack,
  Switch,
  Text,
  Textarea,
  TextInput,
} from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { CheckCircle } from "lucide-react";
import { FC, useEffect, useMemo, useState } from "react";
import { quote as shellQuote } from "shell-quote";
import TagMultiSelector from "@/components/tags/multi-selector";

export type ExecutionType = Types.Execution["type"];

export type ProcedureExecutionComponent<
  T extends ExecutionType,
  P = Extract<Types.Execution, { type: T }>["params"],
> = React.FC<{
  params: P;
  setParams: React.Dispatch<React.SetStateAction<P>>;
  disabled: boolean;
}>;

export type ProcedureMinExecutionType = Exclude<
  ExecutionType,
  | "DeleteNetwork"
  | "DeleteImage"
  | "DeleteVolume"
  | "TestAlerter"
  | "RemoveSwarmNodes"
  | "UpdateSwarmNode"
  | "RemoveSwarmStacks"
  | "RemoveSwarmServices"
  | "CreateSwarmConfig"
  | "RotateSwarmConfig"
  | "RemoveSwarmConfigs"
  | "CreateSwarmSecret"
  | "RotateSwarmSecret"
  | "RemoveSwarmSecrets"
  | "CancelProcedure"
  | "CancelAction"
>;

export type ProcedureExecutionParams<T extends ProcedureMinExecutionType> =
  Extract<Types.Execution, { type: T }>["params"];

export type ProcedureExecutions = {
  [ExType in ProcedureMinExecutionType]: {
    Component: ProcedureExecutionComponent<ExType>;
    params: ProcedureExecutionParams<ExType>;
  };
};

/** The props of an execution's editor, for a type known at runtime. */
type ExecutionEditorProps = {
  params: Types.Execution["params"];
  setParams: (params: Types.Execution["params"]) => void;
  disabled: boolean;
};

/**
 * The editor of an execution, for a type known at runtime. Types
 * without one (eg. `TestAlerter` or the Swarm executions, which a sync
 * or the API can put in a stage) show and edit their params as JSON.
 */
export function ExecutionEditor({
  type,
  ...props
}: ExecutionEditorProps & { type: ExecutionType }) {
  // Each execution type's component takes the params of that type,
  // TypeScript can't pair them up for a type known at runtime.
  const Component = (
    PROCEDURE_EXECUTIONS as Partial<
      Record<ExecutionType, { Component: unknown }>
    >
  )[type]?.Component as FC<ExecutionEditorProps> | undefined;
  if (!Component) return <ExecutionParamsJson type={type} {...props} />;
  return <Component {...props} />;
}

/** Edits the params of an execution without an editor of its own as JSON. */
function ExecutionParamsJson({
  type,
  params,
  setParams,
  disabled,
}: ExecutionEditorProps & { type: ExecutionType }) {
  const [opened, { open, close }] = useDisclosure();
  const [text, setText] = useState("");
  const [error, setError] = useState<string>();
  const onUpdate = () => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch (e) {
      setError(`Invalid JSON: ${e instanceof Error ? e.message : e}`);
      return;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      setError("The params must be a JSON object");
      return;
    }
    setParams(parsed as Types.Execution["params"]);
    close();
  };
  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        title={<Text fz="h2">{fmtUpperCamelcase(type)} (JSON)</Text>}
        size="xl"
      >
        <Stack>
          <Text c="dimmed" size="sm">
            There is no editor for this execution here, its params are
            shown as JSON.
          </Text>
          <MonacoEditor
            value={text}
            onValueChange={(text) => {
              setText(text);
              setError(undefined);
            }}
            language="json"
            readOnly={disabled}
          />
          {error && (
            <Text c="red" size="sm">
              {error}
            </Text>
          )}
          {!disabled && (
            <Group justify="end">
              <Button
                leftSection={<CheckCircle size="1rem" />}
                onClick={onUpdate}
              >
                Update
              </Button>
            </Group>
          )}
        </Stack>
      </Modal>
      {/* Not labelled with the params: they can hold secrets
          (eg. `CreateSwarmSecret`). */}
      <Button
        variant="outline"
        onClick={() => {
          setText(JSON.stringify(params ?? {}, undefined, 2));
          setError(undefined);
          open();
        }}
      >
        {disabled ? "View" : "Edit"} Params (JSON)
      </Button>
    </>
  );
}

/** How a saved Run Stack Service command shows in the editor. */
function runCommandText(command: string[] | undefined) {
  return command?.length ? shellQuote(command) : "";
}

/** How the saved Run Stack Service env shows in the editor. */
function runEnvText(env: Record<string, string> | undefined) {
  return env ? envToText(env) : "  # VARIABLE = value\n";
}

function runEnvFromText(text: string) {
  const vars = textToEnv(text).filter(({ variable }) => variable);
  if (!vars.length) return undefined;
  return Object.fromEntries(vars.map(({ variable, value }) => [variable, value]));
}

export const PROCEDURE_EXECUTIONS: ProcedureExecutions = {
  None: {
    params: {},
    Component: () => <></>,
  },
  // Procedure
  RunProcedure: {
    params: { procedure: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Procedure"
        selected={params.procedure}
        onSelect={(procedure) => setParams({ ...params, procedure })}
        disabled={disabled}
      />
    ),
  },
  BatchRunProcedure: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match procedures"
          value={
            params.pattern ||
            "# Match procedures by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  // Action
  RunAction: {
    params: { action: "", args: {} },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Action"
          selected={params.action}
          onSelect={(action) => setParams({ ...params, action })}
          disabled={disabled}
        />
        <TextUpdateModal
          title="Action Arguments (JSON)"
          value={JSON.stringify(params.args ?? {}, undefined, 2)}
          onUpdate={(args) =>
            setParams({ ...params, args: JSON.parse(args) })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="json"
        />
      </Group>
    ),
  },
  BatchRunAction: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match actions"
          value={
            params.pattern ||
            "# Match actions by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  // Build
  RunBuild: {
    params: { build: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Build"
        selected={params.build}
        onSelect={(build) => setParams({ ...params, build })}
        disabled={disabled}
      />
    ),
  },
  BatchRunBuild: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match builds"
          value={
            params.pattern ||
            "# Match builds by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  CancelBuild: {
    params: { build: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Build"
        selected={params.build}
        onSelect={(build) => setParams({ ...params, build })}
        disabled={disabled}
      />
    ),
  },
  // Deployment
  Deploy: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => {
      return (
        <ResourceSelector
          type="Deployment"
          selected={params.deployment}
          onSelect={(deployment) => setParams({ ...params, deployment })}
          disabled={disabled}
        />
      );
    },
  },
  BatchDeploy: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match deployments"
          value={
            params.pattern ||
            "# Match deployments by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  PullDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  StartDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  RestartDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  PauseDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  UnpauseDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  StopDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  DestroyDeployment: {
    params: { deployment: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Deployment"
        selected={params.deployment}
        onSelect={(deployment) => setParams({ ...params, deployment })}
        disabled={disabled}
      />
    ),
  },
  BatchDestroyDeployment: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match deployments"
          value={
            params.pattern ||
            "# Match deployments by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  // Stack
  DeployStack: {
    params: { stack: "", services: [] },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  BatchDeployStack: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match stacks"
          value={
            params.pattern ||
            "# Match stacks by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  DeployStackIfChanged: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Stack"
        selected={params.stack}
        onSelect={(id) => setParams({ ...params, stack: id })}
        disabled={disabled}
      />
    ),
  },
  BatchDeployStackIfChanged: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match stacks"
          value={
            params.pattern ||
            "# Match stacks by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  PullStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  BatchPullStack: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match stacks"
          value={
            params.pattern ||
            "# Match stacks by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  StartStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  RestartStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  PauseStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  UnpauseStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  StopStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  DestroyStack: {
    params: { stack: "" },
    Component: ({ params, setParams, disabled }) => {
      const allServices = useRead("ListStackServices", {
        stack: params.stack,
      }).data?.map((s) => s.service);
      return (
        <Group>
          <ResourceSelector
            type="Stack"
            selected={params.stack}
            onSelect={(id) =>
              setParams(
                id
                  ? { ...params, stack: id }
                  : { ...params, stack: id, services: [] },
              )
            }
            disabled={disabled}
          />
          <MultiSelect
            leftSection={<ICONS.Service size="1rem" />}
            placeholder={params.services?.length ? undefined : "All services"}
            value={params.services}
            data={allServices}
            onChange={(services) => setParams({ ...params, services })}
            styles={multiSelectStyles()}
            maw={{ base: "100%", xs: 400 }}
            searchable
            clearable
          />
        </Group>
      );
    },
  },
  BatchDestroyStack: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match stacks"
          value={
            params.pattern ||
            "# Match stacks by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  RunStackService: {
    params: {
      stack: "",
      service: "",
      command: undefined,
      no_tty: undefined,
      no_deps: undefined,
      detach: undefined,
      service_ports: undefined,
      env: undefined,
      workdir: undefined,
      user: undefined,
      entrypoint: undefined,
      pull: undefined,
    },
    Component: ({ params, setParams, disabled }) => {
      const [opened, { open, close }] = useDisclosure();
      // local mirrors to allow cancel without committing
      const [stack, setStack] = useState(params.stack ?? "");
      const [service, setService] = useState(params.service ?? "");
      const [commandText, setCommand] = useState(
        runCommandText(params.command),
      );
      const [no_tty, setNoTty] = useState(!!params.no_tty);
      const [no_deps, setNoDeps] = useState(!!params.no_deps);
      const [detach, setDetach] = useState(!!params.detach);
      const [service_ports, setServicePorts] = useState(!!params.service_ports);
      const [workdir, setWorkdir] = useState(params.workdir ?? "");
      const [user, setUser] = useState(params.user ?? "");
      const [entrypoint, setEntrypoint] = useState(params.entrypoint ?? "");
      const [pull, setPull] = useState(!!params.pull);
      const [envText, setEnvText] = useState(runEnvText(params.env));

      useEffect(() => {
        setStack(params.stack ?? "");
        setService(params.service ?? "");
        setCommand(runCommandText(params.command));
        setNoTty(!!params.no_tty);
        setNoDeps(!!params.no_deps);
        setDetach(!!params.detach);
        setServicePorts(!!params.service_ports);
        setWorkdir(params.workdir ?? "");
        setUser(params.user ?? "");
        setEntrypoint(params.entrypoint ?? "");
        setPull(!!params.pull);
        setEnvText(runEnvText(params.env));
      }, [params]);

      const parsedCommand = useMemo(
        () => parseCommandArgs(commandText),
        [commandText],
      );

      const onConfirm = () => {
        if (parsedCommand.error !== undefined) return;
        setParams({
          ...params,
          stack,
          service,
          // Text left as it was keeps the saved command / env as they are.
          command:
            commandText === runCommandText(params.command)
              ? params.command
              : parsedCommand.args.length
                ? parsedCommand.args
                : undefined,
          no_tty: no_tty ? true : undefined,
          no_deps: no_deps ? true : undefined,
          service_ports: service_ports ? true : undefined,
          workdir: workdir || undefined,
          user: user || undefined,
          entrypoint: entrypoint || undefined,
          pull: pull ? true : undefined,
          detach: detach ? true : undefined,
          env:
            envText === runEnvText(params.env)
              ? params.env
              : runEnvFromText(envText),
        });
        close();
      };

      return (
        <>
          <Button onClick={open}>Configure</Button>

          <Modal
            opened={opened}
            onClose={close}
            title="Run Stack Service"
            size="lg"
          >
            <Stack gap="lg">
              <SimpleGrid cols={{ base: 1, sm: 2 }}>
                <Stack gap="0">
                  <Text>Stack</Text>
                  <ResourceSelector
                    type="Stack"
                    selected={stack}
                    onSelect={(id) => setStack(id)}
                    disabled={disabled}
                    width="target"
                    targetProps={{ w: "100%" }}
                  />
                </Stack>

                <Stack gap="0">
                  <Text>Service</Text>
                  <StackServiceSelector
                    stackId={stack}
                    selected={service}
                    onSelect={setService}
                    disabled={disabled}
                    width="target"
                    targetProps={{ w: "100%" }}
                  />
                </Stack>
              </SimpleGrid>

              <Stack gap="0">
                <Text>Command</Text>
                {/* Multiline, so a saved argument with a newline (eg. a
                    `sh -c` script) shows and saves as it is. */}
                <Textarea
                  placeholder="Enter command (Optional)"
                  value={commandText}
                  onChange={(e) => setCommand(e.target.value)}
                  disabled={disabled}
                  autosize
                  minRows={1}
                  maxRows={10}
                  error={parsedCommand.error}
                />
                <Text size="sm" c="dimmed" mt="0.25rem">
                  Split into arguments like a shell does, but nothing is
                  expanded: <Code>$VAR</Code>, <Code>*</Code> and{" "}
                  <Code>#</Code> are passed as written. No shell runs the
                  command, use eg. <Code>sh -c '...'</Code> for one.
                </Text>
                {!!parsedCommand.args?.length && (
                  <Group gap="0.3rem" mt="0.4rem">
                    <Text size="sm" c="dimmed">
                      Arguments:
                    </Text>
                    {parsedCommand.args.map((arg, i) => (
                      <Code key={i} style={{ whiteSpace: "pre-wrap" }}>
                        {arg}
                      </Code>
                    ))}
                  </Group>
                )}
              </Stack>

              <SimpleGrid cols={{ base: 1, sm: 2 }}>
                <Stack gap="0">
                  <Text>Working Directory</Text>
                  <TextInput
                    placeholder="/work/dir (Optional)"
                    value={workdir}
                    onChange={(e) => setWorkdir(e.target.value)}
                    disabled={disabled}
                  />
                </Stack>
                <Stack gap="0">
                  <Text>User</Text>
                  <TextInput
                    placeholder="uid:gid or user (Optional)"
                    value={user}
                    onChange={(e) => setUser(e.target.value)}
                    disabled={disabled}
                  />
                </Stack>
              </SimpleGrid>

              <Stack gap="0">
                <Text>Entrypoint</Text>
                <TextInput
                  placeholder="Custom entrypoint (Optional)"
                  value={entrypoint}
                  onChange={(e) => setEntrypoint(e.target.value)}
                  disabled={disabled}
                />
              </Stack>

              <Stack gap="0">
                <Text>Extra Env</Text>
                <Text size="sm" c="dimmed">
                  One <Code>KEY=value</Code> per line, the value as written
                  (quotes included).
                </Text>
                <MonacoEditor
                  value={envText}
                  onValueChange={setEnvText}
                  language="key_value"
                  readOnly={disabled}
                />
              </Stack>

              <Stack gap="0">
                <Text>Options</Text>
                <SimpleGrid
                  cols={{ base: 1, sm: 2 }}
                  className="accent-hover-light"
                  p="md"
                  bdrs="md"
                  style={{ placeItems: "center" }}
                >
                  <EnableSwitch
                    label="No TTY"
                    checked={no_tty}
                    onCheckedChange={setNoTty}
                    disabled={disabled}
                    labelProps={{
                      w: 210,
                      justify: "end",
                    }}
                  />
                  <EnableSwitch
                    label="No Dependencies"
                    checked={no_deps}
                    onCheckedChange={setNoDeps}
                    disabled={disabled}
                    labelProps={{
                      w: 210,
                      justify: "end",
                    }}
                  />
                  <EnableSwitch
                    label="Detach"
                    checked={detach}
                    onCheckedChange={setDetach}
                    disabled={disabled}
                    labelProps={{
                      w: 210,
                      justify: "end",
                    }}
                  />
                  <EnableSwitch
                    label="Service Ports"
                    checked={service_ports}
                    onCheckedChange={setServicePorts}
                    disabled={disabled}
                    labelProps={{
                      w: 210,
                      justify: "end",
                    }}
                  />
                  <EnableSwitch
                    label="Pull Image"
                    checked={pull}
                    onCheckedChange={setPull}
                    disabled={disabled}
                    labelProps={{
                      w: 210,
                      justify: "end",
                    }}
                  />
                </SimpleGrid>
              </Stack>

              {!disabled && (
                <Button
                  onClick={onConfirm}
                  leftSection={<CheckCircle />}
                  disabled={parsedCommand.error !== undefined}
                >
                  Confirm
                </Button>
              )}
            </Stack>
          </Modal>
        </>
      );
    },
  },
  // Repo
  CloneRepo: {
    params: { repo: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Repo"
        selected={params.repo}
        onSelect={(repo) => setParams({ ...params, repo })}
        disabled={disabled}
      />
    ),
  },
  BatchCloneRepo: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match repos"
          value={
            params.pattern ||
            "# Match repos by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  PullRepo: {
    params: { repo: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Repo"
        selected={params.repo}
        onSelect={(repo) => setParams({ ...params, repo })}
        disabled={disabled}
      />
    ),
  },
  BatchPullRepo: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match repos"
          value={
            params.pattern ||
            "# Match repos by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  BuildRepo: {
    params: { repo: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Repo"
        selected={params.repo}
        onSelect={(repo) => setParams({ ...params, repo })}
        disabled={disabled}
      />
    ),
  },
  BatchBuildRepo: {
    params: { pattern: "", tags: [] },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <TextUpdateModal
          title="Match repos"
          value={
            params.pattern ||
            "# Match repos by name, id, wildcard, or \\regex\\.\n"
          }
          onUpdate={(pattern) =>
            setParams({ ...params, pattern })
          }
          disabled={disabled}
          useMonaco
          monacoLanguage="string_list"
        />
        <TagMultiSelector
          title="Match Tags"
          value={params.tags ?? []}
          onChange={(tags) => setParams({ ...params, tags })}
          disabled={disabled}
          useName
        />
      </Group>
    ),
  },
  CancelRepoBuild: {
    params: { repo: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Repo"
        selected={params.repo}
        onSelect={(repo) => setParams({ ...params, repo })}
        disabled={disabled}
      />
    ),
  },
  // Server
  StartContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  RestartContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  PauseContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  UnpauseContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  StopContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  DestroyContainer: {
    params: { server: "", container: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <ResourceSelector
          type="Server"
          selected={params.server}
          onSelect={(server) => setParams({ ...params, server })}
          disabled={disabled}
        />
        <ContainerSelector
          serverId={params.server}
          selected={params.container}
          onSelect={(container) => setParams({ ...params, container })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  StartAllContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  RestartAllContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PauseAllContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  UnpauseAllContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  StopAllContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneContainers: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneNetworks: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneImages: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneVolumes: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneDockerBuilders: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneBuildx: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  PruneSystem: {
    params: { server: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) => setParams({ ...params, server })}
        disabled={disabled}
      />
    ),
  },
  RunSync: {
    params: { sync: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="ResourceSync"
        selected={params.sync}
        onSelect={(sync) => setParams({ ...params, sync })}
        disabled={disabled}
      />
    ),
  },
  CommitSync: {
    params: { sync: "" },
    Component: ({ params, setParams, disabled }) => (
      <ResourceSelector
        type="ResourceSync"
        selected={params.sync}
        onSelect={(sync) => setParams({ ...params, sync })}
        disabled={disabled}
      />
    ),
  },

  ClearRepoCache: {
    params: {},
    Component: () => <></>,
  },
  BackupCoreDatabase: {
    params: {},
    Component: () => <></>,
  },
  GlobalAutoUpdate: {
    params: { skip_auto_update: false },
    Component: ({ params, setParams, disabled }) => (
      <Group
        style={{ cursor: !disabled ? "pointer" : undefined }}
        onClick={() => {
          if (!disabled) {
            setParams({
              ...params,
              skip_auto_update: !params.skip_auto_update,
            });
          }
        }}
      >
        <Switch checked={params.skip_auto_update} disabled={disabled} />
        Skip redeploy
      </Group>
    ),
  },
  RotateAllServerKeys: {
    params: {},
    Component: () => <></>,
  },
  RotateCoreKeys: {
    params: {},
    Component: ({ params, setParams, disabled }) => (
      <Group
        style={{ cursor: !disabled ? "pointer" : undefined }}
        onClick={() => {
          if (!disabled) {
            setParams({ ...params, force: !params.force });
          }
        }}
      >
        Force:
        <Switch checked={params.force} disabled={disabled} />
      </Group>
    ),
  },
  RotateEncryptionKey: {
    params: {},
    Component: () => <></>,
  },

  SendAlert: {
    params: { message: "" },
    Component: ({ params, setParams, disabled }) => (
      <Group>
        <Select
          aria-label="Alert level"
          value={params.level ?? Types.SeverityLevel.Ok}
          onChange={(level) =>
            level &&
            setParams({ ...params, level: level as Types.SeverityLevel })
          }
          data={Object.values(Types.SeverityLevel)}
          disabled={disabled}
          w={130}
        />
        <TextUpdateModal
          title="Alert message"
          value={params.message}
          placeholder="Configure custom alert message"
          onUpdate={(message) => setParams({ ...params, message })}
          disabled={disabled}
          useMonaco
          monacoLanguage={undefined}
        />
        <TextUpdateModal
          title="Alert details"
          value={params.details}
          placeholder="Optional details"
          onUpdate={(details) => setParams({ ...params, details })}
          disabled={disabled}
          useMonaco
          monacoLanguage={undefined}
          target={(open) => (
            <Button variant="outline" onClick={open}>
              Details
            </Button>
          )}
        />
        <ResourceMultiSelector
          type="Alerter"
          value={params.alerters ?? []}
          onChange={(alerters) => setParams({ ...params, alerters })}
          placeholder="Alerters with Custom alerts"
          disabled={disabled}
        />
      </Group>
    ),
  },

  Sleep: {
    params: { duration_ms: 0 },
    Component: ({ params, setParams, disabled }) => {
      const [internal, setInternal] = useState(
        params.duration_ms?.toString() ?? "",
      );
      useEffect(() => {
        setInternal(params.duration_ms?.toString() ?? "");
      }, [params.duration_ms]);
      const durationMs = Number(internal);
      return (
        <TextInput
          placeholder="Duration in milliseconds"
          value={internal}
          onChange={(e) => setInternal(e.target.value)}
          onBlur={() => {
            const duration_ms = Number(internal);
            if (duration_ms) {
              setParams({ ...params, duration_ms });
            } else {
              notifications.show({
                message: "Duration must be valid number",
                color: "red",
              });
            }
          }}
          disabled={disabled}
          error={!durationMs ? "Duration must be a valid number" : undefined}
        />
      );
    },
  },
};
