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
