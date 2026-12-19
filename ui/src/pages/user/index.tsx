import { useInvalidate, useRead, useUser, useWrite } from "@/lib/hooks";
import {
  ConfirmButton,
  EntityPage,
  LabelledSwitch,
  PageGuard,
  PageBreadcrumbs,
  Section,
} from "mogh_ui";
import { Alert, Group, Stack, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { LogOut, UserCheck, UserMinus } from "lucide-react";
import { Link, useParams } from "react-router-dom";
import UserMemberGroups from "./member-groups";
import SpecificPermissionsSection from "@/components/permissions/specific-section";
import ApiKeysSection from "@/components/api-keys/section";
import SigningKeysSection from "@/components/signing-keys/section";
import BasePermissionsSection from "@/components/permissions/base-section";
import UserHeader from "@/components/user/header";
import LoginRecordsTable from "@/components/login-records/table";
import { ICONS } from "@/lib/icons";

export default function User() {
  const userId = useParams().id as string;
  // Keyed by the user, like the resource page: the route keeps the page
  // mounted when it moves to another user. A dialog which is open then
  // (eg. for a new signing key) would act on the next user.
  return <UserInner key={userId} userId={userId} />;
}

function UserInner({ userId }: { userId: string }) {
  const adminUser = useUser().data;
  const inv = useInvalidate();
  const { data: users, isPending } = useRead("ListUsers", {});
  const user = users?.find((user) => user._id?.$oid === userId);
  // The admin status, groups and whether a workload user is enabled
  // are defined by its trusted issuer rule, Core refuses changes.
  const workload =
    user?.config.type === "Workload" ? user.config.data : undefined;
  const { mutate: updateBase } = useWrite("UpdateUserBasePermissions", {
    onSuccess: () => {
      inv(["FindUser"]);
      inv(["ListUsers"]);
      notifications.show({
        message: "Modified user base permissions",
        color: "green",
      });
    },
  });
  const { mutate: endSessions, isPending: endingSessions } = useWrite(
    "EndUserSessions",
    {
      onSuccess: () =>
        notifications.show({
          message: "Ended the user's login sessions",
          color: "green",
        }),
    },
  );
  const { mutate: updateAdmin } = useWrite("UpdateUserAdmin", {
    onSuccess: () => {
      inv(["FindUser"]);
      inv(["ListUsers"]);
      notifications.show({ message: "Modified user admin", color: "green" });
    },
  });
  return (
    <PageGuard
      isPending={isPending}
      error={
        !adminUser?.admin
          ? "This page is only for admin users."
          : !user
            ? "User could not be found"
            : undefined
      }
    >
      <EntityPage
        backTo="/settings"
        breadcrumbs={
          <PageBreadcrumbs
            items={[
              { label: "Settings", to: "/settings" },
              { label: user?.username },
            ]}
          />
        }
      >
        <UserHeader user={user} />
        <Stack mt="lg" gap="xl">
          {workload && (
            <Alert icon={<ICONS.Workload size="1rem" />} color="grape">
              <Stack gap="xs">
                <Text>
                  This is the user of a workload identity rule. Workloads whose
                  token matches the rule act as this user through short lived
                  tokens, it has no login of its own. Its admin status, groups
                  and whether it is enabled are defined by the rule: disable the
                  rule (or its issuer) to disable the user.
                </Text>
                {adminUser?.super_admin ? (
                  <Link
                    to={`/settings/trusted-issuers/${workload.issuer_id}`}
                    className="hover-underline"
                  >
                    <b>Manage the trusted issuer</b>
                  </Link>
                ) : (
                  <Text c="dimmed">
                    Only super admins can manage trusted issuers.
                  </Text>
                )}
              </Stack>
            </Alert>
          )}

          {!workload &&
            user?._id?.$oid !== adminUser?._id?.$oid &&
            (!user?.admin || (!user.super_admin && adminUser?.super_admin)) && (
              <Section title="User Permissions" titleFz="h3" withBorder>
                <Group>
                  <ConfirmButton
                    icon={<LogOut className="w-4 h-4" />}
                    variant="filled"
                    color="red"
                    loading={endingSessions}
                    onClick={() => endSessions({ user: userId })}
                  >
                    End Sessions
                  </ConfirmButton>
                  <ConfirmButton
                    icon={
                      user?.enabled ? (
                        <UserMinus className="w-4 h-4" />
                      ) : (
                        <UserCheck className="w-4 h-4" />
                      )
                    }
                    variant={user?.enabled ? "filled" : "default"}
                    color={user?.enabled ? "red" : undefined}
                    onClick={() =>
                      updateBase({ user_id: userId, enabled: !user?.enabled })
                    }
                  >
                    {user?.enabled ? "Disable User" : "Enable User"}
                  </ConfirmButton>
                  <ConfirmButton
                    icon={
                      user?.admin ? (
                        <UserMinus className="w-4 h-4" />
                      ) : (
                        <UserCheck className="w-4 h-4" />
                      )
                    }
                    variant={user?.admin ? "filled" : "default"}
                    color={user?.admin ? "red" : undefined}
                    onClick={() =>
                      updateAdmin({ user_id: userId, admin: !user?.admin })
                    }
                  >
                    {user?.admin ? "Take Admin" : "Make Admin"}
                  </ConfirmButton>

                  {!user?.admin &&
                    (["Server", "Build"] as Array<"Server" | "Build">).map(
                      (item) => {
                        const key =
                          `create_${item.toLowerCase()}_permissions` as
                            | "create_server_permissions"
                            | "create_build_permissions";
                        const reqKey = `create_${item.toLowerCase()}s`;
                        return (
                          <LabelledSwitch
                            key={item}
                            label={`Create ${item} Permission`}
                            checked={user?.[key]}
                            onCheckedChange={(checked) =>
                              updateBase({
                                user_id: userId,
                                [reqKey]: checked,
                              })
                            }
                          />
                        );
                      },
                    )}
                </Group>
              </Section>
            )}

          {user?.enabled && !user.admin && (
            <UserMemberGroups userId={userId} readOnly={!!workload} />
          )}

          {user?.config.type === "Service" && (
            <>
              {/* In the profile's order. */}
              <SigningKeysSection userId={userId} mt="md" />
              <ApiKeysSection userId={userId} mt="md" />
            </>
          )}

          {user?.enabled && !user.admin && !workload && (
            <>
              <BasePermissionsSection
                userTarget={{ type: "User", id: userId }}
                mt="md"
              />
              <SpecificPermissionsSection
                userTarget={{ type: "User", id: userId }}
                mt="md"
              />
            </>
          )}

          {adminUser?.admin && (
            <LoginRecordsTable
              title="Recent Logins"
              titleFz="h3"
              user={userId}
              withBorder
            />
          )}
        </Stack>
      </EntityPage>
    </PageGuard>
  );
}
