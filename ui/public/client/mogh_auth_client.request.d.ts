/**
 * A failed request, as the promises of `MoghAuthClient` and
 * `fetchJson` reject.
 */
export type RequestError = {
    /**
     * The http status. `1` when the server wasn't reached (network /
     * CORS failure), or answered with a redirect which a request
     * carrying an api key doesn't follow.
     */
    status: number;
    /**
     * The error body: `{ error, trace }` (`{ error, error_description }`
     * for `tokenExchange`). `error` is always a string, as are `trace`'s
     * entries and `error_description`: a json body of another shape (eg.
     * the error of a proxy in front of the server) is reported like a body
     * which isn't json.
     */
    result: {
        error: string;
        trace?: string[];
    } & Record<string, unknown>;
    /**
     * Set when `result` is the server's own error body: json with a
     * string `error` and a `trace` list, as a mogh server answers. Not for
     * the error page of a proxy, nor for the `401` / `403` of an auth
     * gateway in front of the server: those say nothing about the
     * credentials the request was sent with.
     */
    server?: true;
    /** The caught error, if any. */
    error?: unknown;
};
/**
 * The credential a client sends with its requests:
 * - a JWT, sent as `Authorization`. A string is the shorthand
 *   of `{ jwt }`.
 * - an api key, sent as `X-API-KEY` / `X-API-SECRET`.
 *
 * A `jwt` is sent when set, otherwise the api key when both `key` and
 * `secret` are, otherwise nothing: the request then only carries the
 * session cookie (`credentials: "include"`). So the state of an app
 * client, `{ jwt, key, secret }` with the unused ones `undefined`, can
 * be passed as is.
 */
export type ClientCredential = string | {
    jwt?: string | undefined;
} | {
    key: string;
    secret: string;
};
/**
 * The headers which send `credential` (see `ClientCredential`). Send a
 * request with an api key through `fetchJson` / `fetchResponse`, or
 * with `redirect: "error"` (see `fetchResponse`).
 */
export declare function credentialHeaders(credential: ClientCredential | undefined): Record<string, string>;
/**
 * What a request which got no response rejects with: `status: 1`, the
 * caught error and its causes as the `trace`.
 */
export declare function requestFailed(error: unknown): RequestError;
/**
 * What a response other than `200` rejects with: the server's error
 * body when it has its shape (an object whose `error` is a string,
 * keeping only the string lines of its `trace`), otherwise the status
 * and the start of the body.
 */
export declare function responseError(response: Response): Promise<RequestError>;
/**
 * The json body of a `200` response. Rejects with a `RequestError`
 * otherwise (`responseError`), also when the body can't be read or
 * isn't json: eg. the login page of an SSO proxy, or the app's own
 * `index.html` when the url points at the UI rather than the api.
 */
export declare function responseJson<Res>(response: Response): Promise<Res>;
/**
 * Send a request with `fetch`, and resolve with its `200` response,
 * eg. to stream the body. Rejects with a `RequestError` otherwise:
 * `requestFailed` when no response came, `responseError` for another
 * status.
 *
 * A request carrying an api key (`X-API-KEY` / `X-API-SECRET`) doesn't
 * follow redirects, unless `init.redirect` says otherwise: a redirect
 * rejects with `status: 1`. `fetch` outside a browser (node, Deno, a
 * Komodo Action) drops only `Authorization` (and the browser's
 * cookies) on a redirect to another origin, and sends the other
 * headers on to wherever it points: the login page of an SSO proxy in
 * front of the server, or the new address of a server which moved,
 * would get the api key, and a `307` / `308` sends the body again too.
 * A JWT in `Authorization` is safe to follow with.
 */
export declare function fetchResponse(input: string | URL, init?: RequestInit): Promise<Response>;
/**
 * Send a request with `fetch`, and resolve with its json response.
 * Rejects with a `RequestError` on any failure (see `fetchResponse`
 * and `responseJson`), never with anything else.
 *
 * ```ts
 * const notes = await fetchJson<Note[]>(`${url}/read/ListNotes`, {
 *   method: "POST",
 *   body: JSON.stringify({}),
 *   headers: { "content-type": "application/json", authorization: jwt },
 * });
 * ```
 */
export declare function fetchJson<Res>(input: string | URL, init?: RequestInit): Promise<Res>;
/**
 * A readable message for a caught error and its causes.
 * `JSON.stringify` gives `{}` for an `Error`.
 */
export declare function describeError(error: unknown): string[];
export type Body = 
/** Reading the body failed. */
{
    read: false;
    error: unknown;
} | {
    read: true;
    text: string;
    parsed: true;
    json: unknown;
} | {
    read: true;
    text: string;
    parsed: false;
    parseError: unknown;
};
/** The response body, parsed when it is json. */
export declare function readBody(response: Response): Promise<Body>;
/**
 * The parsed error body when it has the shape of the server's
 * errors: an object whose `error` is a string. Other json (the error of
 * a proxy / gateway, eg. `{ "error": { "code": 403 } }`) is not passed
 * on as is, it would break the declared shape of `RequestError.result`.
 */
export declare function errorBody(body: Body): (Record<string, unknown> & {
    error: string;
}) | undefined;
/** The strings of `trace`, when it is a list. */
export declare function traceList(trace: unknown): string[];
/** The start of a response body which isn't the expected json. */
export declare function bodySnippet(text: string): string[];
export declare function statusMessage({ status, statusText }: Response): string;
//# sourceMappingURL=request.d.ts.map