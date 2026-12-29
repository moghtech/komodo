import { useWrite } from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ConfirmModal } from "mogh_ui";
import { Box, Text, Tooltip } from "@mantine/core";
import { notifications } from "@mantine/notifications";

/**
 * Deletes every terminal on every Server the user can open terminals
 * on (Periphery's DeleteAllTerminals on each), whatever the page shows.
 * It sent the tag filter remembered from the resource pages, which this
 * page neither shows nor applies, and ignored the search: what it
 * deleted matched neither the list nor its label. Now it sends no
 * filter, says so, and is disabled while a search narrows the list.
 */
export default function BatchDeleteAllTerminals({
  refetch,
  noTerminals,
  searching,
}: {
  refetch: () => void;
  noTerminals: boolean;
  /** A search narrows the list, so "all" isn't what is shown. */
  searching: boolean;
}) {
  const { mutateAsync, isPending } = useWrite("BatchDeleteAllTerminals", {
    onSuccess: () => {
      refetch();
      notifications.show({ message: "Deleted All Terminals" });
    },
  });
  const button = (
    <ConfirmModal
      title="Delete All Terminals"
      icon={<ICONS.Delete size="1rem" />}
      onConfirm={() => mutateAsync({})}
      disabled={noTerminals || searching}
      loading={isPending}
      targetProps={{ w: 160 }}
      confirmProps={{ variant: "filled", color: "red" }}
      additional={
        <Text>
          This deletes every terminal on every Server, including the ones
          other users opened.
        </Text>
      }
    >
      Delete All
    </ConfirmModal>
  );
  if (!searching) return button;
  return (
    // A disabled button gets no pointer events: the tooltip goes on a
    // wrapper.
    <Tooltip label="Clear the search first: this deletes every terminal, not only the ones shown.">
      <Box>{button}</Box>
    </Tooltip>
  );
}
