//! Who is returned the file contents Core caches on a resource's
//! info: a Stack's remote / deployed files and resolved compose
//! config, a Resource Sync's files, a Build's dockerfile.
//!
//! The contents can hold secrets, and masking ([crate::stack::mask],
//! [crate::sync::mask]) only covers the secrets Core knows. So the
//! contents are only returned to admins, to users with Write on the
//! resource (who edit and deploy the files), and to users with the
//! `Inspect` permission on it (or inherited from its Server). For
//! everyone else they are removed from the response.

use komodo_client::entities::{
  build::BuildInfo,
  permission::{
    PermissionLevel, PermissionLevelAndSpecifics, SpecificPermission,
  },
  resource::Resource,
  stack::StackInfo,
  sync::ResourceSyncInfo,
  user::User,
};

use crate::{
  permission::{
    ListPermits, get_user_permission_on_resource, load_list_permits,
  },
  resource::KomodoResource,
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
}
