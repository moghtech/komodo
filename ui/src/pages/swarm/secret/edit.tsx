import { languageFromPath, MonacoEditor } from "mogh_ui";
import { useExecute, usePermissions, useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmUpdate } from "mogh_ui";
import { UnsavedChanges } from "mogh_ui";
import { Section, SectionProps } from "mogh_ui";
import { Button, Group, Stack, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useEffect, useState } from "react";

export interface SwarmSecretEditProps extends SectionProps {
  swarm: string;
  secret: string;
}

export default function SwarmSecretEditSection({
  swarm,
  secret,
  ...sectionProps
}: SwarmSecretEditProps) {
  // Kept in memory only: an unsaved secret must not be written to
  // browser storage.
  const [{ edit }, setEdit] = useState<{ edit: string | undefined }>({
    edit: undefined,
  });
  // Remove any draft persisted by earlier versions.
  useEffect(() => {
    try {
      localStorage.removeItem(`swarm-${swarm}-secret-${secret}-edit-v2`);
    } catch {
      // Storage may be unavailable.
    }
  }, [swarm, secret]);
  const {
    data: inspect,
    isPending,
    refetch,
    isError,
  } = useRead("InspectSwarmSecret", {
    swarm,
    secret,
  });
  const { canExecute } = usePermissions({
    type: "Swarm",
    id: swarm,
  });
  const { mutateAsync: confirmEdit } = useExecute("RotateSwarmSecret", {
    onSuccess: (res) => {
      notifications.show({
        message: res.success ? "Secret updated." : "Failed to update secret.",
        color: res.success ? "green" : "red",
      });
      setEdit({ edit: undefined });
      refetch();
    },
  });

  const name = inspect?.Spec?.Name;
  const language = name ? languageFromPath(name) : undefined;

  return (
    <Section
      isPending={isPending}
      error={
        isError
          ? "Failed to inspect swarm secret."
          : !inspect
            ? `No swarm secret found with given name: ${secret}`
            : undefined
      }
      actions={
        canExecute && (
          <Group>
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
              original={{ contents: "" }}
              update={{ contents: edit }}
              onConfirm={async () =>
                name &&
                edit !== undefined &&
                (await confirmEdit({ swarm, secret: name, data: edit }))
              }
              disabled={edit === undefined}
              language={language}
              loading={isPending}
            />
          </Group>
        )
      }
      {...sectionProps}
    >
      <Stack gap="xs">
        <Text size="sm" c="dimmed">
          The current secret cannot be shown. Enter the new secret and save
          to rotate. It is saved exactly as entered, including any trailing
          newline.
        </Text>
        <MonacoEditor
          value={edit ?? ""}
          language={language}
          onValueChange={(edit) => setEdit({ edit })}
          readOnly={!canExecute}
        />
      </Stack>
    </Section>
  );
}
