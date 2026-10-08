import { languageFromPath, MonacoEditor } from "mogh_ui";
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

export default function NewSwarmSecret({ id }: { id: string }) {
  const invalidate = useInvalidate();
  const { canExecute } = usePermissions({ type: "Swarm", id });
  const [name, setName] = useState("");
  const [data, setData] = useState("");
  const { mutateAsync: create, isPending } = useExecute("CreateSwarmSecret");
  const [waiting, setWaiting] = useState(false);

  /** Closes the dialog only once the secret was created. */
  const onConfirm = async () => {
    let update;
    try {
      update = await create({ swarm: id, name, data });
    } catch {
      // The execute call shows the error.
      return false;
    }
    // The secret is created after this answers.
    setWaiting(true);
    try {
      const done = await waitForUpdate(update);
      if (!done.success) {
        notifications.show({
          message: "Failed to create the Swarm secret, see the Update for details.",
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
    invalidate(["ListSwarmSecrets"]);
    notifications.show({ message: "Swarm secret created.", color: "green" });
    setName("");
    setData("");
    return true;
  };
  const language = useMemo(() => languageFromPath(name), [name]);
  return (
    <CreateModal
      modalSize="xl"
      entityType="Swarm Secret"
      onConfirm={onConfirm}
      disabled={!canExecute}
      loading={isPending || waiting}
      configureLabel="a unique name and content"
      configSection={() => (
        <Stack>
          <TextInput
            label="Name"
            autoFocus
            placeholder="config.yaml"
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
          <Text>
            Note: the content is saved exactly as entered, including any
            trailing newline. It cannot be viewed again after creation, but
            can be rotated.
          </Text>
        </Stack>
      )}
    />
  );
}
