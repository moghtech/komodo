/** The public key of the signing key, base64 spki der. */
export declare const API_PUBLIC_KEY_HEADER = "x-api-public-key";
/**
 * The host the request is signed for (`urlHost` of the server's
 * address). The server verifies the signature for it, once it is one of
 * the hosts the server is configured with.
 */
export declare const API_HOST_HEADER = "x-api-host";
/** Unix milliseconds, when the request was signed. */
export declare const API_TIMESTAMP_HEADER = "x-api-timestamp";
/** A random value making every signature unique. */
export declare const API_NONCE_HEADER = "x-api-nonce";
/** The base64 of the 64 byte Ed25519 signature. */
export declare const API_SIGNATURE_HEADER = "x-api-signature";
/**
 * The first line of every signed message: the format (`MOGH1`) and the
 * signature primitive. A signature made with the same key for anything
 * else never verifies as a request, and a later format or another
 * primitive gets another first line.
 */
export declare const SIGNED_REQUEST_VERSION = "MOGH1-ED25519";
/**
 * How the error starts (`401`) which a server answers a request with
 * that is signed for a host (`X-API-HOST`) it is not configured with.
 * It is the server which has to change (the address the client uses
 * belongs in its hosts), or the address of the client: no other key
 * would get through.
 */
export declare const SIGNED_FOR_ANOTHER_HOST = "Signed for a host this server is not configured as";
/**
 * How the error starts (`401`) which a server answers a request with
 * whose timestamp is further from its clock than it tolerates. The
 * clocks have to agree (or the request took too long to arrive): a
 * request signed anew may get through, see `fetchSignedJson`.
 */
export declare const SIGNED_AT_ANOTHER_TIME = "Signed at a time too far from the clock of this server";
/**
 * The key pair requests are signed with, parsed once (`signingKeys`)
 * rather than for every request.
 */
export type SigningKeys = {
    /** The private key, usable for `crypto.subtle.sign` only. */
    readonly privateKey: CryptoKey;
    /**
     * The public key, base64 spki der: the form the server stores, sent
     * in `X-API-PUBLIC-KEY`.
     */
    readonly publicKey: string;
};
/** What a request signature covers. Every field is signed as it is given. */
export type SignedRequest = {
    /**
     * The host of the server the request is for (`urlHost`): its
     * lowercase `host[:port]`.
     */
    host: string;
    /** The request method exactly as it is sent (`POST`). */
    method: string;
    /**
     * The path and query the server receives (eg. `/read?x=1`), never
     * the scheme and host.
     */
    pathAndQuery: string;
    /** Unix milliseconds. */
    timestamp: number;
    /** A random value, see `validNonce` and `randomNonce`. */
    nonce: string;
    /** The request body exactly as sent, empty for none. */
    body: Uint8Array | string;
};
/**
 * Parses the private key of a signing key, deriving its public key,
 * for `signedRequestHeaders` and `requestSigner`. The key is taken as
 * mogh_pki takes it:
 * - pkcs8 pem (rfc7468, openssl, `-----BEGIN PRIVATE KEY-----`),
 * - pkcs8 base64 der (the pem body), v1 or v2 (whose embedded public
 *   key is dropped, the key derives it),
 * - raw key bytes: a value of 32 characters or fewer (its UTF-8 bytes,
 *   exactly as given) is the Ed25519 seed itself, zero padded to 32.
 *   That is how the random keys a server hands out (an onboarding or
 *   recovery key of exactly 32 characters) are used. With
 *   `inline: true`, for a key a person writes down, a shorter raw
 *   value is refused instead: `changeme` would be a key anybody finds
 *   from its public key.
 *
 * A value which reads like the path of a key file (`file:...`, `./`,
 * `~/`, a `.key` / `.pem` ending) is refused: it is no key, and taken
 * as raw bytes the path would be the key. A key of another algorithm
 * (an X25519 key), the all zero seed, and an empty value are refused.
 * The errors name the accepted forms, never the value.
 */
export declare function signingKeys(privateKey: string, options?: {
    inline?: boolean;
}): Promise<SigningKeys>;
/**
 * A new Ed25519 key pair: the private key as base64 pkcs8 der (the
 * form `signingKeys` takes, and the one a server's `CreateSigningKey`
 * returns), and the public key as base64 spki der, to register with
 * the server.
 */
export declare function generateSigningKey(): Promise<{
    privateKey: string;
    publicKey: string;
}>;
/**
 * The host a request to `url` (an `http(s)` or `ws(s)` url) is signed
 * for: its lowercase `host[:port]`, without the port when it is the
 * default of the scheme. `https://Example.com/auth` is `example.com`,
 * `http://10.0.0.5:9120` is `10.0.0.5:9120`, and `http://[::1]:80` is
 * `[::1]`. The server derives the hosts it accepts signatures for the
 * same way, from the origins it is configured with.
 *
 * A url with credentials (`https://user:password@example.com`) is an
 * error, which doesn't repeat them: `fetch` does not send such a url
 * (and its own error would repeat them). The credentials of a proxy in
 * front of the server go as an `Authorization: Basic ...` header, which
 * the server passes over next to a signature (`fetchSignedResponse`).
 */
