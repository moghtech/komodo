/** The public key of the signing key, base64 spki der. */
export declare const API_PUBLIC_KEY_HEADER = "x-api-public-key";
/**
 * The ML-DSA-65 public key of a request signed with both keys
 * (`"hybrid"`): base64 spki der, 2632 characters. The server compares
 * its fingerprint with the one it keeps for the signing key. A request
 * without it is signed with the Ed25519 key alone.
 */
export declare const API_PQ_PUBLIC_KEY_HEADER = "x-api-pq-public-key";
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
/**
 * The signature: the base64 of the 64 byte Ed25519 signature followed
 * by the 3309 byte ML-DSA-65 one (4500 characters), or of the Ed25519
 * signature alone (88 characters).
 */
export declare const API_SIGNATURE_HEADER = "x-api-signature";
/**
 * The first line of the message the Ed25519 signature alone is over
 * (`signedMessage`): the format (`MOGH1`) and the signature primitive.
 * A signature made with the same key for anything else never verifies
 * as a request, and a later format or another primitive gets another
 * first line.
 */
export declare const SIGNED_REQUEST_VERSION = "MOGH1-ED25519";
/**
 * The first line of the message a request signed with both keys is
 * over (`hybridSignedMessage`): the format (`MOGH2`) and the two
 * signature primitives.
 */
export declare const HYBRID_SIGNED_REQUEST_VERSION = "MOGH2-ED25519-MLDSA65";
/**
 * How the error starts (`401`) which a server answers a request with
 * that is signed with the Ed25519 key alone, where it only takes one
 * signed with both keys: the key signed with both before (or was
 * registered with its fingerprint), or the server takes nothing else.
 * The key itself is fine: the client has to sign with both
 * (`"hybrid"`), in a runtime whose WebCrypto has ML-DSA-65.
 * `fetchSignedJson` adds what this client lacked to the `trace`.
 */
export declare const POST_QUANTUM_SIGNATURE_REQUIRED = "A post-quantum signature is required";
/**
 * How a request is signed, as the Rust client's `SignatureScheme`:
 * - `"hybrid"`: an Ed25519 and an ML-DSA-65 signature
 *   (`HYBRID_SIGNED_REQUEST_VERSION`, six headers), by the two keys of
 *   the private key. Needs ML-DSA-65 in the runtime's WebCrypto
 *   (`postQuantumSignaturesSupported`), and a server on mogh_auth 12 or
 *   later.
 * - `"ed25519"`: the Ed25519 signature alone (`SIGNED_REQUEST_VERSION`,
 *   five headers): for a server before 12, which takes no other. A
 *   server refuses it for a key which signed with both before
 *   (`POST_QUANTUM_SIGNATURE_REQUIRED`).
 *
 * Left unset, a request is signed `"hybrid"` with keys which have their
 * ML-DSA-65 key (`SigningKeys.postQuantum`, where the runtime has
 * ML-DSA-65), `"ed25519"` otherwise.
 */
export type SignatureScheme = "hybrid" | "ed25519";
/** The options of the functions making signed request headers. */
export type SignatureOptions = {
    /**
     * Force the scheme (`SignatureScheme`). Default: `"hybrid"` where the
     * keys have their ML-DSA-65 key, `"ed25519"` otherwise.
     */
    scheme?: SignatureScheme | undefined;
};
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
    /** The Ed25519 private key, usable for `crypto.subtle.sign` only. */
    readonly privateKey: CryptoKey;
    /**
     * The Ed25519 public key, base64 spki der: the form the server
     * stores, sent in `X-API-PUBLIC-KEY`.
     */
    readonly publicKey: string;
    /**
     * The ML-DSA-65 key derived from the private key, which requests are
     * signed with too (`"hybrid"`). `undefined` where the runtime's
     * WebCrypto has no ML-DSA-65: requests are then signed with the
     * Ed25519 key alone.
     */
    readonly postQuantum?: PostQuantumKey | undefined;
};
/**
 * The ML-DSA-65 key (FIPS 204) which goes with an Ed25519 signing key:
 * derived from its private key as mogh_pki derives it (`seed =
 * HKDF-SHA256(the Ed25519 seed, salt: none, info: "mogh_pki ML-DSA-65
 * seed v1", 32 bytes)`), so every client of the key has the same one.
 */
