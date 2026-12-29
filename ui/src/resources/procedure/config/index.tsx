import { runWebhookGroup, scheduleGroup } from "@/components/config/run-groups";
import {
  useWebhookIdOrName,
  useWebhookIntegrations,
  useWrite,
  useLocalDraft,
  useConfigCanWrite,
} from "@/lib/hooks";
import { Config } from "mogh_ui";
import { Types } from "komodo_client";
import { useState } from "react";
import Stage from "./stage";
import { Button, Stack } from "@mantine/core";
import { ICONS } from "@/lib/icons";
import { useFullProcedure } from "..";
import ErrorBoundary from "@/components/error-boundary";

const PROCEDURE_GIT_PROVIDER = "Procedure";

export function newStage(next_index: number) {
  return {
    name: `Stage ${next_index}`,
    enabled: true,
    executions: [defaultEnabledExecution()],
  };
}

export function defaultEnabledExecution(): Types.EnabledExecution {
  return {
    enabled: true,
    execution: {
      type: "None",
      params: {},
    },
  };
}

export default function ProcedureConfig({ id }: { id: string }) {
  const [branch, setBranch] = useState("main");
  const canWrite = useConfigCanWrite({ type: "Procedure", id });
  const procedure = useFullProcedure(id);
  const config = procedure?.config;
  const name = procedure?.name;
  const [update, setUpdate] = useLocalDraft<Partial<Types.ProcedureConfig>>({
    key: `procedure-${id}-update-v1`,
    defaultValue: {},
    readOnly: !canWrite,
  });
  const { mutateAsync } = useWrite("UpdateProcedure");
  const { integrations } = useWebhookIntegrations();
  const [idOrName] = useWebhookIdOrName();

  if (!config) return null;

  // `canWrite` includes `ui_write_disabled` (also for admins).
  const disabled = !canWrite;
  const webhookIntegration = integrations[PROCEDURE_GIT_PROVIDER] ?? "Github";
  const stages = update.stages || procedure.config?.stages || [];

  const addStage = () =>
    setUpdate((config) => ({
      ...config,
      stages: [...stages, newStage(stages.length + 1)],
    }));

  return (
    <Config
      disabled={disabled}
      original={config}
      update={update}
      setUpdate={setUpdate}
      onSave={() => mutateAsync({ id, config: update })}
      groups={{
        "": [
          {
            label: "Stages",
            description:
              "The executions in a stage are all run in parallel. The stages themselves are run sequentially.",
            fields: {
              stages: (stages, set) => (
                <Stack gap="xl">
                  {stages?.map((stage, index) => (
                    // One stage which fails to show keeps the others, and
                    // the rest of the page, usable.
                    <ErrorBoundary
                      key={index}
                      label={`stage "${stage.name}"`}
                      resetKey={stage}
                      actions={
                        !disabled && (
                          <Button
                            variant="outline"
                            color="red"
                            onClick={() =>
                              set({
                                stages: stages.filter((_, i) => index !== i),
                              })
                            }
                          >
                            Remove stage
                          </Button>
                        )
                      }
                    >
                      <Stage
                        stage={stage}
                        setStage={(stage) =>
                          set({
                            stages: stages.map((s, i) =>
                              index === i ? stage : s,
                            ),
                          })
                        }
                        removeStage={() =>
                          set({
                            stages: stages.filter((_, i) => index !== i),
                          })
                        }
                        moveUp={
                          index === 0
                            ? undefined
                            : () =>
                                set({
                                  stages: stages.map((stage, i) => {
                                    // Make sure its not the first row
                                    if (i === index && index !== 0) {
                                      return stages[index - 1];
                                    } else if (i === index - 1) {
                                      // Reverse the entry, moving this row "Up"
                                      return stages[index];
                                    } else {
                                      return stage;
                                    }
                                  }),
                                })
                        }
                        moveDown={
                          index === stages.length - 1
                            ? undefined
                            : () =>
                                set({
                                  stages: stages.map((stage, i) => {
                                    // The index also cannot be the last index, which cannot be moved down
                                    if (
                                      i === index &&
                                      index !== stages.length - 1
                                    ) {
                                      return stages[index + 1];
                                    } else if (i === index + 1) {
                                      // Move the row "Down"
                                      return stages[index];
                                    } else {
                                      return stage;
                                    }
                                  }),
                                })
                        }
                        insertAbove={() =>
                          set({
                            stages: [
                              ...stages.slice(0, index),
                              newStage(index + 1),
                              ...stages.slice(index),
                            ],
                          })
                        }
                        insertBelow={() =>
                          set({
                            stages: [
                              ...stages.slice(0, index + 1),
                              newStage(index + 2),
                              ...stages.slice(index + 1),
                            ],
                          })
                        }
                        disabled={disabled}
                      />
                    </ErrorBoundary>
                  ))}
                  <Button
                    leftSection={<ICONS.Add size="1rem" />}
                    onClick={addStage}
                    disabled={disabled}
                    w="fit-content"
                  >
                    Add Stage
                  </Button>
                </Stack>
              ),
            },
          },
          {
            label: "Alert",
            labelHidden: true,
            fields: {
              failure_alert: {
                description: "Send an alert any time the Procedure fails",
              },
            },
          },
          scheduleGroup<Types.ProcedureConfig>({
            kind: "Procedure",
            config,
            update,
            disabled,
          }),
          runWebhookGroup<Types.ProcedureConfig>({
            resource: "procedure",
            gitProvider: PROCEDURE_GIT_PROVIDER,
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
