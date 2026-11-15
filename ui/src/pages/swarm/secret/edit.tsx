import { languageFromPath } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import {
  requestErrorMessage,
  useExecute,
  usePermissions,
  useRead,
  waitForUpdate,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmUpdate } from "mogh_ui";
import { UnsavedChanges } from "mogh_ui";
import { Section, SectionProps } from "mogh_ui";
import { Button, Group, Loader, Stack, Text } from "@mantine/core";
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
  // The list only needs Read on the Swarm (Inspect isn't needed to rotate).
  const {
    data: secrets,
    isPending,
    isError,
  } = useRead("ListSwarmSecrets", { swarm });
  const name = secrets?.find(
    (item) => item.ID === secret || item.Name === secret,
  )?.Name;
  const { canExecute } = usePermissions({
    type: "Swarm",
    id: swarm,
  });
  const { mutateAsync: rotate } = useExecute("RotateSwarmSecret");
  const [rotating, setRotating] = useState(false);

  const onConfirm = async () => {
    if (!name || edit === undefined) return;
    const rotated = edit;
    const update = await rotate({ swarm, secret: name, data: rotated });
    // The rotation runs after this answers, and updates every service
    // using the secret: keep the new value until it is done.
    notifications.show({ message: "Rotating secret..." });
    setRotating(true);
    waitForUpdate(update)
      .then((done) => {
        if (done.success) {
          notifications.show({ message: "Secret rotated.", color: "green" });
          // Unless edited again meanwhile.
          setEdit((current) =>
            current.edit === rotated ? { edit: undefined } : current,
          );
        } else {
          notifications.show({
            message:
              "Failed to rotate secret, see the Update for details. The new value is kept to try again.",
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

  const language = name ? languageFromPath(name) : undefined;

  return (
    <Section
      isPending={isPending}
      error={
        isError
          ? "Failed to list swarm secrets."
          : !name
            ? `No swarm secret found with given name: ${secret}`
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
              original={{ contents: "" }}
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
