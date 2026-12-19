import { useInvalidate, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import {
  Button,
  Group,
  Modal,
  PasswordInput,
  Stack,
  Switch,
  Text,
  TextInput,
} from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import { notifications } from "@mantine/notifications";
import { CircleCheckBig } from "lucide-react";
import { ChangeEvent, useState } from "react";

export default function NewProviderAccount({
  type,
}: {
  type: "GitProvider" | "ImageRegistry";
}) {
  const [opened, { open, close: _close }] = useDisclosure();
  const [domain, setDomain] = useState("");
  const [https, setHttps] = useState(true);
  const [username, setUsername] = useState("");
  const [token, setToken] = useState("");
  // The dialog stays mounted with the page: without a reset the next
  // account opened with the previous one's fields, token included.
  const close = () => {
    setDomain("");
    setHttps(true);
    setUsername("");
    setToken("");
    _close();
  };
  const invalidate = useInvalidate();
  const { mutate: create, isPending } = useWrite(`Create${type}Account`, {
    onSuccess: () => {
      invalidate([`List${type}Accounts`]);
      notifications.show({ message: "Account created" });
      close();
    },
  });
  const submit = () => create({ account: { domain, https, username, token } });

  const form: Array<
    | undefined
    | [
        string,
        string,
        (e: ChangeEvent<HTMLInputElement>) => void,
        false,
        /** Masked, as the accounts table masks it. */
        secret?: true,
      ]
    | [string, boolean, (checked: boolean) => void, true]
  > = [
    [
      "Domain",
      domain,
      (e: ChangeEvent<HTMLInputElement>) => setDomain(e.target.value),
      false,
    ],
    type === "GitProvider"
      ? ["Use HTTPS", https, (https: boolean) => setHttps(https), true]
      : undefined,
    [
      "Username",
      username,
      (e: ChangeEvent<HTMLInputElement>) => setUsername(e.target.value),
      false,
    ],
    [
      "Token",
      token,
      (e: ChangeEvent<HTMLInputElement>) => setToken(e.target.value),
      false,
      true,
    ],
  ];
  const accountType =
    type === "ImageRegistry" ? "Registry Account" : "Git Account";

  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        title={<Text size="lg">Create {accountType}</Text>}
        size="lg"
      >
        <Stack>
          {form.map((item) => {
            if (!item) return;

            if (item[3]) {
              const [title, value, onChange] = item;
              return (
                <Group key={title} justify="space-between">
                  {title}
                  <Switch
                    checked={value}
                    onChange={(e) => onChange(e.target.checked)}
                  />
                </Group>
              );
            }

            const [title, value, onChange, , secret] = item;
            const Input = secret ? PasswordInput : TextInput;
            return (
              <Group key={title} justify="space-between">
                {title}
                <Input
                  placeholder={`Input ${title.toLowerCase()}`}
                  value={value}
                  onChange={onChange}
                  // Next to a Username: never the browser's saved
                  // login password.
                  autoComplete={secret ? "new-password" : undefined}
                  w={{ base: 200, lg: 300 }}
                />
              </Group>
            );
          })}

          <Group justify="end">
            <Button
              leftSection={<CircleCheckBig size="1rem" />}
              onClick={submit}
              loading={isPending}
            >
              Create
            </Button>
          </Group>
        </Stack>
      </Modal>

      <Button leftSection={<ICONS.Create size="1rem" />} onClick={open}>
        New Account
      </Button>
    </>
  );
}
