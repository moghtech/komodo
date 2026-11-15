use std::{
  cmp::Ordering, collections::HashMap, fmt::Write, sync::OnceLock,
};

use anyhow::Context;
use database::mungos::find::find_collect;
use formatting::{Color, bold, colored, muted};
use indexmap::{IndexMap, IndexSet};
use komodo_client::{
  api::{
    read::ListUserTargetPermissions,
    write::{
      CreateUserGroup, DeleteUserGroup, SetEveryoneUserGroup,
      SetUsersInUserGroup, UpdatePermissionOnResourceType,
      UpdatePermissionOnTarget,
    },
  },
  entities::{
    ResourceTargetVariant,
    permission::{
      PermissionLevel, PermissionLevelAndSpecifics,
      SpecificPermission, UserTarget,
    },
    sync::DiffData,
    toml::{PermissionToml, UserGroupToml},
    update::Log,
    user::{User, sync_user},
    user_group::UserGroup,
  },
};
use mogh_resolver::Resolve;
use serde::Serialize;

use crate::{
  api::{read::ReadArgs, write::WriteArgs},
  helpers::{
    matcher::Matcher, validations::validated_user_group_name,
  },
  state::{all_resources_cache, db_client},
};

use super::{
  execute::UpdatesLog,
  replace_ids::{named_target, resource_names, target_of},
  toml::TOML_PRETTY_OPTIONS,
};

/// Used to serialize user group
#[derive(Serialize)]
struct BasicUserGroupToml {
  name: String,
  #[serde(skip_serializing_if = "is_false")]
  everyone: bool,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  users: Vec<String>,
}

fn is_false(b: &bool) -> bool {
  !b
}

/// Used to serialize user group
#[derive(Serialize)]
struct Permissions {
  permissions: Vec<PermissionToml>,
}

pub fn user_group_to_toml(
  user_group: UserGroupToml,
) -> anyhow::Result<String> {
  // Start with the basic body
  let basic = BasicUserGroupToml {
    name: user_group.name,
    everyone: user_group.everyone,
    users: if user_group.everyone {
      Vec::new()
    } else {
      user_group.users
    },
  };
  let basic = toml_pretty::to_string(&basic, TOML_PRETTY_OPTIONS)
    .context("failed to serialize user group to toml")?;
  let mut res = format!("[[user_group]]\n{basic}");

  // Add "all" permissions
  for (variant, PermissionLevelAndSpecifics { level, specific }) in
    user_group.all
  {
    // skip 'zero' all permissions
    if level == PermissionLevel::None && specific.is_empty() {
      continue;
    }
    write!(&mut res, "\nall.{variant} = ")
      .context("failed to serialize user group 'all' to toml")?;
    if specific.is_empty() {
      res.push('"');
      res.push_str(level.as_ref());
      res.push('"');
    } else {
      let specific = serde_json::to_string(&specific)
        .context(
          "failed to serialize user group specifics to... json?",
        )?
        .replace(",", ", ");
      write!(
        &mut res,
        "{{ level = \"{level}\", specific = {specific} }}"
      )
      .context(
        "failed to serialize user group 'all' with specifics to toml",
      )?;
    }
  }

  // End with resource permissions array
  if !user_group.permissions.is_empty() {
    res.push('\n');
    res.push_str(
      &toml_pretty::to_string(
        &Permissions {
          permissions: user_group.permissions,
        },
        TOML_PRETTY_OPTIONS,
      )
      .context(
        "failed to serialize user group permissions to toml",
      )?,
    );
  }

  Ok(res)
}

pub struct UpdateItem {
  user_group: UserGroupToml,
  update_users: bool,
  update_everyone: bool,
  all_diff:
    IndexMap<ResourceTargetVariant, PermissionLevelAndSpecifics>,
}

pub struct DeleteItem {
  id: String,
  name: String,
}

/// What syncing the declared user groups changes, computed once
/// for both the pending view and RunSync, so the preview can't drift
/// from what a run does.
struct UserGroupDeltas {
  /// The creates and updates, in the order the user groups are
  /// declared (the pending view lists them so).
  changes: Vec<UserGroupChange>,
  /// The current user groups (id, as TOML) the declared state drops.
  to_delete: Vec<(String, UserGroupToml)>,
}

