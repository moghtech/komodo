use std::collections::HashMap;

use komodo_client::entities::{
  ResourceTargetVariant,
  sync::{DiffData, ResourceDiff},
  tag::Tag,
  toml::ResourceToml,
};

use crate::resource::secrets;

use super::{
  ResourceSyncTrait,
  deltas::{
    ResourceChange, ResourceDeltas, ResourceUpdate, compute_deltas,
  },
};

#[allow(clippy::too_many_arguments)]
pub async fn push_updates_for_view<Resource: ResourceSyncTrait>(
  resources: Vec<ResourceToml<Resource::PartialConfig>>,
  delete: bool,
  match_resource_type: Option<ResourceTargetVariant>,
  match_resources: Option<&[String]>,
  id_to_tags: &HashMap<String, Tag>,
  match_tags: &[String],
  diffs: &mut Vec<ResourceDiff>,
) -> anyhow::Result<()> {
  // The same deltas RunSync applies, rendered.
  let ResourceDeltas { changes, to_delete } =
    compute_deltas::<Resource>(
      resources,
      delete,
      match_resource_type,
      match_resources,
      id_to_tags,
      match_tags,
    )
    .await?;

  for current in to_delete {
    diffs.push(ResourceDiff {
      target: Resource::resource_target(current.id.clone()),
      data: DiffData::Delete {
        current: super::toml::resource_to_toml::<Resource>(
          redacted::<Resource>(&current),
          false,
          vec![],
          id_to_tags,
        )?,
      },
    });
  }

  for change in changes {
    let diff = match change {
      ResourceChange::Create(proposed) => ResourceDiff {
        // resources to Create don't have ids yet.
        target: Resource::resource_target(String::new()),
        data: DiffData::Create {
          name: proposed.name.clone(),
          proposed: super::toml::resource_toml_to_toml_string::<
            Resource,
          >(redacted_toml::<Resource>(
            &proposed,
          ))?,
        },
      },
      ResourceChange::Update(update) => {
        let ResourceUpdate {
          current, proposed, ..
        } = *update;
        ResourceDiff {
          target: Resource::resource_target(current.id.clone()),
          data: DiffData::Update {
            proposed: super::toml::resource_toml_to_toml_string::<
              Resource,
            >(redacted_toml::<Resource>(
              &proposed,
            ))?,
            current: super::toml::resource_to_toml::<Resource>(
              redacted::<Resource>(&current),
              proposed.deploy,
              proposed.after,
              id_to_tags,
            )?,
          },
        }
      }
    };
    diffs.push(diff);
  }

  Ok(())
}

/// The pending view is stored on the sync,
/// and shows the secrets redacted.
fn redacted<R: ResourceSyncTrait>(
  resource: &komodo_client::entities::resource::Resource<
    R::Config,
    R::Info,
  >,
) -> komodo_client::entities::resource::Resource<R::Config, R::Info> {
  let mut resource = resource.clone();
  secrets::redact_config::<R>(&mut resource.config);
  resource
}

fn redacted_toml<R: ResourceSyncTrait>(
  resource: &ResourceToml<R::PartialConfig>,
) -> ResourceToml<R::PartialConfig> {
  let mut resource = resource.clone();
  secrets::redact_partial_config::<R>(&mut resource.config);
  resource
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    build::{Build, BuildConfig},
    resource::Resource,
  };

  use database::encryption::REDACTED;

  use super::*;

  /// The stored pending view quotes a Build's config with its secret
  /// args redacted like its webhook secret, on both sides of a diff.
  #[test]
  fn pending_view_redacts_the_secret_args() {
    let build = Resource::<BuildConfig, _> {
      config: BuildConfig {
        secret_args: String::from("TOKEN=hunter2"),
        webhook_secret: String::from("hook"),
        dockerfile: String::from("FROM alpine"),
        ..Default::default()
      },
      ..Default::default()
    };
    let current = redacted::<Build>(&build);
    assert_eq!(current.config.secret_args, REDACTED);
    assert_eq!(current.config.webhook_secret, REDACTED);
    assert_eq!(current.config.dockerfile, "FROM alpine");
    let proposed = ResourceToml {
      name: String::from("build"),
      description: String::new(),
      template: false,
      tags: Vec::new(),
      deploy: false,
      after: Vec::new(),
      config: build.config.clone().into(),
    };
    let proposed = redacted_toml::<Build>(&proposed);
    assert_eq!(
      proposed.config.secret_args.as_deref(),
      Some(REDACTED)
    );
  }
}
