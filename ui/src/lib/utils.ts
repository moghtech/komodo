import { UsableResource } from "@/resources";
import { Types } from "komodo_client";
import sanitizeHtml from "sanitize-html";
import ConvertAnsiToHtml from "ansi-to-html";
import { RowSelectionState } from "@tanstack/react-table";
import { Crumb } from "mogh_ui";
import { CSSProperties, ReactNode } from "react";

export const EXECUTION_ACTION_STATE_REQUERY_MS = 500;

export function versionIsNone(version?: Types.Version) {
  if (!version) return true;
  return version.major === 0 && version.minor === 0 && version.patch === 0;
}

export function levelToNumber(level: Types.PermissionLevel | undefined) {
  switch (level) {
    case undefined:
      return 0;
    case Types.PermissionLevel.None:
      return 0;
    case Types.PermissionLevel.Read:
      return 1;
    case Types.PermissionLevel.Execute:
      return 2;
    case Types.PermissionLevel.Write:
      return 3;
  }
}

export function levelSortingFn(
  a: Types.PermissionLevel | undefined,
  b: Types.PermissionLevel | undefined,
) {
  const al = levelToNumber(a);
  const bl = levelToNumber(b);
  const dif = al - bl;
  return dif === 0 ? 0 : dif / Math.abs(dif);
}

export function hasMinimumPermissions(
  permission: Types.PermissionLevelAndSpecifics | undefined,
  greater_than: Types.PermissionLevel,
  specific?: Types.SpecificPermission[],
) {
  if (!permission) return false;
  if (levelToNumber(permission.level) < levelToNumber(greater_than))
    return false;
  if (!specific) return true;
  for (const s of specific) {
    if (!permission.specific.includes(s)) {
      return false;
    }
  }
  return true;
}

/**
 * Returns true if the search term is shorthand for the given resource type keyword,
 * eg. term 'cont' matches keyword 'containers'. This lets searches like 'cont my-name'
 * scope to containers matching 'my-name'. Requires at least 3 characters so short
 * terms like 'on' are still used to search by name.
 */
export function termMatchesTypeKeyword(keyword: string, term: string) {
  return term.length >= 3 && keyword.startsWith(term);
}

export function usableResourcePath(resource: UsableResource) {
  if (resource === "ResourceSync") return "resource-syncs";
  return `${resource.toLowerCase()}s`;
}

export function usableResourceExecuteKey(resource: UsableResource) {
  if (resource === "ResourceSync") return "sync";
  return `${resource.toLowerCase()}`;
}

/** The `Get<Type>` params of a resource, eg. `{ server: id }`. */
export function usableResourceGetParams(
  type: UsableResource,
  id: string,
): Extract<Types.ReadRequest, { type: `Get${UsableResource}` }>["params"] {
  switch (type) {
    case "Server":
      return { server: id };
    case "Swarm":
      return { swarm: id };
    case "Stack":
      return { stack: id };
    case "Deployment":
      return { deployment: id };
    case "Build":
      return { build: id };
    case "Repo":
      return { repo: id };
    case "Procedure":
      return { procedure: id };
    case "Action":
      return { action: id };
    case "Builder":
      return { builder: id };
    case "Alerter":
      return { alerter: id };
    case "ResourceSync":
      return { sync: id };
  }
}

export function sanitizeOnlySpan(log: string) {
  return sanitizeHtml(log, {
    allowedTags: ["span"],
    allowedAttributes: {
      span: ["style"],
    },
  });
}

const convert_ansi = new ConvertAnsiToHtml();

/**
 * Converts the ansi colors in an Update log to html.
 * sanitizes incoming log first for any eg. script tags.
 * @param log incoming log string
 */
export function updateLogToHtml(log: string) {
  if (!log) return "No log.";
  return convert_ansi.toHtml(sanitizeOnlySpan(log));
}

export function getUpdateQuery(target: Types.ResourceTarget, buildId?: string) {
  if (buildId) {
    return {
      $or: [
        {
          "target.type": target.type,
          "target.id": target.id,
        },
        {
          "target.type": "Build",
          "target.id": buildId,
          operation: {
            $in: [Types.Operation.RunBuild, Types.Operation.CancelBuild],
          },
        },
      ],
    };
  } else {
    return {
      "target.type": target.type,
      "target.id": target.id,
    };
  }
}

/** This does NOT include pending deploys, which are only for Execute direction. */
export function resourceSyncNoChanges(sync: Types.ResourceSync) {
  return (
    (sync.info?.resource_updates?.length ?? 0) === 0 &&
    (sync.info?.variable_updates?.length ?? 0) === 0 &&
    (sync.info?.user_group_updates?.length ?? 0) === 0
  );
}