enum UserGroupChange {
  /// The declared user group, permissions expanded.
  Create(UserGroupToml),
  Update(Box<UserGroupUpdate>),
}

struct UserGroupUpdate {
  /// The current user group, as TOML.
  current: UserGroupToml,
  /// The declared user group, permissions expanded and sorted.
  proposed: UserGroupToml,
  /// What RunSync applies.
  item: UpdateItem,
}

async fn user_group_deltas(
  user_groups: Vec<UserGroupToml>,
  delete: bool,
) -> anyhow::Result<UserGroupDeltas> {
  let user_groups = declared_user_groups(user_groups);
  let current = find_collect(&db_client().user_groups, None, None)
    .await
    .context("failed to query db for UserGroups")?;
  let mut converted = Vec::with_capacity(current.len());
  convert_user_groups(current.into_iter(), &mut converted).await?;
  let current = converted
    .into_iter()
    .map(|(id, user_group)| {
      (user_group.name.clone(), (id, user_group))
    })
    .collect::<HashMap<_, _>>();

  let mut deltas = UserGroupDeltas {
    changes: Vec::new(),
    to_delete: Vec::new(),
  };

  if delete {
    for (id, user_group) in current.values() {
      if !user_groups.iter().any(|ug| ug.name == user_group.name) {
        deltas.to_delete.push((id.clone(), user_group.clone()));
      }
    }
  }

  for mut user_group in user_groups {
    if user_group.everyone {
      user_group.users.clear();
    }

    user_group
      .permissions
      .retain(|p| p.level > PermissionLevel::None);

    user_group.permissions =
      expand_user_group_permissions(user_group.permissions)
        .await
        .with_context(|| {
          format!(
            "Failed to expand user group {} permissions",
            user_group.name
          )
        })?;

    let Some((_, original)) = current.get(&user_group.name) else {
      deltas.changes.push(UserGroupChange::Create(user_group));
      continue;
    };

    user_group.users.sort();
    user_group.permissions.sort_by(sort_permissions);

    let all_diff = diff_group_all(&original.all, &user_group.all);
    let update_users = user_group.users != original.users;
    let update_everyone = user_group.everyone != original.everyone;
    let permissions = changed_permissions(
      &original.permissions,
      &user_group.permissions,
    );

    // only push update after diff detected
    if update_users
      || update_everyone
      || !all_diff.is_empty()
      || !permissions.is_empty()
    {
      deltas.changes.push(UserGroupChange::Update(Box::new(
        UserGroupUpdate {
          current: original.clone(),
          item: UpdateItem {
            user_group: UserGroupToml {
              permissions,
              ..user_group.clone()
            },
            update_users,
            update_everyone,
            all_diff: all_diff
              .into_iter()
              .map(|(k, (_, v))| (k, v))
              .collect(),
          },
          proposed: user_group,
        },
      )));
    }
  }

  Ok(deltas)
}

/// The declared user groups, each named as CreateUserGroup stores
/// the name ([validated_user_group_name]: trimmed): the sync finds a
/// group by it (to update or keep it, rather than create it again,
/// which fails as it exists), and sets its users, `everyone` and
/// permissions by it after creating it. A name the validation
/// refuses stays as declared: CreateUserGroup refuses it, and the
/// run logs why.
fn declared_user_groups(
  user_groups: Vec<UserGroupToml>,
) -> Vec<UserGroupToml> {
  user_groups
    .into_iter()
    .map(|mut user_group| {
      if let Ok(name) = validated_user_group_name(&user_group.name) {
        user_group.name = name;
      }
      user_group
    })
    .collect()
}

/// The permissions a run sets on an existing user group: the
/// declared ones which differ from the current ones, and the current
/// ones no longer declared, set back to None.
fn changed_permissions(
  current: &[PermissionToml],
  proposed: &[PermissionToml],
) -> Vec<PermissionToml> {
  let mut permissions = proposed.to_vec();
  permissions.extend(
    current
      .iter()
      .filter(|permission| {
        !proposed.iter().any(|p| p.target == permission.target)
      })
      .map(|permission| PermissionToml {
        target: permission.target.clone(),
        level: PermissionLevel::None,
        specific: IndexSet::new(),
      }),
  );
  permissions.retain(|permission| {
    let Some(current) =
      current.iter().find(|p| p.target == permission.target)
    else {
      // not in current, keep it
      return true;
    };
    current.level != permission.level
      || !specific_equal(&current.specific, &permission.specific)
  });
  permissions
}

