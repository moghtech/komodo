import { useUser, useUserInvalidate } from "@/lib/hooks";
import {
  ActionIcon,
  Group,
  PasswordInput,
  Stack,
  Text,
  TextInput,
} from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Save } from "lucide-react";
import { useEffect, useState } from "react";
import {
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
