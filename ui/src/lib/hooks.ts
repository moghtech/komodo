import { KOMODO_BASE_URL } from "@/main";
import { KomodoClient, MoghAuth, Types } from "komodo_client";
import {
  type ExecuteResponses,
  type ReadResponses,
  type RequestError,
  type WriteResponses,
} from "komodo_client";
import {
  QueryClient,
  UseMutationOptions,
  UseQueryOptions,
  keepPreviousData,
  skipToken,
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
  useSyncExternalStore,
} from "react";
import { RowSelectionState } from "@tanstack/react-table";
import type { WebhookIdOrName } from "@/lib/webhook";
import { knownTagIds } from "@/lib/tags";
import { rememberDeletedResource } from "@/lib/deleted-resources";
import { keepRowSelection } from "@/lib/docker-selection";
import { resourceTypeOfPath } from "@/lib/targets";
import { atom, PrimitiveAtom, useAtom } from "jotai";
import { atomFamily } from "jotai-family";
import { atomWithHash } from "jotai-location";
import { useParams } from "react-router-dom";
import {
  UsableResource,
  UsableResourceTarget,
  RESOURCE_TARGETS,
} from "@/resources";
import {
  EXECUTION_ACTION_STATE_REQUERY_MS,
  hasMinimumPermissions,
  resourceTargetFromTerminalTarget,
  setSelectedStateHandler,
  termMatchesTypeKeyword,
  userDraftKey,
} from "@/lib/utils";
import { shownDraft } from "@/lib/drafts";
import {
  NO_GRANT,
  askedAgain,
  configEditable,
  mustAskAgain,
  resourceGetKey,
  seeLevel,
} from "@/lib/config-access";
import { notifications } from "@mantine/notifications";
import { useLocalStorage } from "@mantine/hooks";
import {
  errorNotificationMessage,
  handleReauthenticationRequired,
  useCurrentUserId,
  useDebounce,
  useSecretMutation,
} from "mogh_ui";
import { handleWriteError } from "@/lib/write-error";
import { DockerResourceType } from "@/components/docker";

/** A client sending `jwt`, by default this tab's current token. */
export function komodo_client(jwt = MoghAuth.LOGIN_TOKENS.jwt()) {
  return KomodoClient(KOMODO_BASE_URL, {
    type: "jwt",
    params: { jwt },
  });
}

// ============== LOGIN TOKENS ==============

/**
 * This tab's login token, `""` when signed out. Re-renders on every
 * change of the login tokens, in this tab or in another one: the
 * tokens are shared by the tabs, and signing a user out in one tab
 * signs out every tab showing that user. Also re-renders when Core
 * refuses the token (`LOGIN_TOKENS.refuse`).
 */
export function useJwt() {
  const tokens = MoghAuth.LOGIN_TOKENS;
  return useSyncExternalStore(tokens.subscribe, tokens.jwt);
}

/**
 * `useLocalStorage` for an unsaved draft (a config update, file edits),
 * stored under the current user ([userDraftKey]): another user of the
 * browser never sees it, also when the user changed without going
 * through the user menu (which clears the drafts of the users it signs
 * out, [clearLocalDrafts]). `readOnly` (a page which can't be saved)
 * shows `defaultValue` instead of the stored draft ([shownDraft]).
 */
export function useLocalDraft<T>({
  key,
  defaultValue,
  readOnly = false,
}: {
  key: string;
  defaultValue: T;
  readOnly?: boolean;
}) {
  const userId = useCurrentUserId();
  const [stored, setDraft, removeDraft] = useLocalStorage<T>({
    key: userDraftKey(userId, key),
    defaultValue,
  });
  return [
    shownDraft(stored, readOnly, defaultValue),
    setDraft,
    removeDraft,
  ] as const;
}

// ============== RESOLVER ==============

const USER_QUERY_KEY = ["GetUser"];

/**
 * Whether there is a token, and Core hasn't refused it yet. Core counts
 * every request which fails auth against a per IP rate limit (5
 * attempts / 15 seconds by default), which logging in shares, so once
 * a token is refused nothing sends it again (`LOGIN_TOKENS.refuse`):
 * not the app, nor mogh_ui's auth queries, which share the store.
 * Otherwise a user could end up rate limited out of the login. Logging
 * in stores a different token, which is sent.
 */
