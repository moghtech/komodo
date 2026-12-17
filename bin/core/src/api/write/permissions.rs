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
    ResourceTarget, ResourceTargetVariant,
    action::Action,
    alerter::Alerter,
    build::Build,
    builder::Builder,
    deployment::Deployment,
    komodo_timestamp,
    permission::{UserTarget, UserTargetVariant},
    procedure::Procedure,
    repo::Repo,
    server::Server,
    stack::Stack,
    swarm::Swarm,
    sync::ResourceSync,
    user::User,
  },
};
use mogh_auth_server::middleware::require_recent_login;
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_resolver::Resolve;

use crate::{
  auth::KomodoAuthImpl,
  helpers::{
    query::{get_user, id_or_name_filter, id_or_username_filter},
    status::{NotFoundContext as _, request_object_id},
    user::lock_user,
  },
  permission::invalidate_readable_tags_cache,
  resource::{self, KomodoResource},
  state::db_client,
};

use super::WriteArgs;

/// Whether a super admin may make `user` an admin (`admin`), or take
/// it away. A disabled user can't be made one (enable it first), but
/// can be demoted: the account of an admin suspected compromised is
/// disabled first, then its admin taken away, without a window where
/// it is enabled again.
fn check_admin_change(
  user: &User,
  admin: bool,
) -> mogh_error::Result<()> {
  if admin && !user.enabled {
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
  Ok(())
}

/// Making a user an admin (`admin`) or enabling a disabled one
/// (`enabled`) hands the account lasting access it doesn't have,
/// as much as minting a credential does: made with a login token,
/// the change needs a login within the reauthentication window
/// (403 `Reauthentication required ...`, [require_recent_login]),
/// like the writes minting credentials (D16) and enabling a key
/// again. Otherwise the holder of a leaked or forgotten admin
/// session could promote, or enable, an account of their own and
/// keep that access after the session ends (K1-3). Demoting and
/// disabling never ask, and the credentials without a login (api
/// keys, signing keys, Actions: `authenticated_at` is `None`) pass.
///
/// Judged on `stored`, the user as loaded under its [lock_user],
/// which both handlers take around their read and write: the change
/// can't land on a state it wasn't judged on.
fn check_user_widening(
  stored: &User,
  admin: Option<bool>,
  enabled: Option<bool>,
  authenticated_at: Option<u64>,
) -> mogh_error::Result<()> {
  let widens = (admin == Some(true) && !stored.admin)
    || (enabled == Some(true) && !stored.enabled);
  if widens {
    require_recent_login(&KomodoAuthImpl, authenticated_at)?;
  }
  Ok(())
}

/// A change made inside Komodo makes the users admin status
/// Komodo's: the update also clears the admin ownership of every
/// external login ([UserExternalLogin::admin]), so a login
/// provider (OIDC admin groups) never takes away a Komodo grant,
/// even one repeating an earlier provider grant.
///
/// Demoting a user the provider still reports as admin only lasts
/// until their next login there, which grants (and owns) it again.
///
/// Making a user an admin needs a recent login
/// ([check_user_widening]).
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
    WriteArgs {
      user: super_admin,
      authenticated_at,
    }: &WriteArgs,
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

    check_admin_change(&user, self.admin)?;

    if user.is_workload() {
      return Err(
        anyhow!(
          "The access of a Workload user is defined by its trusted issuer rule."
        )
        .status_code(StatusCode::BAD_REQUEST),
      );
    }

    check_user_widening(
      &user,
      Some(self.admin),
      None,
      *authenticated_at,
    )?;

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

    invalidate_readable_tags_cache();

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
    WriteArgs {
      user: admin,
      authenticated_at,
    }: &WriteArgs,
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

    // Serializes with UpdateUserAdmin and the login syncs (see
    // there): enabling is judged on the user as read here
    // ([check_user_widening]), so a concurrent disable can't be
    // undone by an enable judged on the state before it.
    let user_id = request_object_id(&user_id)?.to_hex();
    let _lock = lock_user(&user_id).await;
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
    check_user_widening(&user, None, enabled, *authenticated_at)?;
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
    .await
    .context("Failed to update user base permissions on database")?;

    invalidate_readable_tags_cache();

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
    WriteArgs { user: admin, .. }: &WriteArgs,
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

    invalidate_readable_tags_cache();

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
    WriteArgs { user: admin, .. }: &WriteArgs,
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

    invalidate_readable_tags_cache();

    Ok(UpdatePermissionOnTargetResponse {})
  }
}

