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
// Shared with `lib.ts`. Kept in this file, as Core only serves an
// allowlist of the client's files (to Actions).

/** A failed request, as the promises of the client reject. */
export type RequestError = {
  /**
   * The http status. `1` when Core wasn't reached
   * (network / CORS failure, or no answer in time). `0` when the
   * client gave up on its own, eg. polling an Update past the given
   * deadline, or an Update which can't be polled.
   */
  status: number;
  /**
   * Core's error body: `{ error, trace }`, where `error` is always a
   * string and `trace` a list of strings. When the body isn't json (eg.
   * a proxy's `502` page), or is json of another shape (eg. a gateway's
   * `{"error":{"code":403}}`), `error` names the status and `trace`
   * holds the start of the body.
   */
  result: { error: string; trace: string[] } & Record<string, unknown>;
  /**
   * Whether `result` is Core's own error body (json with a string
   * `error` and a `trace` list), rather than eg. a proxy's error page
   * or an auth gateway's `401` / `403` in front of Core.
   */
  core?: true;
  /** The caught error, if any. */
  error?: unknown;
};

/**
 * A readable message for a caught error and its causes.
 * `JSON.stringify` gives `{}` for an `Error`.
 */
function describeError(error: unknown): string[] {
  const messages: string[] = [];
  let current = error;
  for (let depth = 0; depth < 5 && current != null; depth++) {
    if (current instanceof Error) {
      messages.push([current.name, current.message].filter(Boolean).join(": "));
      current = current.cause;
    } else {
      messages.push(String(current));
      break;
    }
  }
  const filtered = messages.filter(Boolean);
  return filtered.length ? filtered : ["Unknown error"];
}

/** The start of a response body which isn't the expected json. */
function bodySnippet(text: string): string[] {
  const snippet = text.replace(/\s+/g, " ").trim();
  if (!snippet) return [];
  return [snippet.length > 500 ? snippet.slice(0, 500) + "..." : snippet];
}

/** What a request which never reached Core rejects with. */
export function requestFailed(error: unknown): RequestError {
  return {
    status: 1,
    result: { error: "Request failed with error", trace: describeError(error) },
    error,
  };
}

/** What the client rejects with when it gives up on its own (`status: 0`). */
export function clientError(error: string, trace: string[] = []): RequestError {
  return { status: 0, result: { error, trace } };
}

/**
 * The line `execute_terminal_stream` ends with when the command
 * finished, followed by its exit code: `__KOMODO_EXIT_CODE:0`.
 */
export const KOMODO_EXIT_CODE = "__KOMODO_EXIT_CODE:";

/** The body of a response, or what the request rejects with. */
async function responseText(response: Response): Promise<string> {
  try {
    return await response.text();
  } catch (error) {
    throw {
      status: response.status,
      result: {
        error: "Failed to get response body",
        trace: describeError(error),
      },
      error,
    } satisfies RequestError;
  }
}

/**
 * What a response other than `200` rejects with: Core's error body
 * when it has its shape (a string `error`, keeping only the strings of
 * `trace`), otherwise the status and the start of the body.
 */
export async function responseError(response: Response): Promise<RequestError> {
  let text: string;
  try {
    text = await responseText(response);
  } catch (error) {
    return error as RequestError;
  }
  let json: unknown;
  try {
    json = JSON.parse(text);
  } catch {
    // Handled below, like json of another shape.
  }
  if (json && typeof json === "object" && !Array.isArray(json)) {
    const body = json as Record<string, unknown>;
    if (typeof body.error === "string") {
      const core = Array.isArray(body.trace);
      const trace = core
        ? (body.trace as unknown[]).filter(
            (line): line is string => typeof line === "string",
          )
        : [];
      return {
        status: response.status,
        result: { ...body, error: body.error, trace },
        ...(core ? { core: true as const } : {}),
      };
    }
  }
  // Not an error of Core, eg. a proxy's 502 page,
  // or its json error of another shape.
  return {
    status: response.status,
    result: {
      error:
        `Request failed with status ${response.status} ${response.statusText}`.trim(),
      trace: bodySnippet(text),
    },
  };
}

/**
 * The json body of a `200` response. Rejects with a [RequestError]
 * otherwise, also when the body can't be read or isn't json.
 */
export async function responseJson<Res>(response: Response): Promise<Res> {
  if (response.status !== 200) throw await responseError(response);
  const text = await responseText(response);
  try {
    return JSON.parse(text) as Res;
  } catch (error) {
    throw {
      status: response.status,
      result: {
        error: "Invalid response body",
        trace: [...describeError(error), ...bodySnippet(text)],
      },
      error,
    } satisfies RequestError;
  }
}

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
    let response: Response;
    try {
      response = await fetch(url + path, {
        method: "POST",
        body: JSON.stringify(request),
        headers: {
          ...(state.jwt
            ? {
                authorization: state.jwt,
              }
            : state.key && state.secret
              ? {
                  "x-api-key": state.key,
                  "x-api-secret": state.secret,
                }
              : {}),
          "content-type": "application/json",
        },
      });
    } catch (error) {
      throw requestFailed(error);
    }
    if (response.status !== 200) throw await responseError(response);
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
        base + `target[params][deployment]=${enc(target.params.deployment ?? "")}`
      );
  }
};
