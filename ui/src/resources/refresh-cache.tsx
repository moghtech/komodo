import {
  useInvalidate,
  useListItem,
  usePermissions,
  useWrite,
} from "@/lib/hooks";
import { ICONS } from "@/lib/icons";
import { ActionIcon } from "@mantine/core";
import { notifications } from "@mantine/notifications";
import { Types } from "komodo_client";

/** The resources whose header has a "Refresh", and its request. */
const REFRESH_REQUESTS = {
  Stack: "RefreshStackCache",
  Build: "RefreshBuildCache",
} as const;

/**
 * The header's "Refresh" of a Stack / Build whose files come from the
 * host or a repo: Core reads them again now. Not shown for files
 * defined in the UI (nothing to read) or without Execute. (The Stack
 * and Build headers each had a copy.)
 */
export default function RefreshCacheButton({
  type,
  id,
}: {
  type: keyof typeof REFRESH_REQUESTS;
  id: string;
}) {
  const inv = useInvalidate();
  const info = useListItem(type, id)?.info as
    | { files_on_host?: boolean; linked_repo?: string; repo?: string }
    | undefined;
  const { canExecute } = usePermissions({ type, id });
  const { mutate, isPending } = useWrite(
    REFRESH_REQUESTS[type] as Types.WriteRequest["type"],
    {
      onSuccess: () => {
        if (type === "Stack") {
          inv(["ListStacks"], ["GetStack", { stack: id }]);
        } else {
          inv(["ListBuilds"], ["GetBuild", { build: id }]);
        }
        notifications.show({ message: "Refreshed source file contents" });
      },
    },
  );

  if (
    !canExecute ||
    // Don't show for UI defined, doesn't do anything
    (!info?.files_on_host && !info?.linked_repo && !info?.repo)
  )
    return null;

  return (
    <ActionIcon
      aria-label="Refresh"
      onClick={() =>
        mutate(type === "Stack" ? { stack: id } : { build: id })
      }
      loading={isPending}
    >
      <ICONS.Refresh size="1rem" />
    </ActionIcon>
  );
}
