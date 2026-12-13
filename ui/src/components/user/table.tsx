import { useUser } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmButton } from "mogh_ui";
import { ConfirmModal } from "mogh_ui";
import { DataTable, DataTableFeatures } from "mogh_ui";
import { StatusBadge } from "mogh_ui";
import { BoxProps, Text } from "@mantine/core";
import { ColumnDef } from "@tanstack/react-table";
import { Types } from "komodo_client";
import { useNavigate } from "react-router-dom";
import UserTypeBadge from "./user-type-badge";

export interface UserTableProps extends BoxProps {
  users: Types.User[];
  onUserRemove?: (user_id: string) => void;
  onUserDelete?: (user_id: string) => Promise<unknown>;
  userDeleteDisabled?: (user_id: string) => boolean;
  noBorder?: boolean;
}

export default function UserTable({
  users,
  onUserRemove,
  onUserDelete,
  userDeleteDisabled,
  noBorder,
  ...boxProps
}: UserTableProps) {
  const user = useUser().data;
  const nav = useNavigate();
  const columns: ColumnDef<
    DataTableFeatures,
    Types.User,
    "User" | "Admin" | "Super Admin"
  >[] = [
    { header: "Username", accessorKey: "username" },
    {
      header: "Type",
      accessorKey: "config.type",
      cell: ({ row }) => <UserTypeBadge config={row.original.config} />,
    },
    {
      header: "Level",
      accessorFn: (user) =>
        user.admin ? (user.super_admin ? "Super Admin" : "Admin") : "User",
    },
    {
      header: "Enabled",
      cell: ({ row }) => {
        return (
          <StatusBadge
            text={row.original.enabled ? "Enabled" : "Disabled"}
            intent={row.original.enabled ? "Good" : "Critical"}
          />
        );
      },
    },
  ];

  if (onUserRemove) {
    columns.push({
      header: "Remove",
      cell: ({ row }) =>
        row.original.config.type === "Workload" ? (
          // The groups of a workload user are defined by its rule.
          <Text c="dimmed" size="sm">
            Set by rule
          </Text>
        ) : (
          <ConfirmButton
            variant="filled"
            color="red"
            icon={<ICONS.Remove size="1rem" />}
            onClick={(e) => {
              e.stopPropagation();
              const userId = row.original._id?.$oid;
              if (userId) onUserRemove(userId);
            }}
          >
            Remove
          </ConfirmButton>
        ),
    });
  }

  if (onUserDelete) {
    columns.push({
      header: "Delete",
      cell: ({ row }) => (
        <ConfirmModal
          icon={<ICONS.Delete size="1rem" />}
          confirmText={row.original.username}
          onConfirm={async () => {
            // Without an id the modal is disabled, see below.
            const userId = row.original._id?.$oid;
            if (userId) await onUserDelete(userId);
          }}
          disabled={
            row.original._id?.$oid
              ? (userDeleteDisabled?.(row.original._id.$oid) ?? true)
              : true
          }
          confirmProps={{ variant: "filled", color: "red" }}
        >
          Delete
        </ConfirmModal>
      ),
    });
  }

  return (
    <DataTable
      noBorder={noBorder}
      tableKey="user-table"
      data={users}
      columns={columns}
      onRowClick={(row) =>
        row._id?.$oid === user?._id?.$oid
          ? nav("/profile")
          : nav(`/users/${row._id!.$oid}`)
      }
      {...boxProps}
    />
  );
}
