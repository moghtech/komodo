import { SearchPicker } from "mogh_ui";
import { useInvalidate, useRead, useWrite } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import { Button, Combobox, ComboboxProps, Group, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useSearchCombobox } from "mogh_ui";

export interface UserAddUserGroupProps extends ComboboxProps {
  userId: string;
}

export default function UserAddUserGroup({
  userId,
  position = "bottom-start",
  ...comboboxProps
}: UserAddUserGroupProps) {
  const picker = useSearchCombobox();
  const { search, combobox } = picker;

  const groups = useRead("ListUserGroups", {}).data?.filter(
    (group) =>
      // Only show groups which user is already a part of
      !group?.users?.includes(userId),
  );

  const inv = useInvalidate();
  const { mutate: addUser, isPending } = useWrite("AddUserToUserGroup", {
    onSuccess: () => {
      inv(["ListUserGroups"]);
      notifications.show({
        message: "Added User to User Group",
        color: "green",
      });
    },
  });

  if (!groups || groups.length === 0) return null;

  const filtered = filterBySplit(groups, search, (item) => item.name);

  return (
    <SearchPicker
      picker={picker}
      width={300}
      position={position}
      onOptionSubmit={(user_group) => {
        combobox.closeDropdown();
        addUser({ user: userId, user_group });
      }}
      {...comboboxProps}
      empty={filtered.length === 0}
      searchPlaceholder="search..."
      target={
        <Button
          onClick={() => combobox.toggleDropdown()}
          leftSection={<ICONS.Add size="1rem" />}
          loading={isPending}
        >
          Add Group
        </Button>
      }
    >
      {filtered.map((group) => {
        const groupId = group._id?.$oid;
        if (groupId === undefined) return null;
        return (
          <Combobox.Option key={groupId} value={groupId}>
            <Group gap="xs">
              <ICONS.UserGroup size="1rem" />
              <Text>{group.name}</Text>
            </Group>
          </Combobox.Option>
        );
      })}
    </SearchPicker>
  );
}
