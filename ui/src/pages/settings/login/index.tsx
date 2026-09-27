import { useRead, useSetTitle, useUser } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Stack, Text } from "@mantine/core";
import { LoginProvidersTable, Section, TrustedIssuersTable } from "mogh_ui";
import LoginRecordsTable from "@/components/login-records/table";

/**
 * How users and workloads log in: the external login providers and
 * the trusted issuers (managed over the auth api, super admin only),
 * and the record of the logins themselves.
 * Providers and issuers from the Core config are listed read only.
 */
export default function SettingsLogin() {
  useSetTitle("Login");
  const superAdmin = !!useUser().data?.super_admin;
  return (
    <Stack gap="xl">
      {superAdmin ? (
        <>
          <LoginProvidersTable
            link={(id) => `/settings/login-providers/${id}`}
            titleFz="h2"
          />
          <IssuersTable />
        </>
      ) : (
        <Section title="Login Providers" icon={<ICONS.Key size="1.3rem" />}>
          <Text c="dimmed">
            Only super admins can manage login providers and trusted issuers:
            they decide who can log in, and who becomes an admin.
          </Text>
        </Section>
      )}
      <LoginRecordsTable />
    </Stack>
  );
}

function IssuersTable() {
  const groups = useRead("ListUserGroups", {}).data;
  return (
    <TrustedIssuersTable
      link={(id) => `/settings/trusted-issuers/${id}`}
      groupOptions={groups?.map((group) => group.name) ?? []}
      description="CI jobs and other workloads exchange the token their platform issues them for a short lived Komodo token at POST /auth/token, instead of holding an API key. The first enabled rule whose claims all match decides, and each rule acts as its own user, with the rule's admin status and user groups. Disabling a rule (or its issuer) disables its user, which refuses the tokens it was already issued."
      titleFz="h2"
    />
  );
}
