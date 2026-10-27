import { useUser, useWrite } from "@/lib/hooks";
import { Group, Text } from "@mantine/core";
import { LogOut } from "lucide-react";
import { MoghAuth } from "komodo_client";
import {
  AuthProfileSections,
  ConfirmButton,
  Section,
  PageGuard,
  EntityPage,
} from "mogh_ui";
import ApiKeysSection from "@/components/api-keys/section";
import SigningKeysSection from "@/components/signing-keys/section";
import UserHeader from "@/components/user/header";
import { ICONS } from "@/lib/icons";
import { clearLocalDrafts, userPasswordSet } from "@/lib/utils";
import LoginRecordsTable from "@/components/login-records/table";

export default function Profile() {
  const { data: user, refetch: refetchUser, isPending } = useUser();
  // Ends every login session of the user, this one included.
  const { mutate: endSessions, isPending: endingSessions } = useWrite(
    "EndUserSessions",
    {
      onSuccess: () => {
        const user_id = user?._id?.$oid;
        if (user_id) {
          MoghAuth.LOGIN_TOKENS.remove(user_id);
          clearLocalDrafts({ userIds: [user_id] });
        }
        location.reload();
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
              <AuthProfileSections
                user={{
                  username: user.username,
                  passwordSet: userPasswordSet(user),
                  totpEnrolled: !!user.totp?.confirmed_at,
                  passkeyEnrolled: !!user.passkey?.created_at,
                  externalSkip2fa: !!user.external_skip_2fa,
                  linkedLogins: user.external_logins ?? [],
                }}
                refetchUser={refetchUser}
                loginExtra={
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
                      Ends every login session of this user, this one included.
                      Changing the password or 2FA, or removing a linked login,
                      ends the other sessions. Api keys and signing keys keep
                      working.
                    </Text>
                  </Group>
                }
              />

              <ApiKeysSection />

              <SigningKeysSection />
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
