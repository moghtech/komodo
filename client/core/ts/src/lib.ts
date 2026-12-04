import {
  fetchJsonWithCredential,
  MoghAuthClient,
  requestFailed,
  requestSigner,
  signedRequestHeaders,
  signingKeys,
  urlHost,
  type RequestError,
  type RequestSigner,
  type SigningKeys,
} from "mogh_auth_client";
import {
  ExecuteResponses,
  ReadResponses,
  WriteResponses,
} from "./responses.js";
import {
  clientError,
  KOMODO_EXIT_CODE,
  terminal_methods,
  TerminalCallbacks,
} from "./terminal.js";
import {
  BatchExecutionResponse,
  BatchExecutionResponseItem,
  ConnectTerminalQuery,
  ExecuteRequest,
  ExecuteTerminalBody,
  ReadRequest,
  Update,
  UpdateListItem,
  UpdateStatus,
  User,
  WriteRequest,
  WsLoginMessage,
} from "./types.js";

export * as MoghAuth from "mogh_auth_client";
export * as Types from "./types.js";
export {
  generateSigningKey,
  hybridPublicKey,
  postQuantumSignaturesSupported,
  signingKeys,
} from "mogh_auth_client";
export type { SignatureScheme, SigningKeys } from "mogh_auth_client";

export type {
  ExecuteResponses,
  ReadResponses,
  WriteResponses,
  TerminalCallbacks,
  RequestError,
};

export { KOMODO_EXIT_CODE };

/**
 * How long polling an Update waits for it to complete by default.
 * Longer than executions take: it only keeps a caller from waiting
 * forever on an Update which never completes.
 */
export const DEFAULT_POLL_TIMEOUT_MS = 24 * 60 * 60_000;

/** Options for polling an Update until it is complete. */
export type PollOptions = {
  /**
   * Give up after this many milliseconds, rejecting with a
   * [RequestError] with `status: 0`. The execution keeps running on
   * Core. Default: [DEFAULT_POLL_TIMEOUT_MS] (24 hours), `Infinity`
   * waits as long as it takes.
   */
  timeout_ms?: number;
  /** The wait between two polls, in milliseconds. Default: 1000. */
  interval_ms?: number;
};

/** Each poll gives up on a request after this long, and tries again. */
const POLL_REQUEST_TIMEOUT_MS = 30_000;
/** The longest wait between two polls while they fail. */
const POLL_MAX_BACKOFF_MS = 30_000;
/**
 * How long polls may keep failing (Core restarting, a proxy answering
 * 502, ...) before the poll gives up with the last error.
 */
const POLL_MAX_FAILING_MS = 5 * 60_000;

/**
 * Whether a failed poll is worth trying again: Core wasn't reached or
 * didn't answer in time, is rate limiting, or failed itself (eg. a
 * proxy's 502 while Core restarts). Anything else (a `400` for a bad
 * id, a refused token: `401` / `403`, ...) won't pass by retrying.
 */
function transientFailure(error: unknown) {
  const status = (error as Partial<RequestError> | undefined)?.status;
  return (
    status === 1 ||
    status === 408 ||
    status === 429 ||
    (typeof status === "number" && status >= 500 && status <= 599)
  );
}

/** A rejection with a note added to its trace. */
function withNote(error: unknown, note: string): unknown {
  const e = error as Partial<RequestError> | undefined;
  if (!e?.result || typeof e.result.error !== "string") return error;
  return {
    ...e,
    result: {
      ...e.result,
      trace: [...(Array.isArray(e.result.trace) ? e.result.trace : []), note],
    },
  };
}

/** The `{ error, trace }` of a rejection, for a batch item. */
function errorResult(error: unknown): { error: string; trace: string[] } {
  const result = (error as Partial<RequestError> | undefined)?.result;
  if (result && typeof result.error === "string") {
    return {
      error: result.error,
      trace: Array.isArray(result.trace) ? result.trace : [],
    };
  }
  return { error: String(error), trace: [] };
}

