//! The file contents Core caches on resource infos, and the
//! environments, secret args and file contents written in the UI on
//! resource configs, which are stored encrypted. Each resource type
//! lists them with [KomodoResource::info_contents] and
//! [KomodoResource::config_contents].
//!
//! The cached contents (a Stack's remote / deployed files, remote
//! errors and resolved compose config, a Resource Sync's files and
//! read errors, a Build's dockerfile (remote and built) and remote
//! error) can hold any secret: a deployed Stack's files and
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
//! The config contents (a Deployment's, Stack's or Repo's
//! `environment`, a Build's `secret_args` and UI defined
//! `dockerfile`, a Stack's, Resource Sync's or Action's
//! `file_contents`) are meant to hold secrets, or can. Most of Core
//! needs them in plaintext (deploys, builds and runs, the cache
//! refreshes, the sync diffs, exports), so unlike the config secrets
//! they are opened in every resource the [super] module hands out
//! ([super::get] and the lists, which also fill the resource caches),
//! and sealed where a config is written ([super::create],
//! [super::update], Commit Sync). They are never redacted: everyone
//! who can read the resource sees them (a Stack's and a Sync's file
//! contents masked for users without Write, see [crate::stack::mask]
//! and [crate::sync::mask]). Code reading a collection directly
//! (`T::coll()`) gets them as stored, so it must leave them unused,
//! or open them ([open_config]).
//!
//! A value is bound to its field and resource id, so it can't be
//! moved between fields (eg. remote to deployed contents) or
//! resources: writers seal the plaintext under the field they write.

use database::encryption::{FieldId, is_sealed};
use komodo_client::entities::resource::Resource;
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
  seal_all(id, T::info_contents(info), true)
}

/// Decrypts the cached contents of an info read from the database.
/// Values stored before encryption pass through as they are. A
/// value which fails to decrypt is logged and left as stored, until
/// the next cache refresh or deploy replaces it.
pub fn open_info<T: KomodoResource>(id: &str, info: &mut T::Info) {
  open_all(id, T::info_contents(info))
}

/// Encrypts the config contents before the config is written.
/// Empty values stay empty. A value which looks already sealed is
/// refused (like a config secret), rather than stored bound to
/// another resource or field, where it would never open.
pub fn seal_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) -> anyhow::Result<()> {
  seal_all(id, T::config_contents(config), false)
}

/// [seal_config] for the config contents present in a partial
/// config (an update).
pub fn seal_partial_config<T: KomodoResource>(
  id: &str,
  config: &mut T::PartialConfig,
) -> anyhow::Result<()> {
  seal_all(id, T::partial_config_contents(config), false)
}

/// Decrypts the config contents of a config read from the database.
/// Values stored before encryption pass through as they are. A
/// value which fails to decrypt is logged and left as stored, so it
/// still compares equal to itself: an update which doesn't change
/// it leaves it alone, while a new value replaces it.
pub fn open_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) {
  open_all(id, T::config_contents(config))
}

/// [open_config] on each resource of a list.
pub fn open_config_list<T: KomodoResource>(
  resources: &mut [Resource<T::Config, T::Info>],
) {
  for resource in resources {
    open_config::<T>(&resource.id, &mut resource.config);
  }
}

fn seal_all(
  id: &str,
  values: Vec<(FieldId, &mut String)>,
  keep_sealed: bool,
) -> anyhow::Result<()> {
  for (field, value) in values {
    if value.is_empty() || keep_sealed && is_sealed(value) {
      continue;
    }
    let plaintext: Zeroizing<String> =
      Zeroizing::new(std::mem::take(value));
    *value = encryption::seal(&plaintext, field, id)?;
  }
  Ok(())
}

