//! The users external logins (OIDC / Github / Google), and the
//! mapping of what the providers report onto them:
//! OIDC groups onto Komodo UserGroups of the same name,
//! and the providers admin groups onto the admin flag.
//!
//! Updates to a users external logins read, modify, and write the
//! whole list, under the users [lock](crate::helpers::user::lock_user).

use anyhow::{Context as _, anyhow};
use database::{
  bson::{Document, doc, to_bson},
  mungos::{
    by_id::{delete_one_by_id, update_one_by_id},
    find::find_collect,
    mongodb::options::FindOptions,
  },
};
use komodo_client::entities::{
  komodo_timestamp,
  user::{
    NewUserParams, User, UserConfig, UserConfigVariant,
    UserExternalLogin,
  },
};
use mogh_auth_server::{
  AuthImpl as _, provider::external::ExternalLoginInfo,
};
use mogh_error::{
  AddStatusCode as _, AddStatusCodeError as _, StatusCode,
};

use crate::{
  config::core_config,
  helpers::{
    query::find_user,
    user::{
      add_user_to_groups, group_ids_by_name, lock_user,
      remove_user_from_groups, user_group_ids,
    },
  },
  state::db_client,
};

/// Matches a user holding the login **at this provider**:
/// both values must match within the same list entry.
fn external_login_filter(
  provider_id: &str,
  external_id: &str,
) -> Document {
  doc! {
    "external_logins": {
      "$elemMatch": {
        "provider_id": provider_id,
        "external_id": external_id,
      }
    }
  }
}

/// The user a login flow (or link) names. Failing to query it is
/// a server error (`500`): logged, and shown without details on the
/// login page the unauthenticated login callback redirects to. Only
/// a missing user is `404`.
async fn get_flow_user(user_id: &str) -> mogh_error::Result<User> {
  find_user(user_id)
    .await?
    .with_context(|| format!("No user found matching '{user_id}'"))
    .status_code(StatusCode::NOT_FOUND)
}

pub async fn find_user_with_external_login(
  provider_id: &str,
  external_id: &str,
) -> anyhow::Result<Option<User>> {
  let mut users = find_collect(
    &db_client().users,
    external_login_filter(provider_id, external_id),
    FindOptions::builder()
      .sort(doc! { "_id": 1 })
      .limit(1)
      .build(),
  )
  .await
  .context("Failed to query database for external login")?;
  Ok(users.pop())
}

async fn count_external_login(
  provider_id: &str,
  external_id: &str,
) -> anyhow::Result<u64> {
  db_client()
    .users
    .count_documents(external_login_filter(provider_id, external_id))
    .await
    .context("Failed to query database for external login")
}

/// A new link, owning the users admin status
/// when `admin` (see [UserExternalLogin::admin]).
fn new_link(
  info: &ExternalLoginInfo,
  admin: bool,
) -> UserExternalLogin {
  UserExternalLogin {
    provider_id: info.provider_id.clone(),
    external_id: info.external_id.clone(),
    avatar_url: info.avatar_url.clone(),
    user_groups: Vec::new(),
    admin,
    linked_at: komodo_timestamp(),
  }
}

async fn set_external_logins(
  user_id: &str,
  logins: &[UserExternalLogin],
  extra: Document,
) -> anyhow::Result<()> {
  let logins =
    to_bson(logins).context("Failed to serialize external logins")?;
  let mut set = doc! {
    "external_logins": logins,
    "updated_at": komodo_timestamp(),
  };
  set.extend(extra);
  update_one_by_id(
    &db_client().users,
    user_id,
    doc! { "$set": set },
    None,
  )
  .await
  .context("Failed to update user external logins on database")?;
  Ok(())
}

