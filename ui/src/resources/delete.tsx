import { useNavigate } from "react-router-dom";
import { Trans, useTranslation } from "react-i18next";
import { UsableResource } from ".";
import { usePermissions, useRead, useWrite } from "@/lib/hooks";
import { usableResourceGetParams, usableResourcePath } from "@/lib/utils";
import { ConfirmModal } from "mogh_ui";
import { ICONS } from "@/lib/icons";

export default function DeleteResource({
  type,
  id,
}: {
  type: UsableResource;
  id: string;
}) {
  const { t } = useTranslation("common");
  const nav = useNavigate();
  const { canWrite } = usePermissions({ type, id });
  const resource = useRead(
    `Get${type}`,
    usableResourceGetParams(type, id),
  ).data;
  const { mutateAsync, isPending } = useWrite(`Delete${type}`, {
    onSuccess: () => nav(`/${usableResourcePath(type)}`),
  });

  if (!resource || !canWrite) return null;

  return (
    <ConfirmModal
      title={
        <Trans t={t} i18nKey="confirmDelete" components={{ b: <b /> }} />
      }
      confirmButtonContent={t("delete")}
      icon={<ICONS.Delete size="1rem" />}
      targetNoIcon
      targetProps={{ w: "fit", px: "xs" }}
      confirmText={resource.name}
      onConfirm={() => mutateAsync({ id })}
      loading={isPending}
      confirmProps={{ variant: "filled", color: "red" }}
    >
      <ICONS.Delete size="1.3rem" />
    </ConfirmModal>
  );
}
