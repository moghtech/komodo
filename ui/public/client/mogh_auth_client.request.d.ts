import { type RequestSigner } from "./mogh_auth_client.signature.js";
/**
 * A failed request, as the promises of `MoghAuthClient` and
 * `fetchJson` reject.
 */
export type RequestError = {
    /**
     * The http status. `1` when the server wasn't reached (network /
     * CORS failure), or answered with a redirect which the request
     * doesn't follow: one carrying an api key or a signature, and every
     * request of `MoghAuthClient`.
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
 * - a signing key, as a `RequestSigner` (`requestSigner`): every
 *   request is signed right before it is sent (`fetchSignedJson`), the
 *   key itself is never sent. It has no static headers:
 *   `credentialHeaders` gives none for it, `credentialSigner` gives
 *   the signer.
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
} | {
    sign: RequestSigner;
};
/**
 * The headers which send `credential` (see `ClientCredential`): none
 * for a signing key, whose requests go through `fetchSignedJson` with
 * `credentialSigner`. Send a request with an api key through
 * `fetchJson` / `fetchResponse`, or with `redirect: "error"` (see
 * `fetchResponse`).
 */
export declare function credentialHeaders(credential: ClientCredential | undefined): Record<string, string>;
/** The signer of a signing key credential, `undefined` for the others. */
export declare function credentialSigner(credential: ClientCredential | undefined): RequestSigner | undefined;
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
 * A request carrying a credential (an api key `X-API-KEY` /
 * `X-API-SECRET`, a signature `X-API-SIGNATURE`, or a JWT in
 * `Authorization`) doesn't follow redirects, unless `init.redirect`
 * says otherwise: a redirect rejects with `status: 1`. One rule for
 * every credential. `fetch` outside a browser (node, Deno, a Komodo
 * Action) drops only `Authorization` (and the browser's cookies) on a
 * redirect to another origin, and sends the other headers on to
 * wherever it points: the login page of an SSO proxy in front of the
 * server, or the new address of a server which moved, would get the
 * api key. And whatever the header, a `307` / `308` sends the body
 * again, which carries secret values in the apps' apis.
 *
 * A url with credentials (`user:password@`) is refused before `fetch`
 * (`refuseUrlCredentials`), with an error which doesn't repeat them.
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
 * The error of a signed request which carries other credentials: an api
 * key, or an `Authorization` header holding a jwt (`authorizationHoldsJwt`).
 * The server would take those over the signature, and count what it
 * makes of them against the client: it is not sent.
 */
export declare const OTHER_CREDENTIALS = "The request carries other credentials (an Authorization header holding a jwt: the Bearer scheme, or no scheme; or an api key), which the server takes over the signature";
/**
 * The error of a request to a url with credentials (`user:password@`),
 * on every request path of the package (`refuseUrlCredentials`).
 * `fetch` refuses such a url, and its own error repeats the url,
 * password included, into the `RequestError` UIs show and scripts log.
 * The credentials of a proxy in front of the server go as an
 * `Authorization: Basic ...` header, which the server passes over next
 * to an api key or a signature.
 */
export declare const URL_CREDENTIALS = "The url carries credentials (user:password@), which fetch does not send: leave them out of the url, and pass a proxy's credentials as an `Authorization: Basic ...` header instead, which the server passes over next to an api key or a signature";
/**
 * Throws a `RequestError` (`status: 1`, `URL_CREDENTIALS`) for a url
 * with credentials, before `fetch` would throw its own error repeating
 * them. The url is read as `fetch` resolves it: against the page in a
 * browser (a protocol relative `//user:password@host` included).
 */
export declare function refuseUrlCredentials(url: string | URL): void;
/**
 * Send a request signed with a signing key (`sign`, see
 * `requestSigner`), and resolve with its `200` response. Rejects with a
 * `RequestError` otherwise, like `fetchResponse`, and never with
 * anything else: a key which doesn't parse, or a request no server
 * could accept, reject with `status: 1` and the reason as the `trace`.
 *
 * The body (a string or bytes, nothing else: it is sent exactly as
 * signed) is signed right before each attempt, with a new timestamp
 * and nonce. The signature is made before the request is sent, so the
 * time to connect (DNS, TCP and TLS of a new connection) counts
 * against the timestamp tolerance of the server, a second by default:
 * on a slow link the first request over a new connection can arrive
 * too late. The server tells so (`401`, `SIGNED_AT_ANOTHER_TIME`),
 * which it finds out before anything else and counts against nobody.
 * Then the request goes out once more, signed anew, over a connection
 * opened before it is signed: an unsigned `HEAD` to the url opens it,
 * which carries no credential of the server (at most the `Basic`
 * header of a proxy, below), and `init.signal` stops like the request.
 * Only once: any other answer, a second refusal included, is the
 * result.
 *
 * A signed request follows no redirect (`redirect: "error"`) and
 * carries no cookies (`credentials: "omit"`), unless `init` sets
 * either. The credentials the server takes over the signature are
 * refused (`OTHER_CREDENTIALS`): an api key, and an `Authorization`
 * holding a jwt (the `Bearer` scheme, or no scheme), in `init` or among
 * the headers of the signer. An `Authorization` of another scheme is
 * sent along: behind a proxy doing basic auth, pass its credentials as
 * `Authorization: Basic ...`, which the server passes over next to the
 * signature. A url with credentials (`user:password@`) is refused,
 * naming that header: `fetch` does not send one. The signature's own
 * headers among `init.headers` are dropped: the signer's replace them.
 *
 * Nothing is sent again with the other signature scheme: a server is
 * upgraded before its clients. But the two refusals which say the
 * scheme is the matter get a first line in their `trace` saying what
 * to do: a request signed with the Ed25519 key alone which the server
 * refuses (`401`, `POST_QUANTUM_SIGNATURE_REQUIRED`: the key is
 * enrolled, or the server takes nothing else), and a request signed
 * with both keys which a server before mogh_auth 12 refuses (`401
 * X-API-SIGNATURE is not a signature (64 bytes, base64)`). The server's
 * `error` stays as it is.
 */
export declare function fetchSignedResponse(input: string | URL, init: RequestInit, sign: RequestSigner): Promise<Response>;
/**
 * `fetchSignedResponse`, resolving with the json of the `200` response
 * (`responseJson`). Rejects with a `RequestError` on any failure.
 *
 * ```ts
 * const sign = requestSigner(signingKeys(privateKey));
 * const notes = await fetchSignedJson<Note[]>(`${url}/read/ListNotes`, {
 *   method: "POST",
 *   body: JSON.stringify({}),
 *   headers: { "content-type": "application/json" },
 * }, sign);
 * ```
 */
export declare function fetchSignedJson<Res>(input: string | URL, init: RequestInit, sign: RequestSigner): Promise<Res>;
/**
 * Send a request with `credential` (see `ClientCredential`), and
 * resolve with its `200` response: the way every client sends its
 * requests, so the policy lives in one place.
 * - A signing key (`credentialSigner`): the request is signed
 *   (`fetchSignedResponse`), without cookies and following no
 *   redirect unless `init` sets either.
 * - Any other credential: its headers (`credentialHeaders`; a header of
 *   `init` of the same name wins) and the session cookie
 *   (`credentials: "include"`, unless `init` sets it), through
 *   `fetchResponse`: a request with an api key or a JWT follows no
 *   redirect.
 *
 * Rejects with a `RequestError` only, like both.
 *
 * ```ts
 * const response = await fetchResponseWithCredential(
 *   `${url}/terminal/execute`,
 *   { method: "POST", body, headers: { "content-type": "application/json" } },
 *   state,
 * );
 * ```
 */
export declare function fetchResponseWithCredential(input: string | URL, init: RequestInit, credential: ClientCredential | undefined): Promise<Response>;
/**
 * `fetchResponseWithCredential`, resolving with the json of the `200`
 * response (`responseJson`). Rejects with a `RequestError` on any
 * failure.
 *
 * ```ts
 * const notes = await fetchJsonWithCredential<Note[]>(
 *   `${url}/read/ListNotes`,
 *   {
 *     method: "POST",
 *     body: JSON.stringify({}),
 *     headers: { "content-type": "application/json" },
 *   },
 *   credential,
 * );
 * ```
 */
export declare function fetchJsonWithCredential<Res>(input: string | URL, init: RequestInit, credential: ClientCredential | undefined): Promise<Res>;
/**
 * Whether the url carries credentials (`user:password@`), read as
 * `fetch` resolves it: against the page in a browser, so a protocol
 * relative `//user:password@host` counts too; outside one against any
 * origin, for the same reason.
 */
export declare function urlHasCredentials(url: string | URL): boolean;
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