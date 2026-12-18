import { fmtVersion } from "@/lib/formatting";
import { useRead } from "@/lib/hooks";
import { versionIsNone } from "@/lib/utils";
import UpdateLog from "@/components/update-log";
import { ResourceComponents, UsableResource } from "@/resources";
import {
  ActionIcon,
  Button,
  Code,
  Drawer,
  Group,
  Stack,
  Text,
} from "@mantine/core";
import ErrorBoundary from "@/components/error-boundary";
import UserAvatar from "@/components/user-avatar";
import { ICONS } from "@/lib/icons";
import { Clock, Link2, SquarePen } from "lucide-react";
import {
  CopyButton,
  fmtDateWithMinutes,
  fmtDuration,
  fmtUpperCamelcase,
} from "mogh_ui";
import { Section } from "mogh_ui";
import { MonacoDiffEditor } from "mogh_ui";
import { LoadingScreen } from "mogh_ui";
import { atom, useAtom } from "jotai";
import { Types } from "komodo_client";
import LogDuration from "./log-duration";
import ResourceLink from "@/resources/link";
import { To, useLocation, useNavigate } from "react-router-dom";

const updateDetailsAtom = atom<string>();

/** There is one update details modal mounted, just change the target update id */
export function useUpdateDetails() {
  const [updateId, setUpdateId] = useAtom(updateDetailsAtom);
  return {
    updateId,
    open: (updateId: string) => setUpdateId(updateId),
    close: () => setUpdateId(undefined),
  };
}

export default function UpdateDetails({
  updateId: __updateId,
}: {
  updateId?: string;
}) {
  const { updateId: _updateId, close } = useUpdateDetails();
  const updateId = __updateId ?? _updateId;
  // https://github.com/remix-run/react-router/discussions/9788#discussioncomment-4604278
  const navTo = (useLocation().key === "default" ? "/" : -1) as To;
  const nav = useNavigate();
  const onClose = __updateId ? () => nav(navTo) : close;
  return (
    <Drawer
      opened={!!updateId}
      onClose={onClose}
      styles={{
        content: {
          flex: "none",
          width: 1400,
          maxWidth: "calc(100vw - 2rem)",
          height: "fit-content",
        },
      }}
      withCloseButton={false}
    >
      {/* The drawer is mounted outside the page's boundary: an
          update failing to render must not unmount the app. */}
      {updateId && (
        <ErrorBoundary
          label="this update"
          resetKey={updateId}
          actions={
            <Button variant="outline" onClick={onClose}>
              Close
            </Button>
          }
        >
          <UpdateDetailsContent
            id={updateId}
            close={onClose}
            // On the standalone page the link navigates on its own,
            // in drawer mode the drawer must be dismissed as well.
            onNavigate={__updateId ? undefined : close}
          />
        </ErrorBoundary>
      )}
    </Drawer>
  );
}

export function UpdateDetailsContent({
  id,
  close: __close,
  onNavigate,
}: {
  id: string;
  close?: () => void;
  onNavigate?: () => void;
}) {
  const { close: _close } = useUpdateDetails();
  const close = __close ?? _close;
  // Each message about this Update invalidates it (lib/socket.tsx).
  const { data: update } = useRead(
    "GetUpdate",
    { id },
    {
      // Live logs aren't sent over the websocket
      refetchInterval: ({ state }) =>
        state.data?.status === Types.UpdateStatus.InProgress ? 1000 : false,
    },
  );

  const enableFancyToml = useRead("GetCoreInfo", {}).data?.enable_fancy_toml;

  if (!update) {
    return <LoadingScreen mt="0" h="50vh" />;
  }

  const inProgress = update.status !== Types.UpdateStatus.Complete;
  // Keyed by stage and start, so a running command's log keeps its box
  // when the final logs, which may include more stages, arrive.
  const seen = new Map<string, number>();
  const logKeys = update.logs.map(({ stage, start_ts }) => {
    const key = `${stage}-${start_ts}`;
    const count = seen.get(key) ?? 0;
    seen.set(key, count + 1);
    return `${key}-${count}`;
  });

  const Components =
    update.target.type === "System"
      ? null
      : ResourceComponents[update.target.type];

  return (
    <Stack gap="xl" m="md">
      {/** HEADER */}
      <Group justify="space-between">
        <Text fz="h2">
          {fmtUpperCamelcase(update.operation)}{" "}
          {!versionIsNone(update.version) && fmtVersion(update.version)}
          {update.no_op && (
            <Text span c="dimmed" fz="h4">
              {" "}
              no-op
            </Text>
          )}
        </Text>
        <ActionIcon size="lg" variant="filled" color="red" onClick={close}>
          <ICONS.Clear size="1.3rem" />
        </ActionIcon>
      </Group>

      {/** DETAILS */}
      <Stack gap="sm">
        <UserAvatar userId={update.operator} iconSize="1.3rem" fz="md" />

        {/** RESOURCE / VERSION */}
        <Group>
          {Components ? (
            <ResourceLink
              type={update.target.type as UsableResource}
              id={update.target.id}
              onClick={onNavigate}
              fz="md"
            />
          ) : (
            <Group gap="xs" wrap="nowrap">
              <ICONS.Settings size="1rem" />
              System
            </Group>
          )}

          {update.version && (
            <Group gap="xs" wrap="nowrap">
              <ICONS.Version size="1rem" />
              {fmtVersion(update.version)}
            </Group>
          )}
        </Group>

        {/** DATE / DURATION / COPY LINK */}
        <Group>
          <Group gap="xs" wrap="nowrap">
            <ICONS.Calendar size="1rem" />
            {fmtDateWithMinutes(new Date(update.start_ts))}
          </Group>
          <Group gap="xs" wrap="nowrap">
            <Clock size="1rem" />
            {update.end_ts
              ? fmtDuration(update.start_ts, update.end_ts)
              : "ongoing"}
          </Group>
          <CopyButton
            content={`${location.origin}/updates/${update._id?.$oid}`}
            icon={<Link2 size="1rem" />}
            label="shareable link"
          />
        </Group>
      </Stack>

      <Stack>
        {/** CONFIG CHANGE DIFF */}
        {update.prev_toml && update.current_toml && (
          <Section
            title="Changes Made"
            titleFz="h3"
            icon={<SquarePen size="1.2rem" />}
            withBorder
          >
            <MonacoDiffEditor
              original={update.prev_toml}
              modified={update.current_toml}
              language="fancy_toml"
              enableFancyToml={enableFancyToml}
              readOnly
            />
          </Section>
        )}

        {/** LOGS */}
        {update?.logs.map((log, i) => (
          <Section
            key={logKeys[i]}
            title={log.stage}
            titleFz="h3"
            description={
              <Group c="dimmed" gap="xs">
                <Text>
                  Stage {i + 1} of {update.logs.length}
                </Text>
                <Text>|</Text>
                <LogDuration log={log} inProgress={inProgress} />
              </Group>
            }
            gap="xs"
            withBorder
          >
            {log.command && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">command</Text>
                <Code
                  fz="sm"
                  mah={500}
                  style={{
                    overflowY: "auto",
                  }}
                >
                  {log.command}
                </Code>
              </Stack>
            )}
            {log.stdout && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">stdout</Text>
                <UpdateLog log={log.stdout} follow={inProgress} />
              </Stack>
            )}
            {log.stderr && (
              <Stack className="bordered-light" bdrs="md" p="md">
                <Text fw="bold">stderr</Text>
                <UpdateLog log={log.stderr} follow={inProgress} />
              </Stack>
            )}
          </Section>
        ))}
      </Stack>
    </Stack>
  );
}
