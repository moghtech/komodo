use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::find_one_by_id,
  find::find_collect,
  mongodb::{bson::doc, options::FindOptions},
};
use komodo_client::{
  api::read::{
    FindUser, FindUserResponse, GetUsername, GetUsernameResponse,
    ListApiKeys, ListApiKeysForServiceUser,
    ListApiKeysForServiceUserResponse, ListApiKeysResponse,
    ListLoginRecords, ListLoginRecordsResponse, ListSigningKeys,
    ListSigningKeysForServiceUser,
    ListSigningKeysForServiceUserResponse, ListSigningKeysResponse,
    ListUsers, ListUsersResponse,
  },
  entities::user::{UserConfig, admin_service_user},
};
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    query::get_user,
    status::{NotFoundContext as _, request_object_id},
  },
  state::db_client,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetUsername {
  async fn resolve(
    self,
    _: &ReadArgs,
  ) -> mogh_error::Result<GetUsernameResponse> {
    if let Some(user) = admin_service_user(&self.user_id) {
      return Ok(GetUsernameResponse {
        username: user.username,
        avatar: None,
      });
    }

    request_object_id(&self.user_id)?;
    let user = find_one_by_id(&db_client().users, &self.user_id)
      .await
      .context("failed at mongo query for user")?
      .not_found_context("no user found with id")?;

    Ok(GetUsernameResponse {
      avatar: user.avatar().map(str::to_string),
      username: user.username,
    })
  }
}

impl Resolve<ReadArgs> for FindUser {
  async fn resolve(
    self,
    ReadArgs { user: admin }: &ReadArgs,
  ) -> mogh_error::Result<FindUserResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let mut user = get_user(&self.user).await?;
    // Never return credential material (password hash,
    // TOTP secret / recovery codes, passkey) to callers.
    user.sanitize();
    Ok(user)
  }
}

impl Resolve<ReadArgs> for ListUsers {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListUsersResponse> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let filter = match self.service_users {
      komodo_client::api::read::ServiceUserQueryBehavior::Include => {
        None
      }
      komodo_client::api::read::ServiceUserQueryBehavior::Exclude => {
        Some(doc! { "config.type": { "$ne": "Service" } })
      }
      komodo_client::api::read::ServiceUserQueryBehavior::Only => {
        Some(doc! { "config.type": "Service" })
      }
    };
    let mut users = find_collect(
      &db_client().users,
      filter,
      FindOptions::builder().sort(doc! { "username": 1 }).build(),
    )
    .await
    .context("failed to pull users from db")?;
    users.iter_mut().for_each(|user| user.sanitize());
    Ok(users)
  }
}

impl Resolve<ReadArgs> for ListApiKeys {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListApiKeysResponse> {
    let api_keys = find_collect(
      &db_client().api_keys,
      doc! { "user_id": &user.id },
      FindOptions::builder().sort(doc! { "name": 1 }).build(),
    )
    .await
    .context("failed to query db for api keys")?
    .into_iter()
    .map(|mut api_keys| {
      api_keys.sanitize();
      api_keys
    })
    .collect();
    Ok(api_keys)
  }
}

impl Resolve<ReadArgs> for ListSigningKeys {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSigningKeysResponse> {
    find_collect(
      &db_client().signing_keys,
      doc! { "user_id": &user.id },
      FindOptions::builder().sort(doc! { "name": 1 }).build(),
    )
    .await
    .context("failed to query db for signing keys")
    .map_err(Into::into)
  }
}

const LOGIN_RECORDS_PAGE_SIZE: i64 = 100;

impl Resolve<ReadArgs> for ListLoginRecords {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListLoginRecordsResponse> {
    let mut filter = doc! {};
    if user.admin {
      if let Some(target) = &self.user {
        filter.insert("user_id", get_user(target).await?.id);
      }
    } else {
      // Non admins only see their own logins.
      filter.insert("user_id", &user.id);
    }
    if let Some(provider_id) = &self.provider_id {
      filter.insert("kind.data.provider_id", provider_id);
    }
    if let Some(issuer_id) = &self.issuer_id {
      filter.insert("kind.data.issuer_id", issuer_id);
    }
    let mut records = find_collect(
      &db_client().login_records,
      filter,
      FindOptions::builder()
        .sort(doc! { "ts": -1 })
        .skip(self.page as u64 * LOGIN_RECORDS_PAGE_SIZE as u64)
        // One more, to know whether there is a next page.
        .limit(LOGIN_RECORDS_PAGE_SIZE + 1)
        .build(),
    )
    .await
    .context("Failed to query database for login records")?;
    let next_page = if records.len() as i64 > LOGIN_RECORDS_PAGE_SIZE
    {
      records.truncate(LOGIN_RECORDS_PAGE_SIZE as usize);
      Some(self.page + 1)
    } else {
      None
    };
    Ok(ListLoginRecordsResponse { records, next_page })
  }
}

impl Resolve<ReadArgs> for ListApiKeysForServiceUser {
  async fn resolve(
    self,
    ReadArgs { user: admin }: &ReadArgs,
  ) -> mogh_error::Result<ListApiKeysForServiceUserResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let user = get_user(&self.user).await?;

    let UserConfig::Service { .. } = user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };
    let api_keys = find_collect(
      &db_client().api_keys,
      doc! { "user_id": &user.id },
      None,
    )
    .await
    .context("failed to query db for api keys")?
    .into_iter()
    .map(|mut api_keys| {
      api_keys.sanitize();
      api_keys
    })
    .collect();
    Ok(api_keys)
  }
}

impl Resolve<ReadArgs> for ListSigningKeysForServiceUser {
  async fn resolve(
    self,
    ReadArgs { user: admin }: &ReadArgs,
  ) -> mogh_error::Result<ListSigningKeysForServiceUserResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let user = get_user(&self.user).await?;

    let UserConfig::Service { .. } = user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };
    find_collect(
      &db_client().signing_keys,
      doc! { "user_id": &user.id },
      FindOptions::builder().sort(doc! { "name": 1 }).build(),
    )
    .await
    .context("failed to query db for signing keys")
    .map_err(Into::into)
  }
}
