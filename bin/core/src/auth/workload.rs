//! Workload identity: machines (CI jobs, Kubernetes service
//! accounts, ...) exchange the token their platform issues them for
//! a short lived Komodo token at `POST /auth/token` (RFC 8693),
//! instead of holding an api key. The auth server verifies the token
//! against a trusted issuer and matches it to one of the issuers
//! rules. Komodo keeps one user per rule, whose admin status,
//! UserGroups and `enabled` the rule (and its issuer) alone define.

use anyhow::{Context as _, anyhow};
use database::{
  bson::{Document, doc, oid::ObjectId},
  mungos::{by_id::update_one_by_id, find::find_collect},
};
use komodo_client::entities::{
  komodo_timestamp,
  user::{NewUserParams, User, UserConfig},
};
use mogh_auth_client::config::TrustedIssuer;
use mogh_auth_server::provider::workload::{
  WorkloadAccess, WorkloadIdentity,
};
use mogh_error::{AddStatusCodeError as _, StatusCode};

use crate::{
  auth::{external::dedupe, workload_access},
  helpers::user::{
    add_user_to_groups, delete_users_with_cleanup, group_ids_by_name,
    lock_user, remove_user_from_groups, user_group_ids,
  },
  state::db_client,
};

/// Subjects are as long as the issuer likes.
const MAX_SUBJECT_LENGTH: usize = 512;

fn workload_filter(issuer_id: &str, rule_id: &str) -> Document {
  doc! {
    "config.type": "Workload",
    "config.data.issuer_id": issuer_id,
    "config.data.rule_id": rule_id,
  }
}

async fn find_workload_user(
  issuer_id: &str,
  rule_id: &str,
) -> anyhow::Result<Option<User>> {
  db_client()
    .users
    .find_one(workload_filter(issuer_id, rule_id))
    .await
    .context("Failed to query database for workload user")
}

/// The id of the user the verified workload acts as, created on
/// the rules first exchange. The rules groups and admin status are
/// applied every time, they are the full definition of the user.
///
/// None of the sign up logic applies: the user is created enabled
/// (the rule is the approval `enable_new_users` stands for), and is
/// never a super admin. `enabled` follows the rule and its issuer
/// ([sync_workload_users]), it is never changed here: the auth
/// server only calls this for enabled rules of enabled issuers, and
/// a user still disabled (eg. by another Core which hasn't seen the
/// rule enabled yet) is refused.
pub async fn get_or_create_workload_user(
  identity: WorkloadIdentity,
) -> mogh_error::Result<String> {
  // Its users may still have access the issuer no longer grants.
  workload_access::check_synced(&identity.issuer_id)?;
  let subject = identity
    .claims
    .get("sub")
    .and_then(|subject| subject.as_str())
    .unwrap_or_default()
    .chars()
    .take(MAX_SUBJECT_LENGTH)
    .collect::<String>();
  let groups = group_ids_by_name(&dedupe(identity.groups)).await?;

  if let Some(user) =
    find_workload_user(&identity.issuer_id, &identity.rule_id).await?
  {
    if !user.enabled {
      return Err(
        anyhow!(
          "The user of this workload ('{}') is disabled",
          user.username
        )
        .status_code(StatusCode::FORBIDDEN),
      );
    }
    apply(&user, &groups, identity.admin, Some(&subject), None)
      .await?;
    return Ok(user.id);
  }

  // `workload-{rule name}`, made unique with the rule id if it is
  // taken, and with a random tail should even that be.
  let suffix = format!("-{}", username_chars(&identity.rule_id));
  let candidates = [
    workload_username(&identity.rule_name, ""),
    workload_username(&identity.rule_name, &suffix),
    workload_username(
      &identity.rule_name,
      &format!("{suffix}-{}", &ObjectId::new().to_hex()[16..]),
    ),
  ];
  let mut last_error = None;
  for username in candidates {
    let user = User::new(NewUserParams {
      username,
      enabled: true,
      admin: identity.admin,
      super_admin: false,
      config: UserConfig::Workload {
        issuer_id: identity.issuer_id.clone(),
        rule_id: identity.rule_id.clone(),
        subject: subject.clone(),
      },
      updated_at: komodo_timestamp(),
    });
    match db_client().users.insert_one(&user).await {
      Ok(res) => {
        let user_id = res
          .inserted_id
          .as_object_id()
          .context("The 'inserted_id' is not ObjectId")?
          .to_hex();
        add_user_to_groups(&user_id, &groups).await?;
        return Ok(user_id);
      }
      Err(e) => {
        // The unique username index: either another first
        // exchange of the rule won (its user is ours), or
        // the username is taken, on to the next one.
        if let Some(user) =
          find_workload_user(&identity.issuer_id, &identity.rule_id)
            .await?
        {
          return Ok(user.id);
        }
        last_error = Some(e);
      }
    }
  }
  Err(
    anyhow::Error::from(
      last_error.expect("at least one username was tried"),
    )
    .context("Failed to create workload user on database")
    .into(),
  )
}

