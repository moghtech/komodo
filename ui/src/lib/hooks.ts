import { KOMODO_BASE_URL } from "@/main";
import { KomodoClient, MoghAuth, Types } from "komodo_client";
import {
  type ExecuteResponses,
  type ReadResponses,
  type WriteResponses,
} from "komodo_client";
import {
  QueryClient,
  UseMutationOptions,
  UseQueryOptions,
  keepPreviousData,
  useMutation,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import {
  Dispatch,
  SetStateAction,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { RowSelectionState } from "@tanstack/react-table";
import { atom, useAtom } from "jotai";
import { atomFamily } from "jotai-family";
import { atomWithHash } from "jotai-location";
import { useParams } from "react-router-dom";
import { UsableResource, RESOURCE_TARGETS } from "@/resources";
import {
  hasMinimumPermissions,
  resourceTargetFromTerminalTarget,
  setSelectedStateHandler,
  termMatchesTypeKeyword,
} from "@/lib/utils";
import { notifications } from "@mantine/notifications";
import { useDebounce } from "mogh_ui";
import { DockerResourceType } from "@/components/docker";

export function komodo_client() {
  return KomodoClient(KOMODO_BASE_URL, {
    type: "jwt",
    params: { jwt: MoghAuth.LOGIN_TOKENS!.jwt() },
  });
}

// ============== RESOLVER ==============

const USER_QUERY_KEY = ["GetUser"];

/**
 * A token Core has already rejected. Core counts every request which
 * fails auth against a per IP rate limit (5 attempts / 15 seconds by
 * default), so once a token comes back 401 the app has to stop sending
 * it, otherwise a user can end up rate limited out of the login.
 * Logging in clears this by storing a different token.
 */
let rejectedJwt: string | undefined = undefined;

/**
 * The app's only authenticated request while the stored token is
 * unproven. Every other authenticated query waits on it through
 * [useIsAuthenticated], so a token Core rejects (after an upgrade which
 * invalidates old JWTs, say) costs exactly one rejected request.
 */
export function useUser() {
  const jwt = MoghAuth.LOGIN_TOKENS!.jwt();

  return useQuery({
    queryKey: USER_QUERY_KEY,
    queryFn: () =>
      komodo_client()
        .getUser()
        .catch((e) => {
          // Latch before the error reaches the observer, so the
          // re-render it triggers already sees the query disabled.
          if ((e as { status?: number } | undefined)?.status === 401) {
            rejectedJwt = jwt;
          }
          throw e;
        }),
    refetchInterval: 30_000,
    enabled: !!jwt && jwt !== rejectedJwt,
  });
}

/**
 * Whether Core has confirmed the stored token, via the single request
 * [useUser] makes at the app root. Doesn't make a request of it's own
 * (`enabled: false`).
 */
export function useIsAuthenticated() {
  return (
    useQuery({
      queryKey: USER_QUERY_KEY,
      queryFn: () => komodo_client().getUser(),
      enabled: false,
    }).data !== undefined
  );
}

export function useUserInvalidate() {
  const qc = useQueryClient();
  return () => {
    qc.invalidateQueries({ queryKey: USER_QUERY_KEY });
  };
}

export function useRead<
  T extends Types.ReadRequest["type"],
  R extends Extract<Types.ReadRequest, { type: T }>,
  P extends R["params"],
  C extends Omit<
    UseQueryOptions<
      ReadResponses[R["type"]],
      unknown,
      ReadResponses[R["type"]],
      (T | P)[]
    >,
    "queryFn" | "queryKey"
  >,
>(type: T, params: P, config?: C) {
  const authenticated = useIsAuthenticated();
  return useQuery({
    ...config,
    queryKey: [type, params],
    queryFn: () => komodo_client().read<T, R>(type, params),
    // Always apply the auth guard, even if config passes `enabled`.
    enabled: authenticated && config?.enabled !== false,
  });
}

export function useInvalidate() {
  const qc = useQueryClient();
  return <
    Type extends Types.ReadRequest["type"],
    Params extends Extract<Types.ReadRequest, { type: Type }>["params"],
  >(
    ...keys: Array<[Type] | [Type, Params]>
  ) => keys.forEach((key) => qc.invalidateQueries({ queryKey: key }));
}

/**
 * Resource CRUD write types, split into operation + resource type.
 *
 * Kept as a literal (rather than derived from `RESOURCE_TARGETS`) to avoid
 * touching the circular `@/resources` import at module init.
 */
const RESOURCE_WRITE_REGEX =
  /^(Create|Update|Rename|Delete|Copy)(Swarm|Server|Stack|Deployment|Build|Repo|Procedure|Action|ResourceSync|Builder|Alerter)$/;

/** The param key each `Get<Resource>` read takes its id / name under. */
const GET_RESOURCE_PARAM: { [key in UsableResource]: string } = {
  Swarm: "swarm",
  Server: "server",
  Stack: "stack",
  Deployment: "deployment",
  Build: "build",
  Repo: "repo",
  Procedure: "procedure",
  Action: "action",
  ResourceSync: "sync",
  Builder: "builder",
  Alerter: "alerter",
};

function invalidateResourceReads(qc: QueryClient, resource: string) {
  for (const key of [
    `Get${resource}`,
    `List${resource}s`,
    `ListFull${resource}s`,
    `Get${resource}sSummary`,
  ]) {
    qc.invalidateQueries({ queryKey: [key] });
  }
}

/**
 * Resync the reads a successful write invalidates.
 *
 * `onUpdate` in [lib/socket] does this too when the resulting Update comes in
 * over the websocket, but a write must not *depend* on that: a dead or half
 * open socket would otherwise leave the page rendering the pre-write config,
 * with the local draft already cleared so nothing hints that it is stale.
 */
function resyncAfterWrite(
  qc: QueryClient,
  type: string,
  data: unknown,
  variables: unknown,
) {
  // Common meta (name / description / tags / template), targeted by ResourceTarget
  // rather than by a per-resource-type write.
  if (type === "UpdateResourceMeta") {
    const target = (variables as Types.UpdateResourceMeta | undefined)?.target;
    if (target && target.type !== "System") {
      invalidateResourceReads(qc, target.type);
      qc.invalidateQueries({ queryKey: ["ListTags"] });
    }
    return;
  }

  const match = RESOURCE_WRITE_REGEX.exec(type);
  if (!match) return;
  const [, operation, resource] = match;

  // `Update<Resource>` returns exactly the `Get<Resource>` response, so the
  // fresh config can go straight into the cache. This makes the config page
  // correct on the very next render after save, without waiting on a refetch.
  // Only `Update` - `Rename` returns an Update, and `Delete` returns the
  // resource it just removed.
  if (operation === "Update") {
    const id = (variables as { id?: string } | undefined)?.id;
    const param = GET_RESOURCE_PARAM[resource as UsableResource];
    if (id && param) {
      qc.setQueryData([`Get${resource}`, { [param]: id }], data);
    }
  }

  invalidateResourceReads(qc, resource);
}

export function useWrite<
  T extends Types.WriteRequest["type"],
  R extends Extract<Types.WriteRequest, { type: T }>,
  P extends R["params"],
  C extends Omit<
    UseMutationOptions<WriteResponses[R["type"]], unknown, P, unknown>,
    "mutationKey" | "mutationFn"
  >,
>(type: T, config?: C) {
  const qc = useQueryClient();
  return useMutation({
    ...config,
    mutationKey: [type],
    mutationFn: (params: P) => komodo_client().write<T, R>(type, params),
    onSuccess: (data, variables, ...args) => {
      resyncAfterWrite(qc, type, data, variables);
      (config?.onSuccess as any)?.(data, variables, ...args);
    },
    onError: (e: { result: { error?: string; trace?: string[] } }, ...args) => {
      console.log("Write error:", e);
      const msg = e.result.error ?? "Unknown error. See console.";
      const detail = e.result?.trace
        ?.map((msg) => msg[0].toUpperCase() + msg.slice(1))
        .join(" | ");
      let msg_log = msg ? msg[0].toUpperCase() + msg.slice(1) + " | " : "";
      if (detail) {
        msg_log += detail + " | ";
      }
      notifications.show({
        title: `Write request ${type} failed`,
        message: `${msg_log}See console for details`,
        color: "red",
      });
      config?.onError && config.onError(e, ...args);
    },
  });
}

export function useExecute<
  T extends Types.ExecuteRequest["type"],
  R extends Extract<Types.ExecuteRequest, { type: T }>,
  P extends R["params"],
  C extends Omit<
    UseMutationOptions<ExecuteResponses[T], unknown, P, unknown>,
    "mutationKey" | "mutationFn"
  >,
>(type: T, config?: C) {
  return useMutation({
    ...config,
    mutationKey: [type],
    mutationFn: (params: P) => komodo_client().execute<T, R>(type, params),
    onError: (e: { result: { error?: string; trace?: string[] } }, ...args) => {
      console.log("Execute error:", e);
      const msg = e.result.error ?? "Unknown error. See console.";
      const detail = e.result?.trace
        ?.map((msg) => msg[0].toUpperCase() + msg.slice(1))
        .join(" | ");
      let msg_log = msg ? msg[0].toUpperCase() + msg.slice(1) + " | " : "";
      if (detail) {
        msg_log += detail + " | ";
      }
      notifications.show({
        title: `Execute request ${type} failed`,
        message: `${msg_log}See console for details`,
        color: "red",
      });
      config?.onError && config.onError(e, ...args);
    },
  });
}

// ============== UTILITY ==============

export function atomWithStorage<T>(key: string, init: T) {
  let initial = init;
  try {
    const stored = localStorage.getItem(key);
    if (stored) initial = JSON.parse(stored);
  } catch {
    // Corrupt / inaccessible storage must not crash the app at module load.
  }
  const inner = atom(initial);
  return atom(
    (get) => get(inner),
    (get, set, update: SetStateAction<T>) => {
      const newValue =
        typeof update === "function"
          ? (update as (prev: T) => T)(get(inner))
          : update;
      set(inner, newValue);
      localStorage.setItem(key, JSON.stringify(newValue));
    },
  );
}

export function useDebouncedTermSearch(props?: {
  debounce?: number;
  onUpdate?: () => void;
  localStorageKey?: string;
}) {
  const { debounce = 200, onUpdate, localStorageKey } = props ?? {};
  // Plain state, optionally seeded from / persisted to localStorage
  // (JSON encoded, compatible with mantine's useLocalStorage format).
  // Keeps hook order fixed without touching storage for keyless callers.
  const [search, setSearch] = useState(() => {
    if (!localStorageKey) return "";
    try {
      const raw = localStorage.getItem(localStorageKey);
      if (raw === null) return "";
      try {
        const parsed = JSON.parse(raw);
        return typeof parsed === "string" ? parsed : "";
      } catch {
        return raw;
      }
    } catch {
      return "";
    }
  });
  useEffect(() => {
    if (!localStorageKey) return;
    try {
      localStorage.setItem(localStorageKey, JSON.stringify(search));
    } catch {
      // storage unavailable, keep working in memory
    }
  }, [localStorageKey, search]);
  const debouncedSearch = useDebounce(search, debounce);
  const onUpdateRef = useRef(onUpdate);
  onUpdateRef.current = onUpdate;
  const initialized = useRef(false);
  useEffect(() => {
    // Only fire on actual search changes, not on mount.
    if (initialized.current) {
      onUpdateRef.current?.();
    } else {
      initialized.current = true;
    }
  }, [debouncedSearch]);
  const terms = useMemo(() => {
    return debouncedSearch
      .toLowerCase()
      .split(" ")
      .map((term) => term.trim())
      .filter((term) => term);
  }, [debouncedSearch]);
  return {
    search,
    setSearch,
    terms,
  };
}

export function useResourceParamType() {
  const type = useParams().type;
  if (!type) return undefined;
  if (type === "resource-syncs") return "ResourceSync";
  return (type[0].toUpperCase() + type.slice(1, -1)) as UsableResource;
}

// ============== BATCHED LIST ITEM LOOKUP ==============

/**
 * All list item lookups mounting within the window (eg. the rows of a
 * rendering table) are combined into a single `List<Type>s` request.
 */
const LIST_ITEM_BATCH_MS = 10;

/** Matches the server side ObjectId parse used to split `query.names` into ids / names. */
const OBJECT_ID_REGEX = /^[0-9a-f]{24}$/i;

type ListItemBatch = {
  names: Set<string>;
  promise: Promise<Map<string, Types.ResourceListItem<unknown>>>;
};

const listItemBatches = new Map<string, ListItemBatch>();

function batchedListItemFetch(
  type: UsableResource,
  name: string,
): Promise<Types.ResourceListItem<unknown>[]> {
  // The server ANDs the id filter / name filter it extracts from
  // `query.names`, so id lookups must be batched separately from
  // name lookups to avoid empty intersections.
  const bucket = `${type}:${OBJECT_ID_REGEX.test(name) ? "id" : "name"}`;
  let batch = listItemBatches.get(bucket);
  if (!batch) {
    const names = new Set<string>();
    const promise = new Promise<Types.ResourceListItem<unknown>[]>(
      (resolve, reject) => {
        setTimeout(() => {
          listItemBatches.delete(bucket);
          komodo_client()
            .read(`List${type}s`, {
              query: { names: [...names] },
              // limit: 0 so large batches aren't truncated to the default page size
              limit: 0,
            })
            .then(resolve, reject);
        }, LIST_ITEM_BATCH_MS);
      },
    ).then((resources) => {
      const map = new Map<string, Types.ResourceListItem<unknown>>();
      for (const resource of resources) {
        map.set(resource.id, resource);
        map.set(resource.name, resource);
      }
      return map;
    });
    batch = { names, promise };
    listItemBatches.set(bucket, batch);
  }
  batch.names.add(name);
  return batch.promise.then((map) => {
    const resource = map.get(name);
    return resource ? [resource] : [];
  });
}

/**
 * The underlying query for [useListItem]. The query key mirrors the
 * plain `useRead("List<Type>s", { query: { names: [id] } })` call, so cache
 * entries are shared and `useInvalidate(["List<Type>s"])` style prefix
 * invalidations reach these too.
 *
 * Polls by default so state colors etc. stay current for passive
 * state changes (which don't come in over the update websocket).
 * The refetches re-batch, so this costs one small request
 * per resource type per interval. Pass `false` to disable.
 */
export function useListItemQuery(
  type: UsableResource,
  id: string | undefined,
  refetchInterval: number | false = 15_000,
) {
  const authenticated = useIsAuthenticated();
  return useQuery({
    queryKey: [`List${type}s`, { query: { names: id ? [id] : [] } }],
    queryFn: () => batchedListItemFetch(type, id!),
    enabled: authenticated && !!id,
    refetchInterval,
  });
}

/**
 * Look up a single resource list item by id (or name, with `useName`).
 * Concurrent lookups are transparently batched into a single
 * `List<Type>s` call per resource type, instead of a request per id.
 */
export function useListItem<T extends UsableResource>(
  type: T,
  id: string | undefined,
  useName?: boolean,
  refetchInterval?: number | false,
): ReadResponses[`List${T}s`][number] | undefined {
  const { data } = useListItemQuery(type, id, refetchInterval);
  return (data as Types.ResourceListItem<unknown>[] | undefined)?.find((r) =>
    useName ? r.name === id : r.id === id,
  ) as ReadResponses[`List${T}s`][number] | undefined;
}

export type ResourceMap = {
  [Resource in UsableResource]: Types.ResourceListItem<unknown>[] | undefined;
};

export function useAllResources(
  terms?: string[],
  limit?: number,
  refetchInterval?: number,
  enabled?: boolean,
): ResourceMap {
  return {
    Swarm: useRead(
      "ListSwarms",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("swarms", term),
          ),
        },
        limit,
      },
      {
        refetchInterval,
        enabled,
        // Keep the previous results visible while fetching after a search
        // change to prevent resource flashing.
        placeholderData: keepPreviousData,
      },
    ).data,
    Server: useRead(
      "ListServers",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("servers", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Stack: useRead(
      "ListStacks",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("stacks", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Deployment: useRead(
      "ListDeployments",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("deployments", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Build: useRead(
      "ListBuilds",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("builds", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Repo: useRead(
      "ListRepos",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("repos", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Procedure: useRead(
      "ListProcedures",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("procedures", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Action: useRead(
      "ListActions",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("actions", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Builder: useRead(
      "ListBuilders",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("builders", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    Alerter: useRead(
      "ListAlerters",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("alerters", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
    ResourceSync: useRead(
      "ListResourceSyncs",
      {
        query: {
          terms: terms?.filter(
            (term) => !termMatchesTypeKeyword("syncs", term),
          ),
        },
        limit,
      },
      { refetchInterval, enabled, placeholderData: keepPreviousData },
    ).data,
  };
}

// Returns true if Komodo has no resources.
export function useNoResources() {
  const resources = useAllResources();
  for (const target of RESOURCE_TARGETS) {
    if (resources[target] && resources[target].length) {
      return false;
    }
  }
  return true;
}

export function usePushRecentlyViewed({ type, id }: Types.ResourceTarget) {
  const userInvalidate = useUserInvalidate();

  const push = useWrite("PushRecentlyViewed", {
    onSuccess: userInvalidate,
  }).mutate;

  const exists = useListItem(type as UsableResource, id) ? true : false;

  useEffect(() => {
    exists && push({ resource: { type, id } });
  }, [exists, push, type, id]);

  return () => push({ resource: { type, id } });
}

export function useSetTitle(more?: string) {
  const info = useRead("GetCoreInfo", {}).data;
  const title = more ? `${more} | ${info?.title}` : info?.title;
  useEffect(() => {
    if (title) {
      document.title = title;
    }
  }, [title]);
}

const tagsAtom = atomWithStorage<string[]>("tags-v0", []);

export function useTags() {
  const [tags, setTags] = useAtom<string[]>(tagsAtom);

  const add_tag = (tag_id: string) => setTags([...tags, tag_id]);
  const remove_tag = (tag_id: string) =>
    setTags(tags.filter((id) => id !== tag_id));
  const toggle_tag = (tag_id: string) => {
    if (tags.includes(tag_id)) {
      remove_tag(tag_id);
    } else {
      add_tag(tag_id);
    }
  };
  const clear_tags = () => setTags([]);

  return {
    tags,
    add_tag,
    remove_tag,
    toggle_tag,
    clear_tags,
  };
}

export function useTagsFilter() {
  const [tags] = useAtom<string[]>(tagsAtom);
  return tags;
}

export type WebhookIntegration = "Github" | "Gitlab";
export type WebhookIntegrations = {
  [key: string]: WebhookIntegration;
};

const WEBHOOK_INTEGRATIONS_ATOM = atomWithStorage<WebhookIntegrations>(
  "webhook-integrations-v2",
  {},
);

export function useWebhookIntegrations() {
  const [integrations, setIntegrations] = useAtom<WebhookIntegrations>(
    WEBHOOK_INTEGRATIONS_ATOM,
  );
  return {
    integrations,
    setIntegration: (provider: string, integration: WebhookIntegration) =>
      setIntegrations({
        ...integrations,
        [provider]: integration,
      }),
    getIntegration: (provider: string) => {
      return integrations[provider]
        ? integrations[provider]
        : provider.includes("gitlab")
          ? "Gitlab"
          : "Github";
    },
  };
}

export type WebhookIdOrName = "Id" | "Name";

const WEBHOOK_ID_OR_NAME_ATOM = atomWithStorage<WebhookIdOrName>(
  "webhook-id-or-name-v1",
  "Id",
);

export function useWebhookIdOrName() {
  return useAtom<WebhookIdOrName>(WEBHOOK_ID_OR_NAME_ATOM);
}

const selectedResources = atomFamily((_: UsableResource) => atom<string[]>([]));
export function useSelectedResources(type: UsableResource) {
  return useAtom(selectedResources(type));
}

/** Controlled DataTable `selectOptions.state` backed by
 * the selected resources atom, so batch executions
 * (eg. Delete) can clear the table selection state. */
export function useResourceSelectionState(
  type: UsableResource,
): [RowSelectionState, Dispatch<SetStateAction<RowSelectionState>>] {
  const [selected, setSelected] = useSelectedResources(type);
  return useSelectionState(selected, setSelected);
}

const selectedDockerResources = atomFamily((_: DockerResourceType) =>
  atom<string[]>([]),
);
/** Holds list of `${server_id} ${resource_name}`
 * (concatenated with a space)
 */
export function useSelectedDockerResources(type: DockerResourceType) {
  return useAtom(selectedDockerResources(type));
}

/** Controlled DataTable `selectOptions.state` backed by
 * the selected docker resources atom, so batch executions
 * (eg. Delete) can clear the table selection state. */
export function useDockerSelectionState(
  type: DockerResourceType,
): [RowSelectionState, Dispatch<SetStateAction<RowSelectionState>>] {
  const [selected, setSelected] = useSelectedDockerResources(type);
  return useSelectionState(selected, setSelected);
}

function useSelectionState(
  selected: string[],
  setSelected: (list: string[]) => void,
): [RowSelectionState, Dispatch<SetStateAction<RowSelectionState>>] {
  const selectionState = useMemo(
    () =>
      selected.reduce((state, item) => {
        state[item] = true;
        return state;
      }, {} as RowSelectionState),
    [selected],
  );
  const setSelectionState = useCallback(
    (state: SetStateAction<RowSelectionState>) =>
      setSelectedStateHandler(state, selectionState, setSelected),
    [selectionState, setSelected],
  );
  // Stable tuple so it can be used in memo dependencies (eg. Containers page).
  return useMemo(
    () => [selectionState, setSelectionState],
    [selectionState, setSelectionState],
  );
}

const filterByUpdateAvailable = atomWithHash<boolean>(
  "filter-update-available",
  false,
);
export function useFilterByUpdateAvailable(): [boolean, () => void] {
  const [filter, set] = useAtom<boolean>(filterByUpdateAvailable);
  return [filter, () => set(!filter)];
}

export function usePermissions({ type, id }: Types.ResourceTarget) {
  const user = useUser().data;
  const perms = useRead(
    "GetPermission",
    { target: { type, id } },
    // skip call for admins
    { enabled: user ? !user?.admin : false },
  ).data as
    Types.PermissionLevelAndSpecifics | Types.PermissionLevel | undefined;
  const info = useRead("GetCoreInfo", {}).data;
  const ui_write_disabled = info?.ui_write_disabled ?? false;
  const disable_non_admin_create = info?.disable_non_admin_create ?? false;

  if (user?.admin) {
    return {
      canWrite: true,
      canExecute: true,
      canCreate: true,
      specific: Object.values(Types.SpecificPermission),
      specificLogs: true,
      specificInspect: true,
      specificTerminal: true,
      specificAttach: true,
      specificProcesses: true,
    };
  }

  const level =
    (perms && typeof perms === "string"
      ? perms
      : (perms as Types.PermissionLevelAndSpecifics | undefined)?.level) ??
    Types.PermissionLevel.None;
  const specific =
    (perms && typeof perms === "string"
      ? []
      : (perms as Types.PermissionLevelAndSpecifics | undefined)?.specific) ??
    [];

  const canWrite = !ui_write_disabled && level === Types.PermissionLevel.Write;
  const canExecute = hasMinimumPermissions(
    { level, specific },
    Types.PermissionLevel.Execute,
  );

  const [
    specificLogs,
    specificInspect,
    specificTerminal,
    specificAttach,
    specificProcesses,
  ] = [
    specific.includes(Types.SpecificPermission.Logs),
    specific.includes(Types.SpecificPermission.Inspect),
    specific.includes(Types.SpecificPermission.Terminal),
    specific.includes(Types.SpecificPermission.Attach),
    specific.includes(Types.SpecificPermission.Processes),
  ];

  const canCreate = canCreateResource(type, user, disable_non_admin_create);

  return {
    canWrite,
    canExecute,
    canCreate,
    specific,
    specificLogs,
    specificInspect,
    specificTerminal,
    specificAttach,
    specificProcesses,
  };
}

export function useTerminalTargetPermissions(target: Types.TerminalTarget) {
  const resourceTarget = resourceTargetFromTerminalTarget(target);
  return usePermissions(resourceTarget);
}

const templatesQueryBehaviorAtom =
  atomWithStorage<Types.TemplatesQueryBehavior>(
    "templates-query-behavior-v0",
    Types.TemplatesQueryBehavior.Exclude,
  );

export function useTemplatesQueryBehavior() {
  return useAtom<Types.TemplatesQueryBehavior>(templatesQueryBehaviorAtom);
}

export type SettingsView =
  | "Variables"
  | "Tags"
  | "Builders"
  | "Alerters"
  | "Providers"
  | "Users"
  | "Login"
  | "Onboarding";

const viewAtom = atomWithStorage<SettingsView>("settings-view-v2", "Variables");
export function useSettingsView() {
  return useAtom<SettingsView>(viewAtom);
}

/**
 * Map of unique host ports to array of formatted full port map spec
 * Formatted ex: 0.0.0.0:3000:3000/tcp
 */
export type PortsMap = { [host_port: string]: Array<Types.Port> };

export function useContainerPortsMap(ports: Types.Port[]) {
  return useMemo(() => {
    const map: PortsMap = {};
    for (const port of ports) {
      if (!port.PublicPort || !port.PrivatePort) continue;
      if (map[port.PublicPort]) {
        map[port.PublicPort].push(port);
      } else {
        map[port.PublicPort] = [port];
      }
    }
    for (const key in map) {
      map[key].sort((a, b) => (a.PrivatePort ?? 0) - (b.PrivatePort ?? 0));
    }
    return map;
  }, [ports]);
}

interface DashboardPreferences {
  showServerStats: boolean;
  showTables: boolean;
}

const dashboardPreferencesAtom = atomWithStorage(
  "komodo-dashboard-preferences-v2",
  {
    showServerStats: false,
    showTables: false,
  },
);

export function useDashboardPreferences() {
  const [preferences, setPreferences] = useAtom<DashboardPreferences>(
    dashboardPreferencesAtom,
  );

  const updatePreference = <K extends keyof DashboardPreferences>(
    key: K,
    value: DashboardPreferences[K],
  ) => {
    setPreferences({ ...preferences, [key]: value });
  };

  const togglePreference = <K extends keyof DashboardPreferences>(key: K) => {
    updatePreference(key, !preferences[key]);
  };

  return {
    preferences,
    updatePreference,
    togglePreference,
  };
}

/**
 * Checks if target operation is cancelling
 * by querying relevant Updates on the target.
 * If a 'Cancel' operation is more recent than
 * an InProgress 'Run' operation, the target
 * is cancelling.
 */
export function useIsCancelling(
  target: Types.ResourceTarget,
  runOp: Types.Operation,
  cancelOp: Types.Operation,
) {
  const updates = useRead("ListUpdates", {
    query: {
      "target.type": target.type,
      "target.id": target.id,
    },
  }).data?.updates;
  if (!updates) {
    return true;
  }
  let hasCancel = false;
  for (const update of updates) {
    if (update.operation === cancelOp) {
      hasCancel = true;
    } else if (
      update.operation === runOp &&
      update.status === Types.UpdateStatus.InProgress
    ) {
      return hasCancel;
    }
  }
  return false;
}

/// Mirrors the backend `user_can_create` for each resource type.
function canCreateResource(
  type: UsableResource | "System",
  user: Types.User | undefined,
  disable_non_admin_create: boolean,
): boolean {
  if (!user) return false;
  if (user.admin) return true;
  switch (type) {
    case "Server":
      return !disable_non_admin_create && !!user.create_server_permissions;
    case "Build":
      return !disable_non_admin_create && !!user.create_build_permissions;
    // Admin only server side
    case "Alerter":
    case "Builder":
    case "Action":
    case "ResourceSync":
      return false;
    default:
      return !disable_non_admin_create;
  }
}

/** Whether the current user can create the given resource type. */
export function useCanCreate(type: UsableResource): boolean {
  const user = useUser().data;
  const disable_non_admin_create =
    useRead("GetCoreInfo", {}).data?.disable_non_admin_create ?? false;
  return canCreateResource(type, user, disable_non_admin_create);
}
