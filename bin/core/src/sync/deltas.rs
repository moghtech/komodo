//! The changes a Sync makes to one resource type, computed once for
//! both its pending view and RunSync, so the preview can't drift
//! from what a run does.

use std::collections::HashMap;

use anyhow::Context;
use database::mungos::find::find_collect;
use komodo_client::entities::{
  ResourceTargetVariant, resource::Resource, tag::Tag,
  toml::ResourceToml,
};
use partial_derive2::MaybeNone;

use crate::resource::{contents, secrets};

use super::{
  ResourceSyncTrait, SyncDeltas, ToUpdateItem, normalize_tag_names,
};

/// What syncing the declared resources of one type changes.
pub struct ResourceDeltas<R: ResourceSyncTrait> {
  /// The creates and updates, in the order the resources are
  /// declared (the pending view lists them so).
  pub changes: Vec<ResourceChange<R>>,
  /// The current resources the declared state drops
  /// (when the Sync deletes), their secrets opened.
  pub to_delete: Vec<Resource<R::Config, R::Info>>,
}

pub enum ResourceChange<R: ResourceSyncTrait> {
  Create(ResourceToml<R::PartialConfig>),
  Update(Box<ResourceUpdate<R>>),
}

/// A declared resource which differs from the current one.
pub struct ResourceUpdate<R: ResourceSyncTrait> {
  /// The current resource, its secrets opened.
  pub current: Resource<R::Config, R::Info>,
  /// The declared resource with its full config (redacted secrets
  /// restored from the current ones) and normalized tag names.
  pub proposed: ResourceToml<R::PartialConfig>,
  /// Only the config fields which change.
  pub diff: R::PartialConfig,
  pub update_description: bool,
  pub update_template: bool,
  pub update_tags: bool,
}

/// Diffs the declared `resources` against the current ones of the
/// type, both filtered by the Sync's match (type, names, tags).
pub async fn compute_deltas<R: ResourceSyncTrait>(
  resources: Vec<ResourceToml<R::PartialConfig>>,
  delete: bool,
  match_resource_type: Option<ResourceTargetVariant>,
  match_resources: Option<&[String]>,
  id_to_tags: &HashMap<String, Tag>,
  match_tags: &[String],
) -> anyhow::Result<ResourceDeltas<R>> {
  let current = find_collect(R::coll(), None, None)
    .await
    .context("failed to get resources from db")?
    .into_iter()
    .filter(|r| {
      R::include_resource(
        &r.name,
        &r.config,
        match_resource_type,
        match_resources,
        &r.tags,
        id_to_tags,
        match_tags,
      )
    })
    .map(|mut r| {
      // Diffed against the proposed secrets and contents in
      // plaintext.
      secrets::open_config::<R>(&r.id, &mut r.config);
      contents::open_config::<R>(&r.id, &mut r.config);
      (r.name.clone(), r)
    })
    .collect::<HashMap<_, _>>();

  let resources = resources
    .into_iter()
    .filter(|r| {
      R::include_resource_partial(
        &r.name,
        &r.config,
        match_resource_type,
        match_resources,
        &r.tags,
        id_to_tags,
        match_tags,
      )
    })
    .collect::<Vec<_>>();

  let mut deltas = ResourceDeltas {
    changes: Vec::new(),
    to_delete: Vec::new(),
  };

  if delete {
    deltas.to_delete = current
      .values()
      .filter(|current| {
        !resources.iter().any(|r| r.name == current.name)
      })
      .cloned()
      .collect();
  }

  for mut proposed in resources {
    proposed.tags = normalize_tag_names(&proposed.tags, id_to_tags);
    let Some(current) = current.get(&proposed.name) else {
      deltas.changes.push(ResourceChange::Create(proposed));
      continue;
    };

    let (config, diff) =
      declared_diff::<R>(proposed.config, &current.config)?;
    proposed.config = config;

    let current_tags = current
      .tags
      .iter()
      .filter_map(|id| id_to_tags.get(id).map(|t| t.name.clone()))
      .collect::<Vec<_>>();

    let update_description =
      proposed.description != current.description;
    let update_template = proposed.template != current.template;
    let update_tags = proposed.tags != current_tags;

    // Only proceed if there are any fields to update,
    // or a change to tags / description / template
    if diff.is_none()
      && !update_description
      && !update_template
      && !update_tags
    {
      continue;
    }

    deltas.changes.push(ResourceChange::Update(Box::new(
      ResourceUpdate {
        current: current.clone(),
        proposed,
        // Minimizes updates through diffing.
        diff: diff.into(),
        update_description,
        update_template,
        update_tags,
      },
    )));
  }

  Ok(deltas)
}