export declare function urlHost(url: string | URL): string;
/**
 * The path and query of `url` as a request to it carries them: percent
 * encoded, without the fragment.
 */
export declare function urlPathAndQuery(url: string | URL): string;
/**
 * Whether `host` has the form a request is signed for and `X-API-HOST`
 * names: what `urlHost` makes of an address, a lowercase `host[:port]`.
 */
export declare function validHost(host: string): boolean;
/**
 * Whether the server accepts `nonce`: 16 to 64 characters of `A-Z`,
 * `a-z`, `0-9`, `-` and `_` (hex and base64url both fit).
 */
export declare function validNonce(nonce: string): boolean;
/** A nonce for a signed request: 16 random bytes as 32 hex characters. */
export declare function randomNonce(): string;
/** The sha256 of a request body as the signature covers it: lowercase hex. */
export declare function bodySha256(body: Uint8Array | string): Promise<string>;
/**
 * Whether `request` is one a server could accept: a host as `urlHost`
 * gives it, a method as one is sent, a path and query as a server
 * receives them (visible ASCII, starting with `/`, without a fragment)
 * and a valid nonce. Throws otherwise, so what a client signs by
 * mistake (a url or a key for the host) is an error here rather than
 * a `401`.
 */
export declare function checkSignedRequest(request: SignedRequest): void;
/**
 * The message which is signed: one line each, joined by `\n` without a
 * trailing one.
 *
 * ```text
 * MOGH1-ED25519
 * {host}
 * {method}
 * {pathAndQuery}
 * {timestamp}
 * {nonce}
 * {sha256(body) hex}
 * ```
 */
export declare function signedMessage(request: SignedRequest): Promise<string>;
/**
 * The signature of `request`: 64 bytes, base64, sent in
 * `X-API-SIGNATURE`. A request no server could accept
 * (`checkSignedRequest`) is an error.
 */
export declare function signRequest(keys: SigningKeys, request: SignedRequest): Promise<string>;
/**
 * The headers authenticating a request made right now to the server at
 * `host` (`urlHost` of its address, never the address itself): the
 * public key, host, timestamp, nonce and signature, a new timestamp
 * and nonce every call. `pathAndQuery` is the path the server receives
 * (where a proxy in front of it strips a prefix, not the one of the
 * url), and `body` exactly the bytes sent (empty for none).
 *
 * The server only accepts the signature for about a second by default,
 * so make them right before sending, and keep the clock of the client
 * synchronized.
 */
export declare function signedRequestHeaders(keys: SigningKeys, host: string, method: string, pathAndQuery: string, body: Uint8Array | string): Promise<Record<string, string>>;
/**
 * `signedRequestHeaders` for a `method` request with `body` sent to
 * `url`: signed for the host of the url (`urlHost`) and its path and
 * query, as they are sent. Where a proxy in front of the server strips
 * a prefix of the path, sign the path the server receives with
 * `signedRequestHeaders` (or `requestSigner` with an `address`)
 * instead.
 */
export declare function signedRequestHeadersForUrl(keys: SigningKeys, method: string, url: string | URL, body: Uint8Array | string): Promise<Record<string, string>>;
/**
 * Signs a request about to be sent: the headers to send it with, made
 * right before each attempt (`fetchSignedJson`). `requestSigner` makes
 * one for a key.
 */
export type RequestSigner = (request: {
    /** The method as it is sent. */
    method: string;
    /** Where the request is sent. */
    url: string;
    /** The body exactly as sent, none for a request without one. */
    body?: Uint8Array | string | undefined;
}) => Promise<Record<string, string>>;
/**
 * A `RequestSigner` signing with `keys`, the key pair of `signingKeys`
 * (or its promise: a key which doesn't parse then rejects every
 * request, nothing else). Every request is signed for the host of its
 * url and its path and query, as they are sent, unless:
 * - `address`: the server's address, which every request url has to
 *   be under: the same origin, and a path at or below the address's.
 *   The request is then signed for the host of the address and the
 *   path after it, the one the server receives where a proxy strips a
 *   prefix (`https://example.com/app` makes a request to
 *   `https://example.com/app/read` sign `/read`). Both are taken as
 *   `fetch` sends them (`/app/x/../read` is `/app/read`, `{` is
 *   `%7B`), not as the text of the url. An address which isn't an
 *   `http(s)` url, carries credentials, or has a query or a fragment,
 *   throws here.
 * - `host`: the host to sign for instead of the url's (or the
 *   address's), one of the hosts the server is configured with: the
 *   server knows itself by another host than the url has.
 * - `headers`: sent along, unsigned, with every request (eg. a client
 *   type the server routes the signer by).
 */
export declare function requestSigner(keys: SigningKeys | Promise<SigningKeys>, options?: {
    address?: string;
    host?: string;
    headers?: Record<string, string>;
}): RequestSigner;
/**
 * Whether `privateKey` reads like the path of a key file, which is
 * refused as a key: `file:` specs, relative paths, Windows drives, a
 * key file's ending, and an absolute path which doesn't read as random
 * base64 (as a raw key's length of it does, bar one in thousands).
 */
export declare function looksLikeAPath(privateKey: string): boolean;
//# sourceMappingURL=signature.d.ts.map