/// Applies what the rule grants to its user: exactly the given
/// UserGroups, and the admin status. With `enabled`, also whether
/// the user is enabled (only [sync_workload_users] passes it).
///
/// The user document goes first: a failure while updating the
/// groups after it leaves a disabled or demoted user as it is,
/// rather than a user which kept its admin status or stays enabled.
async fn apply(
  user: &User,
  groups: &[String],
  admin: bool,
  subject: Option<&str>,
  enabled: Option<bool>,
) -> anyhow::Result<()> {
  let _lock = lock_user(&user.id).await;

  let subject = subject.unwrap_or(workload_subject(user));
  if user_changed(user, admin, subject, enabled) {
    let mut set = doc! {
      "admin": admin,
      "create_server_permissions": admin,
      "create_build_permissions": admin,
      "config.data.subject": subject,
      "updated_at": komodo_timestamp(),
    };
    if let Some(enabled) = enabled {
      set.insert("enabled", enabled);
    }
    update_one_by_id(
      &db_client().users,
      &user.id,
      doc! { "$set": set },
      None,
    )
    .await
    .context("Failed to apply workload rule to its user")?;
  }

  let current = user_group_ids(&user.id).await?;
  let add = groups
    .iter()
    .filter(|group| !current.contains(group))
    .cloned()
    .collect::<Vec<_>>();
  let remove = current
    .iter()
    .filter(|group| !groups.contains(group))
    .cloned()
    .collect::<Vec<_>>();
  add_user_to_groups(&user.id, &add).await?;
  remove_user_from_groups(&user.id, &remove).await?;
  Ok(())
}

/// The subject of the workload which last exchanged a token.
fn workload_subject(user: &User) -> &str {
  match &user.config {
    UserConfig::Workload { subject, .. } => subject,
    _ => "",
  }
}

/// Whether the users document differs from what the rule grants.
/// `enabled` is only compared when given.
fn user_changed(
  user: &User,
  admin: bool,
  subject: &str,
  enabled: Option<bool>,
) -> bool {
  user.admin != admin
    || user.create_server_permissions != admin
    || user.create_build_permissions != admin
    || workload_subject(user) != subject
    || enabled.is_some_and(|enabled| enabled != user.enabled)
}

/// What a rule grants its user: its groups (by name) and admin
/// status while the rule and its issuer are enabled, none of them
/// otherwise. A disabled rule's user is disabled as well, so this
/// only keeps its memberships and admin status from showing, and
/// from coming back without the rule being enabled again.
fn granted(access: &WorkloadAccess) -> (&[String], bool) {
  if access.enabled {
    (access.groups.as_slice(), access.admin)
  } else {
    (&[], false)
  }
}

/// Brings the users of the issuers rules in line with `rules`
/// ([WorkloadAccess::of_issuer], every rule of the issuer). The auth
/// server calls it once an update of the issuer is stored, and Core
/// on startup (and to retry a failed sync, see [workload_access]),
/// holding the issuers lock, so exchanges of its rules wait for it
/// (within this Core).
///
/// - The users of the issuer whose rule isn't among `rules` are
///   deleted, their tokens stop working.
/// - The others get what their rule grants now ([granted]), and its
///   `enabled`: a rule (or issuer) disabled disables its user, whose
///   tokens are refused on their next request. Enabled again, the
///   same user gets its access back.
/// - Rules without a user don't get one, their first exchange
///   creates it.
///
/// Every user is synced even if another (or deleting the users of
/// removed rules) fails, the first error is returned after.
pub async fn sync_workload_users(
  issuer_id: &str,
  rules: &[WorkloadAccess],
) -> anyhow::Result<()> {
  let mut failed = 0;
  let mut first_error = None::<anyhow::Error>;

  let rule_ids = rules
    .iter()
    .map(|rule| rule.rule_id.clone())
    .collect::<Vec<_>>();
  match delete_workload_users(issuer_id, Some(&rule_ids)).await {
    Ok(0) => {}
    Ok(deleted) => info!(
      "Deleted {deleted} user(s) of rules removed from trusted issuer {issuer_id}"
    ),
    Err(e) => {
      let e =
        e.context("Failed to delete the users of removed rules");
      warn!("Trusted issuer {issuer_id} | {e:#}");
      first_error = Some(e);
    }
  }

  let users = find_collect(
    &db_client().users,
    doc! {
      "config.type": "Workload",
      "config.data.issuer_id": issuer_id,
    },
    None,
  )
  .await
  .context("Failed to query database for workload users")?;
  for user in users {
    let UserConfig::Workload { rule_id, .. } = &user.config else {
      continue;
    };
    // Only a user created meanwhile by another Core, the next sync
    // (or startup) deletes it.
    let Some(access) =
      rules.iter().find(|access| &access.rule_id == rule_id)
    else {
      continue;
    };
    let (groups, admin) = granted(access);
    let res = async {
      let groups =
        group_ids_by_name(&dedupe(groups.to_vec())).await?;
      apply(&user, &groups, admin, None, Some(access.enabled)).await
    }
    .await;
    if let Err(e) = res {
      warn!(
        "Failed to sync workload user '{}' of trusted issuer {issuer_id} | {e:#}",
        user.username
      );
      failed += 1;
      first_error.get_or_insert(e);
    }
  }
  match (first_error, failed) {
    (None, _) => Ok(()),
    (Some(e), 0) => Err(e),
    (Some(e), failed) => Err(
      e.context(format!("Failed to sync {failed} workload user(s)")),
    ),
  }
}

