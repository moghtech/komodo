use std::str::FromStr;

use bson::{Document, doc, oid::ObjectId};
use clap::ValueEnum;
use derive_builder::Builder;
use derive_default_builder::DefaultBuilder;
use serde::{Deserialize, Serialize};
use strum::Display;
use typeshare::typeshare;

use crate::{
  deserializers::string_list_deserializer,
  entities::{I64, MongoId},
};

use super::{
  ResourceTargetVariant, permission::PermissionLevelAndSpecifics,
};

/// Generates a utoipa schema type for a type alias of a generic type,
/// eg. `Stack = Resource<StackConfig, StackInfo>`.
///
/// Utoipa's default handling resolves alias schema names at runtime using
/// [`std::any::type_name`], which erases aliases and strips generics. All
/// aliases of the same generic type therefore collapse into a single
/// wrongly-named component (eg. `Resource`), with one arbitrary winner.
/// The generated type pins the component name to the alias name, delegates
/// the schema content to the alias itself (which composes generics
/// correctly), and registers the generic argument schemas, which utoipa's
/// derived `schemas()` skips.
#[cfg(feature = "utoipa")]
macro_rules! alias_schema {
  ($name:ident, $alias_name:literal, $target:ty $(, deps: [$($dep:ty),* $(,)?])?) => {
    #[doc = concat!("utoipa schema for [", $alias_name, "], with the correct component name and generics.")]
    pub struct $name;

    impl utoipa::PartialSchema for $name {
      fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>
      {
        <$target as utoipa::PartialSchema>::schema()
      }
    }

    impl utoipa::ToSchema for $name {
      fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed($alias_name)
      }
      fn schemas(
        schemas: &mut Vec<(
          String,
          utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
        )>,
      ) {
        $($(
          schemas.push((
            <$dep as utoipa::ToSchema>::name().to_string(),
            <$dep as utoipa::PartialSchema>::schema(),
          ));
          <$dep as utoipa::ToSchema>::schemas(schemas);
        )*)?
        <$target as utoipa::ToSchema>::schemas(schemas);
      }
    }
  };
}

#[cfg(feature = "utoipa")]
pub(crate) use alias_schema;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, Builder)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Resource<Config, Info: Default = ()>
where
  Config: Default,
{
  /// The Mongo ID of the resource.
  /// This field is de/serialized from/to JSON as
  /// `{ "_id": { "$oid": "..." }, ...(rest of serialized Resource<T>) }`
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  #[builder(setter(skip))]
  #[cfg_attr(feature = "utoipa", schema(value_type = crate::entities::MongoIdObj))]
  pub id: MongoId,

  /// The resource name.
  /// This is guaranteed unique among others of the same resource type.
  pub name: String,

  /// A description for the resource
  #[serde(default)]
  #[builder(default)]
  pub description: String,

  /// Mark resource as a template
  #[serde(default)]
  #[builder(default)]
  pub template: bool,

  /// Tag Ids
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[builder(default)]
  pub tags: Vec<String>,

  /// Resource-specific information (not user configurable).
  #[serde(default)]
  #[builder(setter(skip))]
  pub info: Info,

  /// Resource-specific configuration.
  #[serde(default)]
  #[builder(default)]
  pub config: Config,

  /// Set a base permission level that all users will have on the
  /// resource.
  #[serde(default)]
  #[builder(default)]
  pub base_permission: PermissionLevelAndSpecifics,

  /// When description last updated
  #[serde(default)]
  #[builder(setter(skip))]
  pub updated_at: I64,
}

impl<C: Default, I: Default> Default for Resource<C, I> {
  fn default() -> Self {
    Self {
      id: String::new(),
      name: String::from("temp-resource"),
      description: String::new(),
      template: Default::default(),
      tags: Vec::new(),
      info: I::default(),
      config: C::default(),
      base_permission: Default::default(),
      updated_at: 0,
    }
  }
}

#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResourceListItem<Info> {
  /// The resource id
  pub id: String,
  /// The resource type, ie `Server` or `Deployment`
  #[serde(rename = "type")]
  pub resource_type: ResourceTargetVariant,
  /// The resource name
  pub name: String,
  /// Whether resource is a template
  pub template: bool,
  /// Tag Ids
  pub tags: Vec<String>,
  /// Resource specific info
  pub info: Info,
}

