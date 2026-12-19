import { useRead } from "@/lib/hooks";
import { getUpdateQuery } from "@/lib/utils";
import UpdateLog from "@/components/update-log";
import { Section } from "mogh_ui";
import { Group, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";

export default function ActionLastRun({ id }: { id: string }) {
  const updates = useRead("ListUpdates", {
    query: {
      ...getUpdateQuery({ type: "Action", id }, undefined),
      operation: "RunAction",
    },
  }).data?.updates;

  // Core writes a run's output when it ends: a run in progress has none
  // yet, so the last finished one is shown (it showed "Never run").
  const running =
    !!updates?.[0] && updates[0].status !== Types.UpdateStatus.Complete;
  const finished = updates?.find(
    (update) => update.status === Types.UpdateStatus.Complete,
  );

  const full_update = useRead(
    "GetUpdate",
    { id: finished?.id ?? "" },
    { enabled: !!finished?.id },
  ).data;

  const log = full_update?.logs.find((log) => log.stage === "Execute Action");
  // A run which failed before its script ran has no output, its errors
  // tell why.
  const errors =
    full_update && !log ? full_update.logs.filter((log) => log.stderr) : [];

  return (
    <Stack>
      {running && (
        <Text c="dimmed">
          A run is in progress: its output shows here when it ends.
        </Text>
      )}
      {log?.stdout && (
        <Stack className="bordered-light" p="lg" bdrs="md">
          <Group gap="xs">
            <Text>Last run:</Text>
            <Text c="Good">Stdout</Text>
          </Group>
          <UpdateLog log={log.stdout} />
        </Stack>
      )}
      {log?.stderr && (
        <Stack className="bordered-light" p="lg" bdrs="md">
          <Group gap="xs">
            <Text>Last run:</Text>
            <Text c="Critical">Stderr</Text>
          </Group>
          <UpdateLog log={log.stderr} />
        </Stack>
      )}
      {log && !log.stdout && !log.stderr && (
        <Section withBorder>
          <Text c="dimmed">Last run: no output</Text>
        </Section>
      )}
      {errors.map((error, i) => (
        <Stack key={i} className="bordered-light" p="lg" bdrs="md">
          <Group gap="xs">
            <Text>Last run failed before running:</Text>
            <Text c="Critical">{error.stage}</Text>
          </Group>
          <UpdateLog log={error.stderr} />
        </Stack>
      ))}
      {updates && !finished && !running && (
        <Section withBorder>
          <Text c="Neutral">Never run</Text>
        </Section>
      )}
    </Stack>
  );
}
