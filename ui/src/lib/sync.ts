// What running a Resource Sync would do, for the checks before it
// runs. Core runs a sync from its files: a sync which deletes
// unmatched resources (`delete`, or `managed`, which implies it) and
// whose files declare nothing deletes every resource (and variable /
// user group) it includes.
//
// No `@/` imports: `node --test src/lib/sync.test.mjs` loads this
// file directly.

import type { Types } from "komodo_client";

/** Checks file contents empty, not including whitespace / comments */
export function fileContentsEmpty(contents?: string) {
  if (!contents) return true;
  return (
    contents
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.length !== 0 && !line.startsWith("#")).length === 0
  );
}

/**
 * Whether a sync's files declare nothing: there are none, or each is
 * empty, whitespace or comments only (eg. `# moved to the infra repo`).
 */
export function syncFilesDeclareNothing(
  files: { contents: string }[] | undefined,
) {
  return (
    !files?.length || files.every(({ contents }) => fileContentsEmpty(contents))
  );
}

/**
 * Whether Core refuses the delete pass of `sync`: it deletes unmatched
 * resources (`delete`, or `managed`), its files declare nothing, and it
 * isn't allowed to delete everything it includes then
 * (`allow_empty_delete`). Its pending error says why.
 */
export function emptyDeleteRefused(sync: Types.ResourceSync) {
  const deletesUnmatched = !!sync.config?.delete || !!sync.config?.managed;
  return (
    deletesUnmatched &&
    !sync.config?.allow_empty_delete &&
    !!sync.info?.remote_contents &&
    syncFilesDeclareNothing(sync.info.remote_contents)
  );
}

export interface SyncRunPreview {
  creates: number;
  updates: number;
  /** Resources, variables and user groups. */
  deletes: number;
  deploys: number;
  /** Why the sync must not run from the UI, if so. */
  refused?: string;
}

/** What running a sync does, from its pending changes (as refreshed). */
export function syncRunPreview(sync: Types.ResourceSync): SyncRunPreview {
  const diffs: Types.DiffData[] = [
    ...(sync.info?.resource_updates?.map((update) => update.data) ?? []),
    ...(sync.info?.variable_updates ?? []),
    ...(sync.info?.user_group_updates ?? []),
  ];
  const count = (type: Types.DiffData["type"]) =>
    diffs.filter((diff) => diff.type === type).length;
  const deletesUnmatched = !!sync.config?.delete || !!sync.config?.managed;
  return {
    creates: count("Create"),
    updates: count("Update"),
    deletes: count("Delete"),
    deploys: sync.info?.pending_deploys?.length ?? 0,
    refused:
      deletesUnmatched && syncFilesDeclareNothing(sync.info?.remote_contents)
        ? sync.config?.allow_empty_delete
          ? "Its files declare nothing, and it is allowed to delete everything it includes: run it on its own."
          : "Its files declare nothing, and it deletes unmatched resources: Core refuses to delete then (set 'allow_empty_delete' to delete everything it includes)."
        : undefined,
  };
}
