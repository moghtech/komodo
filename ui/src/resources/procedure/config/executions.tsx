import ContainerSelector from "@/components/docker/container-selector";
import { ConfigNumberInput, fmtUpperCamelcase } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import StackServiceSelector from "@/components/stack-service-selector";
import { useRead, useUser } from "@/lib/hooks";
import { sendAlertAlertersRequired } from "@/lib/procedure";
import { multiSelectStyles } from "@/lib/utils";
import { envToText, parseCommandArgs, textToEnv } from "@/lib/parse";
import ResourceSelector from "@/resources/selector";
import { UsableResource } from "@/resources";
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
  return (
    <JsonObjectEditor
      title={`${fmtUpperCamelcase(type)} (JSON)`}
      note="There is no editor for this execution here, its params are shown as JSON."
      // Not labelled with the params: they can hold secrets (eg.
      // `CreateSwarmSecret`).
      buttonLabel={`${disabled ? "View" : "Edit"} Params (JSON)`}
      value={params}
      onUpdate={(params) => setParams(params as Types.Execution["params"])}
      disabled={disabled}
    />
  );
}

/**
 * A JSON object edited in a dialog: invalid JSON, or JSON which isn't
 * an object, is shown as an error and keeps the dialog open with the
 * text as typed (a parse error thrown from the update closed nothing
 * and said nothing, the error only reached the console).
 */
function JsonObjectEditor({
  title,
  note,
  buttonLabel,
  value,
  onUpdate,
  disabled,
}: {
  title: string;
  note?: string;
  buttonLabel: string;
  value: object | undefined;
  onUpdate: (value: Record<string, unknown>) => void;
  disabled: boolean;
}) {
  const [opened, { open, close }] = useDisclosure();
  const [text, setText] = useState("");
  const [error, setError] = useState<string>();
  const update = () => {
    let parsed: unknown;
    try {
      parsed = JSON.parse(text);
    } catch (e) {
      setError(`Invalid JSON: ${e instanceof Error ? e.message : e}`);
      return;
    }
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      setError("This must be a JSON object");
      return;
    }
    onUpdate(parsed as Record<string, unknown>);
    close();
  };
  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        title={<Text fz="h2">{title}</Text>}
        size="xl"
      >
        <Stack>
          {note && (
            <Text c="dimmed" size="sm">
              {note}
            </Text>
          )}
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
                onClick={update}
              >
                Update
              </Button>
            </Group>
          )}
        </Stack>
      </Modal>
      <Button
        variant="outline"
        onClick={() => {
          setText(JSON.stringify(value ?? {}, undefined, 2));
          setError(undefined);
          open();
        }}
      >
        {buttonLabel}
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
  return Object.fromEntries(
    vars.map(({ variable, value }) => [variable, value]),
  );
}

// Most executions take their target in one of four shapes: one
// resource, a batch pattern + tags, a Stack and some of its services,
// a Server and one of its containers. One editor each, the table below
// pairs them with the execution types.

/** The editor entry of an execution type. */
type EditorEntry<T extends ProcedureMinExecutionType> = ProcedureExecutions[T];

/** The props of an editor shared by several execution types. */
interface SharedEditorProps<P> {
  params: P;
  setParams: (params: P) => void;
  disabled: boolean;
}

/** An execution of one resource, picked under `key` of its params. */
function resourceEditor<T extends ProcedureMinExecutionType>(
  type: UsableResource,
  key: keyof ProcedureExecutionParams<T> & string,
): EditorEntry<T> {
  const Component = ({
    params,
    setParams,
    disabled,
  }: SharedEditorProps<Record<string, unknown>>) => (
    <ResourceSelector
      type={type}
      selected={params[key] as string | undefined}
      onSelect={(id) => setParams({ ...params, [key]: id })}
      disabled={disabled}
    />
  );
  return { params: { [key]: "" }, Component } as unknown as EditorEntry<T>;
}

/** A batch execution: the resources matching a pattern and / or tags. */
function batchEditor<T extends ProcedureMinExecutionType>(
  /** The resources, plural, eg. "stacks". */
  noun: string,
): EditorEntry<T> {
  const Component = ({
    params,
    setParams,
    disabled,
  }: SharedEditorProps<{ pattern?: string; tags?: string[] }>) => (
    <Group>
      <TextUpdateModal
        title={`Match ${noun}`}
        value={
          params.pattern ||
          `# Match ${noun} by name, id, wildcard, or \\regex\\.\n`
        }
        onUpdate={(pattern) => setParams({ ...params, pattern })}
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
  );
  return {
    params: { pattern: "", tags: [] },
    Component,
  } as unknown as EditorEntry<T>;
}

/**
 * A Stack and some of its services (none picked: all of them). The
 * services are those of the Stack picked: they are cleared when it
 * changes (a service of the old Stack failed the stage at run time),
 * and only fetched once there is one.
 */