/// Creates the user of a new external login. The groups and admin
/// status the provider reports are applied right after, by the
/// [sync_external_user] the auth server calls next.
pub async fn sign_up_external_user(
  username: String,
  info: ExternalLoginInfo,
  no_users_exist: bool,
) -> mogh_error::Result<String> {
  let (_first_user, no_users_exist) =
    super::first_user_sign_up(no_users_exist).await?;
  if !no_users_exist {
    // The providers of the Core config, or stored ones.
    let provider = match super::KomodoAuthImpl
      .static_external_providers()
      .into_iter()
      .find(|provider| provider.id == info.provider_id)
    {
      Some(provider) => Some(provider),
      None => {
        super::KomodoAuthImpl
          .get_external_provider(info.provider_id.clone())
          .await?
      }
    };
    if provider.is_none_or(|provider| {
      super::KomodoAuthImpl.external_registration_disabled(&provider)
    }) {
      return Err(super::registration_disabled());
    }
  }
  let admin = info.admin == Some(true);
  let mut user = User::new(NewUserParams {
    username,
    // A provider reporting the user as admin
    // stands for the admin enabling them.
    enabled: no_users_exist
      || core_config().enable_new_users
      || admin,
    admin: no_users_exist || admin,
    super_admin: no_users_exist,
    config: UserConfig::External {
      provider_id: info.provider_id.clone(),
    },
    updated_at: komodo_timestamp(),
  });
  // The provider granted the admin status, so the link owns it.
  user.external_logins = vec![new_link(&info, admin)];

  let db = db_client();
  let user_id = db
    .users
    .insert_one(&user)
    .await
    .map_err(|e| {
      // The auth server picked a free name, which a sign up of
      // another user took meanwhile: the next login picks another.
      super::username_write_error(
        e,
        "Failed to create user on database",
        || {
          anyhow!(
            "Another sign up took this username at the same time, log in again."
          )
          .status_code(StatusCode::CONFLICT)
        },
      )
    })?
    .inserted_id
    .as_object_id()
    .context("The 'inserted_id' is not ObjectId")?
    .to_hex();

  // Two first logins of the same external user can race
  // (no unique index backs the external logins). The earliest
  // user keeps the login, a later one is removed again.
  let earliest = find_user_with_external_login(
    &info.provider_id,
    &info.external_id,
  )
  .await?;
  if earliest.is_some_and(|earliest| earliest.id != user_id) {
    delete_one_by_id(&db.users, &user_id, None)
      .await
      .context("Failed to remove duplicate user")?;
    return Err(
      anyhow!("This login signed up concurrently, log in again.")
        .status_code(StatusCode::CONFLICT),
    );
  }

  Ok(user_id)
}

pub async fn link_external_login(
  user_id: String,
  info: ExternalLoginInfo,
) -> mogh_error::Result<()> {
  let _lock = lock_user(&user_id).await;
  let user = get_flow_user(&user_id).await?;

  // The auth server refuses disabled users when the link starts and
  // before the callback links it. Checked again on the user read
  // right before the link is written.
  if !user.enabled {
    return Err(
      anyhow!("User is not enabled")
        .status_code(StatusCode::FORBIDDEN),
    );
  }
  if matches!(
    user.config,
    UserConfig::Service { .. } | UserConfig::Workload { .. }
  ) {
    return Err(
      anyhow!("This user can't link external logins.")
        .status_code(StatusCode::BAD_REQUEST),
    );
  }
  if user.external_login(&info.provider_id).is_some() {
    return Err(
      anyhow!("The user already has a login with this provider.")
        .status_code(StatusCode::CONFLICT),
    );
  }
  if find_user_with_external_login(
    &info.provider_id,
    &info.external_id,
  )
  .await?
  .is_some()
  {
    return Err(
      anyhow!("This login is already linked to another user.")
        .status_code(StatusCode::CONFLICT),
    );
  }

  let mut logins = user.external_logins.clone();
  // Owns no admin status yet: the sync that follows decides,
  // knowing whether the user was admin before the link.
  logins.push(new_link(&info, false));
  // A user whose primary login was lost adopts this one.
  let extra = match &user.config {
    UserConfig::External { provider_id }
      if provider_id.is_empty() =>
    {
      doc! { "config.data.provider_id": &info.provider_id }
    }
    _ => Document::new(),
  };
  set_external_logins(&user_id, &logins, extra).await?;

  // Linked concurrently to another user: back out.
  if count_external_login(&info.provider_id, &info.external_id)
    .await?
    > 1
  {
    set_external_logins(
      &user_id,
      &user.external_logins,
      Document::new(),
    )
    .await?;
    return Err(
      anyhow!("This login is already linked to another user.")
        .status_code(StatusCode::CONFLICT),
    );
  }

  Ok(())
}

pub async fn unlink_external_login(
  user_id: String,
  provider_id: String,
) -> mogh_error::Result<()> {
  let _lock = lock_user(&user_id).await;
  remove_link(&user_id, &provider_id, true).await?;
  Ok(())
}