pub async fn get_updates_for_view(
  user_groups: Vec<UserGroupToml>,
  delete: bool,
) -> anyhow::Result<Vec<DiffData>> {
  let UserGroupDeltas { changes, to_delete } =
    user_group_deltas(user_groups, delete).await?;
  let mut diffs = Vec::<DiffData>::new();
  for (_, current) in to_delete {
    diffs.push(DiffData::Delete {
      current: user_group_to_toml(current)?,
    });
  }
  for change in changes {
    diffs.push(match change {
      UserGroupChange::Create(user_group) => DiffData::Create {
        name: user_group.name.clone(),
        proposed: user_group_to_toml(user_group)?,
      },
      UserGroupChange::Update(update) => DiffData::Update {
        proposed: user_group_to_toml(update.proposed)?,
        current: user_group_to_toml(update.current)?,
      },
    });
  }
  Ok(diffs)
}

pub async fn get_updates_for_execution(
  user_groups: Vec<UserGroupToml>,
  delete: bool,
) -> anyhow::Result<(
  Vec<UserGroupToml>,
  Vec<UpdateItem>,
  Vec<DeleteItem>,
)> {
  let UserGroupDeltas { changes, to_delete } =
    user_group_deltas(user_groups, delete).await?;
  let mut to_create = Vec::new();
  let mut to_update = Vec::new();
  for change in changes {
    match change {
      UserGroupChange::Create(user_group) => {
        to_create.push(user_group)
      }
      UserGroupChange::Update(update) => to_update.push(update.item),
    }
  }
  let to_delete = to_delete
    .into_iter()
    .map(|(id, user_group)| DeleteItem {
      id,
      name: user_group.name,
    })
    .collect();
  Ok((to_create, to_update, to_delete))
}

/// order permissions in deterministic way
fn sort_permissions(
  a: &PermissionToml,
  b: &PermissionToml,
) -> Ordering {
  let (a_t, a_id) = a.target.extract_variant_id();
  let (b_t, b_id) = b.target.extract_variant_id();
  match (a_t.cmp(&b_t), a_id.cmp(b_id)) {
    (Ordering::Greater, _) => Ordering::Greater,
    (Ordering::Less, _) => Ordering::Less,
    (_, Ordering::Greater) => Ordering::Greater,
    (_, Ordering::Less) => Ordering::Less,
    _ => Ordering::Equal,
  }
}

/// Creates / updates the User Groups. The deletes are a pass of their
/// own ([run_deletes]), held back with the others after a failure.
pub async fn run_updates(
  to_create: Vec<UserGroupToml>,
  to_update: Vec<UpdateItem>,
) -> UpdatesLog {
  if to_create.is_empty() && to_update.is_empty() {
    return UpdatesLog::default();
  }

  let mut failures = 0;
  let mut log = String::from("running updates on UserGroups");

  // Create the non-existant user groups
  for user_group in to_create {
    // Create the user group
    if let Err(e) = (CreateUserGroup {
      name: user_group.name.clone(),
    })
    .resolve(&WriteArgs {
      user: sync_user().to_owned(),
      authenticated_at: None,
    })
    .await
    {
      failures += 1;
      log.push_str(&format!(
        "\n{}: failed to create user group '{}' | {:#}",
        colored("ERROR", Color::Red),
        bold(&user_group.name),
        e.error
      ));
      continue;
    } else {
      log.push_str(&format!(
        "\n{}: {} user group '{}'",
        muted("INFO"),
        colored("created", Color::Green),
        bold(&user_group.name)
      ))
    };

    set_users(
      user_group.name.clone(),
      user_group.users,
      &mut log,
      &mut failures,
    )
    .await;
    set_everyone(
      user_group.name.clone(),
      user_group.everyone,
      &mut log,
      &mut failures,
    )
    .await;
    run_update_all(
      user_group.name.clone(),
      user_group.all,
      &mut log,
      &mut failures,
    )
    .await;
    run_update_permissions(
      user_group.name,
      user_group.permissions,
      &mut log,
      &mut failures,
    )
    .await;
  }

  // Update the existing user groups
  for UpdateItem {
    user_group,
    update_users,
    update_everyone,
    all_diff,
  } in to_update
  {
    if update_users {
      set_users(
        user_group.name.clone(),
        user_group.users,
        &mut log,
        &mut failures,
      )
      .await;
    }
    if update_everyone {
      set_everyone(
        user_group.name.clone(),
        user_group.everyone,
        &mut log,
        &mut failures,
      )
      .await;
    }
    if !all_diff.is_empty() {
      run_update_all(
        user_group.name.clone(),
        all_diff,
        &mut log,
        &mut failures,
      )
      .await;
    }
    if !user_group.permissions.is_empty() {
      run_update_permissions(
        user_group.name,
        user_group.permissions,
        &mut log,
        &mut failures,
      )
      .await;
    }
  }

  UpdatesLog::new("Update UserGroups", log, failures)
}