function StackServicesEditor({
  params,
  setParams,
  disabled,
}: SharedEditorProps<{ stack?: string; services?: string[] }>) {
  const allServices = useRead(
    "ListStackServices",
    { stack: params.stack ?? "" },
    { enabled: !!params.stack },
  ).data?.map((s) => s.service);
  return (
    <Group>
      <ResourceSelector
        type="Stack"
        selected={params.stack}
        onSelect={(stack) =>
          setParams(
            stack === params.stack
              ? params
              : { ...params, stack, services: [] },
          )
        }
        disabled={disabled}
      />
      <MultiSelect
        leftSection={<ICONS.Service size="1rem" />}
        placeholder={params.services?.length ? undefined : "All services"}
        value={params.services ?? []}
        data={allServices ?? []}
        onChange={(services) => setParams({ ...params, services })}
        styles={multiSelectStyles()}
        maw={{ base: "100%", xs: 400 }}
        searchable
        clearable
        disabled={disabled}
        aria-label="Services"
      />
    </Group>
  );
}

function stackServicesEditor<
  T extends ProcedureMinExecutionType,
>(): EditorEntry<T> {
  return {
    params: { stack: "", services: [] },
    Component: StackServicesEditor,
  } as unknown as EditorEntry<T>;
}

/**
 * A Server and one of its containers, cleared when the Server changes
 * (a container of the old Server would stay picked).
 */
function ContainerEditor({
  params,
  setParams,
  disabled,
}: SharedEditorProps<{ server?: string; container?: string }>) {
  return (
    <Group>
      <ResourceSelector
        type="Server"
        selected={params.server}
        onSelect={(server) =>
          setParams(
            server === params.server
              ? params
              : { ...params, server, container: "" },
          )
        }
        disabled={disabled}
      />
      <ContainerSelector
        serverId={params.server ?? ""}
        selected={params.container}
        onSelect={(container) => setParams({ ...params, container })}
        disabled={disabled}
      />
    </Group>
  );
}

function containerEditor<
  T extends ProcedureMinExecutionType,
>(): EditorEntry<T> {
  return {
    params: { server: "", container: "" },
    Component: ContainerEditor,
  } as unknown as EditorEntry<T>;
}

