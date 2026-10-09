import { useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ActionIcon, Box, Center, Menu } from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import AlertList from "@/components/alerts/list";
import { Types } from "komodo_client";
import { timelengthMs } from "@/lib/timelength";

const QUERY: Types.ListAlerts["query"] = { resolved: false };

/**
 * How often the open alerts are fetched. Core opens and closes them
 * in its monitoring loop, every `monitoring_interval` (15 s by
 * default): polling more often fetches the same answer. An
 * execution's alerts come sooner, its completion message refetches
 * them (lib/socket.tsx). Kept within 3 s (the old rate) and 1 min,
 * for the alerts of Core's other loops.
 */
function alertsPollMs(monitoringInterval: string | undefined) {
  const interval = timelengthMs(monitoringInterval) ?? 15_000;
  return Math.min(Math.max(interval, 3_000), 60_000);
}

export default function TopbarAlerts() {
  const [opened, { open, close }] = useDisclosure();
  const monitoringInterval = useRead("GetCoreInfo", {}).data
    ?.monitoring_interval;
  // The one open alerts query: the dropdown's list shares it.
  const alerts = useRead(
    "ListAlerts",
    { query: QUERY },
    { refetchInterval: alertsPollMs(monitoringInterval) },
  ).data;

  if (!alerts?.alerts.length) {
    return null;
  }

  return (
    <Menu
      opened={opened}
      position="bottom"
      offset={16}
      onOpen={open}
      onClose={close}
    >
      <Menu.Target>
        <ActionIcon size="xl" variant="subtle">
          <Center pos="relative">
            <ICONS.Alert size="1.3rem" />
            <Box
              bg="red"
              c="white"
              px="0.3rem"
              py="0.1rem"
              fz="xs"
              pos="absolute"
              top="-8px"
              right="-6px"
              bdrs="md"
            >
              {alerts.alerts.length}
            </Box>
          </Center>
        </ActionIcon>
      </Menu.Target>
      <Menu.Dropdown>
        <AlertList
          query={QUERY}
          showAllLink="/alerts"
          onAlertClick={close}
          mah="min(500px, calc(100vh - 90px))"
          w={{ base: "92vw", md: 500, xl3: 600 }}
          large
        />
      </Menu.Dropdown>
    </Menu>
  );
}