/// Removes the users link to the provider, along with the groups
/// and admin status it granted. The caller must hold the users lock.
///
/// With `require_remaining_login`, refuses to remove the
/// users last way to log in.
pub async fn remove_link(
  user_id: &str,
  provider_id: &str,
  require_remaining_login: bool,
) -> mogh_error::Result<()> {
  let user = get_flow_user(user_id).await?;
  let Some(link) = user.external_login(provider_id).cloned() else {
    return if require_remaining_login {
      Err(
        anyhow!("The user has no login with this provider.")
          .status_code(StatusCode::NOT_FOUND),
      )
    } else {
      Ok(())
    };
  };
  let remaining = user
    .external_logins
    .iter()
    .filter(|login| login.provider_id != provider_id)
    .cloned()
    .collect::<Vec<_>>();
  // The auth server refuses it first (from the user its request
  // loaded, see `AuthUser::external_login_provider_ids`); checked
  // again on the user read under its lock, for a concurrent unlink
  // of the password.
  if require_remaining_login
    && remaining.is_empty()
    && user.hashed_password().is_none()
  {
    return Err(only_way_to_log_in());
  }

  remove_link_groups(&user.id, &link, &remaining).await?;

  let mut extra = Document::new();
  // The admin flag goes in the same update removing the link
  // (and its ownership of it), as in [sync_external_user].
  if link_removal_demotes(
    user.admin,
    user.super_admin,
    link.admin,
    remaining.iter().any(|login| login.admin),
  ) {
    extra.insert("admin", false);
  }
  let mut unset = Document::new();
  if let UserConfig::External {
    provider_id: primary,
  } = &user.config
    && primary == provider_id
  {
    match (remaining.first(), local_login(&user)) {
      (Some(next), _) => {
        extra.insert("config.data.provider_id", &next.provider_id);
      }
      (None, Some(password)) => {
        extra.insert(
          "config",
          to_bson(&UserConfig::Local {
            password: password.to_string(),
          })
          .context("Failed to serialize user config")?,
        );
        unset.insert("linked_logins.Local", "");
      }
      (None, None) => {
        extra.insert("config.data.provider_id", "");
      }
    }
  }
  set_external_logins(user_id, &remaining, extra).await?;
  if !unset.is_empty() {
    update_one_by_id(
      &db_client().users,
      user_id,
      doc! { "$unset": unset },
      None,
    )
    .await
    .context("Failed to update user logins on database")?;
  }
  Ok(())
}

/// The auth server's refusal of removing a user's last login.
fn only_way_to_log_in() -> mogh_error::Error {
  anyhow!("Cannot remove the only way to log in")
    .status_code(StatusCode::BAD_REQUEST)
}

/// The password of a local login linked to a
/// user who signed up some other way.
fn local_login(user: &User) -> Option<&str> {
  match user.linked_logins.get(UserConfigVariant::Local) {
    Some(UserConfig::Local { password }) if !password.is_empty() => {
      Some(password)
    }
    _ => None,
  }
}

/// Removes the users password, leaving only their external logins.
pub async fn unlink_local_login(
  user_id: String,
) -> mogh_error::Result<()> {
  let _lock = lock_user(&user_id).await;
  let user = get_flow_user(&user_id).await?;
  let update = match &user.config {
    UserConfig::Service { .. } | UserConfig::Workload { .. } => {
      return Err(
        anyhow!("This user has no local login.")
          .status_code(StatusCode::BAD_REQUEST),
      );
    }
    // As in [remove_link]: the auth server refuses it first, this
    // is the check under the user's lock.
    _ if user.external_logins.is_empty() => {
      return Err(only_way_to_log_in());
    }
    UserConfig::Local { .. } => {
      let config = to_bson(&UserConfig::External {
        provider_id: user.external_logins[0].provider_id.clone(),
      })
      .context("Failed to serialize user config")?;
      doc! { "$set": { "config": config, "updated_at": komodo_timestamp() } }
    }
    UserConfig::External { .. } => doc! {
      "$unset": { "linked_logins.Local": "" },
      "$set": { "updated_at": komodo_timestamp() },
    },
  };
  // The auth server reports the change to `credentials_changed`,
  // which ends the other sessions, like changing the password.
  update_one_by_id(&db_client().users, &user_id, update, None)
    .await
    .context("Failed to remove user password on database")?;
  Ok(())
}

