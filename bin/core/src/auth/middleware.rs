use std::net::IpAddr;

use anyhow::anyhow;
use komodo_client::entities::user::{User, action_user};
use mogh_auth_server::{
  RequestAuthentication, middleware::check_user_cidr_whitelist,
};
use mogh_error::{AddStatusCodeError, StatusCode};

use crate::auth::{
  CidrUser, Credential,
  action_key::{RequestOrigin, check_origin},
  get_credential_user, resolve_credential,
  session::{self, Session},
};

/// Authenticate request credentials to a Komodo [User].
///
/// - Jwt: validated (signature, expiry, iss / aud), and its subject
///   must be the id of a user on the database.
/// - Api key: a running Action's
///   ([action_key][crate::auth::action_key]), only accepted from
///   `origin` [RequestOrigin::ThisHost], or one on the database:
///   expiry checked, secret bcrypt verified, the api key cidr
///   whitelist enforced against `ip`, and its owner must be the id
///   of a user on the database.
/// - Public key (a request signed with a signing key):
///   not supported for Komodo users.
///
/// Then loads the user (a workload user must still be granted
/// access by its trusted issuer rule, see [get_credential_user]),
/// refuses a login session the user's sessions ended
/// ([session::check]), optionally requires the user to be enabled,
/// and enforces the user cidr whitelist against `ip`.
pub async fn authenticate_user(
  auth: RequestAuthentication,
  ip: IpAddr,
  origin: RequestOrigin,
  require_user_enabled: bool,
) -> mogh_error::Result<User> {
  authenticate_session(auth, ip, origin, require_user_enabled)
    .await
    .map(|(user, _)| user)
}

/// [authenticate_user], also giving the login session (`None` for an
/// api key), for connections which outlive the request and check it
/// again ([session::check]).
pub async fn authenticate_session(
  auth: RequestAuthentication,
  ip: IpAddr,
  origin: RequestOrigin,
  require_user_enabled: bool,
) -> mogh_error::Result<(User, Option<Session>)> {
  let (user, session) = match resolve_credential(auth, ip).await? {
    Credential::User { id, session } => {
      let user = get_credential_user(&id).await?;
      session::check(&user, session.as_ref())?;
      (user, session)
    }
    Credential::Action => {
      check_origin(origin)?;
      (action_user().to_owned(), None)
    }
  };
  if require_user_enabled && !user.enabled {
    return Err(
      anyhow!("Invalid user credentials")
        .status_code(StatusCode::UNAUTHORIZED),
    );
  }
  let user = CidrUser(user);
  check_user_cidr_whitelist(&user, ip)?;
  Ok((user.0, session))
}
