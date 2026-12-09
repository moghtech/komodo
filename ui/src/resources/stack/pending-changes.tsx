import { useStack } from ".";
import { Types } from "komodo_client";
import {
  ActionIcon,
  Box,
  Button,
  Group,
  HoverCard,
  Stack,
  Text,
} from "@mantine/core";
import { ArrowRight } from "lucide-react";
import { ICONS } from "@/lib/icons";
import { hexColorByIntention } from "mogh_ui";

export default function StackPendingChanges({
  id,
  small,
}: {
  id: string;
  small?: boolean;
}) {
  const info = useStack(id)?.info;

  if (!info?.pending_changes) {
    return null;
  }

  return (
    <Box>
      <HoverCard>
        <HoverCard.Target>
          {small ? (
            <ActionIcon
              variant="outline"
              bd={"1px solid " + hexColorByIntention("Neutral")}
              size="md"
            >
              <ICONS.PendingChanges size="1rem" />
            </ActionIcon>
          ) : (
            <Button
              variant="outline"
              bd={"1px solid " + hexColorByIntention("Neutral")}
              leftSection={<ICONS.PendingChanges size="1rem" />}
            >
              Pending Changes
            </Button>
          )}
        </HoverCard.Target>
        <HoverCard.Dropdown>
          <Changes services={info.services} />
        </HoverCard.Dropdown>
      </HoverCard>
    </Box>
  );
}

function Changes({ services }: { services: Types.StackServiceWithUpdate[] }) {
  // Latest images are not interpolated, so skip the ones using variables.
  const changed = services.filter(
    (s) => s.latest_image && !s.latest_image.includes("${"),
  );

  if (changed.length === 0) {
    return <Text>Files changed since the last deploy</Text>;
  }

  return (
    <Stack gap="0">
      {changed.map((s) => (
        <Group key={s.service} gap="xs">
          <Text c="dimmed">{s.service}</Text>
          <Text c="dimmed"> - </Text>
          <Text c="dimmed">{s.image}</Text>
          <ArrowRight size="0.9rem" />
          <Text>{s.latest_image}</Text>
        </Group>
      ))}
    </Stack>
  );
}
