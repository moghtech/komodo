import {
  useExecute,
  useInvalidate,
  useInvalidateActionStateAfter,
  usePermissions,
  useRead,
  useWrite,
} from "@/lib/hooks";
import { Button, Loader, Stack, Text } from "@mantine/core";
import { ICONS } from "@/lib/icons";
import { ConfirmButton } from "mogh_ui";
import { useFullResourceSync } from ".";
import { useResourceSyncTabsView } from "./hooks";
import { resourceSyncNoChanges } from "@/lib/utils";
import {
  fileContentsEmpty,
  syncExecuteView,
  syncFilesHidden,
} from "@/lib/sync";
import { sanitizeOnlySpan } from "@/lib/log-html";
import ConfirmModalWithDisable from "@/components/confirm-modal-with-disable";

export function RefreshSync({ id }: { id: string }) {
  const inv = useInvalidate();
  const { mutate, isPending } = useWrite("RefreshResourceSyncPending", {
    onSuccess: () => inv(["GetResourceSync"], ["ListResourceSyncs"]),
  });
  const pending = isPending;
  return (
    <Button
      justify="space-between"
      w={190}
      rightSection={
        pending ? (
          <Loader color="white" size="1rem" />
        ) : (
          <ICONS.Refresh size="1rem" />
        )
      }
      onClick={() => mutate({ sync: id })}
      disabled={pending}
    >
      Refresh
    </Button>
  );
}

export function ExecuteSync({ id }: { id: string }) {
  const { mutateAsync: execute, isPending } = useExecute(
    "RunSync",
    useInvalidateActionStateAfter("GetResourceSyncActionState"),
  );
  const syncing = useRead(
    "GetResourceSyncActionState",
    { sync: id },
    { refetchInterval: 5_000 },
  ).data?.syncing;
  const sync = useFullResourceSync(id);
  // Core hides the files from a user who may run the sync but not read
  // them (Execute without Write or Inspect): their emptied list must not
  // read as "the files declare nothing" (see lib/sync.ts).
  const { level, specific } = usePermissions({ type: "ResourceSync", id });
  const filesHidden = syncFilesHidden(level, specific);
  const { view } = useResourceSyncTabsView(sync, filesHidden);

  if (view !== "Execute" || !sync) {
    return null;
  }

  // Files which declare nothing (empty, whitespace or comments only)
  // would make a deleting sync delete everything it includes: Core
  // refuses its delete pass, and its pending error says why, shown in
  // place of the button. Allowed to delete everything
  // (`allow_empty_delete`), the button runs it, after its confirm.
  const executeView = syncExecuteView(sync, filesHidden);
  if (executeView === "refused") {
    return <EmptyDeleteRefused error={sync.info?.pending_error} />;
  }
  if (executeView === "none") {
    return null;
  }

  const pending = isPending || syncing;

  return (
    <ConfirmModalWithDisable
      confirmText={sync.name}
      icon={<ICONS.Run size="1rem" />}
      onConfirm={() => execute({ sync: id })}
      disabled={pending}
      loading={pending}
    >
      Execute Sync
    </ConfirmModalWithDisable>
  );
}

/**
 * In place of "Execute Sync" for a sync whose delete pass Core refuses:
 * why (its pending error, once refreshed).
 */
function EmptyDeleteRefused({ error }: { error?: string }) {
  return (
    <Stack gap={4} maw={360}>
      <Button
        justify="space-between"
        w={190}
        rightSection={<ICONS.Run size="1rem" />}
        disabled
      >
        Execute Sync
      </Button>
      <Text
        c="red"
        fz="xs"
        lineClamp={5}
        dangerouslySetInnerHTML={{
          __html: sanitizeOnlySpan(
            error ||
              "The sync files declare nothing, so Core refuses to delete. Set 'Allow Deleting Everything' to delete everything this sync includes.",
          ),
        }}
      />
    </Stack>
  );
}

export function CommitSync({ id }: { id: string }) {
  const { mutateAsync: commit, isPending } = useWrite("CommitSync");
  const sync = useFullResourceSync(id);
  const { view } = useResourceSyncTabsView(sync);
  const { canWrite } = usePermissions({ type: "ResourceSync", id });

  if (view !== "Commit" || !canWrite || !sync) {
    return null;
  }

  const freshSync =
    !sync.config?.files_on_host &&
    fileContentsEmpty(sync.config?.file_contents) &&
    !sync.config?.repo &&
    !sync.config?.linked_repo;

  if (!freshSync && (!sync.config?.managed || resourceSyncNoChanges(sync))) {
    return null;
  }

  if (freshSync) {
    return (
      <ConfirmButton
        icon={<ICONS.Commit size="1rem" />}
        onClick={() => commit({ sync: id })}
        disabled={isPending}
        loading={isPending}
      >
        Commit Changes
      </ConfirmButton>
    );
  } else {
    return (
      <ConfirmModalWithDisable
        confirmText={sync.name}
        icon={<ICONS.Commit size="1rem" />}
        onConfirm={() => commit({ sync: id })}
        disabled={isPending}
        loading={isPending}
      >
        Commit Changes
      </ConfirmModalWithDisable>
    );
  }
}