export function sendableJwt(jwt: string | undefined): jwt is string {
  return !!jwt && !MoghAuth.LOGIN_TOKENS.isRefused(jwt);
}

/**
 * Whether a failed `GetUser` (a [RequestError]) is Core refusing the
 * token (401 / 403, with Core's own error body, `isTokenRefusal`):
 * expired, invalidated, or its user deleted. Only then does the user
 * have to log in again. Any other failure (Core restarting behind a
 * proxy: 502 / 503 / 504, a proxy's error page, also a 401 / 403 of an
 * auth gateway in front of Core, the network, the auth rate limit:
 * 429) says nothing about the token.
 */
export function isRefusedToken(e: unknown): boolean {
  return e === NOT_SENT || MoghAuth.isTokenRefusal(e, [401, 403]);
}

/** Rejects `GetUser` without sending anything: no token to send. */
const NOT_SENT: RequestError = {
  status: 401,
  result: { error: "No token to send", trace: [] },
};

/**
 * Core's refusal (`403`) of the other requests of a disabled user,
 * whose token stays valid: `GetUser` still answers, with the user
 * (bin/core/src/auth/middleware.rs `user_not_enabled`).
 */
const USER_NOT_ENABLED = "User is not enabled";

/**
 * Whether a read, write or execute failed for its token: Core refused
 * it (`401`, `isTokenRefusal`), or its user is disabled (Core's `403`
 * [USER_NOT_ENABLED]). Any other `403` is a missing permission, which
 * says nothing about the token.
 */
function isRefusedSession(e: unknown) {
  return (
    MoghAuth.isTokenRefusal(e) ||
    (MoghAuth.isTokenRefusal(e, [403]) &&
      (e as RequestError).result?.error === USER_NOT_ENABLED)
  );
}

// ============== DOUBTED TOKENS ==============

/**
 * A token a read, write or execute came back refused for
 * ([sendWithToken], [isRefusedSession]): Core refuses it, or only its
 * user is disabled (Core refuses the other requests of a disabled
 * user, not `GetUser`). Until `GetUser` tells which ([useUser]
 * refetches it), the other queries hold off ([useIsAuthenticated]):
 * each would count against Core's per IP auth rate limit (a disabled
 * user's refusals don't, a refused token's do), and `GetUser` getting
 * its `429` would put off the logout. Cleared once `GetUser` loads the
 * user, enabled, with the token.
 */
const doubts = {
  jwt: undefined as string | undefined,
  listeners: new Set<() => void>(),
};

function setDoubtedJwt(jwt: string | undefined) {
  if (doubts.jwt === jwt) return;
  doubts.jwt = jwt;
  doubts.listeners.forEach((listener) => listener());
}

function subscribeDoubts(listener: () => void) {
  doubts.listeners.add(listener);
  return () => {
    doubts.listeners.delete(listener);
  };
}

const getDoubtedJwt = () => doubts.jwt;

/** Also re-renders on a change of this tab's token. */
function subscribeDoubtsAndTokens(listener: () => void) {
  const unsubscribeDoubts = subscribeDoubts(listener);
  const unsubscribeTokens = MoghAuth.LOGIN_TOKENS.subscribe(listener);
  return () => {
    unsubscribeDoubts();
    unsubscribeTokens();
  };
}

/** Whether this tab's token is doubted. Reads it only while one is. */
const isTokenDoubted = () =>
  doubts.jwt !== undefined && doubts.jwt === MoghAuth.LOGIN_TOKENS.jwt();

function useTokenDoubted() {
  return useSyncExternalStore(subscribeDoubtsAndTokens, isTokenDoubted);
}

/**
 * Sends a request with this tab's token, and doubts the token when
 * Core refuses it for the session ([isRefusedSession], see [doubts]).
 */
function sendWithToken<T>(
  send: (client: ReturnType<typeof komodo_client>) => Promise<T>,
): Promise<T> {
  const jwt = MoghAuth.LOGIN_TOKENS.jwt();
  return send(komodo_client(jwt)).catch((e) => {
    if (isRefusedSession(e) && sendableJwt(jwt)) {
      setDoubtedJwt(jwt);
    }
    throw e;
  });
}

/** The longest wait between two tries of `GetUser`, in ms. */
const MAX_USER_RETRY_DELAY_MS = 15_000;