/// Deletes the User Groups the files no longer declare: in the delete
/// pass of RunSync, after every create / update (none failed).
pub async fn run_deletes(to_delete: Vec<DeleteItem>) -> Option<Log> {
  if to_delete.is_empty() {
    return None;
  }

  let mut has_error = false;
  let mut log = String::from("running deletes on UserGroups");

  for user_group in to_delete {
    if let Err(e) = (DeleteUserGroup { id: user_group.id })
      .resolve(&WriteArgs {
        user: sync_user().to_owned(),
        authenticated_at: None,
      })
      .await
    {
      has_error = true;
      log.push_str(&format!(
        "\n{}: failed to delete user group '{}' | {:#}",
        colored("ERROR", Color::Red),
        bold(&user_group.name),
        e.error
      ))
    } else {
      log.push_str(&format!(
        "\n{}: {} user group '{}'",
        muted("INFO"),
        colored("deleted", Color::Red),
        bold(&user_group.name)
      ))
    }
  }

  let stage = "Delete UserGroups";
  Some(if has_error {
    Log::error(stage, log)
  } else {
    Log::simple(stage, log)
  })
}

async fn set_users(
  user_group: String,
  users: Vec<String>,
  log: &mut String,
  failures: &mut usize,
) {
  if let Err(e) = (SetUsersInUserGroup {
    user_group: user_group.clone(),
    users,
  })
  .resolve(&WriteArgs {
    user: sync_user().to_owned(),
    authenticated_at: None,
  })
  .await
  {
    *failures += 1;
    log.push_str(&format!(
      "\n{}: failed to set users in group {} | {:#}",
      colored("ERROR", Color::Red),
      bold(&user_group),
      e.error
    ))
  } else {
    log.push_str(&format!(
      "\n{}: {} user group '{}' users",
      muted("INFO"),
      colored("updated", Color::Blue),
      bold(&user_group)
    ))
  }
}

async fn set_everyone(
  user_group: String,
  everyone: bool,
  log: &mut String,
  failures: &mut usize,
) {
  if let Err(e) = (SetEveryoneUserGroup {
    user_group: user_group.clone(),
    everyone,
  })
  .resolve(&WriteArgs {
    user: sync_user().to_owned(),
    authenticated_at: None,
  })
  .await
  {
    *failures += 1;
    log.push_str(&format!(
      "\n{}: failed to set everyone for group {} | {:#}",
      colored("ERROR", Color::Red),
      bold(&user_group),
      e.error
    ))
  } else {
    log.push_str(&format!(
      "\n{}: {} user group '{}' everyone",
      muted("INFO"),
      colored("updated", Color::Blue),
      bold(&user_group)
    ))
  }
}

async fn run_update_all(
  user_group: String,
  all_diff: IndexMap<
    ResourceTargetVariant,
    PermissionLevelAndSpecifics,
  >,
  log: &mut String,
  failures: &mut usize,
) {
  for (resource_type, permission) in all_diff {
    if let Err(e) = (UpdatePermissionOnResourceType {
      user_target: UserTarget::UserGroup(user_group.clone()),
      resource_type,
      permission,
    })
    .resolve(&WriteArgs {
      user: sync_user().to_owned(),
      authenticated_at: None,
    })
    .await
    {
      *failures += 1;
      log.push_str(&format!(
        "\n{}: failed to set base permissions on {resource_type} in group {} | {:#}",
        colored("ERROR", Color::Red),
        bold(&user_group),
        e.error
      ))
    } else {
      log.push_str(&format!(
        "\n{}: {} user group '{}' base permissions on {resource_type}",
        muted("INFO"),
        colored("updated", Color::Blue),
        bold(&user_group)
      ))
    }
  }
}

