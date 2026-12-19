import { useRead } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { CopyButton, ShowHideButton } from "mogh_ui";
import { Button, Center, Group, Loader, Stack, Text } from "@mantine/core";
import { Types } from "komodo_client";
import { useState } from "react";

export default function JoinSwarmCommands({
  id,
  close,
}: {
  id: string;
  close: () => void;
}) {
  const nodes = useRead("ListSwarmNodes", { swarm: id });
  const addr = nodes.data?.find(
    (node) => node.State === Types.NodeState.READY && node.ManagerAddr,
  )?.ManagerAddr;
  const inspect = useRead("InspectSwarm", { swarm: id });
  const tokens = inspect.data?.JoinTokens;
  // Why there are no commands to show, once loaded.
  const missing = inspect.isError
    ? "Failed to inspect the Swarm."
    : nodes.isError
      ? "Failed to list the Swarm nodes."
      : inspect.data && !tokens
        ? "The join commands need Write permission on the Swarm."
        : nodes.data && !addr
          ? "There is no ready manager node to join through."
          : undefined;
  // The join tokens are credentials (a manager token joins a node as
  // a manager): hidden until shown, and never in a tooltip.
  const [show, setShow] = useState(false);
  const command = (token: string | undefined, shown: boolean) =>
    `docker swarm join --token ${shown ? token : "*".repeat(12)} ${addr}`;

  return (
    <Stack>
      <Group justify="space-between">
        <Text c="dimmed">
          Copy a command below and run it on the target host to join the swarm.
        </Text>
        <ShowHideButton show={show} setShow={setShow} />
      </Group>

      {addr && tokens ? (
        <>
          {(
            [
              ["As Manager", tokens.Manager],
              ["As Worker", tokens.Worker],
            ] as const
          ).map(([label, token]) => (
            <Group key={label} justify="space-between" gap="sm">
              <Text>{label}</Text>
              <Group gap="sm" wrap="nowrap">
                <Text
                  ff="monospace"
                  className="text-ellipsis accent-hover-light bordered-heavy"
                  bdrs="md"
                  px="md"
                  py="0.4rem"
                  w={600}
                  maw="70vw"
                >
                  {command(token, show)}
                </Text>
                <CopyButton
                  content={command(token, true)}
                  label={`join command (${label.toLowerCase()})`}
                />
              </Group>
            </Group>
          ))}
        </>
      ) : missing ? (
        <Text c="red">{missing}</Text>
      ) : (
        <Center>
          <Loader size="md" />
        </Center>
      )}

      <Group justify="end">
        <Button leftSection={<ICONS.Check size="1rem" />} onClick={close}>
          Close
        </Button>
      </Group>
    </Stack>
  );
}
