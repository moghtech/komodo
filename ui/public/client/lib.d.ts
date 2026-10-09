import { type RequestError } from "npm:mogh_auth_client@^8.0.0";
import { ExecuteResponses, ReadResponses, WriteResponses } from "./responses.js";
import { KOMODO_EXIT_CODE, TerminalCallbacks } from "./terminal.js";
import { BatchExecutionResponseItem, ConnectTerminalQuery, ExecuteRequest, ExecuteTerminalBody, ReadRequest, Update, UpdateListItem, User, WriteRequest } from "./types.js";
export * as MoghAuth from "npm:mogh_auth_client@^8.0.0";
export * as Types from "./types.js";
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
        login: <T extends import("npm:mogh_auth_client@^8.0.0/dist/types.js").LoginRequest["type"], Req extends Extract<import("npm:mogh_auth_client@^8.0.0/dist/types.js").LoginRequest, {
            type: T;
        }>>(type: T, params: Req["params"]) => Promise<import("npm:mogh_auth_client@^8.0.0").LoginResponses[Req["type"]]>;
        manage: <T extends import("npm:mogh_auth_client@^8.0.0/dist/types.js").ManageRequest["type"], Req extends Extract<import("npm:mogh_auth_client@^8.0.0/dist/types.js").ManageRequest, {
            type: T;
        }>>(type: T, params: Req["params"]) => Promise<import("npm:mogh_auth_client@^8.0.0").ManageResponses[Req["type"]]>;
        tokenExchange: (subjectToken: string, subjectTokenType?: "urn:ietf:params:oauth:token-type:id_token" | "urn:ietf:params:oauth:token-type:jwt") => Promise<import("npm:mogh_auth_client@^8.0.0/dist/types.js").TokenExchangeResponse>;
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
     * https://docs.rs/komodo_client/latest/komodo_client/api/user/index.html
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
