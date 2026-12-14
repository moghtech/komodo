import { ActionIcon, Badge, Button, Group, Switch } from "@mantine/core";
import { Spotlight } from "@mantine/spotlight";
import { spotlight, spotlightStore, useOmniSearch } from "./hooks";
import { ICONS } from "@/lib/icons";
import { useShiftKeyListener } from "mogh_ui";
import classes from "./index.module.scss";
import { useLocalStorage } from "@mantine/hooks";
import { useState } from "react";
import { useTranslation } from "react-i18next";

/** The search icon which opens the omni search (small screens). */
export function OmniSearchIcon() {
  const { t } = useTranslation("nav");
  return (
    <ActionIcon
      variant="subtle"
      onClick={() => spotlight.open()}
      size="xl"
      aria-label={t("topbar.search")}
    >
      <ICONS.Search size="1.3rem" />
    </ActionIcon>
  );
}

/** The search button which opens the omni search (large screens). */
export function OmniSearchButton() {
  const { t } = useTranslation("nav");
  return (
    <Button
      justify="space-between"
      rightSection={
        <Badge color="accent.9" tt="lowercase" style={{ cursor: "pointer" }}>
          shift + s
        </Badge>
      }
      onClick={() => spotlight.open()}
      w={{ lg: 230, xl: 300, xl4: 400 }}
    >
      <Group>
        <ICONS.Search size="1rem" />
        {t("topbar.search")}
      </Group>
    </Button>
  );
}

/**
 * The omni search itself: mounted once, the buttons above open it.
 * Its Spotlight is a modal bound to the one store, so a second mount
 * was a second modal under the first, with its own queries and its
 * own first-result selection moving the visible one's.
 */
export default function OmniSearch() {
  const { t } = useTranslation(["nav", "common"]);
  const [opened, setOpened] = useState(false);
  const { search, setSearch, actions } = useOmniSearch(opened);
  useShiftKeyListener("S", () => spotlight.open());
  const [clearOnClose, setClearOnClose] = useLocalStorage({
    key: "omnisearch.clearOnClose",
    defaultValue: true,
  });
  return (
    <>
      <Spotlight.Root
        store={spotlightStore}
        query={search}
        onQueryChange={setSearch}
        clearQueryOnClose={clearOnClose}
        onSpotlightOpen={() => setOpened(true)}
        onSpotlightClose={() => setOpened(false)}
        styles={{ content: { borderRadius: "var(--mantine-radius-sm)" } }}
      >
        <Spotlight.Search
          leftSection={<ICONS.Search size="1.3rem" />}
          placeholder={t("nav:topbar.searchPlaceholder")}
        />
        <Group justify="flex-end" p="0.5rem 1rem">
          <Switch
            label={t("common:clearOnClose")}
            labelPosition="left"
            checked={clearOnClose}
            onChange={(e) => setClearOnClose(e.currentTarget.checked)}
          />
        </Group>
        <Spotlight.ActionsList>
          {actions.map((group) => (
            <Spotlight.ActionsGroup key={group.group} label={group.group}>
              {group.actions.map((action) => (
                <Spotlight.Action
                  key={action.id}
                  className={classes["spotlight-action"]}
                  {...action}
                />
              ))}
            </Spotlight.ActionsGroup>
          ))}
          {actions.length === 0 && (
            <Spotlight.Empty>{t("common:nothingFound")}</Spotlight.Empty>
          )}
        </Spotlight.ActionsList>
      </Spotlight.Root>
    </>
  );
}
