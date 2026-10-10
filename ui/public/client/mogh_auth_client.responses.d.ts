import * as Types from "./mogh_auth_client.types.js";
export type LoginResponses = {
    GetLoginOptions: Types.GetLoginOptionsResponse;
    SignUpLocalUser: Types.SignUpLocalUserResponse;
    LoginLocalUser: Types.LoginLocalUserResponse;
    ExchangeForJwt: Types.ExchangeForJwtResponse;
    ExchangeExternalForJwt: Types.ExchangeExternalForJwtResponse;
    CompleteTotpLogin: Types.CompleteTotpLoginResponse;
    CompletePasskeyLogin: Types.CompletePasskeyLoginResponse;
    CompleteTotpRecoveryLogin: Types.CompleteTotpRecoveryLoginResponse;
};
export type ManageResponses = {
    GetUserId: Types.GetUserIdResponse;
    UpdateUsername: Types.UpdateUsernameResponse;
    UpdatePassword: Types.UpdatePasswordResponse;
    BeginExternalLoginLink: Types.BeginExternalLoginLinkResponse;
    UnlinkLocalLogin: Types.UnlinkLocalLoginResponse;
    UnlinkExternalLogin: Types.UnlinkExternalLoginResponse;
    ListExternalLoginProviders: Types.ListExternalLoginProvidersResponse;
    CreateExternalLoginProvider: Types.CreateExternalLoginProviderResponse;
    UpdateExternalLoginProvider: Types.UpdateExternalLoginProviderResponse;
    DeleteExternalLoginProvider: Types.DeleteExternalLoginProviderResponse;
    ListTrustedIssuers: Types.ListTrustedIssuersResponse;
    CreateTrustedIssuer: Types.CreateTrustedIssuerResponse;
    UpdateTrustedIssuer: Types.UpdateTrustedIssuerResponse;
    DeleteTrustedIssuer: Types.DeleteTrustedIssuerResponse;
    BeginPasskeyEnrollment: Types.BeginPasskeyEnrollmentResponse;
    ConfirmPasskeyEnrollment: Types.ConfirmPasskeyEnrollmentResponse;
    UnenrollPasskey: Types.UnenrollPasskeyResponse;
    BeginTotpEnrollment: Types.BeginTotpEnrollmentResponse;
    ConfirmTotpEnrollment: Types.ConfirmTotpEnrollmentResponse;
    UnenrollTotp: Types.UnenrollTotpResponse;
    UpdateExternalSkip2fa: Types.UpdateExternalSkip2faResponse;
    CreateApiKey: Types.CreateApiKeyResponse;
    DeleteApiKey: Types.DeleteApiKeyResponse;
    CreateSigningKey: Types.CreateSigningKeyResponse;
    DeleteSigningKey: Types.DeleteSigningKeyResponse;
};
//# sourceMappingURL=responses.d.ts.map