/**
 * The status of Core's reply to a failed websocket login, which reads
 * `[<status> <reason>]: <error>`, eg.
 * `[401 Unauthorized]: Invalid user credentials`.
 */
function wsLoginFailureStatus(message: string) {
  const status = /^\[(\d{3})\b/.exec(message)?.[1];
  return status ? Number(status) : undefined;
}

/** Why [subscribe_to_update_websocket] stopped. */
export type UpdateSubscriptionEnd =
  | { type: "Cancelled" }
  /**
   * Core refused the login (eg. `[401 Unauthorized]: ...` for
   * a deleted api key) or the user (`INVALID_USER`, disabled /
   * deleted): logging in again would be refused too.
   */
  | { type: "Refused"; status?: number; message: string }
  /** The socket closed, and `retry` is off. */
  | { type: "Closed" };

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * The credentials of `KomodoClient`:
 * - `jwt`: a login token, sent as `Authorization`.
 * - `api-key`: an api key, sent as `X-API-KEY` / `X-API-SECRET`.
 * - `signing-key`: the private key of one of the user's signing keys:
 *   an Ed25519 key as pkcs8 (pem, or base64 der), the `private_key`
 *   the profile page, `km create signing-key` or the auth api's
 *   `CreateSigningKey` returned, or one of a pair generated elsewhere
 *   whose public key was given to it. A `file:` spec isn't read: pass
 *   the file's contents. Every request is signed with it right before
 *   it is sent, for the host of the address (Core's `host` or one of
 *   its `extra_hosts`), `auth.manage` and the terminal executions
 *   included, and the key itself is never sent. A request Core
 *   refused for its timestamp (a slow connect, clocks apart) is sent
 *   once more, signed anew. Signing uses WebCrypto (node 22 or later,
 *   Deno, Bun). Where the runtime's WebCrypto has ML-DSA-65
 *   (`postQuantumSignaturesSupported`: eg. node 24.7 or later built
 *   with OpenSSL 3.5 or later, Deno 2.9), a request is signed with both
 *   keys of the private key, the Ed25519 key and the post-quantum
 *   (ML-DSA-65) key derived from it: six headers, about 7 KB. Elsewhere
 *   with the Ed25519 key alone, which Core refuses (`401`, "A
 *   post-quantum signature is required") for a key which is enrolled:
 *   one which signed with both keys before, or was registered with the
 *   fingerprint of its post-quantum key (Core's
 *   `signed_request_post_quantum_signatures`).
 *   `subscribe_to_update_websocket` logs the socket in by
 *   its signed upgrade, which needs a `WebSocket` sending the headers
 *   it is given (node's does, a browser's can't: the subscription
 *   rejects there); `get_update_websocket` and `connect_terminal` take
 *   the other credentials. A key which doesn't parse rejects every
 *   request and the subscription (`status: 1`, the reason as the
 *   `trace`, never the key), and an address without a host or with
 *   credentials throws here.
 */
export type InitOptions =
  | { type: "jwt"; params: { jwt: string } }
  | { type: "api-key"; params: { key: string; secret: string } }
  | { type: "signing-key"; params: { privateKey: string } };

export class CancelToken {
  cancelled: boolean;
  constructor() {
    this.cancelled = false;
  }
  cancel() {
    this.cancelled = true;
  }
}

export type ClientState = {
  jwt: string | undefined;
  key: string | undefined;
  secret: string | undefined;
  /**
   * The signer of a `signing-key` client, signing each request for the
   * host of the address and the path after it (`credentialSigner`
   * finds it, so the state passes as a credential).
   */
  sign: RequestSigner | undefined;
  /**
   * The key pair of a `signing-key` client, parsed once (a key which
   * doesn't parse rejects every request).
   */
  keys: Promise<SigningKeys> | undefined;
  /** The host a `signing-key` client signs for: `urlHost` of the address. */
  host: string | undefined;
};

/** The update websocket's path, as Core receives it. */
const UPDATE_WS_PATH = "/ws/update";

/**
 * Why a signing-key client's [subscribe_to_update_websocket] rejects
 * where the `WebSocket` can't send the signed upgrade's headers.
 */
const SIGNED_UPDATE_WEBSOCKET_UNSUPPORTED =
  "subscribe_to_update_websocket signs the websocket upgrade, which needs a WebSocket sending the headers it is given (node's does, a browser's can't): this one refused them";

/**
 * Initialize a new client for Komodo. The url may end with `/`
 * (eg. `https://komodo.example.com/`): it is trimmed, the paths
 * start with one.
 */
export function KomodoClient(url: string, options: InitOptions) {
  url = url.replace(/\/+$/, "");
  const keys =
    options.type === "signing-key"
      ? parsedKeys(options.params.privateKey)
      : undefined;
  const state: ClientState = {
    jwt: options.type === "jwt" ? options.params.jwt : undefined,
    key: options.type === "api-key" ? options.params.key : undefined,
    secret: options.type === "api-key" ? options.params.secret : undefined,
    keys,
    // Throws for an address without a host or with credentials.
    host: keys ? urlHost(url) : undefined,
    // Signs for the host of the address and the path after it: the
    // path Core receives, where a reverse proxy strips a prefix.
    sign: keys ? requestSigner(keys, { address: url }) : undefined,
  };

  // The api key too: `auth.manage` works for an api key client, and a
  // signing key signs them.
  const auth = MoghAuthClient(url + "/auth", state);

  /**
   * Rejects with a [RequestError]. Sent by mogh_auth_client's
   * `fetchJsonWithCredential`, as the terminal executions are: signed
   * with a signing key (`state.sign`: with both keys where the runtime
   * has ML-DSA-65, with the Ed25519 key alone otherwise, see
   * [InitOptions]; a refusal of the Ed25519 key alone says why in the
   * first line of its `trace`), otherwise with the jwt / api key
   * headers and `credentials: "include"`. A request with a credential
   * (a jwt, an api key or a signature) follows no redirect: the
   * credential or the body would go along to wherever it points.
   */
  const request = async <Params = undefined, Res = unknown>(
    path: "/user" | "/read" | "/execute" | "/write",
    type: string,
    params: Params,
    method = "POST",
    signal?: AbortSignal,
  ): Promise<Res> =>
    await fetchJsonWithCredential<Res>(
      `${url}${path}${type ? "/" + type : ""}`,
      {
        method,
        signal,
        body: JSON.stringify(params),
        headers: { "content-type": "application/json" },
      },
      state,
    );

  const getUser = async () =>
    await request<undefined, User>("/user", "", undefined, "GET");

  const read = async <
    T extends ReadRequest["type"],
    Req extends Extract<ReadRequest, { type: T }>,
  >(
    type: T,
    params: Req["params"],
  ) =>
    await request<Req["params"], ReadResponses[Req["type"]]>(
      "/read",
      type,
      params,
    );

  const write = async <
    T extends WriteRequest["type"],
    Req extends Extract<WriteRequest, { type: T }>,
  >(
    type: T,
    params: Req["params"],
  ) =>
    await request<Req["params"], WriteResponses[Req["type"]]>(
      "/write",
      type,
      params,
    );

  const execute = async <
    T extends ExecuteRequest["type"],
    Req extends Extract<ExecuteRequest, { type: T }>,
  >(
    type: T,
    params: Req["params"],
  ) =>
    await request<Req["params"], ExecuteResponses[Req["type"]]>(
      "/execute",
      type,
      params,
    );

  const execute_and_poll = async <
    T extends ExecuteRequest["type"],
    Req extends Extract<ExecuteRequest, { type: T }>,
  >(
    type: T,
    params: Req["params"],
    options?: PollOptions,
  ) => {
    const res = await execute(type, params);
    // Check if its a batch of updates or a single update;
    if (Array.isArray(res)) {
      const batch = res as any as BatchExecutionResponse;
      return await Promise.all(
        batch.map(
          async (item): Promise<Update | BatchExecutionResponseItem> => {
            if (item.status === "Err") {
              return item;
            }
            try {
              return await poll_execution_update(item.data, options);
            } catch (error) {
              // Reported with the item, the others are still followed.
              return {
                status: "Err",
                data: {
                  name: item.data.target?.id ?? "",
                  error: errorResult(error),
                },
              };
            }
          },
        ),
      );
    } else {
      // it is a single update
      return await poll_execution_update(res as any as Update, options);
    }
  };

  /** Follows the Update an execute call answered with until it completes. */
  const poll_execution_update = async (
    update: Update,
    options?: PollOptions,
  ) => {
    if (update.status === UpdateStatus.Complete) return update;
    const id = update._id?.$oid;
    if (!id) {
      // Its `success` says nothing about the execution yet.
      throw clientError(
        `Core answered ${update.operation} with an in progress Update without an id, which can't be followed to completion`,
        ["Its result can be found among the Updates of the target"],
      );
    }
    return await poll_update_until_complete(id, options);
  };

  const poll_update_until_complete = async (
    update_id: string,
    {
      timeout_ms = DEFAULT_POLL_TIMEOUT_MS,
      interval_ms = 1_000,
    }: PollOptions = {},
  ): Promise<Update> => {
    if (!update_id) {
      throw clientError("Can't poll an Update without an id");
    }
    const deadline = Date.now() + timeout_ms;
    let status: UpdateStatus | undefined;
    const timedOut = () =>
      clientError(`Timed out waiting for Update ${update_id} to complete`, [
        `Still ${status ?? "not polled"} after ${timeout_ms}ms, the execution keeps running on Core`,
      ]);
    // Consecutive failed polls, and since when.
    let failures = 0;
    let failingSince: number | undefined;
    while (true) {
      const wait = failures
        ? Math.min(interval_ms * 2 ** failures, POLL_MAX_BACKOFF_MS)
        : interval_ms;
      const untilDeadline = deadline - Date.now();
      if (untilDeadline <= 0) throw timedOut();
      await sleep(Math.min(wait, untilDeadline));
      // Each request gets a timeout of its own, a stalled connection
      // would otherwise hang the poll. The last one before the
      // deadline still gets a second.
      const requestTimeout = Math.min(
        POLL_REQUEST_TIMEOUT_MS,
        Math.max(deadline - Date.now(), 1_000),
      );
      try {
        const update = await request<{ id: string }, Update>(
          "/read",
          "GetUpdate",
          { id: update_id },
          "POST",
          AbortSignal.timeout(requestTimeout),
        );
        failures = 0;
        failingSince = undefined;
        status = update.status;
        if (update.status === UpdateStatus.Complete) {
          return update;
        }
      } catch (error) {
        if (!transientFailure(error)) throw error;
        failures += 1;
        failingSince ??= Date.now();
        if (Date.now() - failingSince > POLL_MAX_FAILING_MS) {
          throw withNote(
            error,
            `Stopped polling Update ${update_id} after failing for ${POLL_MAX_FAILING_MS / 60_000} minutes, the execution may still be running`,
          );
        }
      }
      if (Date.now() >= deadline) {
        throw timedOut();
      }
    }
  };

  const core_version = () => read("GetVersion", {}).then((res) => res.version);

  type UpdateWebsocketHandlers = {
    on_update: (update: UpdateListItem) => void;
    on_login?: () => void;
    on_open?: () => void;
    on_close?: () => void;
    /** The user is no longer valid (disabled / deleted / bad credentials). */
    on_invalid_user?: (msg: any) => void;
  };

  const get_update_websocket = (handlers: UpdateWebsocketHandlers) => {
    if (state.sign) {
      throw new Error(
        "get_update_websocket can't sign the websocket upgrade, which is asynchronous: a signing-key client subscribes with subscribe_to_update_websocket",
      );
    }
    return connect_update_websocket(handlers);
  };

  /**
   * The update websocket, opened: with a signing key, its upgrade is
   * signed (node's `WebSocket` sends the headers it is given, as the
   * Rust client's does), and Core logs the socket in from it, no login
   * message. Signed as the requests are: with both keys where the
   * runtime has ML-DSA-65 (six headers, about 7 KB, which a proxy in
   * front of Core has to let through), with the Ed25519 key alone
   * otherwise, which Core refuses before the switch for an enrolled
   * key. Otherwise the first message logs in
   * ([attach_update_handlers]).
   */
  const open_update_websocket = async (): Promise<WebSocket> => {
    const endpoint = url.replace("http", "ws") + UPDATE_WS_PATH;
    if (!state.keys || !state.host) return new WebSocket(endpoint);
    const headers = await signedRequestHeaders(
      await state.keys,
      state.host,
      "GET",
      UPDATE_WS_PATH,
      "",
    );
    try {
      // A browser's WebSocket takes protocols here and can't send
      // headers (the object is no protocol: a SyntaxError): the signed
      // socket is for node.
      return new WebSocket(endpoint, { headers } as unknown as string[]);
    } catch (error) {
      throw new Error(SIGNED_UPDATE_WEBSOCKET_UNSUPPORTED, { cause: error });
    }
  };

  /**
   * [get_update_websocket], also telling when Core refused the
   * credentials (a `[401 Unauthorized]: ...` / `[403 Forbidden]: ...`
   * login reply) or the user (`INVALID_USER`), rather than failing
   * the login otherwise (eg. `[429 Too Many Requests]: ...`).
   */
  const connect_update_websocket = (
    handlers: UpdateWebsocketHandlers & {
      on_refused?: (status: number | undefined, message: string) => void;
    },
  ) =>
    attach_update_handlers(
      new WebSocket(url.replace("http", "ws") + UPDATE_WS_PATH),
      handlers,
    );

  /**
   * Logs `ws` in with its first message, unless its upgrade was signed
   * (Core answers `LOGGED_IN` on its own then), and delivers what Core
   * sends to the handlers.
   */
  const attach_update_handlers = (
    ws: WebSocket,
    {
      on_update,
      on_login,
      on_open,
      on_close,
      on_invalid_user,
      on_refused,
    }: UpdateWebsocketHandlers & {
      on_refused?: (status: number | undefined, message: string) => void;
    },
  ) => {
    // Handle login on websocket open
    ws.addEventListener("open", () => {
      on_open?.();
      if (options.type === "signing-key") return;
      const login_msg: WsLoginMessage =
        options.type === "jwt"
          ? {
              type: "Jwt",
              params: {
                jwt: options.params.jwt,
              },
            }
          : {
              type: "ApiKeys",
              params: {
                key: options.params.key,
                secret: options.params.secret,
              },
            };
      ws.send(JSON.stringify(login_msg));
    });

    ws.addEventListener("message", ({ data }: MessageEvent) => {
      if (data == "LOGGED_IN") return on_login?.();
      let message: any;
      try {
        message = JSON.parse(data);
      } catch {
        // eg. the "[401 Unauthorized]: ..." login failure text
        const status = wsLoginFailureStatus(String(data));
        if (status === 401 || status === 403) {
          on_refused?.(status, String(data));
        }
        return on_invalid_user?.(String(data));
      }
      // Control frame sent by Core before it closes the socket
      // when the user is no longer valid (disabled / deleted).
      if (message?.type === "INVALID_USER") {
        on_refused?.(undefined, String(message.msg ?? "INVALID_USER"));
        return on_invalid_user?.(message.msg);
      }
      if (!message?.target || !message?.operation) return;
      on_update(message);
    });

    if (on_close) {
      ws.addEventListener("close", on_close);
    }

    return ws;
  };

  /**
   * Why Core refused a signed upgrade, which closes the socket without
   * a reply the client can read (unlike a refused login message): a
   * signed probe over http asks. `undefined` when the probe passes (the
   * socket closed for another reason) or fails otherwise (Core
   * unreachable, rate limiting), which is retried.
   */
  const signed_refusal = async (): Promise<
    { status: number; message: string } | undefined
  > => {
    try {
      await read("GetVersion", {});
      return undefined;
    } catch (error) {
      const e = error as Partial<RequestError> | undefined;
      if ((e?.status === 401 || e?.status === 403) && e.server) {
        return {
          status: e.status,
          message: `[${e.status}]: ${e.result?.error ?? "Unauthorized"}`,
        };
      }
      return undefined;
    }
  };

  const subscribe_to_update_websocket = async ({
    on_update,
    on_open,
    on_login,
    on_close,
    on_invalid_user,
    retry = true,
    retry_timeout_ms = 5_000,
    cancel = new CancelToken(),
    on_cancel,
  }: {
    on_update: (update: UpdateListItem) => void;
    on_login?: () => void;
    on_open?: () => void;
    on_close?: () => void;
    /**
     * Core refused the login, or the user is no longer valid
     * (disabled / deleted / logged out). Also called for a login
     * which failed otherwise (eg. `[429 Too Many Requests]: ...`),
     * which is retried.
     */
    on_invalid_user?: (msg: any) => void;
    retry?: boolean;
    retry_timeout_ms?: number;
    cancel?: CancelToken;
    on_cancel?: () => void;
  }): Promise<UpdateSubscriptionEnd> => {
    // What fails every try the same way ends the subscription at once,
    // rejecting as the client's other calls do, rather than being
    // retried (and logged) forever. A key which doesn't parse: the
    // RequestError its requests reject with (`status: 1`, the reason
    // as the `trace`, never the key).
    if (state.keys) {
      try {
        await state.keys;
      } catch (error) {
        throw requestFailed(error);
      }
    }
    while (true) {
      if (cancel.cancelled) {
        on_cancel?.();
        return { type: "Cancelled" };
      }

      // Also a socket the runtime won't make: a browser's `WebSocket`,
      // which can't send the signed upgrade's headers, or a url it
      // doesn't take. Making one reaches nothing yet: Core being down
      // shows as the socket closing, which is retried below.
      const socket = await open_update_websocket();

      try {
        // Whether Core refused the credentials (`[401 Unauthorized]`
        // / `[403 Forbidden]`) or the user (`INVALID_USER`). Logging
        // in again would be refused too, and each refusal counts
        // against Core's per IP auth rate limit, which every client
        // on this IP shares.
        let refused: { status?: number; message: string } | undefined;
        let logged_in = false;
        const ws = attach_update_handlers(socket, {
          on_open,
          on_login: () => {
            logged_in = true;
            on_login?.();
          },
          on_update,
          on_close,
          on_invalid_user,
          on_refused: (status, message) => {
            refused = { status, message };
          },
        });
        // The close event comes after every message Core sent before
        // closing (eg. `INVALID_USER`), unlike the `readyState` change.
        let closed = false;
        ws.addEventListener("close", () => {
          closed = true;
        });

        // This while loop will end when the socket is closed
        while (!closed) {
          if (cancel.cancelled) ws.close();
          // Sleep for a bit before checking for websocket closed
          await new Promise((resolve) => setTimeout(resolve, 500));
        }

        if (cancel.cancelled) {
          // Handled above, without waiting to retry first.
          continue;
        }

        if (!refused && state.sign && !logged_in) {
          // A refused signed upgrade closes the socket before it
          // opens, with nothing to read: ask over http.
          const refusal = await signed_refusal();
          if (refusal) {
            on_invalid_user?.(refusal.message);
            refused = refusal;
          }
        }

        if (refused) {
          return { type: "Refused", ...refused };
        }

        if (retry) {
          // Sleep for a bit before retrying connection to avoid spam.
          await new Promise((resolve) => setTimeout(resolve, retry_timeout_ms));
        } else {
          return { type: "Closed" };
        }
      } catch (error) {
        console.error(error);
        if (retry) {
          // Sleep for a bit before retrying (eg. a handler threw).
          await new Promise((resolve) => setTimeout(resolve, retry_timeout_ms));
        } else {
          return { type: "Closed" };
        }
      }
    }
  };

  const {
    connect_terminal,
    execute_terminal,
    execute_terminal_stream,
    execute_server_terminal,
    execute_container_terminal,
    execute_stack_service_terminal,
    execute_deployment_terminal,
    execute_container_exec,
    execute_deployment_exec,
    execute_stack_exec,
  } = terminal_methods(url, state);

  return {
    /**
     * Call the `/auth` api.
     *
     * ```
     * const { jwt } = await komodo.auth.login("LoginLocalUser", {
     *   username: "test-user",
     *   password: "test-pass"
     * });
     * ```
     *
     * https://docs.rs/mogh_auth_client/latest/mogh_auth_client/api/index.html
     */
    auth,
    /**
     * Get the current (calling) user.
     *
     * ```
     * const user = await komodo.getUser();
     * ```
     *
     * https://docs.rs/komodo_client/latest/komodo_client/entities/user/struct.User.html
     */
    getUser,
    /**
     * Call the `/read` api.
     *
     * ```
     * const stack = await komodo.read("GetStack", {
     *   stack: "my-stack"
     * });
     * ```
     *
     * https://docs.rs/komodo_client/latest/komodo_client/api/read/index.html
     */
    read,
    /**
     * Call the `/write` api.
     *
     * ```
     * const build = await komodo.write("UpdateBuild", {
     *   id: "my-build",
     *   config: {
     *     version: "1.0.4"
     *   }
     * });
     * ```
     *
     * https://docs.rs/komodo_client/latest/komodo_client/api/write/index.html
     */
    write,
    /**
     * Call the `/execute` api.
     *
     * ```
     * const update = await komodo.execute("DeployStack", {
     *   stack: "my-stack"
     * });
     * ```
     *
     * NOTE. These calls return immediately when the update is created, NOT when the execution task finishes.
     * To have the call only return when the task finishes, use [execute_and_poll].
     *
     * https://docs.rs/komodo_client/latest/komodo_client/api/execute/index.html
     */
    execute,
    /**
     * Call the `/execute` api, and poll the update until the task has completed.
     *
     * ```
     * const update = await komodo.execute_and_poll("DeployStack", {
     *   stack: "my-stack"
     * });
     * ```
     *
     * Polls like [poll_update_until_complete], which takes the same `options`.
     * Rejects when the Update can't be followed (Core answered without its id).
     * For a batch execution, an Update which can't be followed to completion is
     * returned as an `Err` item, like the executions which failed to start.
     *
     * https://docs.rs/komodo_client/latest/komodo_client/api/execute/index.html
     */
    execute_and_poll,
    /**
     * Poll an Update (returned by the `execute` calls) until the `status` is `Complete`.
     * https://docs.rs/komodo_client/latest/komodo_client/entities/update/struct.Update.html#structfield.status.
     *
     * Polls failing for a while (Core restarting, a proxy's `502`, a `429`) are retried with
     * backoff, for up to 5 minutes in a row. Other failures reject at once. Gives up after
     * `timeout_ms` (default 24 hours), rejecting with a [RequestError] with `status: 0`.
     *
     * ```
     * const update = await komodo.poll_update_until_complete(id, { timeout_ms: 600_000 });
     * ```
     */
    poll_update_until_complete,
    /** Returns the version of Komodo Core the client is calling to. */
    core_version,
    /**
     * Connects to update websocket, performs login and attaches handlers,
     * and returns the WebSocket handle.
     */
    get_update_websocket,
    /**
     * Subscribes to the update websocket with automatic reconnect loop.
     *
     * Note. Awaiting this method only finishes once cancelled, or once
     * Core refuses the login (bad credentials, `[401 Unauthorized]` /
     * `[403 Forbidden]`) or the user (disabled / deleted,
     * `INVALID_USER`), after calling `on_invalid_user`: logging in
     * again would only be refused again, and count against Core's auth
     * rate limit. It resolves with the reason ([UpdateSubscriptionEnd]),
     * the refusal included.
     *
     * It rejects at once, trying nothing more, when no try could
     * succeed: a signing key which doesn't parse (with the
     * [RequestError] the client's requests reject with, `status: 1`),
     * a `WebSocket` which can't send the signed upgrade's headers (a
     * browser's, for a signing key) or a url it refuses.
     */
    subscribe_to_update_websocket,
    /**
     * Subscribes to terminal io over websocket message,
     * for use with xtermjs.
     */
    connect_terminal,
    /**
     * Executes a command on a given target / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_terminal(
     *   {
     *     target: {
     *       type: "Server",
     *       params: {
     *         server: "my-server"
     *       }
     *     },
     *     terminal: "name",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     init: {
     *       command: "bash",
     *       recreate: Types.TerminalRecreateMode.Always
     *     }
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_terminal,
    /**
     * Executes a command on a given target / terminal,
     * and returns a stream to process the output as it comes in.
     *
     * Note. The final line of the stream will usually be
     * `__KOMODO_EXIT_CODE:0` (see `KOMODO_EXIT_CODE`). The number
     * is the exit code of the command.
     *
     * If this line is NOT present, it means the stream
     * was terminated early, ie like running `exit`.
     *
     * ```ts
     * const stream = await komodo.execute_terminal_stream({
     *   target: {
     *     type: "Server",
     *     params: {
     *       server: "my-server"
     *     }
     *   },
     *   terminal: "name",
     *   command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *   init: {
     *     command: "bash",
     *     recreate: Types.TerminalRecreateMode.Always
     *   }
     * });
     *
     * for await (const line of stream) {
     *   console.log(line);
     * }
     * ```
     */
    execute_terminal_stream,
    /**
     * Executes a command on a given Server / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_server_terminal(
     *   {
     *     server: "my-server",
     *     terminal: "name",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     init: {
     *       command: "bash",
     *       recreate: Types.TerminalRecreateMode.Always
     *     }
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_server_terminal,
    /**
     * Executes a command on a given Server / Container / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_container_terminal(
     *   {
     *     server: "my-server",
     *     container: "my-container",
     *     terminal: "name",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     init: {
     *       command: "bash",
     *       recreate: Types.TerminalRecreateMode.Always
     *     }
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_container_terminal,
    /**
     * Executes a command on a given Stack / service / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_stack_service_terminal(
     *   {
     *     stack: "my-stack",
     *     service: "my-service",
     *     terminal: "name",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     init: {
     *       command: "bash",
     *       recreate: Types.TerminalRecreateMode.Always
     *     }
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_stack_service_terminal,
    /**
     * Executes a command on a given Deployment / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_deployment_terminal(
     *   {
     *     deployment: "my-deployemnt",
     *     terminal: "name",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     init: {
     *       command: "bash",
     *       recreate: Types.TerminalRecreateMode.Always
     *     }
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_deployment_terminal,
    /**
     * Executes a command on a given Server / Container / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_container_exec(
     *   {
     *     server: "my-server",
     *     container: "my-container",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     shell: "bash",
     *     terminal: "name",
     *     recreate: Types.TerminalRecreateMode.Always,
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_container_exec,
    /**
     * Executes a command on a given Deployment / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_deployment_exec(
     *   {
     *     deployment: "my-deployemnt",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     shell: "bash",
     *     terminal: "name",
     *     recreate: Types.TerminalRecreateMode.Always,
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_deployment_exec,
    /**
     * Executes a command on a given Stack / service / terminal,
     * and gives callbacks to handle the output as it comes in.
     *
     * ```ts
     * await komodo.execute_stack_exec(
     *   {
     *     stack: "my-stack",
     *     service: "my-service",
     *     command: 'for i in {1..3}; do echo "$i"; sleep 1; done',
     *     shell: "bash",
     *     terminal: "name",
     *     recreate: Types.TerminalRecreateMode.Always
     *   },
     *   {
     *     onLine: (line) => console.log(line),
     *     onFinish: (code) => console.log("Finished:", code),
     *   }
     * );
     * ```
     */
    execute_stack_exec,
  };
}

/**
 * The key pair of `privateKey`, parsed once and awaited by the requests
 * signed with it: a key which doesn't parse rejects them, not the
 * process (the rejection is handled where it is awaited).
 */
function parsedKeys(privateKey: string): Promise<SigningKeys> {
  const keys = signingKeys(privateKey);
  keys.catch(() => {});
  return keys;
}
