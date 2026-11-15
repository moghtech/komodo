import { languageFromPath } from "mogh_ui";
import { MonacoEditor } from "@/components/monaco-editor";
import {
  requestErrorMessage,
  useExecute,
  useInvalidate,
  usePermissions,
  waitForUpdate,
} from "@/lib/hooks";
import { CreateModal } from "mogh_ui";
import { Stack, Text, TextInput } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useMemo, useState } from "react";

/**
 * Creates a Swarm secret or config: a name and its content. One dialog
 * for both kinds (it was two copies).
 */
export default function NewSwarmSecretOrConfig({
  kind,
  id,
}: {
  kind: "Secret" | "Config";
  id: string;
}) {
  const noun = kind.toLowerCase();
  const invalidate = useInvalidate();
  const { canExecute } = usePermissions({ type: "Swarm", id });
  const [name, setName] = useState("");
  const [data, setData] = useState("");
  const { mutateAsync: createSecret, isPending: secretPending } =
    useExecute("CreateSwarmSecret");
  const { mutateAsync: createConfig, isPending: configPending } =
    useExecute("CreateSwarmConfig");
  const create = kind === "Secret" ? createSecret : createConfig;
  const isPending = kind === "Secret" ? secretPending : configPending;
  const [waiting, setWaiting] = useState(false);

  /** Closes the dialog only once it was created. */
  const onConfirm = async () => {
    let update;
    try {
      update = await create({ swarm: id, name, data });
    } catch {
      // The execute call shows the error.
      return false;
    }
    // It is created after this answers.
    setWaiting(true);
    try {
      const done = await waitForUpdate(update);
      if (!done.success) {
        notifications.show({
          message: `Failed to create the Swarm ${noun}, see the Update for details.`,
          color: "red",
        });
        return false;
      }
    } catch (e) {
      notifications.show({
        message: `Failed to follow the creation: ${requestErrorMessage(e)}`,
        color: "red",
      });
      return false;
    } finally {
      setWaiting(false);
    }
    invalidate(kind === "Secret" ? ["ListSwarmSecrets"] : ["ListSwarmConfigs"]);
    notifications.show({ message: `Swarm ${noun} created.`, color: "green" });
    setName("");
    setData("");
    return true;
  };
  const language = useMemo(() => languageFromPath(name), [name]);
  return (
    <CreateModal
      modalSize="xl"
      entityType={`Swarm ${kind}`}
      onConfirm={onConfirm}
      disabled={!canExecute}
      loading={isPending || waiting}
      configureLabel="a unique name and content"
      configSection={() => (
        <Stack>
          <TextInput
            label="Name"
            autoFocus
            placeholder={kind === "Secret" ? "db_password" : "config.yaml"}
            value={name}
            onChange={(e) => setName(e.target.value)}
            error={!name.trim() && "Enter name"}
            maw={{ base: "100%", sm: 300 }}
          />
          <Stack gap="0.1rem">
            <Text size="sm">Content</Text>
            <MonacoEditor
              value={data}
              onValueChange={setData}
              language={language}
              maxHeightProportion={0.4}
            />
          </Stack>
          {kind === "Secret" && (
            <Text>
              Note: the content is saved as entered, including any trailing
              newline, with its line endings as LF (the editor turns pasted CRLF
              line endings into LF). It cannot be viewed again after creation,
              but can be rotated.
            </Text>
          )}
        </Stack>
      )}
    />
  );
}