/**
 * The wait before trying `GetUser` again after a failure other than a
 * refused token: 2s doubling up to 15s (15s for a 429), with
 * jitter so tabs don't retry in step. A lookup Core fails (eg. its
 * database unreachable) counts against its per IP auth rate limit (5
 * failures / 15s by default), which a tab stays below.
 */
function userRetryDelay(failures: number, e: unknown) {
  const delay =
    (e as { status?: unknown } | null | undefined)?.status === 429
      ? MAX_USER_RETRY_DELAY_MS
      : Math.min(2_000 * 2 ** failures, MAX_USER_RETRY_DELAY_MS);
  return delay * (0.8 + Math.random() * 0.4);
}

/**
 * The options of every `GetUser` observer. A refetch (eg. by
 * [useUserInvalidate]) runs with the options of whichever observer set
 * them last, so they all latch a refused token and retry alike:
 * - A token Core refuses isn't sent again ([sendableJwt]), nor retried.
 * - Anything else is retried until Core answers, the app waits for it
 *   (`RequireAuth`) rather than sending the user to log in.
 *
 * The retries pause while the tab is hidden or offline, and resume
 * when it comes back.
 */
const USER_QUERY = {
  queryKey: USER_QUERY_KEY,
  queryFn: (): Promise<Types.User> => {
    // The token actually sent, which is the one to latch. Read on
    // every try: a retry may run after a sign out (eg. in another tab).
    const jwt = MoghAuth.LOGIN_TOKENS.jwt();
    if (!sendableJwt(jwt)) return Promise.reject(NOT_SENT);
    return komodo_client(jwt)
      .getUser()
      .then((user) => {
        // A disabled user stays doubted: Core refuses its other requests.
        if (user.enabled && getDoubtedJwt() === jwt) setDoubtedJwt(undefined);
        return user;
      })
      .catch((e) => {
        // Latch before the error reaches the observer, so the
        // re-render it triggers already sees the query disabled. The
        // store's latch also stops mogh_ui's queries sending it.
        if (isRefusedToken(e)) MoghAuth.LOGIN_TOKENS.refuse(jwt);
        throw e;
      });
  },
  retry: (_failures: number, e: unknown) => !isRefusedToken(e),
  retryDelay: userRetryDelay,
};

/**
 * The app's only authenticated request while the stored token is
 * unproven. Every other authenticated query waits on it through
 * [useIsAuthenticated], so a token Core rejects (after an upgrade which
 * invalidates old JWTs, say) costs exactly one rejected request.
 *
 * Only a refused token ([isRefusedToken]) ends it in an error. Other
 * failures are retried with backoff until Core answers: while they
 * last, `failureCount` / `failureReason` tell about them, and a user
 * already loaded stays in `data`.
 */
export function useUser() {
  // Reactive: a sign in / out in another tab re-renders.
  const jwt = useJwt();
  const doubted = useTokenDoubted();
  const qc = useQueryClient();

  // Another request was refused the token: ask Core about it now,
  // rather than at the next poll. A try in progress is kept (with
  // its backoff), not restarted.
  useEffect(() => {
    if (doubted && sendableJwt(jwt)) {
      qc.refetchQueries(
        { queryKey: USER_QUERY_KEY },
        { cancelRefetch: false },
      );
    }
  }, [qc, doubted, jwt]);

  return useQuery({
    ...USER_QUERY,
    refetchInterval: 30_000,
    enabled: sendableJwt(jwt),
  });
}

/**
 * Whether Core has confirmed the stored token, via the single request
 * [useUser] makes at the app root. Doesn't make a request of it's own
 * (`enabled: false`).
 *
 * False again as soon as Core refuses the token, though the user it
 * loaded before stays cached: the queries waiting on this stop sending
 * the refused token (each one would count against the auth rate limit).
 * A sign out, also in another tab, drops the cached user
 * ([useResetOnUserChange]).
 */
export function useIsAuthenticated() {
  const { data, error } = useQuery({ ...USER_QUERY, enabled: false });
  // Also held off while another request was refused the token,
  // until `GetUser` confirms it ([doubts]).
  const doubted = useTokenDoubted();
  return data !== undefined && !isRefusedToken(error) && !doubted;
}

export function useUserInvalidate() {
  const qc = useQueryClient();
  return () => {
    qc.invalidateQueries({ queryKey: USER_QUERY_KEY });
  };
}

