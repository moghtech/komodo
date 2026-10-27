import { ICONS } from "@/lib/icons";
import {
  CopyText,
  CredentialKeysTable,
  type CredentialKey,
  type CredentialKeyColumn,
  Section,
  SectionProps,
  credentialNameError,
  useManageAuth,
} from "mogh_ui";
import NewApiKey from "./new";
import { useInvalidate, useRead, useWrite } from "@/lib/hooks";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { useMemo } from "react";

export interface ApiKeysSectionProps extends SectionProps {
  /** For service user api keys */
  userId?: string;
}

/** An api key as the shared table lists it: named by its key. */
type ApiKeyRow = CredentialKey & { key: string };

function apiKeyRow(key: Types.ApiKey): ApiKeyRow {
  return {
    id: key.key,
    key: key.key,
    name: key.name,
    enabled: key.enabled,
    expires_at: key.expires,
    cidr_whitelist: key.cidr_whitelist,
    created_at: key.created_at,
    updated_at: key.updated_at,
  };
}

const KEY_COLUMN: CredentialKeyColumn<ApiKeyRow> = {
  header: "Key",
  id: "key",
  accessorKey: "key",
  cell: ({ row }) => <CopyText content={row.original.key} label="API key" />,
};

/** Komodo's keys may go unnamed (`km create api-key` without a
 * name), so a rename may clear the name too. */
const nameError = (name: string) =>
  credentialNameError(name, { required: false });

/** The user's api keys (or a service user's, for an admin): created,
 * renamed, disabled and enabled, held to source ips, and deleted. */
export default function ApiKeysSection({
  userId,
  ...sectionProps
}: ApiKeysSectionProps) {
  const { data: keys, isPending } = useRead(
    userId ? "ListApiKeysForServiceUser" : "ListApiKeys",
    userId
      ? {
          user: userId,
        }
      : {},
  );
  const inv = useInvalidate();
  const refresh = () =>
    inv(userId ? ["ListApiKeysForServiceUser"] : ["ListApiKeys"]);
  const { mutateAsync: updateKey } = useWrite("UpdateApiKey", {
    onSuccess: refresh,
  });
  // The user's own keys are deleted over the auth api, a service
  // user's by the admin's write request.
  const { mutateAsync: regularDelete } = useManageAuth("DeleteApiKey");
  const { mutateAsync: serviceDelete } = useWrite("DeleteApiKeyForServiceUser");
  const rows = useMemo(() => keys?.map(apiKeyRow), [keys]);
  return (
    <Section
      isPending={isPending}
      title="API Keys"
      titleFz="h3"
      icon={<ICONS.Key size="1.2rem" />}
      withBorder
      {...sectionProps}
    >
      {rows && (
        <CredentialKeysTable
          entity="API Key"
          tableKey={userId ? "service-user-api-keys" : "api-keys"}
          noBorder
          data={rows}
          keyColumn={KEY_COLUMN}
          nameError={nameError}
          update={({ id, ...changes }) => updateKey({ key: id, ...changes })}
          onDelete={async (keys) => {
            for (const key of keys) {
              await (userId ? serviceDelete({ key }) : regularDelete({ key }));
            }
            notifications.show({
              message: `Deleted ${keys.length} API key${keys.length === 1 ? "" : "s"}.`,
              color: "green",
            });
            refresh();
          }}
          create={<NewApiKey userId={userId} />}
        />
      )}
    </Section>
  );
}
