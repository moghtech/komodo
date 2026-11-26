import { useRead } from "@/lib/hooks";
import { SyncCommitPreview, syncCommitPreview } from "@/lib/sync";
import { Text } from "@mantine/core";

/**
 * What committing to each of these syncs (by name) would do, for the
 * batch "Commit Sync": the batch sent it to every selected sync, and
 * Core refused the ones not in managed mode with a toast which didn't
 * say which. A sync's preview is undefined until it is known.
 */
export function useSyncCommitPreviews(names: string[] | undefined) {
  const { data: syncs } = useRead(
    "ListFullResourceSyncs",
    // As the Run Sync preview reads them (run-preview.tsx).
    { query: { names: names ?? [] }, limit: names?.length },
    { enabled: !!names?.length },
  );
  if (!names) return undefined;
  const previews: Record<string, SyncCommitPreview | undefined> = {};
  for (const sync of syncs ?? []) {
    previews[sync.name] = syncCommitPreview(sync);
  }
  return previews;
}

export function SyncCommitPreviewLine({
  preview,
}: {
  preview: SyncCommitPreview | undefined;
}) {
  if (!preview) {
    return (
      <Text fz="sm" c="dimmed">
        Loading pending changes...
      </Text>
    );
  }
  if (preview.refused) {
    return (
      <Text fz="sm" c="red">
        {preview.refused}
      </Text>
    );
  }
  if (preview.first) {
    return (
      <Text fz="sm" c="blue">
        First commit: writes the resources it includes
      </Text>
    );
  }
  if (!preview.changes) {
    return (
      <Text fz="sm" c="dimmed">
        No pending changes
      </Text>
    );
  }
  return (
    <Text fz="sm" c="blue">
      {preview.changes} {preview.changes === 1 ? "change" : "changes"} to commit
    </Text>
  );
}
