use std::str::FromStr;

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::{find_one_by_id, update_one_by_id},
  mongodb::{
    bson::{Document, doc, oid::ObjectId, to_bson},
    options::UpdateOptions,
  },
};
use komodo_client::{
  api::write::*,
  entities::{
    ResourceTarget, ResourceTargetVariant, komodo_timestamp,
    permission::{UserTarget, UserTargetVariant},
  },
};
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    query::get_user,
    status::{NotFoundContext as _, request_object_id},
    user::lock_user,
  },
  state::db_client,
};

use super::WriteArgs;

/// A change made inside Komodo makes the users admin status
/// Komodo's: the update also clears the admin ownership of every
/// external login ([UserExternalLogin::admin]), so a login
/// provider (OIDC admin groups) never takes away a Komodo grant,
/// even one repeating an earlier provider grant.
///
/// Demoting a user the provider still reports as admin only lasts
/// until their next login there, which grants (and owns) it again.
///
/// [UserExternalLogin::admin]: komodo_client::entities::user::UserExternalLogin::admin
impl Resolve<WriteArgs> for UpdateUserAdmin {
  #[instrument(
    "UpdateUserAdmin",
    skip_all,
    fields(
      operator = super_admin.id,
      target_user = self.user_id,
      admin = self.admin,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: super_admin }: &WriteArgs,
  ) -> mogh_error::Result<UpdateUserAdminResponse> {
    if !super_admin.super_admin {
      return Err(
        anyhow!("Only super admins can call this method.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    // Serializes with the login syncs, which read-modify-write
    // the external logins and the admin flag. They lock on the
    // stored (lowercase hex) id, which also parses from uppercase.
    let user_id = request_object_id(&self.user_id)?.to_hex();
    let _lock = lock_user(&user_id).await;
    let user = find_one_by_id(&db_client().users, &user_id)
      .await
      .context("failed to query mongo for user")?
      .not_found_context("did not find user with given id")?;

    if !user.enabled {
      return Err(
        anyhow!("User is disabled. Enable user first.")
          .status_code(StatusCode::BAD_REQUEST),
      );
    }

    if user.super_admin {
      return Err(
        anyhow!("Cannot update other super admins")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    if user.is_workload() {
      return Err(
        anyhow!(
          "The access of a Workload user is defined by its trusted issuer rule."
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    }

    // No login owns the admin status any more. The whole list
    // is written, positional array updates aren't available
    // on every supported backend.
    let mut logins = user.external_logins;
    for login in &mut logins {
      login.admin = false;
    }
    let logins = to_bson(&logins)
      .context("Failed to serialize user external logins")?;

    update_one_by_id(
      &db_client().users,
      &user_id,
      doc! { "$set": {
        "admin": self.admin,
        "external_logins": logins,
        "updated_at": komodo_timestamp(),
      } },
      None,
    )
    .await
    .context("Failed to update user admin status on database")?;

    Ok(UpdateUserAdminResponse {})
  }
}

impl Resolve<WriteArgs> for UpdateUserBasePermissions {
  #[instrument(
    "UpdateUserBasePermissions",
    skip_all,
    fields(
      operator = admin.id,
      target_user = self.user_id,
      enabled = self.enabled,
      create_servers = self.create_servers,
      create_builds = self.create_builds,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin }: &WriteArgs,
  ) -> mogh_error::Result<UpdateUserBasePermissionsResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let UpdateUserBasePermissions {
      user_id,
      enabled,
      create_servers,
      create_builds,
    } = self;

    request_object_id(&user_id)?;
    let user = find_one_by_id(&db_client().users, &user_id)
      .await
      .context("failed to query mongo for user")?
      .not_found_context("did not find user with given id")?;
    if user.super_admin {
      return Err(
        anyhow!(
          "Cannot use this method to update super admins permissions"
        )
        .status_code(StatusCode::FORBIDDEN),
      );
    }
    if user.admin && !admin.super_admin {
      return Err(
        anyhow!(
          "Only super admins can use this method to update other admins permissions"
        )
        .status_code(StatusCode::FORBIDDEN),
      );
    }
    // Syncing the rule sets `enabled` again (whenever its issuer is
    // saved, and on startup), so a switch here wouldn't last.
    if user.is_workload()
      && (enabled.is_some()
        || create_servers.is_some()
        || create_builds.is_some())
    {
      return Err(
        anyhow!(
          "The access of a Workload user, including whether it is enabled, \
          is defined by its trusted issuer rule. Disable the rule (or its issuer) instead."
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    }
    let mut update_doc = Document::new();
    if let Some(enabled) = enabled {
      update_doc.insert("enabled", enabled);
    }
    if let Some(create_servers) = create_servers {
      update_doc.insert("create_server_permissions", create_servers);
    }
    if let Some(create_builds) = create_builds {
      update_doc.insert("create_build_permissions", create_builds);
    }

    update_one_by_id(
      &db_client().users,
      &user_id,
      database::mungos::update::Update::Set(update_doc),
      None,
    )
    .await?;

    Ok(UpdateUserBasePermissionsResponse {})
  }
}

impl Resolve<WriteArgs> for UpdatePermissionOnResourceType {
  #[instrument(
    "UpdatePermissionOnResourceType",
    skip_all,
    fields(
      operator = admin.id,
      user_target = format!("{:?}", self.user_target),
      resource_type = self.resource_type.to_string(),
      permission = format!("{:?}", self.permission),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin }: &WriteArgs,
  ) -> mogh_error::Result<UpdatePermissionOnResourceTypeResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let Self {
      user_target,
      resource_type,
      permission,
    } = self;

    // Some extra checks if user target is an actual User
    if let UserTarget::User(user_id) = &user_target {
      let user = get_user(user_id).await?;
      if user.is_workload() {
        return Err(
          anyhow!(
            "The access of a Workload user is defined by its trusted issuer rule."
          )
          .status_code(StatusCode::BAD_REQUEST),
        );
      }
      if user.admin {
        return Err(
          anyhow!(
            "cannot use this method to update other admins permissions"
          )
          .status_code(StatusCode::BAD_REQUEST),
        );
      }
      if !user.enabled {
        return Err(
          anyhow!("user not enabled")
            .status_code(StatusCode::BAD_REQUEST),
        );
      }
    }

    let (user_target_variant, user_target_id) =
      extract_user_target_with_validation(&user_target).await?;

    let id = ObjectId::from_str(&user_target_id)
      .context("id is not ObjectId")?;
    let filter = doc! { "_id": id };
    let field = format!("all.{resource_type}");
    let set =
      to_bson(&permission).context("permission is not Bson")?;
    let update = doc! { "$set": { &field: &set } };

    match user_target_variant {
      UserTargetVariant::User => {
        db_client()
          .users
          .update_one(filter, update)
          .await
          .with_context(|| {
            format!("failed to set {field}: {set} on db")
          })?;
      }
      UserTargetVariant::UserGroup => {
        db_client()
          .user_groups
          .update_one(filter, update)
          .await
          .with_context(|| {
            format!("failed to set {field}: {set} on db")
          })?;
      }
    }

    Ok(UpdatePermissionOnResourceTypeResponse {})
  }
}

impl Resolve<WriteArgs> for UpdatePermissionOnTarget {
  #[instrument(
    "UpdatePermissionOnTarget",
    skip_all,
    fields(
      operator = admin.id,
      user_target = format!("{:?}", self.user_target),
      resource_type = self.resource_target.extract_variant().to_string(),
      resource_id = self.resource_target.extract_variant_id().1,
      permission = format!("{:?}", self.permission),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin }: &WriteArgs,
  ) -> mogh_error::Result<UpdatePermissionOnTargetResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This method is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let UpdatePermissionOnTarget {
      user_target,
      resource_target,
      permission,
    } = self;

    // Some extra checks relevant if user target is an actual User
    if let UserTarget::User(user_id) = &user_target {
      let user = get_user(user_id).await?;
      if user.is_workload() {
        return Err(
          anyhow!(
            "The access of a Workload user is defined by its trusted issuer rule."
          )
          .status_code(StatusCode::BAD_REQUEST),
        );
      }
      if !user.enabled {
        return Err(
          anyhow!("user not enabled")
            .status_code(StatusCode::BAD_REQUEST),
        );
      }
      if user.admin {
        return Err(
          anyhow!(
            "cannot use this method to update other admins permissions"
          )
          .status_code(StatusCode::BAD_REQUEST),
        );
      }
    }

    let (user_target_variant, user_target_id) =
      extract_user_target_with_validation(&user_target).await?;
    let (resource_variant, resource_id) =
      extract_resource_target_with_validation(&resource_target)
        .await?;

    let (user_target_variant, resource_variant) =
      (user_target_variant.as_ref(), resource_variant.as_ref());

    let specific = to_bson(&permission.specific)
      .context("permission.specific is not valid Bson")?;

    db_client()
      .permissions
      .update_one(
        doc! {
          "user_target.type": user_target_variant,
          "user_target.id": &user_target_id,
          "resource_target.type": resource_variant,
          "resource_target.id": &resource_id
        },
        doc! {
          "$set": {
            "user_target.type": user_target_variant,
            "user_target.id": user_target_id,
            "resource_target.type": resource_variant,
            "resource_target.id": resource_id,
            "level": permission.level.as_ref(),
            "specific": specific
          }
        },
      )
      .with_options(UpdateOptions::builder().upsert(true).build())
      .await?;

    Ok(UpdatePermissionOnTargetResponse {})
  }
}

/// checks if inner id is actually a `name`, and replaces it with id if so.
async fn extract_user_target_with_validation(
  user_target: &UserTarget,
) -> mogh_error::Result<(UserTargetVariant, String)> {
  match user_target {
    UserTarget::User(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "username": ident },
      };
      let id = db_client()
        .users
        .find_one(filter)
        .await
        .context("Failed to query db for users")?
        .not_found_context("No matching user found")?
        .id;
      Ok((UserTargetVariant::User, id))
    }
    UserTarget::UserGroup(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .user_groups
        .find_one(filter)
        .await
        .context("Failed to query db for user_groups")?
        .not_found_context("No matching user_group found")?
        .id;
      Ok((UserTargetVariant::UserGroup, id))
    }
  }
}

