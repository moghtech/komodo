use std::{collections::HashMap, str::FromStr};

use anyhow::anyhow;
use database::mungos::mongodb::bson::oid::ObjectId;
use komodo_client::entities::{
  ResourceTargetVariant,
  sync::ResourceSyncConfig,
  tag::Tag,
  toml::{ResourceToml, ResourcesToml},
};
use partial_derive2::PartialDiff as _;
use toml::ToToml;

use crate::resource::KomodoResource;

pub mod deltas;
pub mod deploy;
pub mod execute;
pub mod file;
pub mod mask;
pub mod remote;
pub mod replace_ids;
pub mod resources;
pub mod toml;
pub mod user_groups;
pub mod variables;
pub mod view;

#[derive(Default)]
pub struct SyncDeltas<T: Default> {
  pub to_create: Vec<ResourceToml<T>>,
  pub to_update: Vec<ToUpdateItem<T>>,
  pub to_delete: Vec<String>,
}

impl<T: Default> SyncDeltas<T> {
  pub fn no_changes(&self) -> bool {
    self.to_create.is_empty()
      && self.to_update.is_empty()
      && self.to_delete.is_empty()
  }

  /// Splits the creates / updates from the deletes.
  ///
  /// Deletes are executed in their own pass, after every resource type
  /// has been created / updated, and in reverse dependency order, so
  /// eg. a Deployment is deleted (destroying its container) before the
  /// Server it runs on. See `RunSync`.
  pub fn split(self) -> (SyncUpdates<T>, Vec<String>) {
    (
      SyncUpdates {
        to_create: self.to_create,
        to_update: self.to_update,
      },
      self.to_delete,
    )
  }
}

/// The create / update half of [SyncDeltas].
#[derive(Default)]
pub struct SyncUpdates<T: Default> {
  pub to_create: Vec<ResourceToml<T>>,
  pub to_update: Vec<ToUpdateItem<T>>,
}

pub struct ToUpdateItem<T: Default> {
  pub id: String,
  pub resource: ResourceToml<T>,
  pub update_description: bool,
  pub update_template: bool,
  pub update_tags: bool,
}

pub trait ResourceSyncTrait: ToToml + Sized {
  /// To exclude resource syncs with "file_contents" (they aren't compatible)
  fn include_resource(
    name: &String,
    _config: &Self::Config,
    match_resource_type: Option<ResourceTargetVariant>,
    match_resources: Option<&[String]>,
    resource_tags: &[String],
    id_to_tags: &HashMap<String, Tag>,
    match_tags: &[String],
  ) -> bool {
    include_resource_by_resource_type_and_name::<Self>(
      match_resource_type,
      match_resources,
      name,
    ) && include_resource_by_tags(
      resource_tags,
      id_to_tags,
      match_tags,
    )
  }

  /// To exclude resource syncs with "file_contents" (they aren't compatible)
  fn include_resource_partial(
    name: &String,
    _config: &Self::PartialConfig,
    match_resource_type: Option<ResourceTargetVariant>,
    match_resources: Option<&[String]>,
    resource_tags: &[String],
    id_to_tags: &HashMap<String, Tag>,
    match_tags: &[String],
  ) -> bool {
    include_resource_by_resource_type_and_name::<Self>(
      match_resource_type,
      match_resources,
      name,
    ) && include_resource_by_tags(
      resource_tags,
      id_to_tags,
      match_tags,
    )
  }

  // /// Apply any changes to incoming toml partial config
  // /// before it is diffed against existing config
  // fn validate_partial_config(_config: &mut Self::PartialConfig) {}

  /// Diffs the declared toml (partial) against the full existing config.
  /// Removes all fields from toml (partial) that haven't changed.
  fn get_diff(
    mut original: Self::Config,
    update: Self::PartialConfig,
  ) -> anyhow::Result<Self::ConfigDiff> {
    Self::replace_ids(&mut original);
    Ok(original.partial_diff(update))
  }

  /// Apply any changes to computed config diff
  /// before logging
  fn validate_diff(_diff: &mut Self::ConfigDiff) {}
}

/// Toml tags may be given as tag ids or names. Normalize to names
/// (unknown ids are left as is) so they compare equal to the
/// stored tags, otherwise the resource is diffed as changed forever.
pub fn normalize_tag_names(
  tags: &[String],
  id_to_tags: &HashMap<String, Tag>,
) -> Vec<String> {
  tags
    .iter()
    .map(|tag| match ObjectId::from_str(tag) {
      Ok(_) => id_to_tags
        .get(tag)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| tag.clone()),
      Err(_) => tag.clone(),
    })
    .collect()
}

pub fn include_resource_by_tags(
  resource_tags: &[String],
  id_to_tags: &HashMap<String, Tag>,
  match_tags: &[String],
) -> bool {
  let tag_names = resource_tags
    .iter()
    .filter_map(|resource_tag| {
      match ObjectId::from_str(resource_tag) {
        Ok(_) => id_to_tags.get(resource_tag).map(|tag| &tag.name),
        Err(_) => Some(resource_tag),
      }
    })
    .collect::<Vec<_>>();
  match_tags.iter().all(|tag| tag_names.contains(&tag))
}

pub fn include_resource_by_resource_type_and_name<
  T: KomodoResource,
>(
  resource_type: Option<ResourceTargetVariant>,
  resources: Option<&[String]>,
  name: &String,
) -> bool {
  match (resource_type, resources) {
    (Some(resource_type), Some(resources)) => {
      if T::resource_type() != resource_type {
        return false;
      }
      resources.contains(name)
    }
    (Some(resource_type), None) => {
      if T::resource_type() != resource_type {
        return false;
      }
      true
    }
    (None, Some(resources)) => resources.contains(name),
    (None, None) => true,
  }
}

