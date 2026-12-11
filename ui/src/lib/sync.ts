// What running a Resource Sync would do, for the checks before it
// runs. Core runs a sync from its files: a sync which deletes
// unmatched resources (`delete`, or `managed`, which implies it) and
// whose files declare nothing deletes every resource (and variable /
// user group) it includes.
//
// A user without Write or Inspect on a Sync may still run it (Execute),
// but Core removes its file contents (and their read errors) from
// GetResourceSync / ListFullResourceSyncs for that user: `remote_contents`
// is `[]` then, which reads as "the files declare nothing". With the
// files hidden ([syncFilesHidden]) the client side checks are skipped,
// and Core's own answer decides: the pending error of its refresh, and
// RunSync refusing the delete pass (it runs the rest).
//
// No `@/` imports: `node --test src/lib/sync.test.mjs` loads this
// file directly.

import type { Types } from "komodo_client";

/**
 * Whether Core hides the sync files from a user with this permission
 * on the Sync (no Write, no Inspect). An admin's permission is Write.
 */
export function syncFilesHidden(
  level: Types.PermissionLevel | undefined,
  specific: Types.SpecificPermission[] | undefined,
) {
  return (
    (level as string | undefined) !== "Write" &&
    !(specific as string[] | undefined)?.includes("Inspect")
  );
}

/** This does NOT include pending deploys, which are only for Execute direction. */
export function resourceSyncNoChanges(sync: Types.ResourceSync) {
  return (
    (sync.info?.resource_updates?.length ?? 0) === 0 &&
    (sync.info?.variable_updates?.length ?? 0) === 0 &&
    (sync.info?.user_group_updates?.length ?? 0) === 0
  );
}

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
 * (`allow_empty_delete`). Its pending error says why. Not known here
 * with the files hidden (`filesHidden`).
 */
export function emptyDeleteRefused(
  sync: Types.ResourceSync,
  filesHidden = false,
) {
  const deletesUnmatched = !!sync.config?.delete || !!sync.config?.managed;
  return (
    !filesHidden &&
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

/**
 * What the Execute view of a sync shows: "refused" in place of the
 * button ([emptyDeleteRefused]), "none" (nothing to run), or the
 * button ("execute").
 */
export function syncExecuteView(
  sync: Types.ResourceSync,
  filesHidden = false,
): "refused" | "none" | "execute" {
  // Files which declare nothing would make a deleting sync delete
  // everything it includes: Core refuses its delete pass, and its
  // pending error says why, shown in place of the button. Allowed to
  // delete everything (`allow_empty_delete`), the button runs it.
  if (emptyDeleteRefused(sync, filesHidden)) return "refused";
  if (
    (resourceSyncNoChanges(sync) && !sync.info?.pending_deploys?.length) ||
    !sync.info?.remote_contents
  ) {
    return "none";
  }
  // Without deletes, files which declare nothing change nothing.
  if (
    !filesHidden &&
    syncFilesDeclareNothing(sync.info.remote_contents) &&
    !sync.config?.allow_empty_delete
  ) {
    return "none";
  }
  return "execute";
}

/**
 * What running a sync does, from its pending changes (as refreshed).
 * With the files hidden (`filesHidden`) nothing is refused here.
 */
export function syncRunPreview(
  sync: Types.ResourceSync,
  filesHidden = false,
): SyncRunPreview {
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
      !filesHidden &&
      deletesUnmatched &&
      syncFilesDeclareNothing(sync.info?.remote_contents)
        ? sync.config?.allow_empty_delete
          ? "Its files declare nothing, and it is allowed to delete everything it includes: run it on its own."
          : "Its files declare nothing, and it deletes unmatched resources: Core refuses to delete then (set 'allow_empty_delete' to delete everything it includes)."
        : undefined,
  };
}

export interface SyncCommitPreview {
  /** The pending changes (of resources, variables and user groups)
   * the commit writes into the file. */
  changes: number;
  /** A fresh sync taking its first commit: it writes everything the
   * sync includes. */
  first: boolean;
  /** Why the commit is refused, if so: by Core, or here when the
   * pending changes couldn't be computed. */
  refused?: string;
}

/** `Path::extension` of Rust, for the last resource path segment. */
function pathExtension(path: string) {
  const name = path.split("/").filter(Boolean).pop() ?? "";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1) : undefined;
}

/**
 * What committing to a sync does (CommitSync writes the resources it
 * includes, as they are now, to its file), and why Core refuses it, as
 * its `commit_resource_path` does: a sync not in managed mode (unless
 * it is a fresh one defined in the UI, no source and its contents
 * declaring nothing, which takes its first commit), and a files on
 * host / git sync whose first resource path isn't a `.toml` file. Also
 * refused here: a sync whose last refresh failed, see below. Read from
 * the config as a user with Write gets it: Core asks Write for the
 * commit first, and masks the contents for the others.
 */
export function syncCommitPreview(sync: Types.ResourceSync): SyncCommitPreview {
  const config = sync.config;
  const fileBased =
    !!config?.files_on_host || !!config?.repo || !!config?.linked_repo;
  const first = !fileBased && fileContentsEmpty(config?.file_contents);
  const changes =
    (sync.info?.resource_updates?.length ?? 0) +
    (sync.info?.variable_updates?.length ?? 0) +
    (sync.info?.user_group_updates?.length ?? 0);
  // A refresh which failed (files which can't be read or parsed, or a
  // deleting sync whose files declare nothing) stores why in
  // `pending_error` and empties the change lists, so `changes` reads 0
  // while Core commits all the same: it rewrites the file with every
  // resource the sync includes, over what it couldn't read. The Sync's
  // own page offers no commit then. A fresh sync's first commit is that
  // rewrite on purpose: its contents declare nothing, which is the
  // refresh's error for a managed one.
  const refreshFailed =
    !!sync.info?.pending_error || !!sync.info?.remote_errors?.length;
  const refused = () => {
    if (!config?.managed && !first) {
      return "It isn't in managed mode, so Core refuses to commit to it (enable 'Managed' on the sync).";
    }
    if (fileBased) {
      const path = config?.resource_path?.[0];
      if (!path) return "It has no resource path to commit to.";
      if (pathExtension(path) !== "toml") {
        return "Its first resource path isn't a '.toml' file, so Core refuses to commit to it.";
      }
    }
    if (refreshFailed && !first) {
      return "Its pending changes couldn't be read (see its page): a commit would rewrite its file with the resources it includes.";
    }
    return undefined;
  };
  return { changes, first, refused: refused() };
}

/**
 * What the Commit view of a sync's page shows, from its
 * [syncCommitPreview], the rules the batch Commit Sync tells too:
 * "none" with nothing to commit (a fresh sync's first commit aside),
 * "refused" for a commit Core would refuse (the reason in place of the
 * button, eg. a first resource path which isn't a `.toml` file), else
 * the button: "first" for a fresh sync's first commit, "commit" for
 * the others, which take the typed name confirm.
 */
export function syncCommitView({
  changes,
  first,
  refused,
}: SyncCommitPreview): "none" | "refused" | "first" | "commit" {
  if (!first && !changes) return "none";
  if (refused) return "refused";
  return first ? "first" : "commit";
}
