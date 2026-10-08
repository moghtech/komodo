import { useUser, useUserInvalidate, useWrite } from "@/lib/hooks";
import {
  ActionIcon,
  Group,
  PasswordInput,
  Stack,
  Text,
  TextInput,
} from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { LogOut, Save } from "lucide-react";
import { useEffect, useState } from "react";
import { MoghAuth } from "komodo_client";
import {
  ConfirmButton,
  EnableSwitch,
  useLoginOptions,
  useManageAuth,
  Section,
  LinkedLogins,
  PageGuard,
  EntityPage,
  EnrollPasskey,
  EnrollTotp,
} from "mogh_ui";
import ApiKeysSection from "@/components/api-keys/section";
import UserHeader from "@/components/user/header";
import { ICONS } from "@/lib/icons";
import { userPasswordSet } from "@/lib/utils";
import LoginRecordsTable from "@/components/login-records/table";

export default function Profile() {
  const options = useLoginOptions().data;
  const userInvalidate = useUserInvalidate();
  const { data: user, refetch: refetchUser, isPending } = useUser();
  const [username, setUsername] = useState(user?.username);
  useEffect(() => {
    setUsername(user?.username);
  }, [user?.username]);
  const [password, setPassword] = useState("");
  const { mutate: updateUsername } = useManageAuth("UpdateUsername", {
    onSuccess: () => {
      notifications.show({ message: "Username updated.", color: "green" });
      refetchUser();
    },
  });
  const { mutate: updatePassword } = useManageAuth("UpdatePassword", {
    onSuccess: () => {
      notifications.show({ message: "Password updated.", color: "green" });
      setPassword("");
      refetchUser();
    },
  });
  // Ends every login session of the user, this one included.
  const { mutate: endSessions, isPending: endingSessions } = useWrite(
    "EndUserSessions",
    {
      onSuccess: () => {
        const user_id = user?._id?.$oid;
        user_id && MoghAuth.LOGIN_TOKENS!.remove(user_id);
        location.reload();
      },
    },
  );
  const { mutate: updateExternalSkip2fa } = useManageAuth(
    "UpdateExternalSkip2fa",
    {
      onSuccess: () => {
        notifications.show({
          message: "External login skip 2fa mode updated.",
          color: "green",
        });
        refetchUser();
      },
    },
  );

  return (
    <PageGuard
      isPending={isPending}
      error={!user ? "User not found" : undefined}
    >
      {user && (
        <EntityPage>
          <UserHeader user={user} />
          {user.config.type === "Workload" ? (
            <Section
              title="Login"
              titleFz="h3"
              icon={<ICONS.Key size="1.2rem" />}
              withBorder
            >
              <Text c="dimmed">
                This is the user of a workload identity rule. Workloads whose
                token matches the rule act as this user through short lived
                tokens, it has no login of its own.
              </Text>
            </Section>
          ) : (
            <>
              <Section
                title="Login"
                titleFz="h3"
                icon={<ICONS.Key size="1.2rem" />}
                withBorder
              >
                <Stack gap="0">
                  <Group>
                    <Text ff="monospace">Username:</Text>

                    <TextInput
                      placeholder="Update username"
                      value={username}
                      onChange={(e) => setUsername(e.target.value)}
                      w={250}
                    />

                    <ActionIcon
                      onClick={() => username && updateUsername({ username })}
                      disabled={!username || username === user.username}
                    >
                      <Save size="1rem" />
                    </ActionIcon>
                  </Group>

                  {options?.local && (
                    <Group mt="sm">
                      <Text ff="monospace">Password:</Text>

                      <PasswordInput
                        placeholder="Update password"
                        value={password}
                        onChange={(e) => setPassword(e.target.value)}
                        w={250}
                      />

                      <ActionIcon
                        onClick={() => updatePassword({ password })}
                        disabled={!password}
                      >
                        <Save size="1rem" />
                      </ActionIcon>
                    </Group>
                  )}

                  <Group mt="sm">
                    <ConfirmButton
                      icon={<LogOut size="1rem" />}
                      variant="filled"
                      color="red"
                      loading={endingSessions}
                      onClick={() => endSessions({ user: "" })}
                    >
                      Log Out Everywhere
                    </ConfirmButton>
                    <Text c="dimmed" size="sm">
                      Ends every login session of this user, this one
                      included. Changing the password or 2FA ends the
                      other sessions. Api keys keep working.
                    </Text>
                  </Group>
                </Stack>
              </Section>

              <LinkedLogins
                refetchUser={refetchUser}
                passwordSet={userPasswordSet(user)}
                linkedLogins={user.external_logins}
              />

              <Section
                title="2FA"
                titleFz="h3"
                icon={<ICONS.Lock size="1.2rem" />}
                withBorder
              >
                <Group>
                  <EnrollPasskey
                    userInvalidate={userInvalidate}
                    passkeyEnrolled={!!user.passkey?.created_at}
                    totpEnrolled={!!user.totp?.confirmed_at}
                  />
                  <EnrollTotp
                    userInvalidate={userInvalidate}
                    passkeyEnrolled={!!user.passkey?.created_at}
                    totpEnrolled={!!user.totp?.confirmed_at}
                  />
                  {(!!user.totp?.confirmed_at ||
                    !!user.passkey?.created_at) && (
                    <EnableSwitch
                      label="Skip 2FA for external logins"
                      checked={user.external_skip_2fa}
                      onCheckedChange={(external_skip_2fa) =>
                        updateExternalSkip2fa({ external_skip_2fa })
                      }
                      redDisabled={false}
                    />
                  )}
                </Group>
              </Section>

              <ApiKeysSection />
            </>
          )}

          <LoginRecordsTable
            title="Recent Logins"
            titleFz="h3"
            user={user._id?.$oid}
            withBorder
          />
        </EntityPage>
      )}
    </PageGuard>
  );
}