/**
 * Asks Core for the user again, like [useUserInvalidate], but leaves
 * a try already in progress (eg. retrying while Core doesn't answer)
 * to go on with its backoff, rather than restarting it.
 */
export function useUserRecheck() {
  const qc = useQueryClient();
  return () => {
    qc.invalidateQueries(
      { queryKey: USER_QUERY_KEY },
      { cancelRefetch: false },
    );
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
  return useQuery(
    readQueryOptions<T, R, P, C>(type, params, authenticated, config),
  );
}

/**
 * A read sent like [useRead]'s ([sendWithToken]), for a query fetching
 * several reads at once.
 */
export function sendRead<
  T extends Types.ReadRequest["type"],
  R extends Extract<Types.ReadRequest, { type: T }>,
>(type: T, params: R["params"]) {
  return sendWithToken((client) => client.read<T, R>(type, params));
}

/**
 * The query options of a read, as [useRead] makes them: sent through
 * [sendWithToken] (a refused token is doubted, so the other reads hold
 * off until `GetUser` rechecks it), and only while [useIsAuthenticated].
 * For a list of reads (`useQueries`), so each gets the same guard.
 */
export function readQueryOptions<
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
>(type: T, params: P, authenticated: boolean, config?: C) {
  return {
    ...config,
    queryKey: [type, params] as (T | P)[],
    queryFn: () => sendWithToken((client) => client.read<T, R>(type, params)),
    // Always apply the auth guard, even if config passes `enabled`.
    enabled: authenticated && config?.enabled !== false,
  };
}

/**
 * [useRead] for a whole request, which may not be known (yet), eg. an
 * optional prop. The query is skipped while `request` is undefined.
 */
export function useReadRequest(
  request: Types.ReadRequest | undefined,
  config?: { refetchInterval?: number },
) {
  const authenticated = useIsAuthenticated();
  return useQuery({
    ...config,
    queryKey: [request?.type, request?.params],
    queryFn: request
      ? () =>
          sendWithToken((client) => client.read(request.type, request.params))
      : skipToken,
    enabled: authenticated,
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
 * `useExecute` options re-querying a resource's action state (eg.
 * `GetStackActionState`) shortly after an execution was accepted, so
 * its buttons show it running. Written out on every resource page
 * before.
 */
export function useInvalidateActionStateAfter(
  key: Extract<Types.ReadRequest["type"], `Get${string}ActionState`>,
) {
  const invalidate = useInvalidate();
  return {
    onSuccess: () =>
      setTimeout(
        () => invalidate([key]),
        EXECUTION_ACTION_STATE_REQUERY_MS,
      ),
  };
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
  return Promise.all(
    [
      `Get${resource}`,
      `List${resource}s`,
      `ListFull${resource}s`,
      `Get${resource}sSummary`,
    ].map((key) => qc.invalidateQueries({ queryKey: [key] })),
  );
}

/**
 * Writes which change a resource (its file contents / pending changes)
 * without returning it, by the resource type.
 */
const RESOURCE_CONTENT_WRITES: { [type: string]: UsableResource } = {
  WriteStackFileContents: "Stack",
  WriteBuildFileContents: "Build",
  WriteSyncFileContents: "ResourceSync",
  CommitSync: "ResourceSync",
};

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
): Promise<unknown> | undefined {
  // The file editors clear their draft once the write resolves, and then
  // show the resource's contents: the write waits for the refetch (see
  // `useWrite`), so they show what was just written.
  const contentResource = RESOURCE_CONTENT_WRITES[type];
  if (contentResource) {
    return invalidateResourceReads(qc, contentResource);
  }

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

  // The toast of the delete's Update names it, when the lists no
  // longer do.
  if (operation === "Delete") rememberDeletedResource(data);

  invalidateResourceReads(qc, resource);
}

/**
 * Logs a failed request, and shows Core's error: the text is mogh_ui's
 * `errorNotificationMessage` (the error, the causes of its trace it
 * doesn't already show, "See console for details"), the one every mogh
 * app's notifications use, which takes whatever was caught.
 */
function showRequestError(
  kind: "Write" | "Execute",
  type: string,
  e: RequestError | undefined,
) {
  console.log(`${kind} error:`, e);
  notifications.show({
    title: `${kind} request ${type} failed`,
    message: errorNotificationMessage(e),
    color: "red",
  });
}

/**
 * A `/write` request, sent with this tab's token. Built on mogh_ui's
 * `useSecretMutation`, as every write and execution of the app is: many
 * carry a credential one way or the other (a minted api key secret or
 * private key, a pasted private key, a password, a secret variable's
 * value, a provider token, a webhook secret in a resource config), and
 * react-query would otherwise keep the params and the answer in the
 * hook and in the mutation cache after the dialog showing them closed.
 * So the hook forgets each request once it settled: what a caller does
 * with the answer goes in `onSuccess` (or after `mutateAsync`), never
 * in `data` / `variables`, and a callback passed to `mutate` itself
 * doesn't run.
 */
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
  return useSecretMutation({
    ...config,
    mutationKey: [type],
    mutationFn: (params: P) =>
      sendWithToken((client) => client.write<T, R>(type, params)),
    onSuccess: (data, variables, ...args) => {
      const resync = resyncAfterWrite(qc, type, data, variables);
      config?.onSuccess?.(data, variables, ...args);
      // Returned to be awaited before the write resolves.
      return resync;
    },
    onError: (e: RequestError, ...args) => {
      // A write which needs a recent login (Core's 403) sends the
      // user to log in again, rather than showing as failed.
      handleWriteError(e, {
        reauthenticate: handleReauthenticationRequired,
        showFailure: (e) => showRequestError("Write", type, e),
      });
      config?.onError && config.onError(e, ...args);
    },
  });
}

/**
 * An `/execute` request, sent with this tab's token. Forgets each
 * request once it settled, like [useWrite] (some carry a secret, eg.
 * `CreateSwarmSecret`): take the answer in `onSuccess` or after
 * `mutateAsync`.
 */
export function useExecute<
  T extends Types.ExecuteRequest["type"],
  R extends Extract<Types.ExecuteRequest, { type: T }>,
  P extends R["params"],
  C extends Omit<
    UseMutationOptions<ExecuteResponses[T], unknown, P, unknown>,
    "mutationKey" | "mutationFn"
  >,
>(type: T, config?: C) {
  return useSecretMutation({
    ...config,
    mutationKey: [type],
    mutationFn: (params: P) =>
      sendWithToken((client) => client.execute<T, R>(type, params)),
    onError: (e: RequestError, ...args) => {
      showRequestError("Execute", type, e);
      config?.onError && config.onError(e, ...args);
    },
  });
}

/** How long [waitForUpdate] follows an execution before giving up. */
const WAIT_FOR_UPDATE_MS = 30 * 60_000;

/**
 * The Update of an execution once it is complete. The execute calls
 * answer as soon as the Update is created, before the execution ran
 * (its `success` is still `true` then): this polls it until complete.
 * Rejects with a [RequestError] if it can't be followed (or takes
 * longer than 30 minutes, the execution goes on).
 */
export async function waitForUpdate(
  update: Types.Update,
): Promise<Types.Update> {
  if (update.status === Types.UpdateStatus.Complete) return update;
  const id = update._id?.$oid ?? "";
  return await sendWithToken((client) =>
    client.poll_update_until_complete(id, { timeout_ms: WAIT_FOR_UPDATE_MS }),
  );
}

/** A readable message for what [waitForUpdate] rejects with. */
export function requestErrorMessage(e: unknown) {
  return (e as Partial<RequestError> | undefined)?.result?.error ?? String(e);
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

/** The resource type of the url, undefined when it names none. */
export function useResourceParamType(): UsableResource | undefined {
  return resourceTypeOfPath(useParams().type);
}

// ============== BATCHED LIST ITEM LOOKUP ==============

/**
 * All list item lookups mounting within the window (eg. the rows of a
 * rendering table) are combined into a single `List<Type>s` request.
 */
const LIST_ITEM_BATCH_MS = 10;

type ListItemBatch = {
  names: Set<string>;
  promise: Promise<Map<string, Types.ResourceListItem<unknown>>>;
};

const listItemBatches = new Map<string, ListItemBatch>();

function batchedListItemFetch(
  type: UsableResource,
  name: string,
): Promise<Types.ResourceListItem<unknown>[]> {
  // `query.names` takes ids and names alike: a resource matches when
  // its id or its name is listed.
  const bucket = type;
  let batch = listItemBatches.get(bucket);
  if (!batch) {
    const names = new Set<string>();
    const promise = new Promise<Types.ResourceListItem<unknown>[]>(
      (resolve, reject) => {
        setTimeout(() => {
          listItemBatches.delete(bucket);
          sendWithToken((client) =>
            client.read(`List${type}s`, {
              query: { names: [...names] },
              // limit: 0 so large batches aren't truncated to the default page size
              limit: 0,
            }),
          ).then(resolve, reject);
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
  const options = {
    refetchInterval,
    enabled,
    // Keep the previous results visible while fetching after a search
    // change to prevent resource flashing.
    placeholderData: keepPreviousData,
  };
  // A term naming the type ('stacks', ...) scopes the search to it,
  // it isn't part of the names searched.
  const params = (keyword: string) => ({
    query: {
      terms: terms?.filter((term) => !termMatchesTypeKeyword(keyword, term)),
    },
    limit,
  });
  const Swarm = useRead("ListSwarms", params("swarms"), options).data;
  const Server = useRead("ListServers", params("servers"), options).data;
  const Stack = useRead("ListStacks", params("stacks"), options).data;
  const Deployment = useRead(
    "ListDeployments",
    params("deployments"),
    options,
  ).data;
  const Build = useRead("ListBuilds", params("builds"), options).data;
  const Repo = useRead("ListRepos", params("repos"), options).data;
  const Procedure = useRead(
    "ListProcedures",
    params("procedures"),
    options,
  ).data;
  const Action = useRead("ListActions", params("actions"), options).data;
  const Builder = useRead("ListBuilders", params("builders"), options).data;
  const Alerter = useRead("ListAlerters", params("alerters"), options).data;
  const ResourceSync = useRead(
    "ListResourceSyncs",
    params("syncs"),
    options,
  ).data;
  // A new map only when a list changes, not on every render: users
  // depend on it (eg. the omni search selects its first result
  // whenever its results change).
  return useMemo(
    () => ({
      Swarm,
      Server,
      Stack,
      Deployment,
      Build,
      Repo,
      Procedure,
      Action,
      Builder,
      Alerter,
      ResourceSync,
    }),
    [
      Swarm,
      Server,
      Stack,
      Deployment,
      Build,
      Repo,
      Procedure,
      Action,
      Builder,
      Alerter,
      ResourceSync,
    ],
  );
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

/**
 * The tag filter, remembered per browser. `tags` holds only the ids of
 * tags which exist once `ListTags` loads ([knownTagIds]): a deleted
 * tag's id is neither shown nor sent (Core answers a list query with an
 * unknown tag with a 404), and leaves the storage with the next change.
 */
export function useTags() {
  const [stored, setTags] = useAtom<string[]>(tagsAtom);
  const allTags = useRead("ListTags", {}).data;
  const tags = useMemo(
    () => knownTagIds(stored, allTags),
    [stored, allTags],
  );

  const add_tag = (tag_id: string) =>
    setTags((stored) => [
      ...knownTagIds(stored, allTags).filter((id) => id !== tag_id),
      tag_id,
    ]);
  const remove_tag = (tag_id: string) =>
    setTags((stored) =>
      knownTagIds(stored, allTags).filter((id) => id !== tag_id),
    );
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

/** The tag ids to filter the lists by (see [useTags]). */
export function useTagsFilter() {
  return useTags().tags;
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

export type { WebhookIdOrName };

const WEBHOOK_ID_OR_NAME_ATOM = atomWithStorage<WebhookIdOrName>(
  "webhook-id-or-name-v1",
  "Id",
);

export function useWebhookIdOrName() {
  return useAtom<WebhookIdOrName>(WEBHOOK_ID_OR_NAME_ATOM);
}

const selectedResources = atomFamily<UsableResource, PrimitiveAtom<string[]>>(
  () => atom<string[]>([]),
);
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

const selectedDockerResources = atomFamily<
  DockerResourceType,
  PrimitiveAtom<string[]>
>(() => atom<string[]>([]));
/** Holds list of `${server_id} ${resource_name}`
 * (concatenated with a space)
 */
export function useSelectedDockerResources(type: DockerResourceType) {
  return useAtom(selectedDockerResources(type));
}

/**
 * Controlled DataTable `selectOptions.state` of a docker table, backed
 * by the selected docker resources atom, so batch executions (eg.
 * Delete) can clear the table selection state.
 *
 * The selection belongs to the table (see lib/docker-selection.ts): it
 * only ever holds keys of `rowKeys` (the rows of the table's Server,
 * or of the page shown, before any client side search), so a batch
 * action runs on nothing picked in another table, and is cleared when
 * the table goes, as resources/table.tsx does for resource tables.
 * `rowKeys` undefined: the table isn't selectable, nothing is done.
 */
export function useDockerSelectionState(
  type: DockerResourceType,
  rowKeys: string[] | undefined,
): [RowSelectionState, Dispatch<SetStateAction<RowSelectionState>>] {
  const [selected, setSelected] = useSelectedDockerResources(type);
  const selectable = rowKeys !== undefined;
  useEffect(() => {
    if (selectable) return () => setSelected([]);
  }, [selectable, setSelected]);
  useEffect(() => {
    if (!rowKeys) return;
    const kept = keepRowSelection(selected, rowKeys);
    if (kept !== selected) setSelected(kept);
  }, [rowKeys, selected, setSelected]);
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

/**
 * The user's permission level on `target`, undefined while it loads
 * (and without a target, which asks nothing). For a page which tells
 * what a missing permission keeps from the user: [usePermissions]'
 * `level` reads None meanwhile. An admin's is Write (not asked).
 */
export function usePermissionLevel(
  target: Types.ResourceTarget | undefined,
): Types.PermissionLevel | undefined {
  const user = useUser().data;
  const permission = useRead(
    "GetPermission",
    { target: target ?? { type: "System", id: "" } },
    { enabled: !!target?.id && !!user && !user.admin },
  ).data as
    Types.PermissionLevelAndSpecifics | Types.PermissionLevel | undefined;
  if (!target?.id || !user) return undefined;
  if (user.admin) return Types.PermissionLevel.Write;
  return typeof permission === "string" ? permission : permission?.level;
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
      level: Types.PermissionLevel.Write,
      // `ui_write_disabled` locks editing in the UI for admins too: the
      // file editors, rename, tags, description and delete (each
      // gated by `canWrite`), not only the config forms.
      canWrite: !ui_write_disabled,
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
    /** The permission level, unlike `canWrite` also with `ui_write_disabled`. */
    level,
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

/**
 * [usePermissions]' `canWrite` for the editors of a resource's config
 * (its config page, its Info tab files): only on a config Core sent
 * with Write ([configEditable]). Write granted while the page is open
 * asks the resource's Get again, read only until it answered.
 */
export function useConfigCanWrite(target: UsableResourceTarget) {
  const { canWrite } = usePermissions(target);
  const level = usePermissionLevel(target);
  const qc = useQueryClient();
  const key = useMemo(
    () => resourceGetKey(target.type, target.id),
    [target.type, target.id],
  );
  const subscribe = useCallback(
    (onChange: () => void) => qc.getQueryCache().subscribe(onChange),
    [qc],
  );
  const updates = useSyncExternalStore(
    subscribe,
    () => qc.getQueryState(key)?.dataUpdateCount ?? 0,
  );
  const [grant, setGrant] = useState(NO_GRANT);
  // Seen in this render already, not one render later.
  const seen = seeLevel(grant, level);
  if (seen !== grant) setGrant(seen);
  const askAgain = mustAskAgain(seen);
  useEffect(() => {
    if (!askAgain) return;
    // The count before asking: a request in flight is cancelled, so
    // the next answer is one asked now.
    const count = qc.getQueryState(key)?.dataUpdateCount ?? 0;
    setGrant((grant) => askedAgain(grant, count));
    qc.invalidateQueries({ queryKey: key, exact: true });
  }, [askAgain, qc, key]);
  return configEditable(canWrite, seen, updates);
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
  | "Onboard"
  | "Supporter";

const viewAtom = atomWithStorage<SettingsView>("settings-view-v3", "Variables");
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
 * is cancelling. `runOp` may be several operations
 * (a Stack deploys as DeployStack / DeployStackService).
 * A cancel which failed cancelled nothing (eg. the Server
 * couldn't cancel the deploy), so it can be tried again.
 */
export function useIsCancelling(
  target: Types.ResourceTarget,
  runOp: Types.Operation | Types.Operation[],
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
  const runOps = Array.isArray(runOp) ? runOp : [runOp];
  let hasCancel = false;
  for (const update of updates) {
    if (update.operation === cancelOp) {
      // In progress, or went through.
      hasCancel ||= update.success;
    } else if (
      runOps.includes(update.operation) &&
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
