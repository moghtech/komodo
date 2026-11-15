//! Who is returned the file contents Core caches on a resource's
//! info: a Stack's remote / deployed files and resolved compose
//! config, a Resource Sync's files, a Build's dockerfile.
//!
//! The contents can hold secrets, and masking ([crate::stack::mask],
//! [crate::sync::mask], [mask_build_info]) only covers the secrets
//! Core knows. So the contents are only returned to admins, to users
//! with Write on the resource (who edit and deploy the files), and to
//! users with the `Inspect` permission on it (or inherited from its
//! Server), masked. For everyone else they are removed from the
//! response, and so is the output of the Update logs which quote
//! file contents (GetUpdate, see
//! [crate::helpers::update::mask_update_for_access]).

use komodo_client::entities::{
  ResourceTarget,
  build::{Build, BuildInfo},
  permission::{
    PermissionLevel, PermissionLevelAndSpecifics, SpecificPermission,
  },
  resource::Resource,
  stack::StackInfo,
  sync::ResourceSyncInfo,
  user::User,
};

use crate::{
  helpers::{mask::SecretMasker, status::Forbidden},
  permission::{
    ListPermits, check_user_target_access,
    get_user_permission_on_resource, load_list_permits,
  },
  resource::{KomodoResource, contents::open_info},
};

/// How much of the cached file contents a user is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileContentsAccess {
  /// Admins and users with Write: the contents as they are.
  Write,
  /// Users with the Inspect permission: the contents,
  /// with the secrets Core knows masked.
  Inspect,
  /// Everyone else: the contents are removed.
  None,
}

impl FileContentsAccess {
  pub fn from_permission(
    permission: &PermissionLevelAndSpecifics,
  ) -> FileContentsAccess {
    if permission.level >= PermissionLevel::Write {
      FileContentsAccess::Write
    } else if permission
      .specific
      .contains(&SpecificPermission::Inspect)
    {
      FileContentsAccess::Inspect
    } else {
      FileContentsAccess::None
    }
  }
}

/// The user's [FileContentsAccess] on one resource.
pub async fn user_file_contents_access<T: KomodoResource>(
  user: &User,
  id: &str,
) -> anyhow::Result<FileContentsAccess> {
  let permission =
    get_user_permission_on_resource::<T>(user, id).await?;
  Ok(FileContentsAccess::from_permission(&permission))
}

/// The user's [FileContentsAccess] on the target of an Update, which
/// may be gone since (then only the permissions on every resource of
/// its type count, see [check_user_target_access]). Admins have
/// Write; a System target gives non admins nothing.
pub async fn target_file_contents_access(
  target: &ResourceTarget,
  user: &User,
) -> anyhow::Result<FileContentsAccess> {
  if user.admin {
    return Ok(FileContentsAccess::Write);
  }
  for (required, access) in [
    (PermissionLevel::Write.into(), FileContentsAccess::Write),
    (PermissionLevel::Read.inspect(), FileContentsAccess::Inspect),
  ] {
    match check_user_target_access(target, user, required).await {
      Ok(()) => return Ok(access),
      Err(e) if e.downcast_ref::<Forbidden>().is_some() => {}
      Err(e) => return Err(e),
    }
  }
  Ok(FileContentsAccess::None)
}

/// The user's [FileContentsAccess] on the resources of a list,
/// with the permissions loaded once ([load_list_permits]).
pub struct FileContentsPermits {
  write: ListPermits,
  inspect: ListPermits,
}

impl FileContentsPermits {
  pub async fn load<T: KomodoResource>(
    user: &User,
  ) -> anyhow::Result<FileContentsPermits> {
    Ok(FileContentsPermits {
      write: load_list_permits::<T>(
        user,
        PermissionLevel::Write.into(),
      )
      .await?,
      inspect: load_list_permits::<T>(
        user,
        PermissionLevel::Read.inspect(),
      )
      .await?,
    })
  }

  pub async fn access<T: KomodoResource>(
    &mut self,
    resource: &Resource<T::Config, T::Info>,
  ) -> anyhow::Result<FileContentsAccess> {
    if self.write.permitted::<T>(resource).await? {
      Ok(FileContentsAccess::Write)
    } else if self.inspect.permitted::<T>(resource).await? {
      Ok(FileContentsAccess::Inspect)
    } else {
      Ok(FileContentsAccess::None)
    }
  }
}