/// Deletes the workload users of the issuer whose rule isn't in
/// `keep_rules`, or all of the issuers users without it.
pub async fn delete_workload_users(
  issuer_id: &str,
  keep_rules: Option<&[String]>,
) -> anyhow::Result<usize> {
  let mut filter = doc! {
    "config.type": "Workload",
    "config.data.issuer_id": issuer_id,
  };
  if let Some(keep_rules) = keep_rules {
    filter.insert("config.data.rule_id", doc! { "$nin": keep_rules });
  }
  let ids = find_collect(&db_client().users, filter, None)
    .await
    .context("Failed to query database for workload users")?
    .into_iter()
    .map(|user| user.id)
    .collect::<Vec<_>>();
  delete_users_with_cleanup(&ids).await?;
  Ok(ids.len())
}

/// Deletes the workload users whose issuer or rule no longer exists
/// among the issuers `load_issuers` returns.
///
/// The users are queried before the issuers are loaded. A user
/// created meanwhile, by the first exchange of an issuer or rule
/// created meanwhile, is either not among them, or its issuer and
/// rule are among the issuers loaded after: it is never deleted, so
/// this can run while Core serves exchanges. `load_issuers` must read
/// the issuers fresh (not from a cache) for this to hold.
pub async fn prune_workload_users<F>(
  load_issuers: impl FnOnce() -> F,
) -> anyhow::Result<usize>
where
  F: Future<Output = anyhow::Result<Vec<TrustedIssuer>>>,
{
  let users = find_collect(
    &db_client().users,
    doc! { "config.type": "Workload" },
    None,
  )
  .await
  .context("Failed to query database for workload users")?;
  let issuers = load_issuers().await?;
  let ids = orphaned_workload_users(&users, &issuers);
  delete_users_with_cleanup(&ids).await?;
  Ok(ids.len())
}

/// The ids of the workload `users` whose issuer or rule isn't
/// among `issuers`.
fn orphaned_workload_users(
  users: &[User],
  issuers: &[TrustedIssuer],
) -> Vec<String> {
  users
    .iter()
    .filter(|user| {
      let UserConfig::Workload {
        issuer_id, rule_id, ..
      } = &user.config
      else {
        return false;
      };
      !issuers.iter().any(|issuer| {
        &issuer.id == issuer_id
          && issuer.rules.iter().any(|rule| &rule.id == rule_id)
      })
    })
    .map(|user| user.id.clone())
    .collect()
}

/// Usernames allow `a-z A-Z 0-9 . _ @ -`, the rest becomes `-`.
fn username_chars(value: &str) -> String {
  value
    .chars()
    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
    .collect::<String>()
    .to_lowercase()
}