/// Passing empty Vec is the same as not filtering by that field
#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Default, DefaultBuilder,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResourceQuery<T: Default> {
  /// List of search terms. Names must contain
  /// all terms to match.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  pub terms: Vec<String>,
  /// The resources to return, each given by its exact name or its
  /// id: a resource matches when its name or its id is in the list.
  #[serde(default, deserialize_with = "string_list_deserializer")]
  pub names: Vec<String>,
  /// Pass Vec of tag ids or tag names
  #[serde(default, deserialize_with = "string_list_deserializer")]
  pub tags: Vec<String>,
  /// 'All' or 'Any'
  #[serde(default)]
  pub tag_behavior: TagQueryBehavior,
  #[serde(default)]
  pub templates: TemplatesQueryBehavior,
  #[serde(default)]
  pub specific: T,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  Serialize,
  Deserialize,
  ValueEnum,
  Display,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
// Only strum serializes lowercase for clap compat.
#[strum(serialize_all = "lowercase")]
pub enum TemplatesQueryBehavior {
  /// Include templates in results. Default.
  #[default]
  Include,
  /// Exclude templates from results.
  Exclude,
  /// Results *only* includes templates.
  Only,
}

#[typeshare]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum TagQueryBehavior {
  /// Returns resources which have strictly all the tags
  #[default]
  All,
  /// Returns resources which have one or more of the tags
  Any,
}

pub trait AddFilters {
  fn add_filters(&self, _filters: &mut Document) {}
}

impl AddFilters for () {}

impl<T: AddFilters + Default> AddFilters for ResourceQuery<T> {
  fn add_filters(&self, filters: &mut Document) {
    // Name queries using $and doc array.
    let mut name_queries = Vec::<Document>::new();

    // Each entry selects a resource by its id or its name (an entry
    // which looks like an id may still be a name), so a list mixing
    // ids and names matches the resources of both. Inside the `$and`:
    // the top level `$or` is the one of the tags.
    if !self.names.is_empty() {
      let ids = object_ids(&self.names);
      if ids.is_empty() {
        name_queries.push(doc! { "name": { "$in": &self.names } });
      } else {
        name_queries.push(doc! {
          "$or": [
            { "_id": { "$in": ids } },
            { "name": { "$in": &self.names } },
          ]
        });
      }
    }

    for term in &self.terms {
      if term.is_empty() {
        continue;
      }
      name_queries.push(doc! {
        "name": {
          "$regex": regex::escape(term),
          "$options": "i"
        },
      });
    }

    if !name_queries.is_empty() {
      filters.insert("$and", name_queries);
    }

    // Template query
    match self.templates {
      TemplatesQueryBehavior::Exclude => {
        filters.insert("template", doc! { "$ne": true });
      }
      TemplatesQueryBehavior::Only => {
        filters.insert("template", true);
      }
      TemplatesQueryBehavior::Include => {
        // No query on template field necessary
      }
    };

    // Tag queries maybe using $or doc array
    if !self.tags.is_empty() {
      match self.tag_behavior {
        TagQueryBehavior::All => {
          filters.insert("tags", doc! { "$all": &self.tags });
        }
        TagQueryBehavior::Any => {
          let ors = self
            .tags
            .iter()
            .map(|tag| doc! { "tags": tag })
            .collect::<Vec<_>>();
          filters.insert("$or", ors);
        }
      }
    }

    self.specific.add_filters(filters);
  }
}

/// The entries which are object ids.
fn object_ids(names_or_ids: &[String]) -> Vec<ObjectId> {
  names_or_ids
    .iter()
    .filter_map(|name| ObjectId::from_str(name).ok())
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn filters(query: ResourceQuery<()>) -> Document {
    let mut filters = Document::new();
    query.add_filters(&mut filters);
    filters
  }

  /// A list mixing an id and a name selects both resources, rather
  /// than only one whose id and name are both listed.
  #[test]
  fn names_match_by_id_or_name() {
    let id = ObjectId::new();
    let names = vec![id.to_hex(), String::from("server-b")];
    assert_eq!(
      filters(ResourceQuery {
        names: names.clone(),
        ..Default::default()
      }),
      doc! {
        "$and": [{
          "$or": [
            { "_id": { "$in": [id] } },
            { "name": { "$in": &names } },
          ]
        }]
      }
    );
    // Names only.
    assert_eq!(
      filters(ResourceQuery {
        names: vec![String::from("a"), String::from("b")],
        terms: vec![String::from("x")],
        ..Default::default()
      }),
      doc! {
        "$and": [
          { "name": { "$in": ["a", "b"] } },
          { "name": { "$regex": "x", "$options": "i" } },
        ]
      }
    );
    // The tags `Any` filter keeps its top level `$or`.
    let filters = filters(ResourceQuery {
      names: vec![id.to_hex()],
      tags: vec![String::from("t1"), String::from("t2")],
      tag_behavior: TagQueryBehavior::Any,
      ..Default::default()
    });
    assert_eq!(
      filters.get_array("$or").unwrap().len(),
      2,
      "{filters:?}"
    );
    assert!(filters.get("_id").is_none(), "{filters:?}");
  }
}
