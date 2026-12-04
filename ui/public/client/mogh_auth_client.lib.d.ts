import { type ClientCredential } from "./mogh_auth_client.request.js";
import type { LoginResponses, ManageResponses } from "./mogh_auth_client.responses.js";
import type { LoginRequest, ManageRequest, TokenExchangeResponse } from "./mogh_auth_client.types.js";
export * as Types from "./mogh_auth_client.types.js";
export * as Passkey from "./mogh_auth_client.passkey.js";
export { LOGIN_TOKENS, createLoginTokens, extractUserIdFromJwt, isTokenRefusal, } from "./mogh_auth_client.tokens.js";
export type { LoginToken, LoginTokensStore } from "./mogh_auth_client.tokens.js";
export { OTHER_CREDENTIALS, credentialHeaders, credentialSigner, fetchJson, fetchJsonWithCredential, fetchResponse, fetchResponseWithCredential, fetchSignedJson, fetchSignedResponse, requestFailed, responseError, responseJson, } from "./mogh_auth_client.request.js";
export type { ClientCredential, RequestError } from "./mogh_auth_client.request.js";
export { API_HOST_HEADER, API_NONCE_HEADER, API_PQ_PUBLIC_KEY_HEADER, API_PUBLIC_KEY_HEADER, API_SIGNATURE_HEADER, API_TIMESTAMP_HEADER, HYBRID_SIGNED_REQUEST_VERSION, POST_QUANTUM_SIGNATURE_REQUIRED, SIGNED_AT_ANOTHER_TIME, SIGNED_FOR_ANOTHER_HOST, SIGNED_REQUEST_HEADERS, SIGNED_REQUEST_VERSION, bodySha256, checkSignedRequest, generateSigningKey, hybridPublicKey, hybridSignedMessage, looksLikeAPath, postQuantumSignaturesSupported, randomNonce, requestSigner, signRequest, signRequestHybrid, signatureScheme, signedMessage, signedRequestHeaders, signedRequestHeadersForUrl, signingKeys, urlHost, urlPathAndQuery, validHost, validNonce, } from "./mogh_auth_client.signature.js";
export type { HybridRequestSignature, PostQuantumKey, RequestSigner, SignatureOptions, SignatureScheme, SignedRequest, SigningKeys, } from "./mogh_auth_client.signature.js";
export type { LoginResponses, ManageResponses };
/**
 * The error message of a manage request refused with `403` because it
 * needs a recent login starts with this. Requests which change how a user
 * can log in (password, 2fa, linked logins, new api keys, ...) are only
 * accepted with a token issued a short while ago. Send the user to
 * log in again, and retry.
 */
export declare const REAUTHENTICATION_REQUIRED = "Reauthentication required";
/**
 * Whether a rejected request (`{ status, result }`) needs the user to log
 * in again. Takes anything that was caught: it never throws, and is
 * `false` for any other value.
 */
export declare function isReauthenticationRequired(e: unknown): boolean;
/** RFC 8693 identifiers used by the token endpoint. */
export declare const TOKEN_EXCHANGE: {
    readonly GRANT_TYPE: "urn:ietf:params:oauth:grant-type:token-exchange";
    readonly ID_TOKEN: "urn:ietf:params:oauth:token-type:id_token";
    readonly JWT: "urn:ietf:params:oauth:token-type:jwt";
    readonly ACCESS_TOKEN: "urn:ietf:params:oauth:token-type:access_token";
};
/**
 * The path to return to after logging in: `backto` when it is a path
 * on `origin`, otherwise `/`. Check the `backto` query of the login
 * page with it before navigating there, it comes from the url and can
 * be anything (`//evil.example`, `javascript:...`).
 *
 * Only a relative path starting with a single `/` is accepted. The
 * result is the normalized path, and one which only resolves to
 * `//...` (`/.//host`, `/%2e//host`) has its leading slashes
 * collapsed, so it can't be read as a protocol relative url.
 * @param backto Default: the `backto` query of the current location.
 * @param origin Default: the current origin.
 */
export declare function safeBackto(backto?: string | null, origin?: string): string;
/**
 * The client of the auth api mounted at `url`, eg.
 * `https://example.com/auth`.
 *
 * `credential` authenticates its manage requests: a JWT (a string, eg.
 * `LOGIN_TOKENS.jwt()`, or `{ jwt }`), an api key (`{ key, secret }`),
 * which the server takes for the requests open to api keys (eg.
 * `GetUserId`, `DeleteApiKey`, and the login provider / trusted issuer
 * requests of an admin), or a signing key (`{ sign }`, a
 * `RequestSigner` of `requestSigner`), which signs every request the
 * way the server verifies it (`fetchSignedJson`) and which the server
 * takes like an api key. An app client passes the credential it was
 * created with, its `{ jwt, key, secret }` as is. Without one the
 * requests only carry the session cookie.
 *
 * Its requests (`tokenExchange` too) follow no redirect, whatever the
 * credential: their bodies carry passwords, 2fa codes and provider
 * tokens, which a `307` / `308` sends on to wherever it points. A
 * redirect rejects with `status: 1`.
 */
export declare function MoghAuthClient(url: string, credential?: ClientCredential): {
    login: <T extends LoginRequest["type"], Req extends Extract<LoginRequest, {
        type: T;
    }>>(type: T, params: Req["params"]) => Promise<LoginResponses[Req["type"]]>;
    manage: <T extends ManageRequest["type"], Req extends Extract<ManageRequest, {
        type: T;
    }>>(type: T, params: Req["params"]) => Promise<ManageResponses[Req["type"]]>;
    tokenExchange: (subjectToken: string, subjectTokenType?: typeof TOKEN_EXCHANGE.ID_TOKEN | typeof TOKEN_EXCHANGE.JWT) => Promise<TokenExchangeResponse>;
    externalLogin: (providerSlug: string) => void;
    externalLinkUrl: (providerSlug: string) => string;
    externalLink: (providerSlug: string) => Promise<void>;
};
//# sourceMappingURL=lib.d.ts.map