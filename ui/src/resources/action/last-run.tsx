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

  // Core writes the output of a run in progress as it runs, so the
  // latest run is shown, followed until it ends.
  const running =
    !!updates?.[0] && updates[0].status !== Types.UpdateStatus.Complete;
  const shown = updates?.[0];
  const label = running ? "Running:" : "Last run:";

  // Each message about the Update invalidates it (lib/socket.tsx).
  const full_update = useRead(
    "GetUpdate",
    { id: shown?.id ?? "" },
    { enabled: !!shown?.id },
  ).data;

  const log = full_update?.logs.find((log) => log.stage === "Execute Action");
  // A run which failed before its script ran has no output, its errors
  // tell why.
  const errors =
    full_update && !log && !running
      ? full_update.logs.filter((log) => log.stderr)
      : [];

  return (
    <Stack>
      {running && !log && <Text c="dimmed">A run is in progress.</Text>}
      {log?.stdout && (
        <Stack className="bordered-light" p="lg" bdrs="md">
          <Group gap="xs">
            <Text>{label}</Text>
            <Text c="Good">Stdout</Text>
          </Group>
          <UpdateLog log={log.stdout} follow={running} />
        </Stack>
      )}
      {log?.stderr && (
        <Stack className="bordered-light" p="lg" bdrs="md">
          <Group gap="xs">
            <Text>{label}</Text>
            <Text c="Critical">Stderr</Text>
          </Group>
          <UpdateLog log={log.stderr} follow={running} />
        </Stack>
      )}
      {log && !log.stdout && !log.stderr && (
        <Section withBorder>
          <Text c="dimmed">{label} no output</Text>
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
      {updates && !shown && (
        <Section withBorder>
          <Text c="Neutral">Never run</Text>
        </Section>
      )}
    </Stack>
  );
}
