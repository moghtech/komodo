import { useRead, useUser } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Group, Pagination, Text } from "@mantine/core";
import { keepPreviousData } from "@tanstack/react-query";
import { Types } from "komodo_client";
import {
  DataTable,
  fmtDateWithMinutes,
  ItemLink,
  LoginProviderIcon,
  LoginProviderKind,
  Section,
  SectionProps,
  useLoginOptions,
} from "mogh_ui";
import { useState } from "react";
import { useTranslation } from "react-i18next";

export interface LoginRecordsTableProps extends Omit<SectionProps, "title"> {
  title?: string;
  /** Only the logins of this user (id or username). */
  user?: string;
  /** Only the logins through this login provider. */
  providerId?: string;
  /** Only the logins of this trusted issuer's workloads. */
  issuerId?: string;
}

/**
 * The logins recorded by Core, most recent first. Admins see
 * everyone's logins, other users only their own.
 */
export default function LoginRecordsTable({
  title,
  user,
  providerId,
  issuerId,
  ...sectionProps
}: LoginRecordsTableProps) {
  const { t } = useTranslation("common");
  const [page, setPage] = useState(0);
  const { data, isPending } = useRead(
    "ListLoginRecords",
    { user, provider_id: providerId, issuer_id: issuerId, page },
    // Keep the previous rows visible while fetching the next page.
    { placeholderData: keepPreviousData },
  );
  const self = useUser().data;
  const selfId = self?._id?.$oid;
  const admin = !!self?.admin;
  const superAdmin = !!self?.super_admin;
  const providers = useLoginOptions().data?.providers;
  const records = data?.records ?? [];
  // Workload logins are token exchanges, their records carry when
  // the issued token expires. Interactive logins don't, so the
  // column only shows where workload logins are (or can be) listed.
  const showExpires =
    !!issuerId ||
    records.some((record) => record.kind.type === "Workload");

  return (
    <Section
      title={title ?? t("logins")}
      icon={<ICONS.Login size="1.3rem" />}
      isPending={isPending}
      actions={
        (page > 0 || !!data?.next_page) && (
          <Pagination.Root
            total={data?.next_page ? page + 2 : page + 1}
            value={page + 1}
            onChange={(page) => setPage(page - 1)}
          >
            <Group gap="0.2rem" justify="center">
              <Pagination.First />
              <Pagination.Previous />
              <Pagination.Items />
              <Pagination.Next />
            </Group>
          </Pagination.Root>
        )
      }
      {...sectionProps}
    >
      <DataTable
        tableKey="login-records-v1"
        data={records}
        noResults={<Text c="dimmed">{t("noLoginsRecorded")}</Text>}
        columns={[
          {
            header: t("time"),
            accessorKey: "ts",
            cell: ({ row }) => fmtDateWithMinutes(new Date(row.original.ts)),
          },
          !user && {
            header: t("user"),
            accessorKey: "username",
            cell: ({ row: { original: record } }) =>
              admin ? (
                <ItemLink
                  name={record.username}
                  icon={<ICONS.User size="1rem" />}
                  to={
                    record.user_id === selfId
                      ? "/profile"
                      : `/users/${record.user_id}`
                  }
                />
              ) : (
                record.username
              ),
          },
          {
            header: t("method"),
            accessorFn: (record) => loginKindLabel(record.kind),
            cell: ({ row: { original: record } }) => {
              const kind = record.kind;
              return (
                <LoginKind
                  kind={kind}
                  providerKind={
                    kind.type === "Provider"
                      ? providers?.find(
                          (provider) => provider.id === kind.data.provider_id,
                        )?.kind
                      : undefined
                  }
                  link={superAdmin}
                />
              );
            },
          },
          showExpires && {
            header: t("expires"),
            accessorFn: (record) =>
              record.kind.type === "Workload"
                ? (record.kind.data.expires_at ?? 0)
                : 0,
            cell: ({ row: { original: record } }) => (
              <ExpiresCell kind={record.kind} />
            ),
          },
          {
            header: "2FA",
            accessorKey: "second_factor",
            cell: ({ row }) => {
              const factor = row.original.second_factor;
              if (!factor) {
                return (
                  <Text c="dimmed" size="sm">
                    {t("none")}
                  </Text>
                );
              }
              switch (factor) {
                case Types.LoginSecondFactor.Passkey:
                  return t("passkey");
                case Types.LoginSecondFactor.Totp:
                  return "TOTP";
                case Types.LoginSecondFactor.TotpRecovery:
                  return t("recoveryCode");
              }
            },
          },
          {
            header: "IP",
            accessorKey: "ip",
            cell: ({ row }) => <Text ff="monospace">{row.original.ip}</Text>,
          },
        ]}
      />
    </Section>
  );
}

/**
 * When the token of a workload login expires, dimmed once it has.
 * Interactive logins, and workload logins recorded before the
 * expiry was, show a dimmed dash.
 */
function ExpiresCell({ kind }: { kind: Types.LoginRecordKind }) {
  const expires_at =
    kind.type === "Workload" ? kind.data.expires_at : undefined;
  if (!expires_at) {
    return (
      <Text c="dimmed" size="sm">
        —
      </Text>
    );
  }
  const expired = expires_at < Date.now();
  return expired ? (
    <Text c="dimmed" size="sm">
      {fmtDateWithMinutes(new Date(expires_at))}
    </Text>
  ) : (
    <>{fmtDateWithMinutes(new Date(expires_at))}</>
  );
}

function LoginKind({
  kind,
  providerKind,
  link,
}: {
  kind: Types.LoginRecordKind;
  /** The kind of login provider, while it is enabled. */
  providerKind: LoginProviderKind | undefined;
  /** Link the provider / issuer page, only available to super admins. */
  link: boolean;
}) {
  const { t } = useTranslation("common");
  switch (kind.type) {
    case "Local":
      return (
        <Group gap="0.35rem" wrap="nowrap">
          <ICONS.Key size="1rem" />
          {t("local")}
        </Group>
      );
    case "Provider": {
      const icon = providerKind ? (
        <LoginProviderIcon kind={providerKind} />
      ) : (
        <ICONS.Key size="1rem" />
      );
      return link ? (
        <ItemLink
          name={kind.data.provider_name}
          icon={icon}
          to={`/settings/login-providers/${kind.data.provider_id}`}
        />
      ) : (
        <Group gap="0.35rem" wrap="nowrap">
          {icon}
          {kind.data.provider_name}
        </Group>
      );
    }
    case "Workload": {
      const name = `${kind.data.issuer_name} / ${kind.data.rule_name}`;
      const icon = <ICONS.Workload size="1rem" />;
      return link ? (
        <ItemLink
          name={name}
          icon={icon}
          to={`/settings/trusted-issuers/${kind.data.issuer_id}`}
        />
      ) : (
        <Group gap="0.35rem" wrap="nowrap">
          {icon}
          {name}
        </Group>
      );
    }
  }
}

function loginKindLabel(kind: Types.LoginRecordKind) {
  switch (kind.type) {
    case "Local":
      return "Local";
    case "Provider":
      return kind.data.provider_name;
    case "Workload":
      return `${kind.data.issuer_name} / ${kind.data.rule_name}`;
  }
}
