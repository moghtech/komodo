import { InfoCard } from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { useTranslation } from "react-i18next";
import { fmtRateBytes } from "mogh_ui";

export default function ServerNetworkUsage({
  stats,
}: {
  stats: Types.SystemStats | undefined;
}) {
  const { t } = useTranslation("resources");
  return (
    <InfoCard
      title={t("networkUsage")}
      w={{ base: "100%", lg: 300 }}
      gap="xs"
    >
      <Stack gap="0">
        <Group justify="space-between">
          <Text>{t("ingress")}</Text>
          <Text>{fmtRateBytes(stats?.network_ingress_bytes ?? 0)}</Text>
        </Group>
        <Group justify="space-between">
          <Text>{t("egress")}</Text>
          <Text>{fmtRateBytes(stats?.network_egress_bytes ?? 0)}</Text>
        </Group>
      </Stack>
    </InfoCard>
  );
}
