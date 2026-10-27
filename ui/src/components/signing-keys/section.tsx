import { ICONS } from "@/lib/icons";
import { Section, SectionProps, useManageAuth } from "mogh_ui";
import NewSigningKey from "./new";
import SigningKeysTable from "./table";
import { useInvalidate, useRead, useWrite } from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { Box, Text } from "@mantine/core";

export interface SigningKeysSectionProps extends SectionProps {
  /** For service user signing keys */
  userId?: string;
}

/** The user's signing keys: Ed25519 key pairs whose private key
 * signs each request (`km`, the Rust client), where Core only keeps
 * the public key. Managed like the api keys next to it. */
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
  const { mutate: regularDelete, isPending: regularPending } = useManageAuth(
    "DeleteSigningKey",
    {
      onSuccess: () => {
        inv(["ListSigningKeys"]);
        notifications.show({ message: "Signing key deleted.", color: "green" });
      },
    },
  );
  const { mutate: serviceDelete, isPending: servicePending } = useWrite(
    "DeleteSigningKeyForServiceUser",
    {
      onSuccess: () => {
        inv(["ListSigningKeysForServiceUser"]);
        notifications.show({ message: "Signing key deleted.", color: "green" });
      },
    },
  );
  return (
    <Section
      isPending={isPending}
      title="Signing Keys"
      titleFz="h3"
      icon={<ICONS.SigningKey size="1.2rem" />}
      description={
        <Text c="dimmed" size="sm">
          A signing key is an Ed25519 key pair. Clients (<code>km</code>, the
          Rust client) sign each request with the private key, which is never
          sent; Komodo keeps only the public key.
        </Text>
      }
      titleRight={
        <Box ml="md">
          <NewSigningKey userId={userId} />
        </Box>
      }
      withBorder
      {...sectionProps}
    >
      {keys && (
        <SigningKeysTable
          noBorder
          keys={keys}
          onDelete={(public_key) =>
            userId
              ? serviceDelete({ public_key })
              : regularDelete({ public_key })
          }
          deletePending={userId ? servicePending : regularPending}
        />
      )}
    </Section>
  );
}
