import { useInvalidate, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import {
  ENROLLED_LABEL,
  newSigningKeyRequest,
  signingKeySnippet,
} from "@/lib/signing-key";
import {
  Button,
  Code,
  Group,
  Modal,
  Stack,
  Switch,
  Text,
  Textarea,
  TextInput,
} from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import { Types } from "komodo_client";
import { generateSigningKey } from "mogh_auth_client";
import { useState } from "react";
import {
  CidrWhitelistInput,
  CopyButton,
  HoldOpen,
  PUBLIC_KEY_FINGERPRINT_DESCRIPTION,
  RevealOnce,
  publicKeyError,
  publicKeyHints,
  publicKeyValue,
  useHoldOpen,
  useManageAuth,
} from "mogh_ui";
import ExpirySelect from "@/components/expiry-select";
import { API_KEY_EXPIRY_DAYS, ExpiryDays, expiresAt } from "@/lib/expiry";
import { keyNameError } from "@/lib/key-name";

export interface NewSigningKeyProps {
  /** For service user signing keys */
  userId?: string;
}

/** What to do about a pasted key which can't be used, naming the
 * key file the docs' openssl commands write. */
const KEY_HINTS = publicKeyHints("komodo.key");

/** Creates a signing key over the auth api (the user's own), or
 * `CreateSigningKeyForServiceUser` (an admin, for a service user).
 * With a public key, the private key never leaves the user's
 * machine: followed by the fingerprint of its post-quantum key
 * (`<public key>.<fingerprint>`) it registers the key enrolled.
 * Without one a new pair is made, and its private key shown once:
 * enrolled (the default), Core makes it and stores it enrolled; not
 * enrolled, the browser makes it and gives Core the public key alone
 * (`newSigningKeyRequest`). */
export default function NewSigningKey({ userId }: NewSigningKeyProps) {
  const [opened, { open, close: _close }] = useDisclosure();
  const [name, setName] = useState("");
  const [expires, setExpires] = useState<ExpiryDays>(90);
  const [cidrWhitelist, setCidrWhitelist] = useState<string[]>([]);
  const [publicKey, setPublicKey] = useState("");
  const [enrolled, setEnrolled] = useState(true);
  // Why the browser couldn't make the pair of a key which is not
  // enrolled.
  const [pairError, setPairError] = useState<string>();
  const [creating, setCreating] = useState(false);
  const [created, setCreated] = useState<Types.CreateSigningKeyResponse>();
  const invalidate = useInvalidate();
  // The answer is taken after `mutateAsync`: a pair the browser made
  // has its private key there, which the request doesn't carry.
  const { mutateAsync: regularCreate } = useManageAuth("CreateSigningKey", {
    onSuccess: () => invalidate(["ListSigningKeys"]),
  });
  const { mutateAsync: serviceCreate } = useWrite(
    "CreateSigningKeyForServiceUser",
    {
      onSuccess: () => invalidate(["ListSigningKeysForServiceUser"]),
    },
  );
  const keyError = publicKeyError(publicKey, KEY_HINTS);
  const nameError = keyNameError(name);
  // The switch only decides for a new pair: a given public key is
  // enrolled when it carries its fingerprint.
  const newPair = !publicKey.trim();
  const create = async () => {
    if (keyError || nameError) return;
    setCreating(true);
    try {
      let request: Awaited<ReturnType<typeof newSigningKeyRequest>>;
      try {
        request = await newSigningKeyRequest({
          publicKey: publicKeyValue(publicKey),
          enrolled,
          generate: generateSigningKey,
        });
      } catch (e) {
        setPairError(e instanceof Error ? e.message : String(e));
        return;
      }
      const data = {
        name,
        expires: expiresAt(expires),
        cidr_whitelist: cidrWhitelist,
        public_key: request.public_key,
      };
      const res = userId
        ? await serviceCreate({
            user_id: userId,
            ...data,
          })
        : await regularCreate(data);
      // The private key Core made, or the one the browser made.
      setCreated({ private_key: res.private_key || request.private_key });
    } catch {
      // The request's hook showed the failure (or sent the user to
      // log in again).
    } finally {
      setCreating(false);
    }
  };

  // The private key shown once must not vanish on a stray click or
  // Escape: only its Done closes the dialog then, once the user said
  // it is saved (RevealOnce's confirmSaved).
  const { held, setHeld } = useHoldOpen();

  const close = () => {
    setName("");
    setExpires(90);
    setCidrWhitelist([]);
    setPublicKey("");
    setEnrolled(true);
    setPairError(undefined);
    setCreated(undefined);
    _close();
  };

  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        size="lg"
        closeOnClickOutside={!held}
        closeOnEscape={!held}
        withCloseButton={!held}
        title={
          <Text size="lg">
            {!created &&
              "Create Signing Key" + (userId ? " for Service User" : "")}
            {created && "Signing Key Created"}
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
                description="CIDR ranges or ips requests signed with the key are accepted from. Empty allows all ips."
                value={cidrWhitelist}
                onChange={setCidrWhitelist}
              />

              <Textarea
                label="Public key"
                description={`Optional. Your own Ed25519 public key (openssl genpkey -algorithm ed25519 -out komodo.key && openssl pkey -in komodo.key -pubout), so the private key never leaves your machine. ${PUBLIC_KEY_FINGERPRINT_DESCRIPTION} Empty: a new pair is made, and its private key shown once.`}
                placeholder="MCowBQYDK2VwAyEA…(.<fingerprint>) or -----BEGIN PUBLIC KEY-----"
                value={publicKey}
                onChange={(e) => {
                  setPublicKey(e.target.value);
                  setPairError(undefined);
                }}
                error={keyError}
                autosize
                minRows={2}
                maxRows={5}
                styles={{ input: { fontFamily: "monospace" } }}
              />

              {newPair && (
                <Switch
                  label={ENROLLED_LABEL}
                  description={
                    enrolled
                      ? "Komodo makes the pair and keeps the fingerprint of its post-quantum key. By default it then only accepts requests signed with both keys, as km and the Rust client sign."
                      : "Your browser makes the pair, and Komodo gets the public key alone: for a client which signs with the Ed25519 key alone, eg. the TypeScript client without ML-DSA-65. Its first request signed with both keys enrolls it. Where Komodo only accepts enrolled keys, it refuses this one."
                  }
                  checked={enrolled}
                  onChange={(e) => {
                    setEnrolled(e.currentTarget.checked);
                    setPairError(undefined);
                  }}
                  error={pairError}
                />
              )}

              <Group justify="end">
                <Button
                  variant="secondary"
                  className="gap-4"
                  onClick={create}
                  leftSection={<ICONS.Check size="1rem" />}
                  loading={creating}
                  disabled={!!keyError || !!nameError}
                >
                  Create
                </Button>
              </Group>
            </>
          )}

          {created && (
            <HoldOpen.Provider value={setHeld}>
              <CreatedSigningKey created={created} close={close} />
            </HoldOpen.Provider>
          )}
        </Stack>
      </Modal>

      <Button leftSection={<ICONS.Create size="1rem" />} onClick={open}>
        New Signing Key
      </Button>
    </>
  );
}