/// How many declarations of what the Sync manages its files hold:
/// resources with `include_resources` (only those matching its
/// `match_tags` are read), Variables with `include_variables`, User
/// Groups with `include_user_groups`.
pub fn managed_declarations(
  config: &ResourceSyncConfig,
  resources: &ResourcesToml,
) -> usize {
  // Destructured whole, so a new resource type can't be left out.
  let ResourcesToml {
    servers,
    swarms,
    stacks,
    deployments,
    builds,
    repos,
    procedures,
    actions,
    alerters,
    builders,
    resource_syncs,
    user_groups,
    variables,
  } = resources;
  let mut count = 0;
  if config.include_resources {
    count += servers.len()
      + swarms.len()
      + stacks.len()
      + deployments.len()
      + builds.len()
      + repos.len()
      + procedures.len()
      + actions.len()
      + alerters.len()
      + builders.len()
      + resource_syncs.len();
  }
  if config.include_variables {
    count += variables.len();
  }
  if config.include_user_groups {
    count += user_groups.len();
  }
  count
}

/// Why the delete pass of a Sync is refused, if it is (K3-3): the
/// Sync deletes (`delete`, or `managed`) and its files declare nothing
/// it manages ([managed_declarations]), unless it sets
/// `allow_empty_delete`. Such a pass would delete everything the Sync
/// includes, destroying the containers of its Deployments and Stacks,
/// and the likely cause is files gone missing rather than an intent:
/// an empty file, a file renamed or moved away from the resource
/// path, an empty directory, or UI contents left empty. RunSync then
/// runs no deletes and logs this, and the pending view shows it as
/// its error. A webhook, schedule, Procedure, Action or `km` run goes
/// through the same RunSync.
pub fn empty_delete_refusal(
  config: &ResourceSyncConfig,
  resources: &ResourcesToml,
) -> Option<&'static str> {
  let deletes = config.managed || config.delete;
  (deletes
    && !config.allow_empty_delete
    && managed_declarations(config, resources) == 0)
    .then_some(EMPTY_DELETE_REFUSED)
}

const EMPTY_DELETE_REFUSED: &str = "The delete pass is refused: the \
  sync files declare nothing this Sync manages, so it would delete \
  every resource the Sync includes (and with 'include_variables' / \
  'include_user_groups', every Variable / User Group). An empty file, \
  a file renamed or moved away from the resource path, or an empty \
  directory reads as nothing declared: check the files. To let the \
  Sync delete everything it includes, set 'allow_empty_delete'.";

pub fn deserialize_resources_toml(
  toml_str: &str,
) -> anyhow::Result<ResourcesToml> {
  ::toml::from_str::<ResourcesToml>(&escape_between_triple_string(
    toml_str,
  ))
  // the error without this comes through with multiple lines (\n) and looks bad
  .map_err(|e| anyhow!("{e:#}"))
}

fn escape_between_triple_string(toml_str: &str) -> String {
  toml_str
    .split(r#"""""#)
    .enumerate()
    .map(|(i, section)| {
      // The odd entries are between triple string,
      // and the \ need to be escaped.
      if i % 2 == 0 {
        section.to_string()
      } else {
        section.replace(r#"\"#, r#"\\"#)
      }
    })
    .collect::<Vec<_>>()
    .join(r#"""""#)
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    server::PartialServerConfig, variable::Variable,
  };

  use super::*;

  fn server(name: &str) -> ResourceToml<PartialServerConfig> {
    ResourceToml {
      name: name.to_string(),
      description: String::new(),
      template: false,
      tags: Vec::new(),
      deploy: false,
      after: Vec::new(),
      config: Default::default(),
    }
  }

  fn variable(name: &str) -> Variable {
    Variable {
      name: name.to_string(),
      ..Default::default()
    }
  }

  /// A Sync which deletes refuses its delete pass over files which
  /// declare nothing it manages, unless it allows that: the same
  /// RunSync of a webhook, schedule, Procedure or `km`.
  #[test]
  fn files_declaring_nothing_refuse_the_delete_pass() {
    let config = |configure: fn(&mut ResourceSyncConfig)| {
      let mut config = ResourceSyncConfig::default();
      configure(&mut config);
      config
    };
    let nothing = ResourcesToml::default();
    let servers = ResourcesToml {
      servers: vec![server("prod")],
      ..Default::default()
    };
    let variables = ResourcesToml {
      variables: vec![variable("TOKEN")],
      ..Default::default()
    };

    // Without deletes nothing is at stake.
    assert_eq!(empty_delete_refusal(&config(|_| {}), &nothing), None);
    for deletes in
      [config(|c| c.delete = true), config(|c| c.managed = true)]
    {
      assert!(empty_delete_refusal(&deletes, &nothing).is_some());
      assert_eq!(empty_delete_refusal(&deletes, &servers), None);
      // Variables only count when the Sync manages them.
      assert!(empty_delete_refusal(&deletes, &variables).is_some());
    }
    let variables_only = config(|c| {
      c.delete = true;
      c.include_resources = false;
      c.include_variables = true;
    });
    assert_eq!(
      empty_delete_refusal(&variables_only, &variables),
      None
    );
    assert!(
      empty_delete_refusal(&variables_only, &servers).is_some()
    );
    let allowed = config(|c| {
      c.delete = true;
      c.allow_empty_delete = true;
    });
    assert_eq!(empty_delete_refusal(&allowed, &nothing), None);
  }
}
