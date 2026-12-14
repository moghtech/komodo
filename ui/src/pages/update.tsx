import UpdateDetails from "@/components/updates/details";
import { useRead, useSetTitle } from "@/lib/hooks";
import { PageGuard } from "mogh_ui";
import { useTranslation } from "react-i18next";
import { useParams } from "react-router-dom";

export default function Update() {
  const { t } = useTranslation("updates");
  useSetTitle(t("update"));
  const id = useParams().id as string;
  const { data: update, isPending } = useRead(
    "GetUpdate",
    { id },
    { refetchInterval: 10_000 },
  );

  return (
    <PageGuard
      isPending={isPending}
      error={!update ? t("notFound") : undefined}
    >
      <UpdateDetails updateId={id} />
    </PageGuard>
  );
}
