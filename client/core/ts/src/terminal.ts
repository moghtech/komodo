import {
  credentialHeaders,
  fetchResponse,
  fetchSignedResponse,
  type RequestError,
} from "mogh_auth_client";
import { ClientState, Types } from "./lib.js";
import {
  ConnectTerminalQuery,
  ExecuteTerminalBody,
  InitTerminal,
  TerminalTarget,
  WsLoginMessage,
} from "./types.js";

export type TerminalCallbacks = {
  on_message?: (e: MessageEvent<any>) => void;
  on_login?: () => void;
  on_open?: () => void;
  on_close?: () => void;
};

export type ExecuteCallbacks = {
  onLine?: (line: string) => void | Promise<void>;
  onFinish?: (code: string) => void | Promise<void>;
};

// ============== REQUEST ERRORS ==============
// The client rejects with mogh_auth_client's `RequestError`: its
// `status` is the http status, `1` when Core wasn't reached (network /
// CORS failure, no answer in time, or a redirect a request with an api
// key doesn't follow), and `0` when the client gave up on its own (eg.
// polling an Update past the given deadline). `server` is set when the
// error body is Core's own (not a proxy's page, nor an auth gateway's
// `401` / `403` in front of Core).

/** What the client rejects with when it gives up on its own (`status: 0`). */
export function clientError(error: string, trace: string[] = []): RequestError {
  return { status: 0, result: { error, trace } };
}

/**
 * The line `execute_terminal_stream` ends with when the command
 * finished, followed by its exit code: `__KOMODO_EXIT_CODE:0`.
 */
export const KOMODO_EXIT_CODE = "__KOMODO_EXIT_CODE:";

