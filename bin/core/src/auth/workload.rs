//! Workload identity: machines (CI jobs, Kubernetes service
//! accounts, ...) exchange the token their platform issues them for
//! a short lived Komodo token at `POST /auth/token` (RFC 8693),
//! instead of holding an api key. The auth server verifies the token
//! against a trusted issuer and matches it to one of the issuers
//! rules. Komodo keeps one user per rule, whose admin status and
//! UserGroups the rule alone defines.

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
use mogh_auth_server::provider::workload::WorkloadIdentity;
use mogh_error::{AddStatusCodeError as _, StatusCode};

use crate::{
  auth::external::dedupe,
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
/// never a super admin. `enabled` is the admins switch afterwards:
/// a disabled user is refused.
pub async fn get_or_create_workload_user(
  identity: WorkloadIdentity,
) -> mogh_error::Result<String> {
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
    apply(&user, &groups, identity.admin, Some(&subject)).await?;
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
/// UserGroups, and the admin status.
async fn apply(
  user: &User,
  groups: &[String],
  admin: bool,
  subject: Option<&str>,
) -> anyhow::Result<()> {
  let _lock = lock_user(&user.id).await;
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

  let current_subject = match &user.config {
    UserConfig::Workload { subject, .. } => subject.as_str(),
    _ => "",
  };
  let subject = subject.unwrap_or(current_subject);
  if user.admin != admin
    || user.create_server_permissions != admin
    || user.create_build_permissions != admin
    || current_subject != subject
  {
    update_one_by_id(
      &db_client().users,
      &user.id,
      doc! { "$set": {
        "admin": admin,
        "create_server_permissions": admin,
        "create_build_permissions": admin,
        "config.data.subject": subject,
        "updated_at": komodo_timestamp(),
      } },
      None,
    )
    .await
    .context("Failed to apply workload rule to its user")?;
  }
  Ok(())
}

/// Applies the issuers rules to their existing users as they are
/// now: the rules groups and admin status, or nothing while the
/// rule (or the issuer) is disabled. Returns the users changed.
pub async fn apply_workload_rules(
  issuer: &TrustedIssuer,
) -> anyhow::Result<usize> {
  let users = find_collect(
    &db_client().users,
    doc! {
      "config.type": "Workload",
      "config.data.issuer_id": &issuer.id,
    },
    None,
  )
  .await
  .context("Failed to query database for workload users")?;
  let mut applied = 0;
  for user in users {
    let UserConfig::Workload { rule_id, .. } = &user.config else {
      continue;
    };
    let Some(rule) =
      issuer.rules.iter().find(|rule| &rule.id == rule_id)
    else {
      continue;
    };
    let (groups, admin) = if issuer.enabled && rule.enabled {
      (
        group_ids_by_name(&dedupe(rule.groups.clone())).await?,
        rule.admin,
      )
    } else {
      (Vec::new(), false)
    };
    apply(&user, &groups, admin, None).await?;
    applied += 1;
  }
  Ok(applied)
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

/// Deletes the workload users whose issuer or rule
/// no longer exists among the given issuers.
pub async fn prune_workload_users(
  issuers: &[TrustedIssuer],
) -> anyhow::Result<usize> {
  let users = find_collect(
    &db_client().users,
    doc! { "config.type": "Workload" },
    None,
  )
  .await
  .context("Failed to query database for workload users")?;
  let ids = users
    .into_iter()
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
    .map(|user| user.id)
    .collect::<Vec<_>>();
  delete_users_with_cleanup(&ids).await?;
  Ok(ids.len())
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
}
