import { useSettingsView } from "@/lib/hooks";
import {
  ActionIcon,
  Divider,
  Group,
  Kbd,
  Modal,
  SimpleGrid,
  Text,
} from "@mantine/core";
import { useDisclosure } from "@mantine/hooks";
import { Keyboard } from "lucide-react";
import { useShiftKeyListener } from "mogh_ui";
import { useNavigate } from "react-router-dom";
import { useTranslation } from "react-i18next";

export default function KeyboardShortcuts() {
  const { t } = useTranslation("nav");
  const [opened, { open, close }] = useDisclosure();
  const nav = useNavigate();
  const [, setSettingsView] = useSettingsView();

  useShiftKeyListener("H", () => nav("/"));
  useShiftKeyListener("G", () => nav("/servers"));
  useShiftKeyListener("Z", () => nav("/stacks"));
  useShiftKeyListener("D", () => nav("/deployments"));
  useShiftKeyListener("B", () => nav("/builds"));
  useShiftKeyListener("R", () => nav("/repos"));
  useShiftKeyListener("P", () => nav("/procedures"));
  useShiftKeyListener("X", () => nav("/terminals"));
  // Shift + C clears the filter tags (`TagsFilter`).
  useShiftKeyListener("E", () => nav("/schedules"));
  useShiftKeyListener("V", () => {
    setSettingsView("Variables");
    nav("/settings");
  });

  return (
    <>
      <Modal
        opened={opened}
        onClose={close}
        title={<Text size="xl">{t("shortcuts.title")}</Text>}
        size="lg"
      >
        <SimpleGrid cols={2} p="md" bg="accent.1">
          <KeyboardShortcut
            label={t("shortcuts.save")}
            keys={["Meta", "Enter"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.new")}
            keys={["Shift", "N"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goHome")}
            keys={["Shift", "H"]}
          />

          <KeyboardShortcut
            label={t("shortcuts.goToServers")}
            keys={["Shift", "G"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToStacks")}
            keys={["Shift", "Z"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToDeployments")}
            keys={["Shift", "D"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToBuilds")}
            keys={["Shift", "B"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToRepos")}
            keys={["Shift", "R"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToProcedures")}
            keys={["Shift", "P"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToVariables")}
            keys={["Shift", "V"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToTerminals")}
            keys={["Shift", "X"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.goToSchedules")}
            keys={["Shift", "E"]}
          />

          <KeyboardShortcut
            label={t("shortcuts.search")}
            keys={["Shift", "S"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.addFilterTag")}
            keys={["Shift", "T"]}
          />
          <KeyboardShortcut
            label={t("shortcuts.clearFilterTags")}
            keys={["Shift", "C"]}
            divider={false}
          />
        </SimpleGrid>
      </Modal>

      <ActionIcon
        size="xl"
        variant="subtle"
        c="inherit"
        visibleFrom="lg"
        onClick={open}
      >
        <Keyboard size="1.3rem" />
      </ActionIcon>
    </>
  );
}

function KeyboardShortcut({
  label,
  keys,
  divider = true,
}: {
  label: string;
  keys: string[];
  divider?: boolean;
}) {
  return (
    <>
      <Text>{label}</Text>
      <Group gap="xs">
        {keys.map((key) => (
          <Kbd key={key}>{key}</Kbd>
        ))}
      </Group>

      {divider && <Divider style={{ gridColumn: "1 / -1" }} />}
    </>
  );
}
