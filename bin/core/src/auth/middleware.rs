use std::net::IpAddr;

use anyhow::anyhow;
use komodo_client::entities::user::{User, action_user};
use mogh_auth_server::RequestAuthentication;
use mogh_error::{AddStatusCodeError, StatusCode};

use crate::auth::{
  ApiListener, Credential, get_credential_user, resolve_credential,
  session,
};

/// The refusal (`403`) of a disabled user's credential. It is valid,
/// so not counted against the auth rate limit (uncounted): a disabled
/// user's job running every few seconds from an office NAT would lock
/// the office's ip out, and it would read like a bad credential.
pub fn user_not_enabled() -> mogh_error::Error {
  anyhow!("User is not enabled")
    .status_code(StatusCode::FORBIDDEN)
    .uncounted()
}

/// Authenticate request credentials to a Komodo [User], see
/// [resolve_credential].
///
/// - Jwt: validated (signature, expiry, iss / aud), and its subject
///   must be the id of a user on the database.
/// - Api key: on the public listener, one on the database: expiry
///   checked, secret bcrypt verified, the api key cidr whitelist
///   enforced against `ip`, and its owner must be the id of a user on
///   the database. On the Action `listener`, a running Action's
///   ([action_key][crate::auth::action_key]): the one credential
///   accepted there, and never on the public listener.
/// - Public key (a request signed with a signing key, its signature
///   verified by the auth server): a signing key on the database,
///   expiry checked and the key's cidr whitelist enforced against
///   `ip`, and its owner must be the id of a user on the database.
///
/// Then loads the user (a workload user must still be granted
/// access by its trusted issuer rule, see [get_credential_user]),
/// refuses a login session the user's sessions ended
/// ([session::check]), and optionally requires the user to be enabled
/// ([user_not_enabled]).
///
/// Komodo users have no cidr whitelist of their own (only api keys
/// and signing keys do), so nothing limits a user's logins or
/// requests by ip.
pub async fn authenticate_user(
  auth: RequestAuthentication,
  ip: IpAddr,
  listener: ApiListener,
  require_user_enabled: bool,
) -> mogh_error::Result<User> {
  authenticate_session(auth, ip, listener, require_user_enabled)
    .await
    .map(|(user, _)| user)
}

/// [authenticate_user], also giving the credential, for connections
/// which outlive the request and check it again
/// ([check_credential][crate::auth::check_credential]).
///
/// The signed request of a disabled user enrolls no signing key
/// (`SignedBy::enroll_nothing`), also where the route answers it
/// (`/user`): otherwise whoever holds the Ed25519 key of a disabled
/// user's signing key enrolls it with a post-quantum key of their
/// own, ahead of the day the user is enabled again.
pub async fn authenticate_session(
  auth: RequestAuthentication,
  ip: IpAddr,
  listener: ApiListener,
  require_user_enabled: bool,
) -> mogh_error::Result<(User, Credential)> {
  // The signer of a signed request: its clones are one request, so
  // what is marked here, the request's acceptance reads.
  let signed_by = match &auth {
    RequestAuthentication::PublicKey(signed_by) => {
      Some(signed_by.clone())
    }
    _ => None,
  };
  let credential = resolve_credential(auth, ip, listener).await?;
  let user = match &credential {
    Credential::Session { id, session } => {
      let user = get_credential_user(id).await?;
      session::check(&user, Some(session))?;
      user
    }
    Credential::ApiKey { id, .. }
    | Credential::SigningKey { id, .. } => {
      get_credential_user(id).await?
    }
    // Only resolved on the Action listener.
    Credential::Action { .. } => action_user().to_owned(),
  };
  if !user.enabled
    && let Some(signed_by) = &signed_by
  {
    signed_by.enroll_nothing();
  }
  if require_user_enabled && !user.enabled {
    return Err(user_not_enabled());
  }
  Ok((user, credential))
}
