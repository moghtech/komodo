import { type RequestError, type RequestSigner, type SigningKeys } from "./mogh_auth_client.lib.js";
import { ExecuteResponses, ReadResponses, WriteResponses } from "./responses.js";
import { KOMODO_EXIT_CODE, TerminalCallbacks } from "./terminal.js";
import { BatchExecutionResponseItem, ConnectTerminalQuery, ExecuteRequest, ExecuteTerminalBody, ReadRequest, Update, UpdateListItem, User, WriteRequest } from "./types.js";
export * as MoghAuth from "./mogh_auth_client.lib.js";
export * as Types from "./types.js";
export { generateSigningKey, hybridPublicKey, postQuantumSignaturesSupported, signingKeys, } from "./mogh_auth_client.lib.js";
export type { SignatureScheme, SigningKeys } from "./mogh_auth_client.lib.js";
export type { ExecuteResponses, ReadResponses, WriteResponses, TerminalCallbacks, RequestError, };
export { KOMODO_EXIT_CODE };
/**
 * How long polling an Update waits for it to complete by default.
 * Longer than executions take: it only keeps a caller from waiting
 * forever on an Update which never completes.
 */
export declare const DEFAULT_POLL_TIMEOUT_MS: number;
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
/** Why [subscribe_to_update_websocket] stopped. */
export type UpdateSubscriptionEnd = {
    type: "Cancelled";
}
/**
 * Core refused the login (eg. `[401 Unauthorized]: ...` for
 * a deleted api key) or the user (`INVALID_USER`, disabled /
 * deleted): logging in again would be refused too.
 */
 | {
    type: "Refused";
    status?: number;
    message: string;
}
/** The socket closed, and `retry` is off. */
 | {
    type: "Closed";
};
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
export type InitOptions = {
    type: "jwt";
    params: {
        jwt: string;
    };
} | {
    type: "api-key";
    params: {
        key: string;
        secret: string;
    };
} | {
    type: "signing-key";
    params: {
        privateKey: string;
    };
};
export declare class CancelToken {
    cancelled: boolean;
    constructor();
    cancel(): void;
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
/**
 * Initialize a new client for Komodo. The url may end with `/`
 * (eg. `https://komodo.example.com/`): it is trimmed, the paths
 * start with one.
 */
export declare function KomodoClient(url: string, options: InitOptions): {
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
    auth: {
        login: <T extends import("./mogh_auth_client.types.js").LoginRequest["type"], Req extends Extract<import("./mogh_auth_client.types.js").LoginRequest, {
            type: T;
        }>>(type: T, params: Req["params"]) => Promise<import("./mogh_auth_client.lib.js").LoginResponses[Req["type"]]>;
        manage: <T extends import("./mogh_auth_client.types.js").ManageRequest["type"], Req extends Extract<import("./mogh_auth_client.types.js").ManageRequest, {
            type: T;
        }>>(type: T, params: Req["params"]) => Promise<import("./mogh_auth_client.lib.js").ManageResponses[Req["type"]]>;
        tokenExchange: (subjectToken: string, subjectTokenType?: "urn:ietf:params:oauth:token-type:id_token" | "urn:ietf:params:oauth:token-type:jwt") => Promise<import("./mogh_auth_client.types.js").TokenExchangeResponse>;
        externalLogin: (providerSlug: string) => void;
        externalLinkUrl: (providerSlug: string) => string;
        externalLink: (providerSlug: string) => Promise<void>;
    };
    /**
     * Get the current (calling) user.
     *
     * ```
     * const user = await komodo.getUser();
     * ```
     *
     * https://docs.rs/komodo_client/latest/komodo_client/entities/user/struct.User.html
     */
    getUser: () => Promise<User>;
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
    read: <T extends ReadRequest["type"], Req extends Extract<ReadRequest, {
        type: T;
    }>>(type: T, params: Req["params"]) => Promise<ReadResponses[Req["type"]]>;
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
    write: <T extends WriteRequest["type"], Req extends Extract<WriteRequest, {
        type: T;
    }>>(type: T, params: Req["params"]) => Promise<WriteResponses[Req["type"]]>;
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
    execute: <T extends ExecuteRequest["type"], Req extends Extract<ExecuteRequest, {
        type: T;
    }>>(type: T, params: Req["params"]) => Promise<ExecuteResponses[Req["type"]]>;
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
    execute_and_poll: <T extends ExecuteRequest["type"], Req extends Extract<ExecuteRequest, {
        type: T;
    }>>(type: T, params: Req["params"], options?: PollOptions) => Promise<(Update | BatchExecutionResponseItem)[] | Update>;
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
    poll_update_until_complete: (update_id: string, { timeout_ms, interval_ms, }?: PollOptions) => Promise<Update>;
    /** Returns the version of Komodo Core the client is calling to. */
    core_version: () => Promise<string>;
    /**
     * Connects to update websocket, performs login and attaches handlers,
     * and returns the WebSocket handle.
     */
    get_update_websocket: (handlers: {
        on_update: (update: UpdateListItem) => void;
        on_login?: () => void;
        on_open?: () => void;
        on_close?: () => void;
        /** The user is no longer valid (disabled / deleted / bad credentials). */
        on_invalid_user?: (msg: any) => void;
    }) => WebSocket;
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
    subscribe_to_update_websocket: ({ on_update, on_open, on_login, on_close, on_invalid_user, retry, retry_timeout_ms, cancel, on_cancel, }: {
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
    }) => Promise<UpdateSubscriptionEnd>;
    /**
     * Subscribes to terminal io over websocket message,
     * for use with xtermjs.
     */
    connect_terminal: ({ query: { target, terminal, init }, on_message, on_login, on_open, on_close, }: {
        query: ConnectTerminalQuery;
    } & TerminalCallbacks) => WebSocket;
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
    execute_terminal: (request: ExecuteTerminalBody, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_terminal_stream: (request: ExecuteTerminalBody) => Promise<AsyncIterable<string>>;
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
    execute_server_terminal: ({ server, terminal, command, init, }: {
        server: string;
        terminal?: string;
        command: string;
        init?: import("./types.js").InitTerminal;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_container_terminal: ({ server, container, terminal, command, init, }: {
        server: string;
        container: string;
        terminal?: string;
        command: string;
        init?: import("./types.js").InitTerminal;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_stack_service_terminal: ({ stack, service, terminal, command, init, }: {
        stack: string;
        service: string;
        terminal?: string;
        command: string;
        init?: import("./types.js").InitTerminal;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_deployment_terminal: ({ deployment, terminal, command, init, }: {
        deployment: string;
        terminal?: string;
        command: string;
        init?: import("./types.js").InitTerminal;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_container_exec: ({ server, container, shell, command, terminal, recreate, }: {
        server: string;
        container: string;
        shell: string;
        command: string;
        terminal?: string;
        recreate?: import("./types.js").TerminalRecreateMode;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_deployment_exec: ({ deployment, shell, command, terminal, recreate, }: {
        deployment: string;
        shell: string;
        command: string;
        terminal?: string;
        recreate?: import("./types.js").TerminalRecreateMode;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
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
    execute_stack_exec: ({ stack, service, shell, command, terminal, recreate, }: {
        stack: string;
        service: string;
        shell: string;
        command: string;
        terminal?: string;
        recreate?: import("./types.js").TerminalRecreateMode;
    }, callbacks?: import("./terminal.js").ExecuteCallbacks) => Promise<void>;
};
