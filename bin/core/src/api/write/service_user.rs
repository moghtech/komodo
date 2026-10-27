use anyhow::{Context, anyhow};
use database::mungos::{by_id::find_one_by_id, mongodb::bson::doc};
use komodo_client::{
  api::write::*,
  entities::{
    komodo_timestamp,
    user::{NewUserParams, User, UserConfig},
  },
};
use mogh_auth_client::api::manage::{CreateApiKey, CreateSigningKey};
use mogh_auth_server::api::manage::api_key::{
  create_api_key, create_signing_key,
};
use mogh_error::AddStatusCodeError as _;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  auth::KomodoAuthImpl,
  helpers::{
    status::{
      NotFoundContext as _, is_duplicate_key, request_object_id,
    },
    user::{
      check_can_make_credentials, check_new_username, username_taken,
    },
  },
  state::db_client,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateServiceUser {
  #[instrument(
    "CreateServiceUser",
    skip_all,
    fields(
      operator = user.id,
      username = self.username,
      description = self.description,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateServiceUserResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    check_can_make_credentials(user)?;

    check_new_username(&self.username).await?;

    let config = UserConfig::Service {
      description: self.description,
    };

    let mut user = User::new(NewUserParams {
      username: self.username,
      enabled: true,
      admin: false,
      super_admin: false,
      config,
      updated_at: komodo_timestamp(),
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
            .context("failed to create service user on db")
            .into()
        }
      })?
      .inserted_id
      .as_object_id()
      .context("inserted id is not object id")?
      .to_string();

    Ok(user)
  }
}

impl Resolve<WriteArgs> for UpdateServiceUserDescription {
  #[instrument(
    "UpdateServiceUserDescription",
    skip_all,
    fields(
      operator = user.id,
      username = self.username,
      description = self.description,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateServiceUserDescriptionResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let db = db_client();

    let service_user = db
      .users
      .find_one(doc! { "username": &self.username })
      .await
      .context("Failed to query db for user")?
      .not_found_context("No user with given username")?;

    let UserConfig::Service { .. } = &service_user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };

    db.users
      .update_one(
        doc! { "username": &self.username },
        doc! { "$set": { "config.data.description": self.description } },
      )
      .await
      .context("failed to update user on db")?;

    let service_user = db
      .users
      .find_one(doc! { "username": &self.username })
      .await
      .context("failed to query db for user")?
      .context("user with username not found")?;

    Ok(service_user)
  }
}

impl Resolve<WriteArgs> for CreateApiKeyForServiceUser {
  #[instrument(
    "CreateApiKeyForServiceUser",
    skip_all,
    fields(
      operator = user.id,
      service_user = self.user_id,
      name = self.name,
      expires = self.expires,
      cidr_whitelist = ?self.cidr_whitelist,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateApiKeyForServiceUserResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    check_can_make_credentials(user)?;

    request_object_id(&self.user_id)?;
    let service_user =
      find_one_by_id(&db_client().users, &self.user_id)
        .await
        .context("Failed to query db for user")?
        .not_found_context("No user found with id")?;

    let UserConfig::Service { .. } = &service_user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };

    create_api_key(
      &KomodoAuthImpl,
      service_user.id,
      CreateApiKey {
        name: self.name,
        expires: self.expires as u64,
        cidr_whitelist: self.cidr_whitelist,
      },
    )
    .await
  }
}

impl Resolve<WriteArgs> for DeleteApiKeyForServiceUser {
  #[instrument(
    "DeleteApiKeyForServiceUser",
    skip_all,
    fields(
      operator = user.id,
      key = self.key,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteApiKeyForServiceUserResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let db = db_client();

    let api_key = db
      .api_keys
      .find_one(doc! { "key": &self.key })
      .await
      .context("failed to query db for api key")?
      .not_found_context("did not find matching api key")?;

    let service_user =
      find_one_by_id(&db_client().users, &api_key.user_id)
        .await
        .context("failed to query db for user")?
        .context("no user found with id")?;

    let UserConfig::Service { .. } = &service_user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };

    db.api_keys
      .delete_one(doc! { "key": self.key })
      .await
      .context("failed to delete api key on db")?;
    Ok(DeleteApiKeyForServiceUserResponse {})
  }
}

impl Resolve<WriteArgs> for CreateSigningKeyForServiceUser {
  #[instrument(
    "CreateSigningKeyForServiceUser",
    skip_all,
    fields(
      operator = user.id,
      service_user = self.user_id,
      name = self.name,
      expires = self.expires,
      cidr_whitelist = ?self.cidr_whitelist,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateSigningKeyForServiceUserResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    check_can_make_credentials(user)?;

    request_object_id(&self.user_id)?;
    let service_user =
      find_one_by_id(&db_client().users, &self.user_id)
        .await
        .context("Failed to query db for user")?
        .not_found_context("No user found with id")?;

    let UserConfig::Service { .. } = &service_user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };

    // The auth server validates the name and whitelist, normalizes
    // or generates the key pair, and stores the key through
    // KomodoAuthImpl::create_signing_key.
    create_signing_key(
      &KomodoAuthImpl,
      service_user.id,
      CreateSigningKey {
        name: self.name,
        expires: self.expires as u64,
        cidr_whitelist: self.cidr_whitelist,
        public_key: self.public_key,
      },
    )
    .await
  }
}

impl Resolve<WriteArgs> for DeleteSigningKeyForServiceUser {
  #[instrument(
    "DeleteSigningKeyForServiceUser",
    skip_all,
    fields(
      operator = user.id,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteSigningKeyForServiceUserResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can manage Service Users")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let db = db_client();

    let signing_key = db
      .signing_keys
      .find_one(doc! { "public_key": &self.public_key })
      .await
      .context("failed to query db for signing key")?
      .not_found_context("did not find matching signing key")?;

    let service_user =
      find_one_by_id(&db_client().users, &signing_key.user_id)
        .await
        .context("failed to query db for user")?
        .context("no user found with id")?;

    let UserConfig::Service { .. } = &service_user.config else {
      return Err(
        anyhow!("Target user is not Service User")
          .status_code(StatusCode::FORBIDDEN),
      );
    };

    db.signing_keys
      .delete_one(doc! { "public_key": self.public_key })
      .await
      .context("failed to delete signing key on db")?;
    Ok(DeleteSigningKeyForServiceUserResponse {})
  }
}