export const terminal_methods = (url: string, state: ClientState) => {
  const connect_terminal = ({
    query: { target, terminal, init },
    on_message,
    on_login,
    on_open,
    on_close,
  }: {
    query: ConnectTerminalQuery;
  } & TerminalCallbacks) => {
    if (state.sign) {
      throw new Error(
        "connect_terminal logs in with a jwt or an api key: a signing-key client runs commands with execute_terminal, over http",
      );
    }
    let url_query = connect_terminal_target_query(target);
    if (terminal) {
      url_query += `&terminal=${encodeURIComponent(terminal)}`;
    }
    if (init?.command) {
      url_query += `&init[command]=${encodeURIComponent(init.command)}`;
    }
    if (init?.recreate) {
      url_query += `&init[recreate]=${encodeURIComponent(init.recreate)}`;
    }
    if (init?.mode) {
      url_query += `&init[mode]=${encodeURIComponent(init.mode)}`;
    }
    const ws = new WebSocket(
      url.replace("http", "ws") + "/ws/terminal?" + url_query,
    );
    // Handle login on websocket open
    ws.onopen = () => {
      const login_msg: WsLoginMessage = state.jwt
        ? {
            type: "Jwt",
            params: {
              jwt: state.jwt,
            },
          }
        : {
            type: "ApiKeys",
            params: {
              key: state.key!,
              secret: state.secret!,
            },
          };
      ws.send(JSON.stringify(login_msg));
      on_open?.();
    };

    ws.onmessage = (e) => {
      if (e.data == "LOGGED_IN") {
        ws.binaryType = "arraybuffer";
        ws.onmessage = (e) => on_message?.(e);
        on_login?.();
        return;
      } else {
        on_message?.(e);
      }
    };

    ws.onclose = () => on_close?.();

    return ws;
  };

  const execute_terminal = async (
    request: ExecuteTerminalBody,
    callbacks?: ExecuteCallbacks,
  ) => {
    const stream = await execute_terminal_stream(request);
    for await (const line of stream) {
      if (line.startsWith("__KOMODO_EXIT_CODE")) {
        await callbacks?.onFinish?.(line.split(":")[1]);
        return;
      } else {
        await callbacks?.onLine?.(line);
      }
    }
    // This is hit if no __KOMODO_EXIT_CODE is sent, ie early exit
    await callbacks?.onFinish?.("Early exit without code");
  };

  const execute_terminal_stream = (request: ExecuteTerminalBody) =>
    execute_stream("/terminal/execute", request);

  const execute_stream = async (
    path: string,
    request: any,
  ): Promise<AsyncIterable<string>> => {
    // Rejects like the other requests; with an api key or a signing
    // key, follows no redirect.
    const init = {
      method: "POST",
      body: JSON.stringify(request),
      headers: { "content-type": "application/json" },
    };
    const response = state.sign
      ? await fetchSignedResponse(url + path, init, state.sign)
      : await fetchResponse(url + path, {
          ...init,
          headers: { ...credentialHeaders(state), ...init.headers },
        });
    if (!response.body) {
      throw {
        status: response.status,
        result: { error: "No response body", trace: [] },
      } satisfies RequestError;
    }
    return response.body
      .pipeThrough(new TextDecoderStream("utf-8"))
      .pipeThrough(
        new TransformStream<string, string>({
          start(_controller) {
            this.tail = "";
          },
          transform(chunk, controller) {
            const data = this.tail + chunk; // prepend any carry‑over
            const parts = data.split(/\r?\n/); // split on CRLF or LF
            this.tail = parts.pop()!; // last item may be incomplete
            for (const line of parts) controller.enqueue(line);
          },
          flush(controller) {
            if (this.tail) controller.enqueue(this.tail); // final unterminated line
          },
        } as Transformer<string, string> & { tail: string }),
      );
  };

  const execute_server_terminal = (
    {
      server,
      terminal,
      command,
      init,
    }: {
      server: string;
      terminal?: string;
      command: string;
      init?: InitTerminal;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_terminal(
      {
        target: { type: "Server", params: { server } },
        terminal,
        command,
        init,
      },
      callbacks,
    );

  const execute_container_terminal = async (
    {
      server,
      container,
      terminal,
      command,
      init,
    }: {
      server: string;
      container: string;
      terminal?: string;
      command: string;
      init?: InitTerminal;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_terminal(
      {
        target: { type: "Container", params: { server, container } },
        terminal,
        command,
        init,
      },
      callbacks,
    );

  const execute_stack_service_terminal = async (
    {
      stack,
      service,
      terminal,
      command,
      init,
    }: {
      stack: string;
      service: string;
      terminal?: string;
      command: string;
      init?: InitTerminal;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_terminal(
      {
        target: { type: "Stack", params: { stack, service } },
        terminal,
        command,
        init,
      },
      callbacks,
    );

  const execute_deployment_terminal = async (
    {
      deployment,
      terminal,
      command,
      init,
    }: {
      deployment: string;
      terminal?: string;
      command: string;
      init?: InitTerminal;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_terminal(
      {
        target: { type: "Deployment", params: { deployment } },
        terminal,
        command,
        init,
      },
      callbacks,
    );

  // LEGACY METHODS
  const execute_container_exec = (
    {
      server,
      container,
      shell,
      command,
      terminal,
      recreate = Types.TerminalRecreateMode.DifferentCommand,
    }: {
      /** Server Id or name */
      server: string;
      /** The container name */
      container: string;
      /** The shell to use (eg. `sh` or `bash`) */
      shell: string;
      /** The command to execute. */
      command: string;
      /** The name of the terminal to connect to */
      terminal?: string;
      /** The behavior if  */
      recreate?: Types.TerminalRecreateMode;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_container_terminal(
      {
        server,
        container,
        command,
        terminal,
        init: {
          command: shell,
          recreate,
        },
      },
      callbacks,
    );

  const execute_deployment_exec = (
    {
      deployment,
      shell,
      command,
      terminal,
      recreate = Types.TerminalRecreateMode.DifferentCommand,
    }: {
      /** Deployment Id or name */
      deployment: string;
      /** The shell to use (eg. `sh` or `bash`) */
      shell: string;
      /** The command to execute. */
      command: string;
      /** The name of the terminal to connect to */
      terminal?: string;
      /** The behavior if  */
      recreate?: Types.TerminalRecreateMode;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_deployment_terminal(
      {
        deployment,
        command,
        terminal,
        init: {
          command: shell,
          recreate,
        },
      },
      callbacks,
    );

  const execute_stack_exec = (
    {
      stack,
      service,
      shell,
      command,
      terminal,
      recreate = Types.TerminalRecreateMode.DifferentCommand,
    }: {
      /** Stack Id or name */
      stack: string;
      /** The service name to connect to */
      service: string;
      /** The shell to use (eg. `sh` or `bash`) */
      shell: string;
      /** The command to execute. */
      command: string;
      /** The name of the terminal to connect to */
      terminal?: string;
      /** The behavior if  */
      recreate?: Types.TerminalRecreateMode;
    },
    callbacks?: ExecuteCallbacks,
  ) =>
    execute_stack_service_terminal(
      {
        stack,
        service,
        command,
        terminal,
        init: {
          command: shell,
          recreate,
        },
      },
      callbacks,
    );

  return {
    connect_terminal,
    execute_terminal,
    execute_terminal_stream,
    // Convenience methods
    execute_server_terminal,
    execute_container_terminal,
    execute_deployment_terminal,
    execute_stack_service_terminal,
    // Legacy convenience methods
    execute_container_exec,
    execute_deployment_exec,
    execute_stack_exec,
  };
};

// Values are user provided (names may contain '&', '#', '+' etc.)
// and must be encoded to survive the query string.
const enc = encodeURIComponent;
const connect_terminal_target_query = (target: TerminalTarget) => {
  const base = `target[type]=${target.type}&`;
  switch (target.type) {
    case "Server":
      return base + `target[params][server]=${enc(target.params.server ?? "")}`;
    case "Container":
      return (
        base +
        `target[params][server]=${enc(target.params.server ?? "")}&target[params][container]=${enc(target.params.container ?? "")}`
      );
    case "Stack":
      return (
        base +
        `target[params][stack]=${enc(target.params.stack ?? "")}&target[params][service]=${enc(target.params.service ?? "")}`
      );
    case "Deployment":
      return (
        base +
        `target[params][deployment]=${enc(target.params.deployment ?? "")}`
      );
  }
};
