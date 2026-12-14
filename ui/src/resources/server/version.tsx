import { serverVersionMismatch } from "@/lib/server-version";
import { useRead } from "@/lib/hooks";
import { useServer } from ".";
import { Group, HoverCard, Text } from "@mantine/core";
import { Trans, useTranslation } from "react-i18next";
import { ICONS } from "@/lib/icons";
import { Types } from "komodo_client";
import { hexColorByIntention } from "mogh_ui";

export default function ServerVersion({ id }: { id: string }) {
  const { t } = useTranslation(["common", "resources"]);
  const coreVersion = useRead("GetVersion", {}).data?.version;
  const server = useServer(id);
  const serverVersion = server?.info.version;
  const mismatch = serverVersionMismatch(coreVersion, serverVersion);

  return (
    <HoverCard width={300} position="bottom-start">
      <HoverCard.Target>
        {/* Focusable: the card also opens on keyboard focus. */}
        <Group gap="xs" wrap="nowrap" tabIndex={0}>
          {!serverVersion ? (
            <ICONS.Alert size="1rem" color={hexColorByIntention("Unknown")} />
          ) : mismatch ? (
            <ICONS.Alert size="1rem" color={hexColorByIntention("Critical")} />
          ) : (
            <ICONS.Check size="1rem" color={hexColorByIntention("Good")} />
          )}
          <Text style={{ textWrap: "nowrap" }}>
            {serverVersion ?? t("common:unknown")}
          </Text>
        </Group>
      </HoverCard.Target>
      <HoverCard.Dropdown>
        {server?.info.state === Types.ServerState.Disabled ? (
          <Trans
            t={t}
            i18nKey="resources:serverVersionDisabled"
            components={{ b: <b /> }}
          />
        ) : !serverVersion ? (
          <Trans
            t={t}
            i18nKey="resources:peripheryVersionUnknown"
            components={{ b: <b /> }}
          />
        ) : mismatch ? (
          <Trans
            t={t}
            i18nKey="resources:peripheryVersionMismatch"
            values={{ version: coreVersion }}
            components={{ b: <b /> }}
          />
        ) : (
          <Trans
            t={t}
            i18nKey="resources:peripheryVersionMatch"
            components={{ b: <b /> }}
          />
        )}
      </HoverCard.Dropdown>
    </HoverCard>
  );
}