impl<R: ResourceSyncTrait> ResourceDeltas<R> {
  /// The deltas as RunSync applies them.
  pub fn into_sync_deltas(self) -> SyncDeltas<R::PartialConfig> {
    let mut deltas = SyncDeltas {
      to_create: Vec::new(),
      to_update: Vec::new(),
      to_delete: self
        .to_delete
        .into_iter()
        .map(|resource| resource.name)
        .collect(),
    };
    for change in self.changes {
      match change {
        ResourceChange::Create(resource) => {
          deltas.to_create.push(resource)
        }
        ResourceChange::Update(update) => {
          let ResourceUpdate {
            current,
            proposed,
            diff,
            update_description,
            update_template,
            update_tags,
          } = *update;
          deltas.to_update.push(ToUpdateItem {
            id: current.id,
            resource: ResourceToml {
              config: diff,
              ..proposed
            },
            update_description,
            update_template,
            update_tags,
          });
        }
      }
    }
    deltas
  }
}

/// The full config a declared (partial) config stands for, and its
/// diff against the `current` config (secrets and contents opened).
fn declared_diff<R: ResourceSyncTrait>(
  declared: R::PartialConfig,
  current: &R::Config,
) -> anyhow::Result<(R::PartialConfig, R::ConfigDiff)> {
  // First merge toml resource config (partial) onto default resource config.
  // Makes sure things that aren't defined in toml (come through as None) actually get removed.
  let mut config: R::Config = declared.into();
  // Redacted secrets and contents in the toml are unchanged.
  secrets::restore_redacted_config::<R>(&mut config, current);
  let proposed: R::PartialConfig = config.into();
  let mut diff = R::get_diff(current.clone(), proposed.clone())?;
  R::validate_diff(&mut diff);
  Ok((proposed, diff))
}

#[cfg(test)]
mod tests {
  use database::encryption::REDACTED;
  use komodo_client::entities::{
    build::{Build, BuildConfig},
    server::{PartialServerConfig, Server, ServerConfig},
    stack::{PartialStackConfig, Stack, StackConfig},
  };

  use crate::{
    helpers::mask::SecretMasker,
    sync::{
      deserialize_resources_toml, toml::resource_toml_to_toml_string,
    },
  };

  use super::*;

  /// The sync TOML of a resource as an export gives it to a user
  /// without Write on it: the secrets redacted, the config contents
  /// redacted where they hold a known secret.
  fn exported_without_write<R: ResourceSyncTrait>(
    name: &str,
    current: &R::Config,
  ) -> String {
    let masker = SecretMasker::new(
      &[(String::from("DB_PASSWORD"), String::from("hunter2"))]
        .into(),
    );
    let mut config = current.clone();
    secrets::open_or_redact_config::<R>("id", &mut config, false);
    contents::redact_masked_config::<R>(&mut config, &masker);
    resource_toml_to_toml_string::<R>(ResourceToml {
      name: name.to_string(),
      description: String::new(),
      template: false,
      tags: Vec::new(),
      deploy: false,
      after: Vec::new(),
      config: config.into(),
    })
    .unwrap()
  }