/** The new key: the private key when Komodo or the browser made the
 * pair (never retrievable again), and how a client uses it. */
function CreatedSigningKey({
  created,
  close,
}: {
  created: Types.CreateSigningKeyResponse;
  close: () => void;
}) {
  const privateKey = created.private_key || undefined;
  const snippet = signingKeySnippet({
    address: location.origin,
    privateKey,
  });
  return (
    <RevealOnce
      confirmSaved
      message={
        privateKey ? (
          <>
            Copy the private key. <b>It will not be shown again:</b> Komodo only
            keeps the public key.
          </>
        ) : (
          "Komodo stored your public key. Sign requests with its private key, which stays on your machine."
        )
      }
      values={
        privateKey
          ? [{ label: "Private key", value: privateKey, monospace: true }]
          : []
      }
      onDone={close}
    >
      <Text size="sm" c="dimmed">
        Clients sign each request with the private key and the post-quantum
        (ML-DSA-65) key derived from it, which are never sent. A request is
        signed for the address the client reaches Komodo at, which has to be
        Core&apos;s <code>host</code> or one of its <code>extra_hosts</code>.
        For <code>km</code>, set <code>KOMODO_CLI_SIGNING_KEY</code> (or{" "}
        <code>signing_key</code> in its config) instead of an api key.
      </Text>
      <Group justify="end">
        <CopyButton content={snippet} label="snippet" />
      </Group>
      {/* Unwrapped (scrolling): a wrapped key would read as two. */}
      <Code block style={{ overflowX: "auto" }}>
        {snippet}
      </Code>
    </RevealOnce>
  );
}
