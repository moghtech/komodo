import NewVariable from "@/pages/settings/variables/new";
import {
  useInvalidate,
  useRead,
  useSetTitle,
  useUser,
  useWrite,
} from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { CopyButton } from "mogh_ui";
import { DataTable, SortableHeader } from "mogh_ui";
import { Badge, Button, Group, Stack, Switch, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useState } from "react";
import DeleteVariable from "./delete";
import { SharedTextUpdate, useSharedTextUpdateData } from "mogh_ui";
import { CopyText } from "mogh_ui";
import { SearchInput } from "mogh_ui";
import ExportToml from "@/components/export-toml";

/** Names which usually hold a credential, warned about when not secret. */
const SECRET_LOOKING_NAME = /PASS|SECRET|TOKEN|KEY|CREDENTIAL/i;

export default function SettingsVariables() {
  const user = useUser().data;
  const disabled = !user?.admin;
  useSetTitle("Variables");
  const [updateMenuData, setUpdateMenuData] = useSharedTextUpdateData();

  const [search, setSearch] = useState("");

  const variables = useRead("ListVariables", {}).data ?? [];
  const secrets = useRead("ListSecrets", {}).data ?? [];

  const filtered = filterBySplit(variables, search, (item) => item.name);

  const inv = useInvalidate();

  const { mutate: updateValue } = useWrite("UpdateVariableValue", {
    onSuccess: () => {
      inv(["ListVariables"], ["GetVariable"]);
      notifications.show({ message: "Updated variable value" });
    },
  });

  const { mutate: updateDescription } = useWrite("UpdateVariableDescription", {
    onSuccess: () => {
      inv(["ListVariables"], ["GetVariable"]);
      notifications.show({ message: "Updated variable description" });
    },
  });

  const { mutate: updateIsSecret } = useWrite("UpdateVariableIsSecret", {
    onSuccess: () => {
      inv(["ListVariables"], ["GetVariable"]);
      notifications.show({ message: "Updated variable 'is secret'" });
    },
  });

  return (
    <>
      <Stack>
        <Group>
          <NewVariable />
          <SearchInput value={search} onSearch={setSearch} />
          <ExportToml includeVariables />
        </Group>

        <DataTable
          tableKey="variables"
          data={filtered}
          columns={[
            {
              accessorKey: "name",
              header: ({ column }) => (
                <SortableHeader column={column} title="Name" />
              ),
              cell: ({ row }) => {
                return (
                  <CopyText content={row.original.name} label="variable name" />
                );
              },
            },
            // Before the value: a secret is set secret before its
            // value, which Core then stores encrypted and never logs.
            {
              header: "Secret",
              cell: ({ row }) => (
                <Switch
                  checked={row.original.is_secret}
                  onChange={(e) =>
                    updateIsSecret({
                      name: row.original.name,
                      is_secret: e.target.checked,
                    })
                  }
                  disabled={disabled}
                />
              ),
            },
            {
              accessorKey: "value",
              header: ({ column }) => (
                <SortableHeader column={column} title="Value" />
              ),
              cell: ({ row }) => {
                return (
                  <Group gap="sm" wrap="nowrap">
                    <Button
                      className="text-ellipsis"
                      onClick={() => {
                        setUpdateMenuData({
                          title: `${row.original.name} - Value`,
                          titleRight: !row.original.is_secret &&
                            SECRET_LOOKING_NAME.test(row.original.name) && (
                              <Badge color="yellow" tt="none">
                                Not secret: the value is stored and logged in
                                plain text
                              </Badge>
                            ),
                          value: row.original.value ?? "",
                          placeholder: "Set value",
                          onUpdate: (value) => {
                            if (row.original.value === value) {
                              return;
                            }
                            updateValue({ name: row.original.name, value });
                          },
                        });
                      }}
                      w={{ base: 200, lg: 300 }}
                      justify="start"
                    >
                      {(row.original.is_secret
                        ? "*".repeat(row.original.value?.length ?? 0)
                        : row.original.value) || (
                        <Text c="dimmed">Set value</Text>
                      )}
                    </Button>
                    <CopyButton content={row.original.value ?? ""} />
                  </Group>
                );
              },
            },
            {
              accessorKey: "description",
              header: ({ column }) => (
                <SortableHeader column={column} title="Description" />
              ),
              cell: ({ row }) => {
                return (
                  <Button
                    className="text-ellipsis"
                    onClick={() => {
                      setUpdateMenuData({
                        title: `${row.original.name} - Description`,
                        value: row.original.description ?? "",
                        placeholder: "Set description",
                        onUpdate: (description) => {
                          if (row.original.description === description) {
                            return;
                          }
                          updateDescription({
                            name: row.original.name,
                            description,
                          });
                        },
                      });
                    }}
                    w={{ base: 200, lg: 300 }}
                    justify="start"
                  >
                    {row.original.description || (
                      <Text c="dimmed">Set description</Text>
                    )}
                  </Button>
                );
              },
            },
            {
              header: "Delete",
              cell: ({ row }) => (
                <DeleteVariable name={row.original.name} disabled={disabled} />
              ),
            },
          ]}
        />

        {secrets?.length ? (
          <Group>
            <Text c="dimmed">Core Secrets:</Text>
            <Group gap="xs">
              {secrets.map((secret) => (
                <Badge key={secret} tt="none">
                  {secret}
                </Badge>
              ))}
            </Group>
          </Group>
        ) : undefined}
      </Stack>

      <SharedTextUpdate
        data={updateMenuData}
        setData={setUpdateMenuData}
        disabled={disabled}
      />
    </>
  );
}
