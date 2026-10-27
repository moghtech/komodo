import { ICONS } from "@/lib/icons";
import { publicKeyExcerpt } from "@/lib/signing-key";
import { ConfirmButton, CopyButton, DataTable } from "mogh_ui";
import { Group, Text, Tooltip } from "@mantine/core";
import { Types } from "komodo_client";

const ONE_DAY_MS = 1000 * 60 * 60 * 24;

export interface SigningKeysTableProps {
  keys: Types.SigningKey[];
  onDelete: (publicKey: string) => void;
  deletePending: boolean;
  noBorder?: boolean;
}

export default function SigningKeysTable({
  keys,
  onDelete,
  deletePending,
  noBorder,
}: SigningKeysTableProps) {
  return (
    <DataTable
      noBorder={noBorder}
      tableKey="signing-keys"
      data={keys}
      columns={[
        { header: "Name", accessorKey: "name" },
        {
          // An excerpt telling the keys apart, the whole key on
          // hover and to copy.
          header: "Public Key",
          cell: ({
            row: {
              original: { public_key },
            },
          }) => (
            <Group gap="xs" wrap="nowrap">
              <Tooltip label={public_key} openDelay={500} ff="monospace">
                <Text ff="monospace" fz="sm">
                  {publicKeyExcerpt(public_key)}
                </Text>
              </Tooltip>
              <CopyButton content={public_key} label="public key" />
            </Group>
          ),
        },
        {
          header: "Expires",
          cell: ({ row }) => {
            return (
              <Text>
                {row.original.expires ? (
                  <>
                    In{" "}
                    <b>
                      {(
                        (row.original.expires - Date.now()) /
                        ONE_DAY_MS
                      ).toFixed()}
                    </b>{" "}
                    Days
                  </>
                ) : (
                  <b>Never</b>
                )}
              </Text>
            );
          },
        },
        {
          header: "Delete",
          cell: ({ row }) => (
            <ConfirmButton
              icon={<ICONS.Delete size="1rem" />}
              onClick={() => onDelete(row.original.public_key)}
              loading={deletePending}
              confirmProps={{ variant: "filled", color: "red" }}
            >
              Delete
            </ConfirmButton>
          ),
        },
      ]}
    />
  );
}
