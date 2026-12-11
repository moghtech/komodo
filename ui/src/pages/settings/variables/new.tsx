import { useInvalidate, useUser, useWrite } from "@/lib/hooks";
import { CreateModal } from "mogh_ui";
import { Stack, Switch, Text, Textarea, TextInput } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useState } from "react";

export default function NewVariable() {
  const invalidate = useInvalidate();
  const [name, setName] = useState("");
  const [value, setValue] = useState("");
  // On by default: Core stores and logs a value by the variable's
  // secret flag at the time it is set, so a secret must never be
  // created plain and flipped afterwards (its first value would stay
  // readable in the Update).
  const [isSecret, setIsSecret] = useState(true);
  const reset = () => {
    setName("");
    setValue("");
    setIsSecret(true);
  };
  const { mutateAsync: create, isPending } = useWrite("CreateVariable", {
    onSuccess: () => {
      invalidate(["ListVariables"], ["GetVariable"]);
      notifications.show({ message: "Variable Created" });
      reset();
    },
  });
  const user = useUser().data;
  const disabled = !user?.admin;
  return (
    <CreateModal
      entityType="Variable"
      configureLabel="a unique name and the value"
      onConfirm={() =>
        create({ name, value, is_secret: isSecret }).then(() => true)
      }
      // A value typed into a closed dialog isn't kept around.
      onOpenChange={(opened) => {
        if (!opened) reset();
      }}
      disabled={disabled}
      loading={isPending}
      openShiftKeyListener="N"
      configSection={() => (
        <Stack gap="sm">
          <TextInput
            autoFocus
            label="Name"
            placeholder="variable-name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            error={!name.trim() && "Enter name"}
          />
          <Switch
            label="Secret"
            description="Encrypted in the database, hidden from non admins and masked in Updates and logs."
            checked={isSecret}
            onChange={(e) => setIsSecret(e.target.checked)}
          />
          <Textarea
            label="Value"
            placeholder="Set value"
            value={value}
            onChange={(e) => setValue(e.target.value)}
            autosize
            minRows={2}
            maxRows={10}
          />
          {!isSecret && !!value && (
            <Text size="sm" c="dimmed">
              A variable which isn't secret is stored and shown in its Updates
              in plain text.
            </Text>
          )}
        </Stack>
      )}
    />
  );
}
