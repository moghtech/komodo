use std::collections::VecDeque;

use anyhow::{Context, anyhow};
use async_timing_util::unix_timestamp_ms;
use database::{
  bson::to_bson,
  end_sessions_set, hash_password,
  mungos::{by_id::update_one_by_id, mongodb::bson::doc},
};
use komodo_client::{
  api::write::*,
  entities::{
    NoData, komodo_timestamp,
    user::{NewUserParams, User, UserConfig},
  },
};
use mogh_auth_server::AuthImpl;
use mogh_error::{AddStatusCode as _, AddStatusCodeError};
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  auth::KomodoAuthImpl,
  helpers::{
    query::{find_user, get_user, id_or_username_filter},
    status::{is_duplicate_key, not_found},
    user::{
      check_can_make_credentials, check_new_username,
      delete_users_with_cleanup, username_taken,
    },
    validations::validate_password,
  },
  state::db_client,
};

use super::WriteArgs;

//

const RECENTLY_VIEWED_MAX: usize = 10;

impl Resolve<WriteArgs> for PushRecentlyViewed {
  #[instrument(
    "PushRecentlyViewed",
    level = "debug",
    skip_all,
    fields(
      user_id = user.id,
      resource = format!("{:?}", self.resource)
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<PushRecentlyViewedResponse> {
    let user = get_user(&user.id).await?;

    let (resource_type, id) = self.resource.extract_variant_id();

    let field = format!("recents.{resource_type}");

    let update = match user.recents.get(&resource_type) {
      Some(recents) => {
        let mut recents = recents
          .iter()
          .filter(|_id| !id.eq(*_id))
          .take(RECENTLY_VIEWED_MAX - 1)
          .collect::<VecDeque<_>>();

        recents.push_front(id);

        doc! { &field: to_bson(&recents)? }
      }
      None => {
        doc! { &field: [id] }
      }
    };

    update_one_by_id(
      &db_client().users,
      &user.id,
      database::mungos::update::Update::Set(update),
      None,
    )
    .await
    .with_context(|| format!("Failed to update user '{field}'"))?;

    Ok(PushRecentlyViewedResponse {})
  }
}

//

impl Resolve<WriteArgs> for SetLastSeenUpdate {
  #[instrument(
    "SetLastSeenUpdate",
    level = "debug",
    skip_all,
    fields(user_id = user.id)
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<SetLastSeenUpdateResponse> {
    update_one_by_id(
      &db_client().users,
      &user.id,
      database::mungos::update::Update::Set(doc! {
        "last_update_view": komodo_timestamp()
      }),
      None,
    )
    .await
    .context("Failed to update user 'last_update_view'")?;

    Ok(SetLastSeenUpdateResponse {})
  }
}

//

impl Resolve<WriteArgs> for CreateLocalUser {
  #[instrument(
    "CreateLocalUser",
    skip_all,
    fields(
      admin_id = admin.id,
      username = self.username
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateLocalUserResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is Admin Only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    check_can_make_credentials(admin)?;

    check_new_username(&self.username).await?;
    validate_password(&self.password)
      .status_code(StatusCode::BAD_REQUEST)?;

    let ts = unix_timestamp_ms() as i64;
    // bcrypt takes tens of milliseconds of CPU,
    // keep it off the async workers.
    let password = self.password;
    let hashed_password =
      tokio::task::spawn_blocking(move || hash_password(password))
        .await
        .context("Failed to hash password")??;

    let mut user = User::new(NewUserParams {
      username: self.username,
      enabled: true,
      admin: false,
      super_admin: false,
      config: UserConfig::Local {
        password: hashed_password,
      },
      updated_at: ts,
    });

    user.id = db_client()
      .users
      .insert_one(&user)
      .await
      .map_err(|e| {
        if is_duplicate_key(&e) {
          username_taken()
        } else {
          anyhow::Error::from(e)
            .context("failed to create user")
            .into()
        }
      })?
      .inserted_id
      .as_object_id()
      .context("inserted_id is not ObjectId")?
      .to_string();

    user.sanitize();

    Ok(user)
  }
}

//

impl Resolve<WriteArgs> for EndUserSessions {
  #[instrument(
    "EndUserSessions",
    skip_all,
    fields(operator = user.id, user = self.user)
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<EndUserSessionsResponse> {
    let own = self.user.is_empty()
      || self.user == user.id
      || self.user == user.username;
    let target_id = if own {
      check_can_end_own_sessions(&KomodoAuthImpl, user)?;
      user.id.clone()
    } else {
      if !user.admin {
        return Err(
          anyhow!("Only admins can end another user's sessions.")
            .status_code(StatusCode::FORBIDDEN),
        );
      }
      let target = find_user(&self.user).await?.ok_or_else(|| {
        not_found("No user found with given id / username")
      })?;
      if target.admin && !user.super_admin {
        return Err(
          anyhow!("Only a Super Admin can end an admin's sessions.")
            .status_code(StatusCode::FORBIDDEN),
        );
      }
      target.id
    };
    // Built in users (eg. Action) have no user on the database
    // and no login sessions: nothing to end.
    if User::is_service_user(&target_id) {
      return Ok(NoData {});
    }
    update_one_by_id(
      &db_client().users,
      &target_id,
      doc! { "$set": end_sessions_set(None) },
      None,
    )
    .await
    .context("Failed to end user sessions on database")?;
    Ok(NoData {})
  }
}

/// A user whose login credentials are locked
/// (`lock_login_credentials_for`, eg. the demo user many people share)
/// can't end the account's sessions: one of them would log everybody
/// using it out, over and over. An admin can, on purpose.
fn check_can_end_own_sessions(
  auth: &impl AuthImpl,
  user: &User,
) -> mogh_error::Result<()> {
  if user.admin || auth.check_username_locked(&user.username).is_ok()
  {
    return Ok(());
  }
  Err(
    anyhow!(
      "Login credentials are locked for this user, which can't end its sessions"
    )
    .status_code(StatusCode::FORBIDDEN),
  )
}

impl Resolve<WriteArgs> for DeleteUser {
  #[instrument(
    "DeleteUser",
    skip_all,
    fields(
      admin_id = admin.id,
      user_to_delete = self.user
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteUserResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin-only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    if admin.username == self.user || admin.id == self.user {
      return Err(
        anyhow!("User cannot delete themselves.")
          .status_code(StatusCode::BAD_REQUEST),
      );
    }

    let query = id_or_username_filter(&self.user);

    let db = db_client();

    let Some(mut user) = db
      .users
      .find_one(query.clone())
      .await
      .context("Failed to query database for users.")?
    else {
      return Err(
        not_found("No user found with given id / username").into(),
      );
    };

    if user.super_admin {
      return Err(
        anyhow!("Cannot delete a super admin user.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    if user.admin && !admin.super_admin {
      return Err(
        anyhow!("Only a Super Admin can delete an admin user.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    delete_users_with_cleanup(std::slice::from_ref(&user.id)).await?;

    user.sanitize();

    Ok(user)
  }
}

#[cfg(test)]
mod tests {
  use mogh_auth_server::{
    DynFuture, RequestAuthentication, provider::jwt::JwtProvider,
    user::BoxAuthUser,
  };

  use super::*;

  /// Locks the credentials of `demo`, like
  /// `lock_login_credentials_for = ["demo"]`.
  struct DemoLocked;

  impl AuthImpl for DemoLocked {
    fn new() -> Self {
      DemoLocked
    }
    fn get_user(
      &self,
      _user_id: String,
    ) -> DynFuture<mogh_error::Result<BoxAuthUser>> {
      unimplemented!()
    }
    fn handle_request_authentication(
      &self,
      _auth: RequestAuthentication,
      _ip: std::net::IpAddr,
      _require_user_enabled: bool,
      _req: axum::extract::Request,
    ) -> DynFuture<mogh_error::Result<axum::extract::Request>> {
      unimplemented!()
    }
    fn jwt_provider(&self) -> &JwtProvider {
      unimplemented!()
    }
    fn locked_usernames(&self) -> &'static [String] {
      static LOCKED: std::sync::LazyLock<Vec<String>> =
        std::sync::LazyLock::new(|| vec![String::from("demo")]);
      &LOCKED
    }
  }

  fn user(username: &str, admin: bool) -> User {
    User {
      username: username.to_string(),
      admin,
      ..Default::default()
    }
  }

  /// One visitor of a shared demo account can't log everybody else
  /// out; other users, and an admin on purpose, can.
  #[test]
  fn locked_accounts_keep_their_sessions() {
    let e =
      check_can_end_own_sessions(&DemoLocked, &user("demo", false))
        .unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    check_can_end_own_sessions(&DemoLocked, &user("alice", false))
      .unwrap();
    check_can_end_own_sessions(&DemoLocked, &user("demo", true))
      .unwrap();
  }
}
