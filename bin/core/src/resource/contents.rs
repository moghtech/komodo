//! The file contents Core caches on resource infos, which are
//! stored encrypted: a Stack's remote / deployed files, remote
//! errors and resolved compose config, a Resource Sync's files and
//! read errors, a Build's dockerfile (remote and built) and remote
//! error. Each resource type lists them with
//! [KomodoResource::info_contents].
//!
//! The contents can hold any secret: a deployed Stack's files and
//! resolved compose config hold its secret Variables interpolated,
//! a sync file holds what Commit Sync exported, and anything can be
//! written in a repo or on the host. So, like the config secrets
//! ([super::secrets]), they are sealed where they are written
//! ([seal_info]) and stay sealed in every resource read from the
//! database (and in the resource caches), until the code which
//! needs them opens them ([open_info]): the api responses, after
//! which they are masked or removed by permission
//! ([crate::helpers::contents]), the deploy if changed comparisons,
//! and the cache refreshes, which compare the fresh contents with
//! the stored ones before writing.
//!
//! A value is bound to its field and resource id, so it can't be
//! moved between fields (eg. remote to deployed contents) or
//! resources: writers seal the plaintext under the field they write.

use database::encryption::is_sealed;
use zeroize::Zeroizing;

use crate::encryption;

use super::KomodoResource;

/// Encrypts the cached contents of an info before it is written.
/// Empty values stay empty, and a value which is already sealed
/// (carried over from the stored info, or one which failed to open)
/// is left as it is rather than double encrypted.
pub fn seal_info<T: KomodoResource>(
  id: &str,
  info: &mut T::Info,
) -> anyhow::Result<()> {
  for (field, value) in T::info_contents(info) {
    if value.is_empty() || is_sealed(value) {
      continue;
    }
    let plaintext: Zeroizing<String> =
      Zeroizing::new(std::mem::take(value));
    *value = encryption::seal(&plaintext, field, id)?;
  }
  Ok(())
}

