import { useInvalidate, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Button, Group, Modal, Stack, Text, TextInput } from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import { Types } from "komodo_client";
import { useState } from "react";
import {
  CidrWhitelistInput,
  HoldOpen,
  RevealOnce,
  useHoldOpen,
  useManageAuth,
} from "mogh_ui";
import ExpirySelect from "@/components/expiry-select";
import { API_KEY_EXPIRY_DAYS, ExpiryDays, expiresAt } from "@/lib/expiry";
import { keyNameError } from "@/lib/key-name";

export interface NewApiKeyProps {
  /** For service user api keys */
  userId?: string;
}

export default function NewApiKey({ userId }: { userId?: string }) {
  const [opened, { open, close: _close }] = useDisclosure();
  const [name, setName] = useState("");
  const [expires, setExpires] = useState<ExpiryDays>(90);
  const [cidrWhitelist, setCidrWhitelist] = useState<string[]>([]);
  const [created, setCreated] = useState<Types.CreateApiKeyResponse>();
  const invalidate = useInvalidate();
  const { mutate: regularCreate, isPending: regularPending } = useManageAuth(
    "CreateApiKey",
    {
      onSuccess: (res) => {
        invalidate(["ListApiKeys"]);
        setCreated(res);
      },
    },
  );
  const { mutate: serviceCreate, isPending: servicePending } = useWrite(
    "CreateApiKeyForServiceUser",
    {
      onSuccess: (res) => {
        invalidate(["ListApiKeysForServiceUser"]);
        setCreated(res);
      },
    },
  );
  const nameError = keyNameError(name);
  const create = () => {
    if (nameError) return;
    const data = {
      name,
      expires: expiresAt(expires),
      cidr_whitelist: cidrWhitelist,
    };
    if (userId) {
      serviceCreate({
        user_id: userId,
        ...data,
      });
    } else {
      regularCreate(data);
    }
  };

  // The secret shown once must not vanish on a stray click or Escape:
  // only its Done closes the dialog then, once the user said it is
  // saved (RevealOnce's confirmSaved).
  const { held, setHeld } = useHoldOpen();

  const close = () => {
    setName("");
    setExpires(90);
    setCidrWhitelist([]);
    setCreated(undefined);
    _close();
  };

  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        closeOnClickOutside={!held}
        closeOnEscape={!held}
        withCloseButton={!held}
        title={
          <Text size="lg">
            {!created && "Create API Key" + (userId ? " for Service User" : "")}
            {created && "API Key Created"}
          </Text>
        }
      >
        <Stack>
          {!created && (
            <>
              <Group justify="space-between">
                <Text>Name</Text>
                <TextInput
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="Optional"
                  error={nameError}
                  w={{ base: 200, lg: 300 }}
                />
              </Group>

              <ExpirySelect
                options={API_KEY_EXPIRY_DAYS}
                value={expires}
                onChange={setExpires}
              />

              <CidrWhitelistInput
                label="Source IP whitelist"
                description="CIDR ranges or ips the key is accepted from. Empty allows all ips."
                value={cidrWhitelist}
                onChange={setCidrWhitelist}
              />

              <Group justify="end">
                <Button
                  variant="secondary"
                  className="gap-4"
                  onClick={create}
                  leftSection={<ICONS.Check size="1rem" />}
                  loading={userId ? servicePending : regularPending}
                  disabled={!!nameError}
                >
                  Create
                </Button>
              </Group>
            </>
          )}

          {created && (
            <HoldOpen.Provider value={setHeld}>
              <RevealOnce
                confirmSaved
                message={
                  <>
                    Copy the API key and secret.{" "}
                    <b>The secret will not be shown again.</b>
                  </>
                }
                values={[
                  { label: "API key", value: created.key, monospace: true },
                  {
                    label: "API secret",
                    value: created.secret,
                    monospace: true,
                  },
                ]}
                onDone={close}
              />
            </HoldOpen.Provider>
          )}
        </Stack>
      </Modal>

      <Button leftSection={<ICONS.Create size="1rem" />} onClick={open}>
        New API Key
      </Button>
    </>
  );
}
