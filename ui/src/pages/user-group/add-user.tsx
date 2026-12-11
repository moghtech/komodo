import { SearchPicker } from "mogh_ui";
import UserAvatar from "@/components/user-avatar";
import { useInvalidate, useRead, useWrite } from "@/lib/hooks";
import { filterBySplit } from "mogh_ui";
import { ICONS } from "@/lib/icons";
import { Button, Combobox, ComboboxProps } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useSearchCombobox } from "mogh_ui";

export interface UserGroupAddUserProps extends ComboboxProps {
  groupId: string;
}

export default function UserGroupAddUser({
  groupId,
  position = "bottom-start",
  ...comboboxProps
}: UserGroupAddUserProps) {
  const picker = useSearchCombobox();
  const { search, combobox } = picker;

  const group = useRead("ListUserGroups", {}).data?.find(
    (group) => group._id?.$oid === groupId,
  );

  const users = useRead("ListUsers", {}).data?.filter(
    (user) =>
      // Only show users not already in group
      !group?.users?.some((id) => id === user._id?.$oid) &&
      // The groups of workload users are defined by their rule
      user.config.type !== "Workload",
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

  if (!users || users.length === 0) return null;

  const filtered = filterBySplit(users, search, (item) => item.username);

  return (
    <SearchPicker
      picker={picker}
      width={300}
      position={position}
      onOptionSubmit={(user) => {
        combobox.closeDropdown();
        addUser({ user_group: groupId, user });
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
          Add User
        </Button>
      }
    >
      {filtered.map((user) => {
        const userId = user._id?.$oid;
        if (userId === undefined) return null;
        return (
          <Combobox.Option key={userId} value={userId}>
            <UserAvatar userId={userId} fz="md" />
          </Combobox.Option>
        );
      })}
    </SearchPicker>
  );
}