/// Removes the file contents on the Stack info (the deployed and
/// remote files, the remote errors which can quote them, and the
/// resolved compose config).
pub fn strip_stack_info_contents(info: &mut StackInfo) {
  info.deployed_contents = None;
  info.remote_contents = None;
  info.remote_errors = None;
  info.deployed_config = None;
}

/// Removes the sync files on the Resource Sync info (and the read
/// errors, which can quote them). The pending changes computed from
/// them stay, masked.
pub fn strip_sync_info_contents(info: &mut ResourceSyncInfo) {
  info.remote_contents.clear();
  info.remote_errors.clear();
}

/// Removes the dockerfile contents on the Build info (the last built
/// and the remote contents, and the remote error which can quote it).
pub fn strip_build_info_contents(info: &mut BuildInfo) {
  info.built_contents = None;
  info.remote_contents = None;
  info.remote_error = None;
}

/// Masks the (opened) dockerfile contents on the Build info with the
/// secrets Core knows: the last built and the remote contents, and
/// the remote error which can quote them.
pub fn mask_build_info(masker: &SecretMasker, info: &mut BuildInfo) {
  if masker.is_empty() {
    return;
  }
  for contents in [
    &mut info.built_contents,
    &mut info.remote_contents,
    &mut info.remote_error,
  ]
  .into_iter()
  .flatten()
  {
    *contents = masker.mask(contents);
  }
}

