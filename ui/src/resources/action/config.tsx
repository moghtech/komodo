import { runWebhookGroup, scheduleGroup } from "@/components/config/run-groups";
import { Anchor, Group, Select, Stack, Text } from "@mantine/core";
import { useState } from "react";
import { Types } from "komodo_client";
import {
  useWebhookIdOrName,
  useWebhookIntegrations,
  useWrite,
  useLocalDraft,
  useConfigCanWrite,
} from "@/lib/hooks";
import { fmtSnakeCaseToUpperSpaceCase } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import { Config } from "mogh_ui";
import ActionLastRun from "./last-run";
import SecretsSearch from "@/components/config/secrets-search";
import SecretSelector from "@/components/config/secret-selector";
import { useFullAction } from ".";

const ACTION_GIT_PROVIDER = "Action";

/** The values Core gives each run of an Action, see the Actions docs. */
const ACTION_RUN_VALUES = [
  "ACTION_API_URL",
  "ACTION_API_KEY",
  "ACTION_API_SECRET",
];

export default function ActionConfig({ id }: { id: string }) {
  const [branch, setBranch] = useState("main");
  const canWrite = useConfigCanWrite({ type: "Action", id });
  const action = useFullAction(id);
  const config = action?.config;
  const name = action?.name;
  const [update, setUpdate] = useLocalDraft<Partial<Types.ActionConfig>>({
    key: `action-${id}-update-v1`,
    defaultValue: {},
    readOnly: !canWrite,
  });
  const { mutateAsync } = useWrite("UpdateAction");
  const { integrations } = useWebhookIntegrations();
  const [idOrName] = useWebhookIdOrName();

  if (!config) return null;

  // `canWrite` includes `ui_write_disabled` (also for admins).
  const disabled = !canWrite;
  const webhookIntegration = integrations.Action ?? "Github";

  return (
    <Config
      disabled={disabled}
      original={config}
      update={update}
      setUpdate={setUpdate}
      onSave={async () => {
        await mutateAsync({ id, config: update });
      }}
      groups={{
        "": [
          {
            label: "Action File",
            description: "Manage the action file contents here.",
            fields: {
              file_contents(value, set) {
                return (
                  <Stack>
                    <Group justify="space-between">
                      <Group>
                        <SecretsSearch />
                        {/* Each run's Action listener url and its
                            credential, for code calling the API itself
                            (the `komodo` client of the script uses them). */}
                        <SecretSelector
                          type="Run Value"
                          keys={ACTION_RUN_VALUES}
                          position="bottom-start"
                        />
                      </Group>
                      <Group visibleFrom="lg">
                        <Text c="dimmed">Docs</Text>
                        {["read", "execute", "write"].map((api) => (
                          <Anchor
                            key={api}
                            href={`https://docs.rs/komodo_client/latest/komodo_client/api/${api}/index.html`}
                            target="_blank"
                          >
                            {api}
                          </Anchor>
                        ))}
                      </Group>
                    </Group>
                    <MonacoEditor
                      value={value}
                      onValueChange={(file_contents) => set({ file_contents })}
                      language="typescript"
                      readOnly={disabled}
                    />
                    <ActionLastRun id={id} />
                  </Stack>
                );
              },
            },
          },
          {
            label: "Arguments",
            description: "Manage the action file default arguments.",
            fields: {
              arguments(args, set) {
                const format =
                  update.arguments_format ??
                  config.arguments_format ??
                  Types.FileFormat.KeyValue;

                return (
                  <Stack>
                    <Group>
                      <SecretsSearch />
                      <Select
                        placeholder="Select format"
                        value={format}
                        onChange={(format) =>
                          format &&
                          set({ arguments_format: format as Types.FileFormat })
                        }
                        data={Object.values(Types.FileFormat).map((format) => ({
                          value: format,
                          label: fmtSnakeCaseToUpperSpaceCase(format),
                        }))}
                        disabled={disabled}
                      />
                    </Group>
                    <MonacoEditor
                      value={args || defaultArguments(format)}
                      onValueChange={(args) => set({ arguments: args })}
                      language={
                        update.arguments_format ??
                        config.arguments_format ??
                        Types.FileFormat.KeyValue
                      }
                      readOnly={disabled}
                    />
                  </Stack>
                );
              },
            },
          },
          {
            label: "Alert",
            labelHidden: true,
            fields: {
              failure_alert: {
                description: "Send an alert any time the Action fails",
              },
            },
          },
          scheduleGroup<Types.ActionConfig>({
            kind: "Action",
            config,
            update,
            disabled,
          }),
          {
            label: "Startup",
            labelHidden: true,
            fields: {
              run_at_startup: {
                label: "Run on Startup",
                description:
                  "Run this action on completion of startup of Komodo Core",
              },
            },
          },
          {
            label: "Reload",
            labelHidden: true,
            fields: {
              reload_deno_deps: {
                label: "Reload Dependencies",
                description:
                  "Whether deno will be instructed to reload all dependencies. This can usually be kept disabled outside of development.",
              },
            },
          },
          runWebhookGroup<Types.ActionConfig>({
            resource: "action",
            gitProvider: ACTION_GIT_PROVIDER,
            integration: webhookIntegration,
            branch,
            setBranch,
            target: { idOrName, id, name },
          }),
        ],
      }}
    />
  );
}

const defaultArguments = (format: Types.FileFormat) => {
  switch (format) {
    case Types.FileFormat.KeyValue:
      return "# ARG_NAME = value\n";
    case Types.FileFormat.Toml:
      return '# ARG_NAME = "value"\n';
    case Types.FileFormat.Yaml:
      return "# ARG_NAME: value\n";
    case Types.FileFormat.Json:
      return "{}\n";
  }
};