async fn run_update_permissions(
  user_group: String,
  permissions: Vec<PermissionToml>,
  log: &mut String,
  failures: &mut usize,
) {
  for PermissionToml {
    target,
    level,
    specific,
  } in permissions
  {
    if let Err(e) = (UpdatePermissionOnTarget {
      user_target: UserTarget::UserGroup(user_group.clone()),
      resource_target: target.clone(),
      permission: level.specifics(specific.clone()),
    })
    .resolve(&WriteArgs {
      user: sync_user().to_owned(),
      authenticated_at: None,
    })
    .await
    {
      *failures += 1;
      log.push_str(&format!(
        "\n{}: failed to set permission in group {} | target: {target:?} | {:#}",
        colored("ERROR", Color::Red),
        bold(&user_group),
        e.error
      ))
    } else {
      log.push_str(&format!(
        "\n{}: {} user group '{}' permissions | {}: {target:?} | {}: {level} | {}: {}",
        muted("INFO"),
        colored("updated", Color::Blue),
        bold(&user_group),
        muted("target"),
        muted("level"),
        muted("specific"),
        specific.into_iter().map(|s| s.into()).collect::<Vec<&'static str>>().join(", ")
      ))
    }
  }
}

/// Expands any regex defined targets into the full list
async fn expand_user_group_permissions(
  permissions: Vec<PermissionToml>,
) -> anyhow::Result<Vec<PermissionToml>> {
  let mut expanded =
    Vec::<PermissionToml>::with_capacity(permissions.capacity());
  let all_resources = all_resources_cache().load();

  for permission in permissions {
    let (variant, id) = permission.target.extract_variant_id();
    if id.is_empty() {
      continue;
    }
    let matcher = Matcher::new(id)?;
    expanded.extend(
      resource_names(&all_resources, variant)
        .into_iter()
        .filter(|name| matcher.is_match(name))
        .map(|name| PermissionToml {
          target: target_of(variant, name),
          level: permission.level,
          specific: permission.specific.clone(),
        }),
    );
  }

  Ok(expanded)
}

type AllDiff = IndexMap<
  ResourceTargetVariant,
  (PermissionLevelAndSpecifics, PermissionLevelAndSpecifics),
>;

fn default_permission() -> &'static PermissionLevelAndSpecifics {
  static DEFAULT_PERMISSION: OnceLock<PermissionLevelAndSpecifics> =
    OnceLock::new();
  DEFAULT_PERMISSION.get_or_init(Default::default)
}

/// diffs user_group.all
fn diff_group_all(
  original: &IndexMap<
    ResourceTargetVariant,
    PermissionLevelAndSpecifics,
  >,
  incoming: &IndexMap<
    ResourceTargetVariant,
    PermissionLevelAndSpecifics,
  >,
) -> AllDiff {
  let mut to_update = IndexMap::new();

  // need to compare both forward and backward because either hashmap could be sparse.

  // forward direction
  for (variant, permission) in incoming {
    let original_permission =
      original.get(variant).unwrap_or(default_permission());
    if permission.level != original_permission.level
      || !specific_equal(
        &original_permission.specific,
        &permission.specific,
      )
    {
      to_update.insert(
        *variant,
        (original_permission.clone(), permission.clone()),
      );
    }
  }

  // backward direction
  for (variant, permission) in original {
    let incoming_permission =
      incoming.get(variant).unwrap_or(default_permission());
    if permission.level != incoming_permission.level
      || !specific_equal(
        &incoming_permission.specific,
        &permission.specific,
      )
    {
      to_update.insert(
        *variant,
        (permission.clone(), incoming_permission.clone()),
      );
    }
  }

  to_update
}

fn specific_equal(
  a: &IndexSet<SpecificPermission>,
  b: &IndexSet<SpecificPermission>,
) -> bool {
  for item in a {
    if !b.contains(item) {
      return false;
    }
  }
  for item in b {
    if !a.contains(item) {
      return false;
    }
  }
  true
}