/// checks if inner id is actually a `name`, and replaces it with id if so.
async fn extract_resource_target_with_validation(
  resource_target: &ResourceTarget,
) -> mogh_error::Result<(ResourceTargetVariant, String)> {
  match resource_target {
    ResourceTarget::System(_) => {
      let res = resource_target.extract_variant_id();
      Ok((res.0, res.1.clone()))
    }
    ResourceTarget::Swarm(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .swarms
        .find_one(filter)
        .await
        .context("Failed to query db for swarms")?
        .not_found_context("No matching swarm found")?
        .id;
      Ok((ResourceTargetVariant::Swarm, id))
    }
    ResourceTarget::Server(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .servers
        .find_one(filter)
        .await
        .context("Failed to query db for servers")?
        .not_found_context("No matching server found")?
        .id;
      Ok((ResourceTargetVariant::Server, id))
    }
    ResourceTarget::Stack(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .stacks
        .find_one(filter)
        .await
        .context("Failed to query db for stacks")?
        .not_found_context("No matching stack found")?
        .id;
      Ok((ResourceTargetVariant::Stack, id))
    }
    ResourceTarget::Deployment(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .deployments
        .find_one(filter)
        .await
        .context("Failed to query db for deployments")?
        .not_found_context("No matching deployment found")?
        .id;
      Ok((ResourceTargetVariant::Deployment, id))
    }
    ResourceTarget::Build(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .builds
        .find_one(filter)
        .await
        .context("Failed to query db for builds")?
        .not_found_context("No matching build found")?
        .id;
      Ok((ResourceTargetVariant::Build, id))
    }
    ResourceTarget::Repo(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .repos
        .find_one(filter)
        .await
        .context("Failed to query db for repos")?
        .not_found_context("No matching repo found")?
        .id;
      Ok((ResourceTargetVariant::Repo, id))
    }
    ResourceTarget::Procedure(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .procedures
        .find_one(filter)
        .await
        .context("Failed to query db for procedures")?
        .not_found_context("No matching procedure found")?
        .id;
      Ok((ResourceTargetVariant::Procedure, id))
    }
    ResourceTarget::Action(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .actions
        .find_one(filter)
        .await
        .context("Failed to query db for actions")?
        .not_found_context("No matching action found")?
        .id;
      Ok((ResourceTargetVariant::Action, id))
    }
    ResourceTarget::ResourceSync(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .resource_syncs
        .find_one(filter)
        .await
        .context("Failed to query db for resource syncs")?
        .not_found_context("No matching resource sync found")?
        .id;
      Ok((ResourceTargetVariant::ResourceSync, id))
    }
    ResourceTarget::Builder(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .builders
        .find_one(filter)
        .await
        .context("Failed to query db for builders")?
        .not_found_context("No matching builder found")?
        .id;
      Ok((ResourceTargetVariant::Builder, id))
    }
    ResourceTarget::Alerter(ident) => {
      let filter = match ObjectId::from_str(ident) {
        Ok(id) => doc! { "_id": id },
        Err(_) => doc! { "name": ident },
      };
      let id = db_client()
        .alerters
        .find_one(filter)
        .await
        .context("Failed to query db for alerters")?
        .not_found_context("No matching alerter found")?
        .id;
      Ok((ResourceTargetVariant::Alerter, id))
    }
  }
}
