import { BATCH_NOT_FOUND, batchNotFound } from "@/lib/batch";
import {
  readQueryOptions,
  useIsAuthenticated,
  useRead,
  useUser,
} from "@/lib/hooks";
import { SyncRunPreview, syncFilesHidden, syncRunPreview } from "@/lib/sync";
import { Group, Text } from "@mantine/core";
import { useTranslation } from "react-i18next";
import { useQueries } from "@tanstack/react-query";
import { Types } from "komodo_client";

/**
 * What running each of these syncs (by name) would do, for the batch
 * "Run Sync": the batch ran them without the pending view or the
 * Execute guard. `blocked` until each is known, and when any is
 * refused (also one Core no longer lists, [batchNotFound]).
 */
export function useSyncRunPreviews(names: string[] | undefined) {
  const admin = useUser().data?.admin;
  const authenticated = useIsAuthenticated();
  const { data: syncs } = useRead(
    "ListFullResourceSyncs",
    // Every selected one (the default page holds 50).
    { query: { names: names ?? [] }, limit: names?.length },
    { enabled: !!names?.length },
  );
  // Core hides the files of a sync from a user who may run it but not
  // read them, and the checks must not take that for files declaring
  // nothing (lib/sync.ts): each one's permission tells (an admin reads
  // every one).
  const permissions = useQueries({
    queries: (admin === false ? (syncs ?? []) : []).map((sync) =>
      readQueryOptions(
        "GetPermission",
        { target: { type: "ResourceSync", id: sync._id?.$oid ?? "" } },
        authenticated,
      ),
    ),
  });
  if (!names) return undefined;
  const previews: Record<string, SyncRunPreview | undefined> = {};
  (syncs ?? []).forEach((sync, i) => {
    let filesHidden = false;
    if (!admin) {
      const permission = permissions[i]?.data as
        | Types.PermissionLevelAndSpecifics
        | Types.PermissionLevel
        | undefined;
      // Not known yet: blocked, like a sync whose changes aren't.
      if (permission === undefined) return;
      filesHidden =
        typeof permission === "string"
          ? syncFilesHidden(permission, [])
          : syncFilesHidden(permission.level, permission.specific);
    }
    previews[sync.name] = syncRunPreview(sync, filesHidden);
  });
  // Deleted or renamed since selected: refused for Deselect to drop it,
  // it would wait for its changes forever.
  for (const name of batchNotFound(
    names,
    syncs?.map((sync) => sync.name),
  )) {
    previews[name] = {
      creates: 0,
      updates: 0,
      deletes: 0,
      deploys: 0,
      refused: BATCH_NOT_FOUND,
    };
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
  const { t } = useTranslation("resources");
  if (!preview) {
    return (
      <Text fz="sm" c="dimmed">
        {t("loadingPendingChanges")}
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
        {t("noPendingChanges")}
      </Text>
    );
  }
  return (
    <Group gap="sm" fz="sm">
      {!!creates && <Text c="green">{t("toCreate", { count: creates })}</Text>}
      {!!updates && <Text c="blue">{t("toUpdate", { count: updates })}</Text>}
      {!!deletes && <Text c="red">{t("toDelete", { count: deletes })}</Text>}
      {!!deploys && <Text c="yellow">{t("toDeploy", { count: deploys })}</Text>}
    </Group>
  );
}