/// `workload-{rule name}{suffix}` in the characters and the
/// length usernames allow, the name giving way to the suffix.
fn workload_username(rule_name: &str, suffix: &str) -> String {
  const PREFIX: &str = "workload-";
  const MAX_LENGTH: usize = 100;
  let name = username_chars(rule_name.trim());
  let room = MAX_LENGTH.saturating_sub(PREFIX.len() + suffix.len());
  format!("{PREFIX}{}{suffix}", &name[..name.len().min(room)])
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn workload_usernames_are_valid_and_bounded() {
    assert_eq!(
      workload_username("Deploy Prod!", ""),
      "workload-deploy-prod-"
    );
    assert_eq!(
      workload_username("deploy", "-abc123"),
      "workload-deploy-abc123"
    );
    let long = workload_username(&"a".repeat(500), "-suffix");
    assert_eq!(long.len(), 100);
    assert!(long.ends_with("-suffix"));
  }

  fn issuer(enabled: bool) -> TrustedIssuer {
    serde_json::from_value(serde_json::json!({
      "id": "ci",
      "name": "CI",
      "enabled": enabled,
      "issuer": "https://ci.example.com",
      "rules": [
        {
          "id": "deploy",
          "name": "deploy",
          "enabled": true,
          "groups": ["deployers", "deployers", "viewers"],
          "admin": true,
        },
        {
          "id": "paused",
          "name": "paused",
          "enabled": false,
          "groups": ["deployers"],
          "admin": true,
        },
      ],
    }))
    .unwrap()
  }

  #[test]
  fn enabled_rules_grant_their_groups_and_admin() {
    let access = WorkloadAccess::of_issuer(&issuer(true));
    assert_eq!(access.len(), 2);
    let (groups, admin) = granted(&access[0]);
    assert_eq!(groups, ["deployers", "deployers", "viewers"]);
    assert!(admin);
    assert!(access[0].enabled);
  }

  #[test]
  fn disabled_rules_grant_nothing_and_disable_the_user() {
    let access = WorkloadAccess::of_issuer(&issuer(true));
    assert!(!access[1].enabled);
    assert_eq!(granted(&access[1]), (&[] as &[String], false));
    // A disabled issuer disables every rule.
    for access in WorkloadAccess::of_issuer(&issuer(false)) {
      assert!(!access.enabled);
      assert_eq!(granted(&access), (&[] as &[String], false));
    }
  }

  fn workload_user(enabled: bool, admin: bool) -> User {
    User {
      enabled,
      admin,
      create_server_permissions: admin,
      create_build_permissions: admin,
      config: UserConfig::Workload {
        issuer_id: String::from("ci"),
        rule_id: String::from("deploy"),
        subject: String::from("repo:org/app"),
      },
      ..Default::default()
    }
  }

  #[test]
  fn user_changed_compares_enabled_only_when_given() {
    let user = workload_user(true, false);
    assert!(!user_changed(&user, false, "repo:org/app", None));
    assert!(!user_changed(&user, false, "repo:org/app", Some(true)));
    // Disabling the rule disables the user.
    assert!(user_changed(&user, false, "repo:org/app", Some(false)));
    // The exchange never touches `enabled`: a disabled user
    // stays disabled.
    let disabled = workload_user(false, false);
    assert!(!user_changed(&disabled, false, "repo:org/app", None));
    // Enabling the rule again brings the user back.
    assert!(user_changed(
      &disabled,
      false,
      "repo:org/app",
      Some(true)
    ));
  }

  fn user_of(issuer_id: &str, rule_id: &str) -> User {
    User {
      id: format!("{issuer_id}/{rule_id}"),
      config: UserConfig::Workload {
        issuer_id: issuer_id.to_string(),
        rule_id: rule_id.to_string(),
        subject: String::new(),
      },
      ..Default::default()
    }
  }

  /// Only the users of issuers / rules missing from the issuers are
  /// deleted: disabled rules keep their (disabled) user, and other
  /// users are never touched.
  #[test]
  fn orphaned_users_are_those_without_issuer_or_rule() {
    let users = [
      user_of("ci", "deploy"),
      user_of("ci", "paused"),
      user_of("ci", "removed"),
      user_of("gone", "deploy"),
      User {
        id: String::from("local"),
        ..Default::default()
      },
    ];
    let orphaned = orphaned_workload_users(&users, &[issuer(false)]);
    assert_eq!(orphaned, ["ci/removed", "gone/deploy"]);
    // Nothing is orphaned by an issuer created meanwhile, which the
    // (fresh) listing includes.
    let mut new = issuer(true);
    new.id = String::from("gone");
    let orphaned =
      orphaned_workload_users(&users, &[issuer(true), new]);
    assert_eq!(orphaned, ["ci/removed"]);
  }

  #[test]
  fn user_changed_compares_admin_and_subject() {
    let user = workload_user(true, true);
    assert!(!user_changed(&user, true, "repo:org/app", Some(true)));
    assert!(user_changed(&user, false, "repo:org/app", Some(true)));
    assert!(user_changed(&user, true, "repo:org/other", None));
    // The create permissions follow the admin status.
    let user = User {
      create_build_permissions: false,
      ..workload_user(true, true)
    };
    assert!(user_changed(&user, true, "repo:org/app", None));
  }
}
