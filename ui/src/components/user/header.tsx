import { ICONS } from "@/lib/icons";
import { DividedChildren, useTrustedIssuers } from "mogh_ui";
import { EntityHeader } from "mogh_ui";
import { Box, Group, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { Link } from "react-router-dom";
import UserAvatar from "@/components/user-avatar";
import UpdatesSection from "@/components/updates/section";
import { useUser } from "@/lib/hooks";
import UserTypeBadge from "./user-type-badge";

export interface UserHeaderProps {
  user: Types.User | undefined;
}

export default function UserHeader({ user }: UserHeaderProps) {
  const userId = user?._id?.$oid;
  const enabledIntent = user?.enabled ? "Good" : "Critical";
  const Header = (
    <Stack justify="space-between">
      <Stack gap="md" pb="md" className="bordered-light" bdrs="md">
        <EntityHeader
          name={user?.username}
          icon={ICONS.User}
          intent={enabledIntent}
          state={user?.enabled ? "Enabled" : "Disabled"}
        />
        <DividedChildren px="md">
          <Box>{userId && <UserAvatar userId={userId} onlyAvatar />}</Box>
          <Text>
            Level:{" "}
            <b>
              {user?.super_admin
                ? "Super Admin"
                : user?.admin
                  ? "Admin"
                  : "User"}
            </b>
          </Text>
          <Group gap="xs" wrap="nowrap">
            <Text>Type:</Text>
            <UserTypeBadge config={user?.config} />
          </Group>
          {user?.config.type === "Workload" && (
            <WorkloadInfo workload={user.config.data} />
          )}
        </DividedChildren>
      </Stack>
    </Stack>
  );

  return (
    <>
      <Stack hiddenFrom="lg" w="100%">
        {Header}
        <UpdatesSection
          query={user?._id?.$oid && { operator: user._id.$oid }}
        />
      </Stack>
      <Group
        visibleFrom="lg"
        gap="xl"
        w="100%"
        align="stretch"
        grow
        preventGrowOverflow={false}
      >
        {Header}
        <UpdatesSection
          query={user?._id?.$oid && { operator: user._id.$oid }}
        />
      </Group>
    </>
  );
}

/**
 * The trusted issuer rule a workload user belongs to.
 * The issuers are only listed to super admins, others see the ids.
 */
function WorkloadInfo({
  workload,
}: {
  workload: Extract<Types.UserConfig, { type: "Workload" }>["data"];
}) {
  const superAdmin = !!useUser().data?.super_admin;
  const issuer = useTrustedIssuers({ enabled: superAdmin }).data?.find(
    (item) => item.issuer.id === workload.issuer_id,
  )?.issuer;
  const rule = issuer?.rules?.find((rule) => rule.id === workload.rule_id);
  return (
    <>
      <Text>
        Issuer:{" "}
        {superAdmin ? (
          <Link
            to={`/settings/trusted-issuers/${workload.issuer_id}`}
            className="hover-underline"
          >
            <b>{issuer?.name ?? workload.issuer_id}</b>
          </Link>
        ) : (
          <b>{workload.issuer_id}</b>
        )}
      </Text>
      <Text>
        Rule: <b>{rule?.name ?? workload.rule_id}</b>
      </Text>
      {workload.subject && (
        <Text
          maw={400}
          title={workload.subject}
          style={{
            overflow: "hidden",
            textOverflow: "ellipsis",
            textWrap: "nowrap",
          }}
        >
          Subject: <b>{workload.subject}</b>
        </Text>
      )}
    </>
  );
}
