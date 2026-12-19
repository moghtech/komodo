import type * as Types from "./mogh_auth_client.types.js";
/**
 ## USAGE:
 ```
 navigator.credentials
  .get(prepareRequestChallengeResponse(requestChallengeResponse))
  .then((credential) =>
    completePasskeyLogin({ credential: credentialToJSON(credential) })
  )
 ```
 */
export declare function prepareRequestChallengeResponse(challenge: Types.RequestChallengeResponse): any;
/**
 ## USAGE:
 ```
 navigator.credentials
  .create(prepareCreationChallengeResponse(creationChallengeResponse))
  .then((credential) =>
    confirmPasskeyEnrollment({ credential: credentialToJSON(credential) })
  )
 ```
 */
export declare function prepareCreationChallengeResponse(challenge: Types.CreationChallengeResponse): any;
/**
 * A passkey credential in the JSON form the server expects
 * (`PublicKeyCredential.toJSON`): binary fields are base64url strings.
 */
export type PublicKeyCredentialJson = {
    id: string;
    rawId: string;
    type: string;
    authenticatorAttachment?: string | null;
    clientExtensionResults?: Record<string, unknown>;
    response: Record<string, unknown>;
};
/**
 * The credential returned by `navigator.credentials.get` / `.create`,
 * in the JSON form to send in `CompletePasskeyLogin` /
 * `ConfirmPasskeyEnrollment`. `MoghAuthClient` applies it to those
 * requests already, use it when sending the credential another way.
 *
 * Uses the browser's `PublicKeyCredential.toJSON` where it exists.
 * Older browsers, and some password manager extensions, return
 * credentials without it, which `JSON.stringify` turns into `{}`: their
 * binary fields are base64url encoded here instead. A credential which
 * is already in JSON form is returned as is.
 */
export declare function credentialToJSON(credential: object | null | undefined): PublicKeyCredentialJson;
export declare function base64urlToArrayBuffer(base64url: any): ArrayBuffer;
export declare function arrayBufferToBase64url(buffer: any): string;
export declare function base64UrlDecode(str: string): string;
//# sourceMappingURL=passkey.d.ts.map