export function extractRegistryDomain(image_name: string) {
  if (!image_name) return "docker.io";
  const maybe_domain = image_name.split("/")[0];
  if (maybe_domain.includes(".")) {
    return maybe_domain;
  } else {
    return "docker.io";
  }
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

export function resourceTargetFromTerminalTarget(
  target: Types.TerminalTarget,
): Types.ResourceTarget {
  switch (target.type) {
    case "Server":
      return { type: "Server", id: target.params.server! };
    case "Container":
      return { type: "Server", id: target.params.server };
    case "Stack":
      return { type: "Stack", id: target.params.stack };
    case "Deployment":
      return { type: "Deployment", id: target.params.deployment };
  }
}

export function terminalLink({
  target,
  name,
}: {
  target: Types.TerminalTarget;
  name: string;
}) {
  switch (target.type) {
    case "Server":
      return `/servers/${target.params.server}/terminal/${name}`;
    case "Container":
      return `/servers/${target.params.server}/container/${target.params.container}/terminal/${name}`;
    case "Stack":
      return `/stacks/${target.params.stack}/service/${target.params.service}/terminal/${name}`;
    case "Deployment":
      return `/deployments/${target.params.deployment}/terminal/${name}`;
  }
}

export function listsEqual(a: string[], b: string[]) {
  for (const aa of a) {
    if (!b.includes(aa)) {
      return false;
    }
  }
  for (const bb of b) {
    if (!a.includes(bb)) {
      return false;
    }
  }
  return true;
}

export function setSelectedStateHandler(
  state: React.SetStateAction<RowSelectionState>,
  selectionState: RowSelectionState,
  setSelectedList: (list: string[]) => void,
) {
  switch (typeof state) {
    case "function":
      setSelectedList(
        Object.entries(state(selectionState))
          .filter((item) => item[1])
          .map((item) => item[0]),
      );
      break;
    case "object":
      setSelectedList(
        Object.entries(state)
          .filter((item) => item[1])
          .map((item) => item[0]),
      );
      break;
  }
}

export function parseVersion(version: string): Types.Version {
  const [major, minor, patch] = version
    // In case of 'v2.0.0' fmt
    .replaceAll("v", "")
    .split(".")
    .map(Number);
  return {
    major,
    minor,
    patch,
  };
}

/** Crumb linking to the list page for a resource type, eg. `Servers` -> /servers */
export function resourceTypeCrumb(type: UsableResource): Crumb {
  const name = type === "ResourceSync" ? "Resource Sync" : type;
  return { label: `${name}s`, to: `/${usableResourcePath(type)}` };
}

/** The localStorage keys of unsaved config drafts / file edits. */
const DRAFT_KEY = /-(update-v\d+|edits?(-v\d+)?)$/;

/** The prefix of the keys of the drafts of a user ([userDraftKey]). */
const USER_DRAFT_PREFIX = "user-";

/**
 * The localStorage key of an unsaved draft (`useLocalDraft`), under the
 * user it belongs to: drafts must never show for another user of the
 * same browser, however the user changed (a session which expired and
 * someone else signing in, another account added, ...).
 */
export function userDraftKey(userId: string | undefined, key: string) {
  return `${USER_DRAFT_PREFIX}${userId ?? ""}/${key}`;
}

/**
 * Unsaved config drafts / file edits are kept in localStorage under
 * resource keyed names. Clear them on logout / account switch so they
 * never carry over to another user of the same browser.
 *
 * `unscopedOnly` clears only the drafts stored by earlier versions, under
 * keys which don't tell whose they are.
 */
export function clearLocalDrafts({ unscopedOnly = false } = {}) {
  try {
    const keys: string[] = [];
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (
        key &&
        DRAFT_KEY.test(key) &&
        !(unscopedOnly && key.startsWith(USER_DRAFT_PREFIX))
      ) {
        keys.push(key);
      }
    }
    keys.forEach((key) => localStorage.removeItem(key));
  } catch {
    // storage unavailable
  }
}

/**
 * Whether the user can log in with a password, either as a Local user
 * or through a password linked to a user from a login provider.
 * The password (hash) itself is always sanitized away by Core.
 */
export function userPasswordSet(user: Types.User) {
  if (user.config.type === "Local" && user.config.data.password) {
    return true;
  }
  const linked = user.linked_logins?.Local;
  return linked?.type === "Local" && !!linked.data.password;
}

/**
 * The users avatar from their primary login provider, falling back
 * to any other linked provider with one. Matches `User::avatar` in Core.
 */
export function userAvatar(user: Types.User | undefined) {
  if (!user) return undefined;
  const logins = user.external_logins ?? [];
  const config = user.config;
  const primary =
    config.type === "External"
      ? logins.find((login) => login.provider_id === config.data.provider_id)
      : undefined;
  return (
    primary?.avatar_url || logins.find((login) => login.avatar_url)?.avatar_url
  );
}

/** Running, or Unhealthy (running, but failing its healthcheck). */
export function deploymentIsUp(state?: Types.DeploymentState) {
  return (
    state === Types.DeploymentState.Running ||
    state === Types.DeploymentState.Unhealthy
  );
}

/** Running, or Unhealthy (containers failing healthchecks, mixed, or missing). */
export function stackIsUp(state?: Types.StackState) {
  return (
    state === Types.StackState.Running || state === Types.StackState.Unhealthy
  );
}

/**
 * Styles for MultiSelect / TagsInput which keep the selected pills on a
 * single horizontally scrolling row (scrollbar hidden) instead of wrapping
 * and growing the input, with a fixed width search field. Pair with `maw`
 * on the component to cap the total width.
 */
export function multiSelectStyles(
  inputWidth = 160,
): Record<"pillsList" | "pill" | "inputField", CSSProperties> {
  return {
    pillsList: {
      flexWrap: "nowrap",
      overflowX: "auto",
      scrollbarWidth: "none",
    },
    pill: { flexShrink: 0 },
    inputField: { width: inputWidth },
  };
}

/**
 * Config group `fields` which only render something (eg. the webhook
 * urls), under names which aren't config fields. `Config` renders a
 * field function under any name, the `fields` type only has the config
 * fields: spread these into it.
 */
export function renderOnlyFields(fields: { [name: string]: () => ReactNode }) {
  return fields;
}
