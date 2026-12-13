import { batchPermissionNeeded, batchPermissionRefusal } from "@/lib/batch";
import { readQueryOptions, useIsAuthenticated, useUser } from "@/lib/hooks";
import { UsableResource } from "@/resources";
import {
  SyncCommitPreviewLine,
  useSyncCommitPreviews,
} from "@/resources/sync/commit-preview";
import {
  SyncRunPreviewLine,
  useSyncRunPreviews,
} from "@/resources/sync/run-preview";
import { Text } from "@mantine/core";
import { useQueries } from "@tanstack/react-query";
import { Types } from "komodo_client";
import { ReactNode } from "react";

export interface BatchPreview {
  /** What shows under each selected resource, by its name. */
  lines: Record<string, ReactNode>;
  /** The selected resources Core would refuse the request on. */
  refused: string[];
  /** Confirming isn't possible: a resource is refused, or one isn't
   * known yet. */
  blocked: boolean;
}

/**
 * Why Core would refuse `request` on each of these resources (by name)
 * for the user's permission on it, as [batchPermissionNeeded] says.
 * Nothing is asked for an admin. `loading` until each is known.
 */
function usePermissionRefusals(
  type: UsableResource,
  names: string[] | undefined,
  request: string | undefined,
) {
  const admin = useUser().data?.admin;
  const authenticated = useIsAuthenticated();
  const permissions = useQueries({
    queries: (admin === false ? (names ?? []) : []).map((name) =>
      readQueryOptions(
        "GetPermission",
        // Core takes the name for the id here, as the requests of the
        // batch do.
        { target: { type, id: name } },
        authenticated,
      ),
    ),
  });
  const refusals: Record<string, string | undefined> = {};
  if (!names || !request || admin) return { refusals, loading: false };
  // The user isn't known yet.
  if (admin === undefined) return { refusals, loading: true };
  const needed = batchPermissionNeeded(request);
  let loading = false;
  names.forEach((name, i) => {
    const { data, isError } = permissions[i] ?? {};
    const permission = data as
      Types.PermissionLevelAndSpecifics | Types.PermissionLevel | undefined;
    if (permission === undefined) {
      // Not answered (eg. the resource is gone): Core's refusal of the
      // request tells.
      if (!isError) loading = true;
      return;
    }
    refusals[name] = batchPermissionRefusal(
      typeof permission === "string" ? permission : permission.level,
      needed,
    );
  });
  return { refusals, loading };
}

function PreviewLine({ c, children }: { c: string; children: ReactNode }) {
  return (
    <Text fz="sm" c={c}>
      {children}
    </Text>
  );
}

/**
 * What the batch dialog tells about each selected resource (by name)
 * before `request` is confirmed, and whether it can be. The menu
 * offers every request for every selection, and Core refused the ones
 * it doesn't allow one by one, each with a toast which didn't name its
 * resource: a resource the user lacks the permission on (Write to
 * delete or commit, Execute otherwise), and for a Resource Sync what
 * its run or commit would do (resources/sync). A refused resource
 * blocks the confirm until it is deselected.
 */
export function useBatchPreview(
  type: UsableResource,
  request: string | undefined,
  selected: string[],
): BatchPreview {
  const names = request ? selected : undefined;
  const { refusals, loading } = usePermissionRefusals(type, names, request);
  const sync = type === "ResourceSync";
  // Each sync's pending changes, and a sync whose files declare
  // nothing refused, like its own Execute button.
  const runs = useSyncRunPreviews(
    sync && request === "RunSync" ? names : undefined,
  );
  const commits = useSyncCommitPreviews(
    sync && request === "CommitSync" ? names : undefined,
  );

  const lines: Record<string, ReactNode> = {};
  const refused: string[] = [];
  let unknown = loading;
  for (const name of names ?? []) {
    const refusal = refusals[name];
    if (refusal) {
      lines[name] = <PreviewLine c="red">{refusal}</PreviewLine>;
      refused.push(name);
    } else if (runs) {
      const preview = runs.previews[name];
      lines[name] = <SyncRunPreviewLine preview={preview} />;
      if (!preview) unknown = true;
      else if (preview.refused) refused.push(name);
    } else if (commits) {
      const preview = commits[name];
      lines[name] = <SyncCommitPreviewLine preview={preview} />;
      if (!preview) unknown = true;
      else if (preview.refused) refused.push(name);
    }
  }
  return { lines, refused, blocked: unknown || refused.length > 0 };
}
