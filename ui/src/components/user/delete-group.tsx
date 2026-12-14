import { useInvalidate, useWrite } from "@/lib/hooks";
import { Trans, useTranslation } from "react-i18next";
import { ICONS } from "@/lib/icons";
import { ConfirmModal } from "mogh_ui";
import { ButtonProps } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { ReactNode } from "react";
import { useNavigate } from "react-router-dom";

/**
 * Deletes a User Group (typed name confirm), for the Settings groups
 * table and the group's page header (which passes its own button look
 * and content). The name comes from the group given, ie. the list the
 * page shows, so it stays current after a rename.
 */
export default function DeleteUserGroup({
  group,
  targetProps,
  targetNoIcon,
  children,
}: {
  group: Types.UserGroup;
  targetProps?: ButtonProps;
  targetNoIcon?: boolean;
  /** The button's content. */
  children?: ReactNode;
}) {
  const { t } = useTranslation("common");
  const nav = useNavigate();
  const inv = useInvalidate();
  const { mutateAsync: deleteGroup, isPending } = useWrite("DeleteUserGroup", {
    onSuccess: (_, { id }) => {
      inv(["ListUserGroups"], ["GetUserGroup", { user_group: id }]);
      notifications.show({
        message: t("deletedUserGroup", { name: group.name }),
        color: "green",
      });
      nav("/settings");
    },
  });

  return (
    <ConfirmModal
      title={
        <Trans t={t} i18nKey="confirmDelete" components={{ b: <b /> }} />
      }
      confirmButtonContent={t("delete")}
      icon={<ICONS.Delete size="1rem" />}
      onConfirm={async () => {
        const id = group._id?.$oid;
        if (id) await deleteGroup({ id });
      }}
      confirmText={group.name}
      loading={isPending}
      targetProps={targetProps}
      targetNoIcon={targetNoIcon}
      confirmProps={{ variant: "filled", color: "red" }}
    >
      {children ?? t("delete")}
    </ConfirmModal>
  );
}
