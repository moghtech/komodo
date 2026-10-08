import { useInvalidate, useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmModal } from "mogh_ui";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";
import { useNavigate } from "react-router-dom";

export default function DeleteUserGroup({ group }: { group: Types.UserGroup }) {
  const nav = useNavigate();
  const inv = useInvalidate();
  const { mutateAsync: deleteGroup, isPending } = useWrite("DeleteUserGroup", {
    onSuccess: (_, { id }) => {
      inv(["ListUserGroups"], ["GetUserGroup", { user_group: id }]);
      notifications.show({
        message: `Deleted User Group ${group.name}`,
        color: "green",
      });
      nav("/settings");
    },
  });

  return (
    <ConfirmModal
      icon={<ICONS.Delete size="1rem" />}
      onConfirm={async () => {
        const id = group._id?.$oid;
        if (id) await deleteGroup({ id });
      }}
      confirmText={group.name}
      loading={isPending}
      confirmProps={{ variant: "filled", color: "red" }}
    >
      Delete
    </ConfirmModal>
  );
}
