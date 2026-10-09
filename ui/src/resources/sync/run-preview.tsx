import { useRead } from "@/lib/hooks";
import { SyncRunPreview, syncRunPreview } from "@/lib/sync";
import { Group, Text } from "@mantine/core";

/**
 * What running each of these syncs (by name) would do, for the batch
 * "Run Sync": the batch ran them without the pending view or the
 * Execute guard. `blocked` until each is known, and when any is
 * refused.
 */
export function useSyncRunPreviews(names: string[] | undefined) {
  const { data: syncs } = useRead(
    "ListFullResourceSyncs",
    // Every selected one (the default page holds 50).
    { query: { names: names ?? [] }, limit: names?.length },
    { enabled: !!names?.length },
  );
  if (!names) return undefined;
  const previews: Record<string, SyncRunPreview | undefined> = {};
  for (const sync of syncs ?? []) {
    previews[sync.name] = syncRunPreview(sync);
  }
  const refused = names.filter((name) => previews[name]?.refused);
  return {
    previews,
    refused,
    // Also while a sync's changes aren't known.
    blocked: names.some((name) => !previews[name] || previews[name].refused),
  };
}

export function SyncRunPreviewLine({
  preview,
}: {
  preview: SyncRunPreview | undefined;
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
  const { creates, updates, deletes, deploys } = preview;
  if (!creates && !updates && !deletes && !deploys) {
    return (
      <Text fz="sm" c="dimmed">
        No pending changes
      </Text>
    );
  }
  return (
    <Group gap="sm" fz="sm">
      {!!creates && <Text c="green">{creates} to create</Text>}
      {!!updates && <Text c="blue">{updates} to update</Text>}
      {!!deletes && <Text c="red">{deletes} to delete</Text>}
      {!!deploys && <Text c="yellow">{deploys} to deploy</Text>}
    </Group>
  );
}