  /// K-B-5: the TOML export of a user without Write, synced back,
  /// changes nothing. The export gives the environment, which holds
  /// a known secret, and the webhook secret as the placeholder (never
  /// a `<NAME>` inside the text, which a Sync would write into the
  /// Stack), and the compose file, which holds none, as it is. Read
  /// with the parser the Sync uses, which ends an environment and a
  /// file with a line break (the placeholder too), they keep their
  /// current value, and an edit of the compose file in the export is
  /// the one change.
  #[test]
  fn an_export_made_without_write_syncs_back_unchanged() {
    let current = StackConfig {
      environment: String::from(
        "  DB_HOST = db\n  DB_PASSWORD = hunter2\n",
      ),
      file_contents: String::from(
        "services:\n  db:\n    image: postgres\n",
      ),
      webhook_secret: String::from("hook"),
      ..Default::default()
    };
    let toml = exported_without_write::<Stack>("stack", &current);
    assert!(
      toml.contains(&format!("environment = \"{REDACTED}\"")),
      "{toml}"
    );
    assert!(
      toml.contains(&format!("webhook_secret = \"{REDACTED}\"")),
      "{toml}"
    );
    assert!(toml.contains("image: postgres"), "{toml}");
    assert!(!toml.contains("hunter2"), "{toml}");
    assert!(!toml.contains("<DB_PASSWORD>"), "{toml}");
    assert!(!toml.contains("DB_HOST"), "{toml}");

    let declared = deserialize_resources_toml(&toml)
      .unwrap()
      .stacks
      .pop()
      .unwrap()
      .config;
    // As the parser reads the placeholder of an environment.
    assert_eq!(declared.environment, Some(format!("{REDACTED}\n")));
    let (proposed, diff) =
      declared_diff::<Stack>(declared.clone(), &current).unwrap();
    assert!(diff.is_none());
    assert_eq!(
      proposed.environment.as_deref(),
      Some(current.environment.as_str())
    );
    assert_eq!(proposed.webhook_secret.as_deref(), Some("hook"));

    let mut edited = declared;
    edited.file_contents = Some(String::from("services: {}\n"));
    let (_, diff) = declared_diff::<Stack>(edited, &current).unwrap();
    let diff: PartialStackConfig = diff.into();
    assert_eq!(diff.file_contents.as_deref(), Some("services: {}\n"));
    assert_eq!(diff.environment, None);
    assert_eq!(diff.webhook_secret, None);

    // The same for a file holding the secret, and for a Build's
    // secret args, which are withheld whatever they hold.
    let current = StackConfig {
      file_contents: String::from(
        "services:\n  db:\n    environment:\n      PASSWORD: hunter2\n",
      ),
      ..Default::default()
    };
    let toml = exported_without_write::<Stack>("stack", &current);
    assert!(
      toml.contains(&format!("file_contents = \"{REDACTED}\"")),
      "{toml}"
    );
    assert!(!toml.contains("services"), "{toml}");
    let declared = deserialize_resources_toml(&toml)
      .unwrap()
      .stacks
      .pop()
      .unwrap()
      .config;
    assert_eq!(declared.file_contents, Some(format!("{REDACTED}\n")));
    let (proposed, diff) =
      declared_diff::<Stack>(declared, &current).unwrap();
    assert!(diff.is_none());
    assert_eq!(
      proposed.file_contents.as_deref(),
      Some(current.file_contents.as_str())
    );

    let current = BuildConfig {
      secret_args: String::from("  TOKEN = abc\n"),
      dockerfile: String::from("FROM alpine\nENV PASS=hunter2\n"),
      build_args: String::from("  VERSION = 1\n"),
      ..Default::default()
    };
    let toml = exported_without_write::<Build>("build", &current);
    assert!(
      toml.contains(&format!("secret_args = \"{REDACTED}\"")),
      "{toml}"
    );
    assert!(
      toml.contains(&format!("dockerfile = \"{REDACTED}\"")),
      "{toml}"
    );
    assert!(toml.contains("VERSION = 1"), "{toml}");
    assert!(!toml.contains("abc"), "{toml}");
    let declared = deserialize_resources_toml(&toml)
      .unwrap()
      .builds
      .pop()
      .unwrap()
      .config;
    let (proposed, diff) =
      declared_diff::<Build>(declared, &current).unwrap();
    assert!(diff.is_none());
    assert_eq!(
      proposed.secret_args.as_deref(),
      Some(current.secret_args.as_str())
    );
    assert_eq!(
      proposed.dockerfile.as_deref(),
      Some(current.dockerfile.as_str())
    );
  }

  fn toml(
    name: &str,
    address: &str,
  ) -> ResourceToml<PartialServerConfig> {
    ResourceToml {
      name: name.to_string(),
      description: String::new(),
      template: false,
      tags: Vec::new(),
      deploy: false,
      after: Vec::new(),
      config: PartialServerConfig {
        address: Some(address.to_string()),
        ..Default::default()
      },
    }
  }

  /// RunSync applies the minimized diff of an update, under the
  /// current id, and deletes by name.
  #[test]
  fn run_applies_the_diff_of_each_update() {
    let current = Server {
      id: String::from("s1"),
      name: String::from("prod"),
      config: ServerConfig {
        address: String::from("https://old:8120"),
        ..Default::default()
      },
      ..Default::default()
    };
    let deltas = ResourceDeltas::<Server> {
      changes: vec![
        ResourceChange::Create(toml("new", "https://new:8120")),
        ResourceChange::Update(Box::new(ResourceUpdate {
          current: current.clone(),
          proposed: toml("prod", "https://prod:8120"),
          diff: PartialServerConfig {
            address: Some(String::from("https://prod:8120")),
            ..Default::default()
          },
          update_description: false,
          update_template: false,
          update_tags: true,
        })),
      ],
      to_delete: vec![Server {
        name: String::from("gone"),
        ..Default::default()
      }],
    };
    let deltas = deltas.into_sync_deltas();
    assert_eq!(deltas.to_create.len(), 1);
    assert_eq!(deltas.to_create[0].name, "new");
    assert_eq!(deltas.to_update.len(), 1);
    let update = &deltas.to_update[0];
    assert_eq!(update.id, "s1");
    assert_eq!(update.resource.name, "prod");
    assert!(update.update_tags && !update.update_description);
    assert_eq!(
      update.resource.config.address.as_deref(),
      Some("https://prod:8120")
    );
    assert_eq!(deltas.to_delete, ["gone"]);
  }
}