/// Decrypts the cached contents of an info read from the database.
/// Values stored before encryption pass through as they are. A
/// value which fails to decrypt is logged and left as stored, until
/// the next cache refresh or deploy replaces it.
pub fn open_info<T: KomodoResource>(id: &str, info: &mut T::Info) {
  for (field, value) in T::info_contents(info) {
    if value.is_empty() {
      continue;
    }
    match encryption::open(value, field, id) {
      Ok(plaintext) => *value = plaintext.to_string(),
      Err(e) => {
        warn!(
          "{} {id} | {} failed to decrypt, left encrypted | {e:#}",
          field.entity, field.path
        )
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use database::encryption::FieldId;
  use komodo_client::entities::{
    FileContents,
    build::{Build, BuildInfo},
    deployment::Deployment,
    repo::Repo,
    server::Server,
    stack::{Stack, StackInfo, StackRemoteFileContents},
    sync::{ResourceSync, ResourceSyncInfo, SyncFileContents},
  };

  use super::*;

  const ID: &str = "65f0c0ffee65f0c0ffee65f0";

  fn values<T: KomodoResource>(info: &T::Info) -> Vec<String> {
    let mut info = info.clone();
    T::info_contents(&mut info)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn fields_of<T: KomodoResource>(info: &T::Info) -> Vec<FieldId> {
    let mut info = info.clone();
    T::info_contents(&mut info)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn file(path: &str, contents: &str) -> FileContents {
    FileContents {
      path: path.to_string(),
      contents: contents.to_string(),
    }
  }

  fn stack_info() -> StackInfo {
    StackInfo {
      deployed_contents: Some(vec![
        file("compose.yaml", "services: {}"),
        file(".env", "DB_PASSWORD=hunter2"),
      ]),
      deployed_config: Some(String::from("services:\n  db: {}")),
      remote_contents: Some(vec![StackRemoteFileContents {
        path: String::from("compose.yaml"),
        contents: String::from("services: {}"),
        ..Default::default()
      }]),
      remote_errors: Some(vec![file("bad.yaml", "line 3: bad")]),
      deployed_hash: Some(String::from("abc1234")),
      ..Default::default()
    }
  }

  fn sync_info() -> ResourceSyncInfo {
    let sync_file = |path: &str, contents: &str| SyncFileContents {
      resource_path: String::from("/"),
      path: path.to_string(),
      contents: contents.to_string(),
    };
    ResourceSyncInfo {
      remote_contents: vec![
        sync_file("resources.toml", "[[variable]]"),
        sync_file("more.toml", "[[stack]]"),
      ],
      remote_errors: vec![sync_file("bad.toml", "parse error")],
      pending_error: Some(String::from("pending")),
      ..Default::default()
    }
  }

  fn build_info() -> BuildInfo {
    BuildInfo {
      built_contents: Some(String::from("FROM a")),
      remote_contents: Some(String::from("FROM b")),
      remote_error: Some(String::from("missing")),
      remote_path: Some(String::from("Dockerfile")),
      ..Default::default()
    }
  }

  #[test]
  fn seal_open_round_trip_per_info() {
    encryption::init_test_keys();

    fn round_trip<T: KomodoResource>(info: T::Info) {
      let plain = values::<T>(&info);
      assert!(!plain.is_empty());
      assert!(plain.iter().all(|value| !value.is_empty()));

      let mut sealed = info.clone();
      seal_info::<T>(ID, &mut sealed).unwrap();
      for value in values::<T>(&sealed) {
        assert!(is_sealed(&value), "{value}");
      }
      // Sealing again leaves the sealed values as they are.
      let mut again = sealed.clone();
      seal_info::<T>(ID, &mut again).unwrap();
      assert_eq!(values::<T>(&again), values::<T>(&sealed));

      let mut opened = sealed.clone();
      open_info::<T>(ID, &mut opened);
      assert_eq!(values::<T>(&opened), plain);

      // Bound to the resource id: fails to open, left as stored.
      let mut kept = sealed.clone();
      open_info::<T>("65f0c0ffee65f0c0ffee65f1", &mut kept);
      assert_eq!(values::<T>(&kept), values::<T>(&sealed));

      // Stored before encryption: passes through.
      let mut plain_info = info.clone();
      open_info::<T>(ID, &mut plain_info);
      assert_eq!(values::<T>(&plain_info), plain);
    }

    round_trip::<Stack>(stack_info());
    round_trip::<ResourceSync>(sync_info());
    round_trip::<Build>(build_info());
  }

  #[test]
  fn empty_and_missing_values_stay_as_they_are() {
    encryption::init_test_keys();
    let mut info = StackInfo {
      deployed_contents: Some(vec![file("empty", "")]),
      deployed_config: Some(String::new()),
      ..Default::default()
    };
    seal_info::<Stack>(ID, &mut info).unwrap();
    assert_eq!(info.deployed_contents.unwrap()[0].contents, "");
    assert_eq!(info.deployed_config.unwrap(), "");
    let mut none = StackInfo::default();
    seal_info::<Stack>(ID, &mut none).unwrap();
    assert!(none.deployed_contents.is_none());
    assert!(none.deployed_config.is_none());
    assert!(none.remote_contents.is_none());
    assert!(none.remote_errors.is_none());
  }

  /// The rest of the info is left alone.
  #[test]
  fn only_the_contents_are_sealed() {
    encryption::init_test_keys();
    let mut info = stack_info();
    seal_info::<Stack>(ID, &mut info).unwrap();
    assert_eq!(info.deployed_hash.as_deref(), Some("abc1234"));
    let files = info.deployed_contents.unwrap();
    assert_eq!(files[0].path, "compose.yaml");
    assert_eq!(files[1].path, ".env");
    let remote = info.remote_contents.unwrap();
    assert_eq!(remote[0].path, "compose.yaml");
    let mut sync = sync_info();
    seal_info::<ResourceSync>(ID, &mut sync).unwrap();
    assert_eq!(sync.pending_error.as_deref(), Some("pending"));
    assert_eq!(sync.remote_contents[0].path, "resources.toml");
    assert_eq!(sync.remote_contents[0].resource_path, "/");
    let mut build = build_info();
    seal_info::<Build>(ID, &mut build).unwrap();
    assert_eq!(build.remote_path.as_deref(), Some("Dockerfile"));
  }

  /// Every accessor names exactly the fields the startup sweep
  /// encrypts, so values written and swept agree.
  #[test]
  fn info_fields_match_the_sweep_registry() {
    let mut accessed = Vec::new();
    for (fields, entity) in [
      (fields_of::<Stack>(&stack_info()), "Stack"),
      (fields_of::<ResourceSync>(&sync_info()), "ResourceSync"),
      (fields_of::<Build>(&build_info()), "Build"),
    ] {
      assert!(fields.iter().all(|field| field.entity == entity));
      accessed.extend(fields);
    }
    accessed.sort_by_key(|f| (f.entity, f.path));
    accessed.dedup();
    let mut registry = database::encryption::contents_registry()
      .into_iter()
      .map(|field| field.field)
      .collect::<Vec<_>>();
    registry.sort_by_key(|f| (f.entity, f.path));
    assert_eq!(accessed, registry);

    // The other resource types cache no contents.
    assert!(fields_of::<Deployment>(&Default::default()).is_empty());
    assert!(fields_of::<Repo>(&Default::default()).is_empty());
    assert!(fields_of::<Server>(&Default::default()).is_empty());
  }
}