export type PostQuantumKey = {
    /** The ML-DSA-65 private key, usable for `crypto.subtle.sign` only. */
    readonly privateKey: CryptoKey;
    /**
     * The ML-DSA-65 public key, base64 spki der (2632 characters), sent
     * in `X-API-PQ-PUBLIC-KEY`.
     */
    readonly publicKey: string;
    /**
     * Its fingerprint: the base64 sha256 of its spki der (44
     * characters). What the server keeps of it once the key is
     * enrolled, and what follows the public key in
     * `hybridPublicKey(keys)`.
     */
    readonly fingerprint: string;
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
 * Where ML-DSA-65 is found, for the errors which tell a runtime lacks
 * it: Node.js per its docs (since 24.7, built with OpenSSL 3.5 or
 * later), Deno and Chromium as tested (2.9.8; 159, the build
 * Playwright 1.65 drives).
 */
export declare const ML_DSA_RUNTIMES = "eg. Node.js 24.7 or later built with OpenSSL 3.5 or later, Deno 2.9, Chromium 159";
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
 * The errors name the accepted forms, never the value. A value which
 * is no string (in plain javascript: a `Buffer`, as a key file read
 * without an encoding gives) rejects with a `TypeError` saying to pass
 * the text.
 *
 * Where the runtime's WebCrypto has ML-DSA-65
 * (`postQuantumSignaturesSupported`), the ML-DSA-65 key of the private
 * key is derived too (`postQuantum`), and requests are signed with both
 * keys by default. Elsewhere `postQuantum` is `undefined`, and requests
 * are signed with the Ed25519 key alone. Any other failure (one which
 * doesn't say the runtime lacks ML-DSA-65) rejects.
 */
export declare function signingKeys(privateKey: string, options?: {
    inline?: boolean;
}): Promise<SigningKeys>;
/**
 * A new Ed25519 key pair: the private key as base64 pkcs8 der (the
 * form `signingKeys` takes, and the one a server's `CreateSigningKey`
 * returns), and the public key as base64 spki der.
 *
 * Where the runtime's WebCrypto has ML-DSA-65, also the fingerprint of
 * the key's ML-DSA-65 key (`postQuantumFingerprint`) and the public key
 * followed by it (`hybridPublicKey`, `<public key>.<fingerprint>`): the
 * form to register the key with (`CreateSigningKey`'s `public_key`)
 * when every client which signs with it signs with both keys. The
 * server then takes no request of it signed with the Ed25519 key alone.
 * Registered as `publicKey`, it is enrolled by its first request signed
 * with both keys instead.
 */
export declare function generateSigningKey(): Promise<{
    privateKey: string;
    publicKey: string;
    postQuantumFingerprint?: string | undefined;
    hybridPublicKey?: string | undefined;
}>;
/**
 * The public key of `keys` followed by the fingerprint of its ML-DSA-65
 * key: `<public key>.<fingerprint>` (105 characters), as mogh_pki's key
 * CLI prints a public key. Given to a server's `CreateSigningKey` as
 * the `public_key`, the key is enrolled from the start: the server
 * takes its requests signed with both keys only. A client prints it for
 * whoever registers the key: the fingerprint is derived from the
 * private key, nothing else can tell it.
 *
 * Throws where the runtime's WebCrypto has no ML-DSA-65
 * (`keys.postQuantum` is `undefined`).
 */
export declare function hybridPublicKey(keys: SigningKeys): string;
/**
 * Whether the runtime's WebCrypto has ML-DSA-65, so requests can be
 * signed with both keys (`"hybrid"`). Found out once, by deriving,
 * exporting and signing with a key as `signingKeys` does, and kept:
 * never by the version of the runtime.
 *
 * `false` when WebCrypto says it doesn't know the algorithm or the key
 * format (a `NotSupportedError`, or the `TypeError` of a key format it
 * doesn't know, as runtimes before ML-DSA throw). Any other failure
 * rejects (and is found out anew the next time): it says nothing about
 * what the runtime has.
 */
export declare function postQuantumSignaturesSupported(): Promise<boolean>;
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
 * The message the Ed25519 signature alone is over (`"ed25519"`): one
 * line each, joined by `\n` without a trailing one.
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
 * The message a request signed with both keys is over (`"hybrid"`): one
 * line each, joined by `\n` without a trailing one. Both signatures are
 * over these bytes, the ML-DSA-65 one with an empty context.
 *
 * ```text
 * MOGH2-ED25519-MLDSA65
 * {publicKey}
 * {postQuantumFingerprint}
 * {host}
 * {method}
 * {pathAndQuery}
 * {timestamp}
 * {nonce}
 * {sha256(body) hex}
 * ```
 *
 * - `publicKey`: the Ed25519 public key (`X-API-PUBLIC-KEY`, base64
 *   spki der).
 * - `postQuantumFingerprint`: the fingerprint of the ML-DSA-65 public
 *   key (`X-API-PQ-PUBLIC-KEY`): the base64 sha256 of its spki der
 *   (`PostQuantumKey.fingerprint`).
 *
 * The keys are signed with the request, so neither signature is one of
 * a request with another key beside it, and the Ed25519 half is no
 * signature of `signedMessage`.
 */
export declare function hybridSignedMessage(request: SignedRequest, publicKey: string, postQuantumFingerprint: string): Promise<string>;
/**
 * The Ed25519 signature of `request` alone (`"ed25519"`): 64 bytes,
 * base64, sent in `X-API-SIGNATURE`. `signRequestHybrid` is the
 * signature requests are sent with where the runtime has ML-DSA-65. A
 * request no server could accept (`checkSignedRequest`) is an error.
 */
export declare function signRequest(keys: SigningKeys, request: SignedRequest): Promise<string>;
/**
 * The signature of a request signed with both keys (`signRequestHybrid`),
 * with the public keys the server verifies it with.
 */
export type HybridRequestSignature = {
    /** `X-API-PUBLIC-KEY`: the Ed25519 public key, as it is signed. */
    publicKey: string;
    /**
     * `X-API-PQ-PUBLIC-KEY`: the ML-DSA-65 public key (base64 spki der,
     * 2632 characters).
     */
    postQuantumPublicKey: string;
    /**
     * `X-API-SIGNATURE`: the Ed25519 signature followed by the ML-DSA-65
     * signature, 3373 bytes, base64 (4500 characters).
     */
    signature: string;
};
/**
 * The signature of `request` with both keys (`"hybrid"`): an Ed25519
 * and an ML-DSA-65 signature over `hybridSignedMessage`, by the two
 * keys of `keys`. The ML-DSA-65 signature is randomized: it is new
 * every time, also for the same request.
 *
 * Throws where the keys have no ML-DSA-65 key (the runtime's WebCrypto
 * has no ML-DSA-65), and for a request no server could accept
 * (`checkSignedRequest`).
 */
export declare function signRequestHybrid(keys: SigningKeys, request: SignedRequest): Promise<HybridRequestSignature>;
/**
 * The scheme a request is signed with: `options.scheme`, or by default
 * `"hybrid"` where the keys have their ML-DSA-65 key, `"ed25519"`
 * otherwise.
 */
export declare function signatureScheme(keys: SigningKeys, options?: SignatureOptions): SignatureScheme;
/**
 * The headers authenticating a request made right now to the server at
 * `host` (`urlHost` of its address, never the address itself), a new
 * timestamp and nonce every call. `pathAndQuery` is the path the server
 * receives (where a proxy in front of it strips a prefix, not the one
 * of the url), and `body` exactly the bytes sent (empty for none).
 *
 * Signed with both keys where the keys have their ML-DSA-65 key
 * (`"hybrid"`): six headers, `X-API-PUBLIC-KEY`, `X-API-PQ-PUBLIC-KEY`,
 * `X-API-HOST`, `X-API-TIMESTAMP`, `X-API-NONCE` and `X-API-SIGNATURE`
 * (about 7.2 KB). With the Ed25519 key alone otherwise (`"ed25519"`):
 * the five without `X-API-PQ-PUBLIC-KEY`. `options.scheme` forces one:
 * `"ed25519"` for a server before mogh_auth 12, `"hybrid"` to fail
 * rather than sign with the Ed25519 key alone.
 *
 * The server only accepts the signature for about a second by default,
 * so make them right before sending, and keep the clock of the client
 * synchronized.
 */
export declare function signedRequestHeaders(keys: SigningKeys, host: string, method: string, pathAndQuery: string, body: Uint8Array | string, options?: SignatureOptions): Promise<Record<string, string>>;
/**
 * `signedRequestHeaders` for a `method` request with `body` sent to
 * `url`: signed for the host of the url (`urlHost`) and its path and
 * query, as they are sent. Where a proxy in front of the server strips
 * a prefix of the path, sign the path the server receives with
 * `signedRequestHeaders` (or `requestSigner` with an `address`)
 * instead.
 */
export declare function signedRequestHeadersForUrl(keys: SigningKeys, method: string, url: string | URL, body: Uint8Array | string, options?: SignatureOptions): Promise<Record<string, string>>;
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
 * - `scheme`: how every request is signed (`SignatureScheme`). Default:
 *   with both keys where the keys have their ML-DSA-65 key (the
 *   runtime's WebCrypto has ML-DSA-65), with the Ed25519 key alone
 *   otherwise. `"ed25519"` for a server before mogh_auth 12.
 */
export declare function requestSigner(keys: SigningKeys | Promise<SigningKeys>, options?: {
    address?: string;
    host?: string;
    headers?: Record<string, string>;
    scheme?: SignatureScheme | undefined;
}): RequestSigner;
/** The headers of a signed request (`signedRequestHeaders`). */
export declare const SIGNED_REQUEST_HEADERS: readonly string[];
/**
 * `headers` without those of a signature (`SIGNED_REQUEST_HEADERS`, in
 * any case), which the signature's own replace: a stray
 * `X-API-PQ-PUBLIC-KEY` would say a request signed with the Ed25519 key
 * alone is signed with both.
 */
export declare function withoutSignatureHeaders(headers: Record<string, string> | undefined): Record<string, string>;
/**
 * Whether `privateKey` reads like the path of a key file, which is
 * refused as a key: `file:` specs, relative paths, Windows drives, a
 * key file's ending, and an absolute path which doesn't read as random
 * base64 (as a raw key's length of it does, bar one in thousands).
 *
 * A value which is no string (in plain javascript: a `Buffer`, as a
 * key file read without an encoding gives) throws the `TypeError` of
 * `signingKeys`, saying to pass the text: bytes are no text which
 * reads like a path or not, and `false` would send them on to where
 * they fail later with less of a reason. None at all (`undefined`,
 * `null`) is an empty key, as `signingKeys` takes it: no path.
 */
export declare function looksLikeAPath(privateKey: string): boolean;
//# sourceMappingURL=signature.d.ts.map