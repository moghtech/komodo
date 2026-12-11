import UserTable from "@/components/user/table";
import { useInvalidate, useRead, useUser, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { userGroupMembers } from "@/lib/user-group";
import {
  DividedChildren,
  EntityHeader,
  EntityPage,
  PageBreadcrumbs,
  PageGuard,
  Section,
} from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { useParams } from "react-router-dom";
import UserGroupAddUser from "./add-user";
import { LabelledSwitch } from "mogh_ui";
import BasePermissionsSection from "@/components/permissions/base-section";
import SpecificPermissionsSection from "@/components/permissions/specific-section";
import DeleteUserGroup from "@/components/user/delete-group";

export default function UserGroup() {
  const groupId = useParams().id as string;
  // Keyed by the group, like the resource page: an open dialog or an
  // unsaved name belongs to the group it was opened for.
  return <UserGroupInner key={groupId} groupId={groupId} />;
}

function UserGroupInner({ groupId }: { groupId: string }) {
  const adminUser = useUser().data;
  const inv = useInvalidate();
  const group = useRead("ListUserGroups", {}).data?.find(
    (group) => group._id?.$oid === groupId,
  );

  const { data: users, isPending } = useRead("ListUsers", {});

  const { mutateAsync: rename, isPending: renamePending } = useWrite(
    "RenameUserGroup",
    {
      onSuccess: () => {
        inv(["ListUserGroups"]);
        notifications.show({ message: "Renamed User Group", color: "green" });
      },
    },
  );

  const removeMutate = useWrite("RemoveUserFromUserGroup", {
    onSuccess: () => {
      inv(["ListUserGroups"]);
      notifications.show({
        message: "Removed User from User Group",
        color: "green",
      });
    },
  }).mutate;

  const everyoneMutate = useWrite("SetEveryoneUserGroup", {
    onSuccess: () => {
      inv(["ListUserGroups"]);
      notifications.show({
        message: "Toggled User Group 'everyone'",
        color: "green",
      });
    },
  }).mutate;

  return (
    <PageGuard
      isPending={isPending}
      error={
        !adminUser?.admin
          ? "This page is only for admin users."
          : !group
            ? "Group could not be found"
            : undefined
      }
    >
      <EntityPage
        backTo="/settings"
        breadcrumbs={
          <PageBreadcrumbs
            items={[
              { label: "Settings", to: "/settings" },
              { label: group?.name },
            ]}
          />
        }
      >
        <Stack gap="md" pb="md" className="bordered-light" bdrs="md">
          <EntityHeader
            name={group?.name}
            icon={ICONS.UserGroup}
            intent="Good"
            onRename={(name) => rename({ id: groupId, name })}
            renamePending={renamePending}
            action={
              group && (
                <DeleteUserGroup
                  group={group}
                  targetNoIcon
                  targetProps={{
                    variant: "filled",
                    color: "red",
                    w: "fit",
                    px: "xs",
                  }}
                >
                  <ICONS.Delete size="1.3rem" />
                </DeleteUserGroup>
              )
            }
          />
          <DividedChildren px="md">
            <Text>User Group</Text>
            <Text>{userGroupMembers(group)}</Text>
          </DividedChildren>
        </Stack>

        <Stack mt="lg" gap="xl">
          <Section
            title="Users"
            titleFz="h3"
           
            icon={<ICONS.User size="1.2rem" />}
            titleRight={
              <Group ml="md">
                {!group?.everyone && <UserGroupAddUser groupId={groupId} />}
                <LabelledSwitch
                  label="Everyone"
                  checked={group?.everyone}
                  onCheckedChange={(everyone) =>
                    everyoneMutate({ user_group: groupId, everyone })
                  }
                />
                {group?.everyone && (
                  <Text c="dimmed">
                    All users will inherit the permissions in this group.
                  </Text>
                )}
              </Group>
            }
            withBorder
          >
            {!group?.everyone && (
              <UserTable
                noBorder
                users={
                  users?.filter((user) =>
                    group
                      ? (group.users ?? []).some((id) => id === user._id?.$oid)
                      : false,
                  ) ?? []
                }
                onUserRemove={(user) =>
                  removeMutate({ user_group: groupId, user })
                }
              />
            )}
          </Section>

          <BasePermissionsSection
            userTarget={{ type: "UserGroup", id: groupId }}
            mt="md"
          />
          <SpecificPermissionsSection
            userTarget={{ type: "UserGroup", id: groupId }}
            mt="md"
          />
        </Stack>
      </EntityPage>
    </PageGuard>
  );
}