fn open_all(id: &str, values: Vec<(FieldId, &mut String)>) {
  for (field, value) in values {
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
  use komodo_client::entities::{
    FileContents,
    action::{Action, ActionConfig, PartialActionConfig},
    alerter::Alerter,
    build::{Build, BuildConfig, BuildInfo, PartialBuildConfig},
    builder::Builder,
    deployment::{Deployment, DeploymentConfig},
    procedure::Procedure,
    repo::{PartialRepoConfig, Repo, RepoConfig},
    server::Server,
    stack::{
      PartialStackConfig, Stack, StackConfig, StackInfo,
      StackRemoteFileContents,
    },
    swarm::Swarm,
    sync::{
      PartialResourceSyncConfig, ResourceSync, ResourceSyncConfig,
      ResourceSyncInfo, SyncFileContents,
    },
  };

  use super::*;

  const ID: &str = "65f0c0ffee65f0c0ffee65f0";
  const OTHER_ID: &str = "65f0c0ffee65f0c0ffee65f1";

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

  fn config_values<T: KomodoResource>(
    config: &T::Config,
  ) -> Vec<String> {
    let mut config = config.clone();
    T::config_contents(&mut config)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn config_fields_of<T: KomodoResource>(
    config: &T::Config,
  ) -> Vec<FieldId> {
    let mut config = config.clone();
    T::config_contents(&mut config)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn partial_fields_of<T: KomodoResource>(
    config: &T::PartialConfig,
  ) -> Vec<FieldId> {
    let mut config = config.clone();
    T::partial_config_contents(&mut config)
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

  fn environment() -> String {
    String::from("  DB_PASSWORD = hunter2\n  OTHER = [[SECRET]]\n")
  }

  fn deployment_config() -> DeploymentConfig {
    DeploymentConfig {
      environment: environment(),
      server_id: String::from("server"),
      ..Default::default()
    }
  }

  fn stack_config() -> StackConfig {
    StackConfig {
      environment: environment(),
      file_contents: String::from(
        "services:\n  db:\n    image: postgres\n",
      ),
      webhook_secret: String::from("hook"),
      server_id: String::from("server"),
      ..Default::default()
    }
  }

  fn repo_config() -> RepoConfig {
    RepoConfig {
      environment: environment(),
      repo: String::from("org/repo"),
      ..Default::default()
    }
  }

  fn build_config() -> BuildConfig {
    BuildConfig {
      secret_args: String::from("  TOKEN = hunter2\n"),
      dockerfile: String::from("FROM scratch\n"),
      build_args: String::from("  VERSION = 1\n"),
      ..Default::default()
    }
  }

  fn sync_config() -> ResourceSyncConfig {
    ResourceSyncConfig {
      file_contents: String::from(
        "[[variable]]\nname = \"VAR\"\nvalue = \"hunter2\"\n",
      ),
      ..Default::default()
    }
  }

  fn action_config() -> ActionConfig {
    ActionConfig {
      file_contents: String::from("const token = \"[[TOKEN]]\";\n"),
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
      open_info::<T>(OTHER_ID, &mut kept);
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
  fn seal_open_round_trip_per_config() {
    encryption::init_test_keys();

    fn round_trip<T: KomodoResource>(config: T::Config) {
      let plain = config_values::<T>(&config);
      assert!(!plain.is_empty());
      assert!(plain.iter().all(|value| !value.is_empty()));

      let mut sealed = config.clone();
      seal_config::<T>(ID, &mut sealed).unwrap();
      for value in config_values::<T>(&sealed) {
        assert!(is_sealed(&value), "{value}");
      }
      // Sealing again is refused rather than double encrypting.
      assert!(seal_config::<T>(ID, &mut sealed.clone()).is_err());

      let mut opened = sealed.clone();
      open_config::<T>(ID, &mut opened);
      assert_eq!(config_values::<T>(&opened), plain);

      // Bound to the resource id: fails to open, left as stored.
      let mut kept = sealed.clone();
      open_config::<T>(OTHER_ID, &mut kept);
      assert_eq!(
        config_values::<T>(&kept),
        config_values::<T>(&sealed)
      );

      // Stored before encryption: passes through.
      let mut plain_config = config.clone();
      open_config::<T>(ID, &mut plain_config);
      assert_eq!(config_values::<T>(&plain_config), plain);

      // Partial configs (updates) seal the same way.
      let mut partial: T::PartialConfig = config.clone().into();
      seal_partial_config::<T>(ID, &mut partial).unwrap();
      let mut from_partial: T::Config = partial.into();
      for value in config_values::<T>(&from_partial) {
        assert!(is_sealed(&value), "{value}");
      }
      open_config::<T>(ID, &mut from_partial);
      assert_eq!(config_values::<T>(&from_partial), plain);
    }

    round_trip::<Deployment>(deployment_config());
    round_trip::<Stack>(stack_config());
    round_trip::<Repo>(repo_config());
    round_trip::<Build>(build_config());
    round_trip::<ResourceSync>(sync_config());
    round_trip::<Action>(action_config());

    // Lists open each resource.
    let mut stacks = vec![
      Resource::<StackConfig, StackInfo> {
        id: ID.to_string(),
        config: stack_config(),
        ..Default::default()
      },
      Resource {
        id: OTHER_ID.to_string(),
        config: stack_config(),
        ..Default::default()
      },
    ];
    for stack in &mut stacks {
      seal_config::<Stack>(&stack.id, &mut stack.config).unwrap();
    }
    open_config_list::<Stack>(&mut stacks);
    for stack in &stacks {
      assert_eq!(
        config_values::<Stack>(&stack.config),
        config_values::<Stack>(&stack_config())
      );
    }
  }

  #[test]
  fn partial_accessors_only_yield_present_contents() {
    assert!(
      partial_fields_of::<Stack>(&PartialStackConfig::default())
        .is_empty()
    );
    assert_eq!(
      partial_fields_of::<Stack>(&PartialStackConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::STACK_FILE_CONTENTS]
    );
    assert_eq!(
      partial_fields_of::<Stack>(&PartialStackConfig {
        environment: Some(String::new()),
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![
        encryption::STACK_ENVIRONMENT,
        encryption::STACK_FILE_CONTENTS
      ]
    );
    assert_eq!(
      partial_fields_of::<Build>(&PartialBuildConfig {
        dockerfile: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::BUILD_DOCKERFILE]
    );
    assert_eq!(
      partial_fields_of::<Build>(&PartialBuildConfig {
        secret_args: Some(String::new()),
        build_args: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::BUILD_SECRET_ARGS]
    );
    assert_eq!(
      partial_fields_of::<Repo>(&PartialRepoConfig {
        environment: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::REPO_ENVIRONMENT]
    );
    assert_eq!(
      partial_fields_of::<ResourceSync>(&PartialResourceSyncConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::RESOURCE_SYNC_FILE_CONTENTS]
    );
    assert_eq!(
      partial_fields_of::<Action>(&PartialActionConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::ACTION_FILE_CONTENTS]
    );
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

    let mut config = StackConfig::default();
    seal_config::<Stack>(ID, &mut config).unwrap();
    assert_eq!(config.environment, "");
    assert_eq!(config.file_contents, "");
    let mut partial = PartialStackConfig {
      environment: Some(String::new()),
      ..Default::default()
    };
    seal_partial_config::<Stack>(ID, &mut partial).unwrap();
    assert_eq!(partial.environment.as_deref(), Some(""));
    assert!(partial.file_contents.is_none());
  }

  /// The rest of the info / config is left alone.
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

    // The config secrets are sealed on their own ([super::secrets]),
    // and the build args are part of the image.
    let mut config = stack_config();
    seal_config::<Stack>(ID, &mut config).unwrap();
    assert_eq!(config.webhook_secret, "hook");
    assert_eq!(config.server_id, "server");
    let mut config = build_config();
    seal_config::<Build>(ID, &mut config).unwrap();
    assert_eq!(config.build_args, "  VERSION = 1\n");
  }

  /// Every accessor names exactly the fields the startup sweep
  /// encrypts, so values written and swept agree.
  #[test]
  fn accessor_fields_match_the_sweep_registry() {
    let mut accessed = Vec::new();
    for (fields, entity) in [
      (fields_of::<Stack>(&stack_info()), "Stack"),
      (fields_of::<ResourceSync>(&sync_info()), "ResourceSync"),
      (fields_of::<Build>(&build_info()), "Build"),
      (
        config_fields_of::<Deployment>(&Default::default()),
        "Deployment",
      ),
      (config_fields_of::<Stack>(&Default::default()), "Stack"),
      (config_fields_of::<Repo>(&Default::default()), "Repo"),
      (config_fields_of::<Build>(&Default::default()), "Build"),
      (
        config_fields_of::<ResourceSync>(&Default::default()),
        "ResourceSync",
      ),
      (config_fields_of::<Action>(&Default::default()), "Action"),
    ] {
      assert!(fields.iter().all(|field| field.entity == entity));
      // An info accessor yields a field once per file.
      let mut fields = fields;
      fields.sort_by_key(|f| (f.entity, f.path));
      fields.dedup();
      for field in fields {
        // The info and config accessors name distinct fields.
        assert!(!accessed.contains(&field), "{field}");
        accessed.push(field);
      }
    }
    accessed.sort_by_key(|f| (f.entity, f.path));
    let mut registry = database::encryption::contents_registry()
      .into_iter()
      .map(|field| field.field)
      .collect::<Vec<_>>();
    registry.sort_by_key(|f| (f.entity, f.path));
    assert_eq!(accessed, registry);

    // The other resource types cache no contents.
    assert!(fields_of::<Deployment>(&Default::default()).is_empty());
    assert!(fields_of::<Repo>(&Default::default()).is_empty());
    assert!(fields_of::<Action>(&Default::default()).is_empty());
    assert!(fields_of::<Server>(&Default::default()).is_empty());
    // And these have no config contents.
    assert!(
      config_fields_of::<Server>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Swarm>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Builder>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Alerter>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Procedure>(&Default::default()).is_empty()
    );
  }
}