/// Maps what the provider reported onto the user,
/// on every external login (and right after sign up / link):
///
/// - **groups**: the user is added to the existing UserGroups
///   named by the reported groups (never created), and removed
///   from the ones this link added on an earlier login which the
///   provider no longer reports. The link remembers the groups it
///   added ([UserExternalLogin::user_groups]): a group the user
///   was added to inside Komodo is never taken away, and neither
///   is one another of the users links maps.
/// - **admin**: the same way, see [sync_link_admin]. A user the
///   provider reports as admin is made admin, and the flag is taken
///   away again when the provider reports them as not admin (not
///   when it sends no group information). Admin status granted
///   (or last changed, see [UpdateUserAdmin]) inside Komodo, or
///   owned by another link, is never taken away, and neither is
///   a super admins.
///
/// [UpdateUserAdmin]: komodo_client::api::write::UpdateUserAdmin
pub async fn sync_external_user(
  user_id: String,
  info: ExternalLoginInfo,
) -> mogh_error::Result<()> {
  if info.groups.is_none()
    && info.admin.is_none()
    && info.avatar_url.is_none()
  {
    return Ok(());
  }
  let _lock = lock_user(&user_id).await;
  let user = get_flow_user(&user_id).await?;
  let Some(index) = user
    .external_logins
    .iter()
    .position(|login| login.provider_id == info.provider_id)
  else {
    return Ok(());
  };
  let mut logins = user.external_logins.clone();
  let link = &mut logins[index];
  // Fields to set along with the logins. The admin flag and the
  // links ownership of it are written in one update: apart, a
  // failure in between would leave admin status the provider
  // granted looking like a Komodo grant, never taken away again.
  let mut extra = Document::new();
  // For the same reason, the user is only added to groups after
  // the link records owning them (and removed before it lets go).
  // A failure in between is repaired by the next login.
  let mut add = Vec::new();

  if info.avatar_url.is_some() {
    link.avatar_url = info.avatar_url.clone();
  }

  if let Some(reported) = info.groups {
    let reported = group_ids_by_name(&dedupe(reported)).await?;
    let current = user_group_ids(&user_id).await?;
    let others = user
      .external_logins
      .iter()
      .filter(|login| login.provider_id != info.provider_id)
      .flat_map(|login| &login.user_groups)
      .collect::<Vec<_>>();
    let groups = merge_link_groups(
      &current,
      &link.user_groups,
      &others,
      &reported,
    );
    add = groups
      .iter()
      .filter(|group| !current.contains(group))
      .cloned()
      .collect();
    let remove = current
      .iter()
      .filter(|group| !groups.contains(group))
      .cloned()
      .collect::<Vec<_>>();
    remove_user_from_groups(&user_id, &remove).await?;
    link.user_groups = link_owned_groups(
      &current,
      &link.user_groups,
      &others,
      reported,
    );
  }

  if let Some(reported) = info.admin {
    let others_own = user.external_logins.iter().any(|login| {
      login.provider_id != info.provider_id && login.admin
    });
    let (set_admin, owned) = sync_link_admin(
      user.admin,
      user.super_admin,
      link.admin,
      others_own,
      reported,
    );
    if let Some(admin) = set_admin {
      extra.insert("admin", admin);
    }
    link.admin = owned;
  }

  if logins != user.external_logins || !extra.is_empty() {
    set_external_logins(&user_id, &logins, extra).await?;
  }
  add_user_to_groups(&user_id, &add).await?;
  Ok(())
}

/// Removes the groups a link added, on unlinking or on the
/// providers deletion, so access a provider granted doesn't
/// outlive it. Spares the ones another of the users links maps
/// too. Runs before the link is removed: a failure in between
/// leaves the link (and its ownership) in place, never a group
/// the provider granted looking like a Komodo grant.
///
/// The admin flag goes with the link, see [link_removal_demotes].
async fn remove_link_groups(
  user_id: &str,
  link: &UserExternalLogin,
  remaining: &[UserExternalLogin],
) -> anyhow::Result<()> {
  let remove = link
    .user_groups
    .iter()
    .filter(|group| {
      !remaining
        .iter()
        .any(|login| login.user_groups.contains(group))
    })
    .cloned()
    .collect::<Vec<_>>();
  remove_user_from_groups(user_id, &remove).await
}

pub fn dedupe(groups: Vec<String>) -> Vec<String> {
  let mut deduped = Vec::with_capacity(groups.len());
  for group in groups {
    if !deduped.contains(&group) {
      deduped.push(group);
    }
  }
  deduped
}