/// The (encrypted) dockerfile contents on the Build info for a user
/// with `access`, like a Stack's files: opened for Write, opened and
/// masked ([mask_build_info]) for Inspect, removed for anyone else.
/// The masker is loaded on first use into `masker`, so a list loads
/// it once, and only when a Build needs it.
pub async fn open_build_info_for_access(
  build: &mut Build,
  access: FileContentsAccess,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<()> {
  match access {
    FileContentsAccess::Write => {
      open_info::<Build>(&build.id, &mut build.info)
    }
    FileContentsAccess::Inspect => {
      let masker = match masker {
        Some(masker) => masker,
        None => masker.insert(SecretMasker::load().await?),
      };
      open_info::<Build>(&build.id, &mut build.info);
      mask_build_info(masker, &mut build.info);
    }
    FileContentsAccess::None => {
      strip_build_info_contents(&mut build.info)
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    FileContents, stack::StackRemoteFileContents,
    sync::SyncFileContents,
  };

  use super::*;

  #[test]
  fn file_contents_need_write_or_inspect() {
    use FileContentsAccess::*;
    let access = FileContentsAccess::from_permission;
    assert_eq!(access(&PermissionLevel::Write.into()), Write);
    assert_eq!(access(&PermissionLevel::Write.logs()), Write);
    assert_eq!(access(&PermissionLevel::Read.inspect()), Inspect);
    assert_eq!(access(&PermissionLevel::Execute.inspect()), Inspect);
    assert_eq!(access(&PermissionLevel::Read.into()), None);
    assert_eq!(access(&PermissionLevel::Execute.logs()), None);
  }

  #[test]
  fn strips_the_stack_info_contents_only() {
    let file = |path: &str| FileContents {
      path: path.to_string(),
      contents: String::from("DB_PASSWORD=hunter2\n"),
    };
    let mut info = StackInfo {
      deployed_contents: Some(vec![file("compose.yaml")]),
      remote_contents: Some(vec![StackRemoteFileContents::default()]),
      remote_errors: Some(vec![file("bad.yaml")]),
      deployed_config: Some(String::from("DB_PASSWORD: hunter2\n")),
      deployed_hash: Some(String::from("abc1234")),
      ..Default::default()
    };
    strip_stack_info_contents(&mut info);
    assert!(info.deployed_contents.is_none());
    assert!(info.remote_contents.is_none());
    assert!(info.remote_errors.is_none());
    assert!(info.deployed_config.is_none());
    assert_eq!(info.deployed_hash.as_deref(), Some("abc1234"));
  }

  #[test]
  fn strips_the_sync_files_only() {
    let mut info = ResourceSyncInfo {
      remote_contents: vec![SyncFileContents::default()],
      remote_errors: vec![SyncFileContents::default()],
      pending_error: Some(String::from("pending")),
      pending_hash: Some(String::from("abc1234")),
      ..Default::default()
    };
    strip_sync_info_contents(&mut info);
    assert!(info.remote_contents.is_empty());
    assert!(info.remote_errors.is_empty());
    assert_eq!(info.pending_error.as_deref(), Some("pending"));
    assert_eq!(info.pending_hash.as_deref(), Some("abc1234"));
  }

  #[test]
  fn strips_the_build_dockerfile_only() {
    let mut info = BuildInfo {
      built_contents: Some(String::from("FROM a")),
      remote_contents: Some(String::from("FROM b")),
      remote_error: Some(String::from("bad")),
      remote_path: Some(String::from("Dockerfile")),
      built_hash: Some(String::from("abc1234")),
      ..Default::default()
    };
    strip_build_info_contents(&mut info);
    assert!(info.built_contents.is_none());
    assert!(info.remote_contents.is_none());
    assert!(info.remote_error.is_none());
    assert_eq!(info.remote_path.as_deref(), Some("Dockerfile"));
    assert_eq!(info.built_hash.as_deref(), Some("abc1234"));
  }

  fn build_info() -> BuildInfo {
    BuildInfo {
      built_contents: Some(String::from("ENV TOKEN=hunter2\n")),
      remote_contents: Some(String::from("ARG TOKEN=hunter2\n")),
      remote_error: Some(String::from("line 1: hunter2")),
      remote_path: Some(String::from("Dockerfile")),
      built_hash: Some(String::from("abc1234")),
      ..Default::default()
    }
  }

  fn masker() -> SecretMasker {
    SecretMasker::new(
      &[(String::from("TOKEN"), String::from("hunter2"))].into(),
    )
  }

  #[test]
  fn masks_the_build_dockerfile_only() {
    let mut info = build_info();
    mask_build_info(&masker(), &mut info);
    assert_eq!(
      info.built_contents.as_deref(),
      Some("ENV TOKEN=<TOKEN>\n")
    );
    assert_eq!(
      info.remote_contents.as_deref(),
      Some("ARG TOKEN=<TOKEN>\n")
    );
    assert_eq!(info.remote_error.as_deref(), Some("line 1: <TOKEN>"));
    assert_eq!(info.remote_path.as_deref(), Some("Dockerfile"));
    assert_eq!(info.built_hash.as_deref(), Some("abc1234"));
  }

  /// Like a Stack's files: a user with Inspect (and neither admin nor
  /// Write) gets the Build's dockerfile with the known secrets
  /// masked, a user with Write as it is, anyone else nothing.
  #[tokio::test]
  async fn build_dockerfile_by_access() {
    let json = |info: &BuildInfo| serde_json::to_value(info).unwrap();
    crate::encryption::init_test_keys();
    let id = "65f0c0ffee65f0c0ffee65f0";
    let mut sealed = Build {
      id: id.to_string(),
      info: build_info(),
      ..Default::default()
    };
    crate::resource::contents::seal_info::<Build>(
      id,
      &mut sealed.info,
    )
    .unwrap();
    // Loaded already: no database needed.
    let mut loaded = Some(masker());

    let mut build = sealed.clone();
    open_build_info_for_access(
      &mut build,
      FileContentsAccess::Write,
      &mut None,
    )
    .await
    .unwrap();
    assert_eq!(json(&build.info), json(&build_info()));

    let mut build = sealed.clone();
    open_build_info_for_access(
      &mut build,
      FileContentsAccess::Inspect,
      &mut loaded,
    )
    .await
    .unwrap();
    let mut masked = build_info();
    mask_build_info(&masker(), &mut masked);
    assert_eq!(json(&build.info), json(&masked));
    assert!(
      !serde_json::to_string(&build.info)
        .unwrap()
        .contains("hunter2")
    );

    let mut build = sealed.clone();
    open_build_info_for_access(
      &mut build,
      FileContentsAccess::None,
      &mut None,
    )
    .await
    .unwrap();
    let mut stripped = sealed.info.clone();
    strip_build_info_contents(&mut stripped);
    assert_eq!(json(&build.info), json(&stripped));
  }
}