/// The id of the user / user group a permission is given to, named
/// by id or (user)name (`404` when there is none).
async fn extract_user_target_with_validation(
  user_target: &UserTarget,
) -> anyhow::Result<(UserTargetVariant, String)> {
  match user_target {
    UserTarget::User(ident) => {
      let id = db_client()
        .users
        .find_one(id_or_username_filter(ident))
        .await
        .context("Failed to query db for users")?
        .not_found_context("No matching user found")?
        .id;
      Ok((UserTargetVariant::User, id))
    }
    UserTarget::UserGroup(ident) => {
      let id = db_client()
        .user_groups
        .find_one(id_or_name_filter(ident))
        .await
        .context("Failed to query db for user_groups")?
        .not_found_context("No matching user_group found")?
        .id;
      Ok((UserTargetVariant::UserGroup, id))
    }
  }
}

/// The id of the resource a permission is on, named by id or name
/// (`404` when there is none).
async fn extract_resource_target_with_validation(
  resource_target: &ResourceTarget,
) -> anyhow::Result<(ResourceTargetVariant, String)> {
  let (variant, ident) = resource_target.extract_variant_id();
  let id = match variant {
    ResourceTargetVariant::System => ident.clone(),
    ResourceTargetVariant::Swarm => {
      resolve_resource_id::<Swarm>(ident).await?
    }
    ResourceTargetVariant::Server => {
      resolve_resource_id::<Server>(ident).await?
    }
    ResourceTargetVariant::Stack => {
      resolve_resource_id::<Stack>(ident).await?
    }
    ResourceTargetVariant::Deployment => {
      resolve_resource_id::<Deployment>(ident).await?
    }
    ResourceTargetVariant::Build => {
      resolve_resource_id::<Build>(ident).await?
    }
    ResourceTargetVariant::Repo => {
      resolve_resource_id::<Repo>(ident).await?
    }
    ResourceTargetVariant::Procedure => {
      resolve_resource_id::<Procedure>(ident).await?
    }
    ResourceTargetVariant::Action => {
      resolve_resource_id::<Action>(ident).await?
    }
    ResourceTargetVariant::ResourceSync => {
      resolve_resource_id::<ResourceSync>(ident).await?
    }
    ResourceTargetVariant::Builder => {
      resolve_resource_id::<Builder>(ident).await?
    }
    ResourceTargetVariant::Alerter => {
      resolve_resource_id::<Alerter>(ident).await?
    }
  };
  Ok((variant, id))
}

async fn resolve_resource_id<T: KomodoResource>(
  id_or_name: &str,
) -> anyhow::Result<String> {
  resource::get::<T>(id_or_name)
    .await
    .map(|resource| resource.id)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn user(enabled: bool, super_admin: bool) -> User {
    User {
      enabled,
      admin: true,
      super_admin,
      ..Default::default()
    }
  }

  /// A disabled admin can be demoted (it couldn't: "Enable user
  /// first"), not promoted; super admins are never changed here.
  #[test]
  fn disabled_users_are_demoted_not_promoted() {
    check_admin_change(&user(false, false), false).unwrap();
    let e =
      check_admin_change(&user(false, false), true).unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
    check_admin_change(&user(true, false), true).unwrap();
    let e = check_admin_change(&user(true, true), false).unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
  }

  /// Made with a session whose login is older than the window,
  /// promoting a user to admin and enabling a disabled user are
  /// refused with the auth api's refusal (they went through with any
  /// session); a recent login, or no login (an api key), passes.
  /// Demoting, disabling, and re-sending the state the user has
  /// already never ask (K1-3).
  #[test]
  fn promoting_or_enabling_a_user_needs_a_recent_login() {
    let now = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_secs();
    let stale = Some(now - 3_600);
    let stored = |enabled: bool, admin: bool| User {
      enabled,
      admin,
      ..Default::default()
    };
    let widening = [
      (stored(true, false), Some(true), None),
      (stored(false, false), None, Some(true)),
      (stored(false, false), Some(true), Some(true)),
    ];
    for (user, admin, enabled) in widening {
      let e = check_user_widening(&user, admin, enabled, stale)
        .unwrap_err();
      assert_eq!(e.status, StatusCode::FORBIDDEN);
      assert!(
        e.error.to_string().starts_with("Reauthentication required"),
        "{:#}",
        e.error
      );
      check_user_widening(&user, admin, enabled, Some(now)).unwrap();
      check_user_widening(&user, admin, enabled, None).unwrap();
    }
    let not_widening = [
      (stored(true, true), Some(true), None),
      (stored(true, true), Some(false), None),
      (stored(true, false), Some(false), None),
      (stored(true, false), None, Some(true)),
      (stored(true, false), None, Some(false)),
      (stored(false, false), None, Some(false)),
      (stored(false, false), None, None),
    ];
    for (user, admin, enabled) in not_widening {
      check_user_widening(&user, admin, enabled, stale).unwrap();
    }
  }
}
