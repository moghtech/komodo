import { languageFromPath } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import {
  requestErrorMessage,
  useExecute,
  useLocalDraft,
  usePermissions,
  useRead,
  waitForUpdate,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmUpdate } from "mogh_ui";
import { UnsavedChanges } from "mogh_ui";
import { Section, SectionProps } from "mogh_ui";
import { Button, Group, Loader } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useRef, useState } from "react";

export interface SwarmConfigEditProps extends SectionProps {
  swarm: string;
  config: string;
}

export default function SwarmConfigEditSection({
  swarm,
  config,
  ...sectionProps
}: SwarmConfigEditProps) {
  const [{ edit }, setEdit] = useLocalDraft<{ edit: string | undefined }>({
    key: `swarm-${swarm}-config-${config}-edit-v2`,
    defaultValue: { edit: undefined },
  });
  const {
    data: inspect,
    isPending,
    refetch,
    isError,
  } = useRead("InspectSwarmConfig", {
    swarm,
    config,
  });
  const { canExecute } = usePermissions({
    type: "Swarm",
    id: swarm,
  });
  const name = inspect?.Spec?.Name;
  const data = inspect?.Spec?.Data;
  const language = name ? languageFromPath(name) : undefined;

  const { mutateAsync: rotate } = useExecute("RotateSwarmConfig");
  const [rotating, setRotating] = useState(false);
  // The latest draft, also once this unmounted: the rotation may
  // finish after the page was left, and its draft is stored.
  const editRef = useRef(edit);
  editRef.current = edit;

  const onConfirm = async () => {
    if (!name || edit === undefined) return;
    const rotated = edit;
    const update = await rotate({ swarm, config: name, data: rotated });
    // The rotation runs after this answers, and updates every service
    // using the config: keep the draft until it is done.
    notifications.show({ message: "Rotating config..." });
    setRotating(true);
    waitForUpdate(update)
      .then((done) => {
        if (done.success) {
          notifications.show({ message: "Config rotated.", color: "green" });
          // Unless edited again meanwhile.
          if (editRef.current === rotated) setEdit({ edit: undefined });
          refetch();
        } else {
          notifications.show({
            message:
              "Failed to rotate config, see the Update for details. The draft is kept to try again.",
            color: "red",
          });
        }
      })
      .catch((e) =>
        notifications.show({
          message: `Failed to follow the rotation: ${requestErrorMessage(e)}`,
          color: "red",
        }),
      )
      .finally(() => setRotating(false));
  };

  return (
    <Section
      isPending={isPending}
      error={
        isError
          ? "Failed to inspect swarm config."
          : !inspect
            ? `No swarm config found with given name: ${config}`
            : undefined
      }
      actions={
        canExecute && (
          <Group>
            {rotating && <Loader size="sm" />}
            {edit !== undefined && <UnsavedChanges />}{" "}
            <Button
              variant="outline"
              onClick={(e) => {
                e.stopPropagation();
                setEdit({ edit: undefined });
              }}
              disabled={edit === undefined}
              leftSection={<ICONS.History size="1rem" />}
              w={100}
            >
              Reset
            </Button>
            <ConfirmUpdate
              original={{ contents: data }}
              update={{ contents: edit }}
              onConfirm={onConfirm}
              disabled={edit === undefined || rotating}
              language={language}
              loading={isPending}
            />
          </Group>
        )
      }
      {...sectionProps}
    >
      <MonacoEditor
        value={edit ?? data ?? "Failed to retrieve config data"}
        language={language}
        onValueChange={(edit) => setEdit({ edit })}
        readOnly={!canExecute}
      />
    </Section>
  );
}