export const PROCEDURE_EXECUTIONS: ProcedureExecutions = {
  None: {
    params: {},
    Component: () => <></>,
  },
  // Procedure
  RunProcedure: resourceEditor<"RunProcedure">("Procedure", "procedure"),
  BatchRunProcedure: batchEditor<"BatchRunProcedure">("procedures"),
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
        <JsonObjectEditor
          title="Action Arguments (JSON)"
          buttonLabel="Arguments"
          value={params.args}
          onUpdate={(args) => setParams({ ...params, args })}
          disabled={disabled}
        />
      </Group>
    ),
  },
  BatchRunAction: batchEditor<"BatchRunAction">("actions"),
  // Build
  RunBuild: resourceEditor<"RunBuild">("Build", "build"),
  BatchRunBuild: batchEditor<"BatchRunBuild">("builds"),
  CancelBuild: resourceEditor<"CancelBuild">("Build", "build"),
  // Deployment
  Deploy: resourceEditor<"Deploy">("Deployment", "deployment"),
  BatchDeploy: batchEditor<"BatchDeploy">("deployments"),
  CancelDeploy: resourceEditor<"CancelDeploy">("Deployment", "deployment"),
  PullDeployment: resourceEditor<"PullDeployment">("Deployment", "deployment"),
  StartDeployment: resourceEditor<"StartDeployment">(
    "Deployment",
    "deployment",
  ),
  RestartDeployment: resourceEditor<"RestartDeployment">(
    "Deployment",
    "deployment",
  ),
  PauseDeployment: resourceEditor<"PauseDeployment">(
    "Deployment",
    "deployment",
  ),
  UnpauseDeployment: resourceEditor<"UnpauseDeployment">(
    "Deployment",
    "deployment",
  ),
  StopDeployment: resourceEditor<"StopDeployment">("Deployment", "deployment"),
  DestroyDeployment: resourceEditor<"DestroyDeployment">(
    "Deployment",
    "deployment",
  ),
  BatchDestroyDeployment: batchEditor<"BatchDestroyDeployment">("deployments"),
  // Stack
  DeployStack: stackServicesEditor<"DeployStack">(),
  BatchDeployStack: batchEditor<"BatchDeployStack">("stacks"),
  DeployStackIfChanged: resourceEditor<"DeployStackIfChanged">(
    "Stack",
    "stack",
  ),
  BatchDeployStackIfChanged: batchEditor<"BatchDeployStackIfChanged">("stacks"),
  CancelStackDeploy: resourceEditor<"CancelStackDeploy">("Stack", "stack"),
  PullStack: stackServicesEditor<"PullStack">(),
  BatchPullStack: batchEditor<"BatchPullStack">("stacks"),
  StartStack: stackServicesEditor<"StartStack">(),
  RestartStack: stackServicesEditor<"RestartStack">(),
  PauseStack: stackServicesEditor<"PauseStack">(),
  UnpauseStack: stackServicesEditor<"UnpauseStack">(),
  StopStack: stackServicesEditor<"StopStack">(),
  DestroyStack: stackServicesEditor<"DestroyStack">(),
  BatchDestroyStack: batchEditor<"BatchDestroyStack">("stacks"),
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
                  expanded: <Code>$VAR</Code>, <Code>*</Code> and <Code>#</Code>{" "}
                  are passed as written. No shell runs the command, use eg.{" "}
                  <Code>sh -c '...'</Code> for one.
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
  CloneRepo: resourceEditor<"CloneRepo">("Repo", "repo"),
  BatchCloneRepo: batchEditor<"BatchCloneRepo">("repos"),
  PullRepo: resourceEditor<"PullRepo">("Repo", "repo"),
  BatchPullRepo: batchEditor<"BatchPullRepo">("repos"),
  BuildRepo: resourceEditor<"BuildRepo">("Repo", "repo"),
  BatchBuildRepo: batchEditor<"BatchBuildRepo">("repos"),
  CancelRepoBuild: resourceEditor<"CancelRepoBuild">("Repo", "repo"),
  // Server
  StartContainer: containerEditor<"StartContainer">(),
  RestartContainer: containerEditor<"RestartContainer">(),
  PauseContainer: containerEditor<"PauseContainer">(),
  UnpauseContainer: containerEditor<"UnpauseContainer">(),
  StopContainer: containerEditor<"StopContainer">(),
  DestroyContainer: containerEditor<"DestroyContainer">(),
  StartAllContainers: resourceEditor<"StartAllContainers">("Server", "server"),
  RestartAllContainers: resourceEditor<"RestartAllContainers">(
    "Server",
    "server",
  ),
  PauseAllContainers: resourceEditor<"PauseAllContainers">("Server", "server"),
  UnpauseAllContainers: resourceEditor<"UnpauseAllContainers">(
    "Server",
    "server",
  ),
  StopAllContainers: resourceEditor<"StopAllContainers">("Server", "server"),
  PruneContainers: resourceEditor<"PruneContainers">("Server", "server"),
  PruneNetworks: resourceEditor<"PruneNetworks">("Server", "server"),
  PruneImages: resourceEditor<"PruneImages">("Server", "server"),
  PruneVolumes: resourceEditor<"PruneVolumes">("Server", "server"),
  PruneDockerBuilders: resourceEditor<"PruneDockerBuilders">(
    "Server",
    "server",
  ),
  PruneBuildx: resourceEditor<"PruneBuildx">("Server", "server"),
  PruneSystem: resourceEditor<"PruneSystem">("Server", "server"),
  RunSync: resourceEditor<"RunSync">("ResourceSync", "sync"),
  CommitSync: resourceEditor<"CommitSync">("ResourceSync", "sync"),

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
    // A labelled switch (keyboard and screen readers reach it), it was
    // a Switch without onChange in a clickable group.
    Component: ({ params, setParams, disabled }) => (
      <Switch
        label="Skip redeploy"
        checked={!!params.skip_auto_update}
        onChange={(e) =>
          setParams({ ...params, skip_auto_update: e.currentTarget.checked })
        }
        disabled={disabled}
      />
    ),
  },
  RotateAllServerKeys: {
    params: {},
    Component: () => <></>,
  },
  RotateCoreKeys: {
    params: {},
    Component: ({ params, setParams, disabled }) => (
      <Switch
        label="Force"
        labelPosition="left"
        checked={!!params.force}
        onChange={(e) =>
          setParams({ ...params, force: e.currentTarget.checked })
        }
        disabled={disabled}
      />
    ),
  },
  RotateEncryptionKey: {
    params: {},
    Component: () => <></>,
  },

  SendAlert: {
    params: { message: "" },
    Component: ({ params, setParams, disabled }) => {
      const admin = !!useUser().data?.admin;
      return (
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
          {/* Core stores the Alerters by id: shown by name. */}
          <ResourceMultiSelector
            type="Alerter"
            value={params.alerters ?? []}
            onChange={(alerters) => setParams({ ...params, alerters })}
            placeholder={
              admin ? "Alerters with Custom alerts" : "Alerters to send to"
            }
            disabled={disabled}
            byId
            // Empty sends to every Alerter, which only an admin may
            // configure: Core refuses the save.
            error={
              sendAlertAlertersRequired(params.alerters, admin)
                ? "Required"
                : undefined
            }
          />
        </Group>
      );
    },
  },

  Sleep: {
    params: { duration_ms: 0 },
    // Whole milliseconds (`duration_ms` is an i64): an emptied input
    // isn't saved, and a focus / blur alone writes nothing (the hand
    // written field wrote the stage on every blur, took 1.5, which then
    // failed the save, and flagged the default 0 as invalid).
    Component: ({ params, setParams, disabled }) => (
      <ConfigNumberInput
        value={params.duration_ms}
        onValueChange={(duration_ms) => setParams({ ...params, duration_ms })}
        min={0}
        max={Number.MAX_SAFE_INTEGER}
        allowDecimal={false}
        rightSection="ms"
        placeholder="Duration in milliseconds"
        aria-label="Sleep duration in milliseconds"
        disabled={disabled}
        w={200}
      />
    ),
  },
};
