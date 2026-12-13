import { Page } from "mogh_ui";
import {
  useDashboardPreferences,
  useSetTitle,
  useTagsFilter,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Group } from "@mantine/core";
import DashboardRecents from "./recents";
import ExportToml from "@/components/export-toml";
import ServerShowStats from "@/resources/server/show-stats";
import ShowTables from "./show-tables";
import DashboardTables from "./tables";
import DashboardActiveResources from "./active";
import { useTranslation } from "react-i18next";

export default function Dashboard() {
  const { t } = useTranslation("dashboard");
  const { preferences } = useDashboardPreferences();
  const tags = useTagsFilter();
  useSetTitle(undefined);
  return (
    <Page
      aboveTitle={<DashboardActiveResources />}
      title={t("title")}
      icon={ICONS.Dashboard}
      oppositeTitle={
        <Group w={{ base: "100%", xs: "fit-content" }}>
          <ShowTables />
          <ServerShowStats />
          <ExportToml tags={preferences.showTables ? tags : undefined} />
        </Group>
      }
    >
      {preferences.showTables ? <DashboardTables /> : <DashboardRecents />}
    </Page>
  );
}