/// The users groups after a links sync: `current` without the
/// groups the link added before (`previous`) that are neither
/// `reported` any more nor mapped by another link (`others`),
/// then the newly reported ones appended. Order is kept.
fn merge_link_groups(
  current: &[String],
  previous: &[String],
  others: &[&String],
  reported: &[String],
) -> Vec<String> {
  let mut groups = current
    .iter()
    .filter(|group| {
      !previous.contains(group)
        || reported.contains(group)
        || others.contains(group)
    })
    .cloned()
    .collect::<Vec<_>>();
  for group in reported {
    if !groups.contains(group) {
      groups.push(group.clone());
    }
  }
  groups
}

/// The reported groups the link owns after its sync, ie. may take
/// away again: the ones it owned before (`previous`), the ones it
/// adds right now (not among the users `current` groups), and the
/// ones another link owns too (`others`). What is left out is a
/// reported group the user already had without any link: it was
/// granted inside Komodo, and stays when the provider drops it.
fn link_owned_groups(
  current: &[String],
  previous: &[String],
  others: &[&String],
  reported: Vec<String>,
) -> Vec<String> {
  reported
    .into_iter()
    .filter(|group| {
      previous.contains(group)
        || others.contains(&group)
        || !current.contains(group)
    })
    .collect()
}

/// Maps the providers admin report onto the user, the same way
/// the groups are: a link only takes away the admin status it
/// owns ([UserExternalLogin::admin]), which is the status its
/// provider granted.
///
/// - `reported` admin: a user who isn't admin is made admin, and
///   the link owns it. A user who already is admin stays so, and
///   the link owns it only if it did before (`previous_owned`) or
///   another of the users links owns it (`others_own`), so the
///   status stays while either provider reports it. Otherwise it
///   was granted inside Komodo, and the link doesn't own it.
/// - Not `reported`: the admin flag is removed if the link owned
///   it, no other link owns it, and the user is not a super admin.
///
/// Returns the admin flag to set on the user if it changes,
/// and whether the link owns the users admin status after.
fn sync_link_admin(
  user_admin: bool,
  super_admin: bool,
  previous_owned: bool,
  others_own: bool,
  reported: bool,
) -> (Option<bool>, bool) {
  match (reported, user_admin) {
    (true, false) => (Some(true), true),
    (true, true) => (None, previous_owned || others_own),
    (false, true)
      if previous_owned && !others_own && !super_admin =>
    {
      (Some(false), false)
    }
    (false, _) => (None, false),
  }
}

/// Whether removing a link (unlinking, or deleting its provider)
/// takes away the users admin flag: only when the user is admin,
/// the link owns it (`link_owned`, its provider granted it, see
/// [sync_link_admin]), and none of the users other links owns it
/// too (`remaining_own`). Never admin status granted inside
/// Komodo, or a super admins.
fn link_removal_demotes(
  user_admin: bool,
  super_admin: bool,
  link_owned: bool,
  remaining_own: bool,
) -> bool {
  user_admin && link_owned && !remaining_own && !super_admin
}

#[cfg(test)]
mod tests {
  use super::*;

  fn groups(groups: &[&str]) -> Vec<String> {
    groups.iter().map(|group| group.to_string()).collect()
  }

  #[test]
  fn link_groups_follow_the_provider_but_spare_local_grants() {
    // The user holds 'local' and 'ops' from inside Komodo, the link
    // added 'devs' earlier, another link maps 'shared'.
    let current = groups(&["local", "ops", "devs", "shared"]);
    let previous = groups(&["devs"]);
    let shared = String::from("shared");
    let others = vec![&shared];
    // The provider now reports 'ops' (held locally), 'shared'
    // (the other links) and 'sec' (new), and no longer 'devs'.
    let reported = groups(&["ops", "shared", "sec"]);

    assert_eq!(
      merge_link_groups(&current, &previous, &others, &reported),
      ["local", "ops", "shared", "sec"]
    );
    // 'ops' is not the links to take away later.
    let owned =
      link_owned_groups(&current, &previous, &others, reported);
    assert_eq!(owned, ["shared", "sec"]);

    // Next login the provider reports nothing: only what the link
    // owns goes ('shared' stays, the other link still maps it).
    let current = groups(&["local", "ops", "shared", "sec"]);
    assert_eq!(
      merge_link_groups(&current, &owned, &others, &[]),
      ["local", "ops", "shared"]
    );
    assert!(
      link_owned_groups(&current, &owned, &others, Vec::new())
        .is_empty()
    );
  }

