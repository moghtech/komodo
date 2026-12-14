import AlertDetails from "@/components/alerts/details";
import { useRead, useSetTitle } from "@/lib/hooks";
import { PageGuard } from "mogh_ui";
import { useTranslation } from "react-i18next";
import { useParams } from "react-router-dom";

export default function Alert() {
  const { t } = useTranslation("alerts");
  useSetTitle(t("alert"));
  const id = useParams().id as string;
  const { data: alert, isPending } = useRead("GetAlert", { id });

  return (
    <PageGuard
      isPending={isPending}
      error={!alert ? t("notFound") : undefined}
    >
      <AlertDetails alertId={id} />
    </PageGuard>
  );
}
