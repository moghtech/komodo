use std::net::IpAddr;

use anyhow::anyhow;
use komodo_client::entities::user::User;
use mogh_auth_server::{
  RequestAuthentication, middleware::check_user_cidr_whitelist,
};
use mogh_error::{AddStatusCode, AddStatusCodeError, StatusCode};

use crate::{
  auth::{CidrUser, resolve_user_id},
  helpers::query::get_user,
};

/// Authenticate request credentials to a Komodo [User].
///
/// - Jwt: validated (signature, expiry, iss / aud).
/// - Api key: expiry checked, secret bcrypt verified,
///   and the api key cidr whitelist enforced against `ip`.
/// - Public key: not supported for Komodo users.
///
/// Then loads the user, optionally requires it to be enabled,
/// and enforces the user cidr whitelist against `ip`.
pub async fn authenticate_user(
  auth: RequestAuthentication,
  ip: IpAddr,
  require_user_enabled: bool,
) -> mogh_error::Result<User> {
  let user_id = resolve_user_id(auth, ip).await?;
  let user = get_user(&user_id)
    .await
    .status_code(StatusCode::UNAUTHORIZED)?;
  if require_user_enabled && !user.enabled {
    return Err(
      anyhow!("Invalid user credentials")
        .status_code(StatusCode::UNAUTHORIZED),
    );
  }
  let user = CidrUser(user);
  check_user_cidr_whitelist(&user, ip)?;
  Ok(user.0)
}