  // sync_link_admin(user_admin, super_admin, previous_owned,
  //   others_own, reported) -> (set user admin, link owns admin)

  #[test]
  fn link_admin_never_removes_komodo_granted_admin() {
    // Made admin inside Komodo, the provider reports admin:
    // the link doesn't take ownership.
    assert_eq!(
      sync_link_admin(true, false, false, false, true),
      (None, false)
    );
    // The provider stops reporting admin: nothing changes.
    assert_eq!(
      sync_link_admin(true, false, false, false, false),
      (None, false)
    );
  }

  #[test]
  fn link_admin_follows_the_provider_it_granted() {
    // The provider promotes a regular user, the link owns it.
    assert_eq!(
      sync_link_admin(false, false, false, false, true),
      (Some(true), true)
    );
    // Still reported on the next login: still owned.
    assert_eq!(
      sync_link_admin(true, false, true, false, true),
      (None, true)
    );
    // No longer reported: the admin status goes.
    assert_eq!(
      sync_link_admin(true, false, true, false, false),
      (Some(false), false)
    );
    // Never reported: a regular user stays one.
    assert_eq!(
      sync_link_admin(false, false, false, false, false),
      (None, false)
    );
  }

  #[test]
  fn link_admin_shared_with_another_link() {
    // Another link granted admin, this provider reports it too:
    // both own it, so either one going leaves it.
    assert_eq!(
      sync_link_admin(true, false, false, true, true),
      (None, true)
    );
    // Both keep reporting it: this link keeps owning it.
    assert_eq!(
      sync_link_admin(true, false, true, true, true),
      (None, true)
    );
    // This provider stops reporting it while the other link still
    // owns it: the admin status stays, this link lets go.
    assert_eq!(
      sync_link_admin(true, false, true, true, false),
      (None, false)
    );
    // Only the other link ever granted it, this provider reports
    // the user as not admin: not this links to take away.
    assert_eq!(
      sync_link_admin(true, false, false, true, false),
      (None, false)
    );
  }

  #[test]
  fn link_admin_drops_stale_ownership() {
    // The link owned admin status the user no longer has (demoted
    // outside the link): the provider not reporting admin changes
    // nothing on the user, and the link lets go of the ownership.
    assert_eq!(
      sync_link_admin(false, false, true, false, false),
      (None, false)
    );
    assert_eq!(
      sync_link_admin(false, false, true, true, false),
      (None, false)
    );
    // Reporting admin again grants it anew, owned by the link.
    assert_eq!(
      sync_link_admin(false, false, true, false, true),
      (Some(true), true)
    );
  }

  // link_removal_demotes(user_admin, super_admin, link_owned,
  //   remaining_own) -> remove the users admin flag

  #[test]
  fn link_removal_demotes_only_admin_the_link_owns_alone() {
    // The removed link granted admin, no other link owns it.
    assert!(link_removal_demotes(true, false, true, false));
    // Granted inside Komodo: stays.
    assert!(!link_removal_demotes(true, false, false, false));
    // Another remaining link owns it too: stays.
    assert!(!link_removal_demotes(true, false, true, true));
    assert!(!link_removal_demotes(true, false, false, true));
    // Super admins are never demoted.
    assert!(!link_removal_demotes(true, true, true, false));
    // Stale ownership of admin the user no longer has: nothing to do.
    assert!(!link_removal_demotes(false, false, true, false));
    assert!(!link_removal_demotes(false, false, false, false));
  }

  #[test]
  fn link_admin_never_demotes_super_admins() {
    assert_eq!(
      sync_link_admin(true, true, true, false, false),
      (None, false)
    );
    assert_eq!(
      sync_link_admin(true, true, false, false, true),
      (None, false)
    );
  }

  #[test]
  fn dedupe_keeps_first_occurrences_in_order() {
    assert_eq!(
      dedupe(groups(&["b", "a", "b", "c", "a"])),
      ["b", "a", "c"]
    );
  }

  #[test]
  fn external_login_filter_matches_within_one_entry() {
    let filter = external_login_filter("oidc", "sub-1");
    let elem = filter
      .get_document("external_logins")
      .unwrap()
      .get_document("$elemMatch")
      .unwrap();
    assert_eq!(elem.get_str("provider_id").unwrap(), "oidc");
    assert_eq!(elem.get_str("external_id").unwrap(), "sub-1");
  }
}
