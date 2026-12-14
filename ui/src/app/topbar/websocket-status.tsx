import { useWebsocketConnected, useWebsocketReconnect } from "@/lib/socket";
import { ActionIcon, Box, HoverCard, Text } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Circle } from "lucide-react";
import { hexColorByIntention } from "mogh_ui";
import { useTranslation } from "react-i18next";

export default function WebsocketStatus() {
  const { t } = useTranslation("nav");
  const connected = useWebsocketConnected();
  const reconnect = useWebsocketReconnect();
  const onClick = () => {
    reconnect();
    notifications.show({
      message: connected
        ? t("topbar.triggeredReconnect")
        : t("topbar.triggeredConnect"),
      color: "blue",
    });
  };
  const intention = connected ? "Good" : "Critical";
  const color = hexColorByIntention(intention);

  const Target = (
    <ActionIcon variant="subtle" onClick={onClick} size="xl">
      <Circle
        size="1.2rem"
        color={color}
        fill={color}
        style={{ transition: "all 300ms ease" }}
      />
    </ActionIcon>
  );

  return (
    <>
      {/* The hovercard can open unexpectedly on mobile so is hidden */}
      <Box hiddenFrom="sm">{Target}</Box>
      <Box visibleFrom="sm">
        <HoverCard offset={16}>
          <HoverCard.Target>{Target}</HoverCard.Target>
          <HoverCard.Dropdown>
            <Text>{t("topbar.websocketStatus")}</Text>
            <Text c="dimmed" fz="sm">
              {t("topbar.clickToReconnect")}
            </Text>
          </HoverCard.Dropdown>
        </HoverCard>
      </Box>
    </>
  );
}