pub async fn convert_user_groups(
  user_groups: impl Iterator<Item = UserGroup>,
  res: &mut Vec<(String, UserGroupToml)>,
) -> anyhow::Result<()> {
  let db = db_client();

  // Workload users memberships are defined by their
  // trusted issuer rule, they are left out of syncs.
  let usernames = find_collect(&db.users, None, None)
    .await?
    .into_iter()
    .filter(|user| !user.is_workload())
    .map(|user| (user.id, user.username))
    .collect::<HashMap<_, _>>();

  let all = all_resources_cache().load();

  for mut user_group in user_groups {
    user_group.all.retain(|_, p| {
      p.level > PermissionLevel::None || !p.specific.is_empty()
    });

    // this method is admin only, but we already know user can see user group if above does not return Err
    let mut permissions = (ListUserTargetPermissions {
      user_target: UserTarget::UserGroup(user_group.id.clone()),
    })
    .resolve(&ReadArgs {
      user: User {
        admin: true,
        ..Default::default()
      },
    })
    .await
    .map_err(|e| e.error)?
    .into_iter()
    .filter(|permission| permission.level > PermissionLevel::None)
    .map(|permission| PermissionToml {
      target: named_target(&all, &permission.resource_target),
      level: permission.level,
      specific: permission.specific,
    })
    .collect::<Vec<_>>();

    let mut users = if user_group.everyone {
      Vec::new()
    } else {
      user_group
        .users
        .into_iter()
        .filter_map(|user_id| usernames.get(&user_id).cloned())
        .collect::<Vec<_>>()
    };

    permissions.sort_by(sort_permissions);
    users.sort();

    res.push((
      user_group.id,
      UserGroupToml {
        name: user_group.name,
        everyone: user_group.everyone,
        all: user_group.all,
        users,
        permissions,
      },
    ));
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::ResourceTarget;

  use super::*;

  fn permission(
    stack: &str,
    level: PermissionLevel,
  ) -> PermissionToml {
    PermissionToml {
      target: ResourceTarget::Stack(stack.to_string()),
      level,
      specific: IndexSet::new(),
    }
  }

  /// The view lists an update exactly when a run sets something:
  /// both go by these changed permissions.
  #[test]
  fn only_changed_permissions_are_set() {
    let current = [
      permission("app", PermissionLevel::Read),
      permission("db", PermissionLevel::Write),
    ];
    // Unchanged: nothing to set.
    assert!(changed_permissions(&current, &current).is_empty());
    // Raised on one, dropped on the other.
    let proposed = [permission("app", PermissionLevel::Execute)];
    assert_eq!(
      changed_permissions(&current, &proposed),
      [
        permission("app", PermissionLevel::Execute),
        permission("db", PermissionLevel::None),
      ]
    );
    // New target.
    let proposed = [
      permission("app", PermissionLevel::Read),
      permission("db", PermissionLevel::Write),
      permission("web", PermissionLevel::Read),
    ];
    assert_eq!(
      changed_permissions(&current, &proposed),
      [permission("web", PermissionLevel::Read)]
    );
  }

  /// A declared name with surrounding whitespace is the name
  /// CreateUserGroup stores (trimmed): the next sync finds the group
  /// it created, instead of creating it again (409), and the users
  /// and permissions are set on it by that name. One the validation
  /// refuses stays as declared, for CreateUserGroup to refuse.
  #[test]
  fn declared_names_are_the_stored_names() {
    let declared = |name: &str| UserGroupToml {
      name: name.to_string(),
      everyone: false,
      users: Vec::new(),
      all: IndexMap::new(),
      permissions: Vec::new(),
    };
    let names = declared_user_groups(vec![
      declared(" ops "),
      declared("\tdev team\n"),
      declared("admins"),
      declared("  "),
      declared(" 5f1d7e9a0c3b2a1f4e6d8c7b "),
    ])
    .into_iter()
    .map(|user_group| user_group.name)
    .collect::<Vec<_>>();
    assert_eq!(
      names,
      [
        "ops",
        "dev team",
        "admins",
        "  ",
        " 5f1d7e9a0c3b2a1f4e6d8c7b "
      ]
    );
    // The stored name of the first, as CreateUserGroup made it.
    assert_eq!(validated_user_group_name(" ops ").unwrap(), names[0]);
  }
}
