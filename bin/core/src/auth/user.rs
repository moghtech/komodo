use anyhow::Context as _;
use komodo_client::entities::{JsonValue, user::User};
use mogh_auth_server::{passkey::Passkey, user::AuthUserImpl};
use zeroize::Zeroizing;

use crate::encryption::{
  self, USER_PASSKEY, USER_TOTP_RECOVERY_CODES, USER_TOTP_SECRET,
};

/// The [User] as the auth server sees it, with its
/// 2fa credentials decrypted.
pub struct AuthUser {
  user: User,
  totp_secret: Option<Zeroizing<String>>,
  totp_recovery_codes: Vec<String>,
  passkey: Option<Passkey>,
  /// The providers of [User::external_logins].
  provider_ids: Vec<String>,
}

impl AuthUser {
  /// Decrypts the users 2fa credentials.
  ///
  /// This fails closed: the auth server treats a user without
  /// passkey and TOTP secret as not enrolled in 2fa, so credentials
  /// which can't be decrypted or parsed must refuse the login,
  /// never skip the second factor. An admin can clear the 2fa of
  /// a user locked out this way with `km update user <user> clear2fa`.
  pub fn load(user: User) -> anyhow::Result<AuthUser> {
    let totp_secret = if user.totp.secret.is_empty() {
      None
    } else {
      Some(
        encryption::open(
          &user.totp.secret,
          USER_TOTP_SECRET,
          &user.id,
        )
        .context("Failed to decrypt the users TOTP secret")?,
      )
    };
    let totp_recovery_codes = user
      .totp
      .recovery_codes
      .iter()
      .map(|code| {
        encryption::open(code, USER_TOTP_RECOVERY_CODES, &user.id)
          .map(|code| code.to_string())
      })
      .collect::<anyhow::Result<Vec<_>>>()
      .context("Failed to decrypt the users TOTP recovery codes")?;
    let passkey = match &user.passkey.passkey {
      None | Some(JsonValue::Null) => None,
      Some(JsonValue::String(sealed)) if sealed.is_empty() => None,
      Some(JsonValue::String(sealed)) => {
        let passkey =
          encryption::open(sealed, USER_PASSKEY, &user.id)
            .context("Failed to decrypt the users passkey")?;
        Some(
          serde_json::from_str(&passkey)
            .context("Invalid passkey on database")?,
        )
      }
      // Stored before passkeys were encrypted,
      // until the startup sweep encrypts it.
      Some(passkey) => Some(
        serde_json::from_value(passkey.clone())
          .context("Invalid passkey on database")?,
      ),
    };
    let provider_ids = user
      .external_logins
      .iter()
      .map(|login| login.provider_id.clone())
      .collect();
    Ok(AuthUser {
      user,
      totp_secret,
      totp_recovery_codes,
      passkey,
      provider_ids,
    })
  }
}

impl AuthUserImpl for AuthUser {
  fn id(&self) -> &str {
    &self.user.id
  }

  fn username(&self) -> &str {
    &self.user.username
  }

  fn hashed_password(&self) -> Option<&str> {
    self.user.hashed_password()
  }

  fn passkey(&self) -> Option<Passkey> {
    self.passkey.clone()
  }

  fn totp_secret(&self) -> Option<&str> {
    self.totp_secret.as_deref().map(String::as_str)
  }

  fn hashed_totp_recovery_codes(&self) -> &[String] {
    &self.totp_recovery_codes
  }

  fn external_skip_2fa(&self) -> bool {
    self.user.external_skip_2fa
  }

  /// So the auth server refuses `UnlinkLocalLogin` without a linked
  /// provider, and `UnlinkExternalLogin` of the only one without a
  /// password (`400`). The unlink hooks check it again under the
  /// user's lock, for two unlinks sent at once
  /// ([external::unlink_local_login][super::external]).
  fn external_login_provider_ids(&self) -> Option<&[String]> {
    Some(&self.provider_ids)
  }

  /// The auth server refuses disabled users its whole management
  /// api (403), except `GetUserId`. Logging in is still allowed,
  /// so a user waiting to be enabled sees that in the UI.
  fn is_enabled(&self) -> bool {
    self.user.enabled
  }

  /// Managing login providers and trusted issuers is equivalent
  /// to full control of Komodo (a provider can sign up admins),
  /// so it is left to super admins.
  fn is_admin(&self) -> bool {
    self.user.enabled && self.user.super_admin
  }

  fn is_workload(&self) -> bool {
    self.user.is_workload()
  }

  // `cidr_whitelist` keeps the default (none): Komodo users have no
  // cidr whitelist, only api keys do, so a user's logins aren't
  // limited by ip.
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::user::UserExternalLogin;

  use super::*;

  /// The auth server knows the linked providers, so it keeps a user
  /// from removing their only way to log in.
  #[test]
  fn linked_providers_are_reported() {
    let login = |provider_id: &str| UserExternalLogin {
      provider_id: provider_id.to_string(),
      external_id: String::from("123"),
      avatar_url: None,
      user_groups: Vec::new(),
      admin: false,
      linked_at: 0,
    };
    let user = User {
      external_logins: vec![login("oidc"), login("github")],
      ..Default::default()
    };
    let user = AuthUser::load(user).unwrap();
    assert_eq!(
      user.external_login_provider_ids(),
      Some(["oidc".to_string(), "github".to_string()].as_slice())
    );
    let user = AuthUser::load(User::default()).unwrap();
    assert_eq!(
      user.external_login_provider_ids(),
      Some([].as_slice())
    );
  }
}
