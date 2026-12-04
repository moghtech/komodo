import { ICONS } from "@/lib/icons";
import {
  CopyButton,
  CredentialKeysTable,
  type CredentialKey,
  type CredentialKeyColumn,
  Section,
  SectionProps,
  publicKeyExcerpt,
  useManageAuth,
} from "mogh_ui";
import NewSigningKey from "./new";
import { useInvalidate, useRead, useWrite } from "@/lib/hooks";
import { keyNameError } from "@/lib/key-name";
import { notifications } from "@mantine/notifications";
import { Group, Text, Tooltip } from "@mantine/core";
import { Types } from "komodo_client";
import { useMemo } from "react";

export interface SigningKeysSectionProps extends SectionProps {
  /** For service user signing keys */
  userId?: string;
}

/** A signing key as the shared table lists it: named by its public
 * key. */
type SigningKeyRow = CredentialKey & { public_key: string };

function signingKeyRow(key: Types.SigningKey): SigningKeyRow {
  return {
    id: key.public_key,
    public_key: key.public_key,
    name: key.name,
    enabled: key.enabled,
    expires_at: key.expires,
    cidr_whitelist: key.cidr_whitelist,
    created_at: key.created_at,
    updated_at: key.updated_at,
    // The fingerprint of the post-quantum key it is enrolled with.
    post_quantum: key.post_quantum,
  };
}

/** The public key: an excerpt telling the keys apart, the whole key
 * on hover and to copy. */
const PUBLIC_KEY_COLUMN: CredentialKeyColumn<SigningKeyRow> = {
  header: "Public Key",
  id: "public_key",
  accessorKey: "public_key",
  cell: ({ row }) => (
    <Group gap="xs" wrap="nowrap">
      <Tooltip label={row.original.public_key} openDelay={500} ff="monospace">
        <Text ff="monospace" fz="sm">
          {publicKeyExcerpt(row.original.public_key)}
        </Text>
      </Tooltip>
      <CopyButton content={row.original.public_key} label="public key" />
    </Group>
  ),
};

/** The user's signing keys: Ed25519 key pairs whose private key
 * signs each request (`km`, the Rust and TypeScript clients), with the
 * post-quantum (ML-DSA-65) key derived from it too, where Core only
 * keeps the public key and, once the key is enrolled, the fingerprint
 * of its post-quantum key. Managed like the api keys next to it. */
export default function SigningKeysSection({
  userId,
  ...sectionProps
}: SigningKeysSectionProps) {
  const { data: keys, isPending } = useRead(
    userId ? "ListSigningKeysForServiceUser" : "ListSigningKeys",
    userId
      ? {
          user: userId,
        }
      : {},
  );
  const inv = useInvalidate();
  const refresh = () =>
    inv(userId ? ["ListSigningKeysForServiceUser"] : ["ListSigningKeys"]);
  const { mutateAsync: updateKey } = useWrite("UpdateSigningKey", {
    onSuccess: refresh,
  });
  // The user's own keys are deleted over the auth api, a service
  // user's by the admin's write request.
  const { mutateAsync: regularDelete } = useManageAuth("DeleteSigningKey");
  const { mutateAsync: serviceDelete } = useWrite(
    "DeleteSigningKeyForServiceUser",
  );
  const rows = useMemo(() => keys?.map(signingKeyRow), [keys]);
  return (
    <Section
      isPending={isPending}
      title="Signing Keys"
      titleFz="h3"
      icon={<ICONS.SigningKey size="1.2rem" />}
      description={
        <Text c="dimmed" size="sm">
          A signing key is an Ed25519 key pair. Clients (<code>km</code>, the
          Rust and TypeScript clients) sign each request with the private key
          and the post-quantum key derived from it, which are never sent; Komodo
          keeps only the public key. Once a key is enrolled, Komodo refuses its
          requests signed with the Ed25519 key alone.
        </Text>
      }
      withBorder
      {...sectionProps}
    >
      {rows && (
        <CredentialKeysTable
          entity="Signing Key"
          tableKey={userId ? "service-user-signing-keys" : "signing-keys"}
          noBorder
          data={rows}
          keyColumn={PUBLIC_KEY_COLUMN}
          postQuantumColumn
          nameError={keyNameError}
          label={(key) => key.name || publicKeyExcerpt(key.public_key)}
          update={({ id, ...changes }) =>
            updateKey({ public_key: id, ...changes })
          }
          onDelete={async (publicKeys) => {
            for (const public_key of publicKeys) {
              await (userId
                ? serviceDelete({ public_key })
                : regularDelete({ public_key }));
            }
            notifications.show({
              message: `Deleted ${publicKeys.length} signing key${publicKeys.length === 1 ? "" : "s"}.`,
              color: "green",
            });
            refresh();
          }}
          create={<NewSigningKey userId={userId} />}
        />
      )}
    </Section>
  );
}
