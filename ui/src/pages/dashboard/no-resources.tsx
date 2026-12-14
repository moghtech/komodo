import { useNoResources, useUser } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { Group, Text } from "@mantine/core";
import { useTranslation } from "react-i18next";

export default function DashboardNoResources() {
  const { t } = useTranslation("dashboard");
  const noResources = useNoResources();
  const user = useUser().data!;
  return (
    noResources && (
      <Group gap="sm" opacity={0.6}>
        <ICONS.Alert size="1rem" />
        <Text fz="lg">
          {t("noResourcesPrefix")}{" "}
          {user.admin ? t("noResourcesAdmin") : t("noResourcesUser")}
        </Text>
      </Group>
    )
  );
}
