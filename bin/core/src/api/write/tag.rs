use std::str::FromStr;

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::{delete_one_by_id, update_one_by_id},
  mongodb::{
    Collection,
    bson::{Document, doc, oid::ObjectId},
  },
};
use komodo_client::{
  api::write::{CreateTag, DeleteTag, RenameTag, UpdateTagColor},
  entities::{
    action::Action, alerter::Alerter, build::Build, builder::Builder,
    deployment::Deployment, onboarding_key::OnboardingKey,
    permission::PermissionLevel, procedure::Procedure, repo::Repo,
    server::Server, stack::Stack, swarm::Swarm, sync::ResourceSync,
    tag::Tag, user::User,
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  helpers::{
    query::{create_tag, get_tag, get_tag_check_owner},
    status::{conflict_on_duplicate, forbidden},
  },
  permission::{
    invalidate_readable_tags_cache, list_resource_ids_for_user,
  },
  resource::{self, KomodoResource},
  state::db_client,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateTag {
  #[instrument(
    "CreateTag",
    skip_all,
    fields(
      operator = user.id,
      tag = self.name,
      color = format!("{:?}", self.color),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    Ok(create_tag(self.name, self.color, user).await?)
  }
}

impl Resolve<WriteArgs> for RenameTag {
  #[instrument(
    "RenameTag",
    skip_all,
    fields(
      operator = user.id,
      tag = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    if ObjectId::from_str(&self.name).is_ok() {
      return Err(
        anyhow!("Tag name cannot be ObjectId")
          .status_code(StatusCode::BAD_REQUEST),
      );
    }

    let tag = get_tag_check_owner(&self.id, user).await?;
    check_tag_use(&tag, user).await?;

    update_one_by_id(
      &db_client().tags,
      &tag.id,
      doc! { "$set": { "name": &self.name } },
      None,
    )
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!("Tag '{}' already exists", self.name)
      })
    })
    .context("failed to rename tag on db")?;

    let keys = &db_client().onboarding_keys;
    rename_tag_in_onboarding_keys(keys, &tag.name, &self.name)
      .await
      .context(
        "Renamed the tag, but failed to rename it in the Onboarding Keys' tags",
      )?;

    Ok(get_tag(&tag.id).await?)
  }
}

impl Resolve<WriteArgs> for UpdateTagColor {
  #[instrument(
    "UpdateTagColor",
    skip_all,
    fields(
      operator = user.id,
      tag = self.tag,
      color = format!("{:?}", self.color),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    let tag = get_tag_check_owner(&self.tag, user).await?;

    update_one_by_id(
      &db_client().tags,
      &tag.id,
      doc! { "$set": { "color": self.color.as_ref() } },
      None,
    )
    .await
    .context("failed to update tag color on db")?;

    // By the id checked above, not the name again.
    Ok(get_tag(&tag.id).await?)
  }
}

impl Resolve<WriteArgs> for DeleteTag {
  #[instrument(
    "DeleteTag",
    skip_all,
    fields(
      operator = user.id,
      tag_id = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    let tag = get_tag_check_owner(&self.id, user).await?;
    check_tag_use(&tag, user).await?;

    // By the found tag's id: the request may name it instead.
    tokio::try_join!(
      resource::remove_tag_from_all::<Swarm>(&tag.id),
      resource::remove_tag_from_all::<Server>(&tag.id),
      resource::remove_tag_from_all::<Stack>(&tag.id),
      resource::remove_tag_from_all::<Deployment>(&tag.id),
      resource::remove_tag_from_all::<Build>(&tag.id),
      resource::remove_tag_from_all::<Repo>(&tag.id),
      resource::remove_tag_from_all::<Procedure>(&tag.id),
      resource::remove_tag_from_all::<Action>(&tag.id),
      resource::remove_tag_from_all::<ResourceSync>(&tag.id),
      resource::remove_tag_from_all::<Builder>(&tag.id),
      resource::remove_tag_from_all::<Alerter>(&tag.id),
      remove_tag_from_onboarding_keys(
        &db_client().onboarding_keys,
        &tag
      ),
    )?;

    delete_one_by_id(&db_client().tags, &tag.id, None).await?;
    invalidate_readable_tags_cache();

    Ok(tag)
  }
}

/// Onboarding Keys hold their `tags` by name (resources hold tag ids,
/// which a rename leaves valid), and a Server's onboarding resolves
/// them by name, creating a tag it doesn't find. So a renamed tag is
/// renamed in them too ([onboarding_key_tag_rename]), and a deleted
/// one pulled from them ([onboarding_key_tag_removal]): the next
/// onboarding with the key neither recreates the old tag nor tags
/// the Server with a stale name. Storing ids, as resources do, is
/// the later shape.
async fn rename_tag_in_onboarding_keys(
  keys: &Collection<OnboardingKey>,
  old: &str,
  new: &str,
) -> anyhow::Result<()> {
  let (filter, update, array_filter) =
    onboarding_key_tag_rename(old, new);
  keys
    .update_many(filter, update)
    .array_filters([array_filter])
    .await
    .context("Failed to rename the tag in the Onboarding Keys")?;
  Ok(())
}

/// See [rename_tag_in_onboarding_keys].
async fn remove_tag_from_onboarding_keys(
  keys: &Collection<OnboardingKey>,
  tag: &Tag,
) -> anyhow::Result<()> {
  let (filter, update) =
    onboarding_key_tag_removal(&tag.name, &tag.id);
  keys
    .update_many(filter, update)
    .await
    .context("Failed to remove the tag from the Onboarding Keys")?;
  Ok(())
}

/// The filter, update and array filter renaming every `old` entry
/// of an Onboarding Key's `tags` to `new`.
fn onboarding_key_tag_rename(
  old: &str,
  new: &str,
) -> (Document, Document, Document) {
  (
    doc! { "tags": old },
    doc! { "$set": { "tags.$[tag]": new } },
    doc! { "tag": old },
  )
}

/// The filter and update pulling the tag from Onboarding Keys'
/// `tags`: by name, as they are stored, and by id too, which nothing
/// stores but would name the deleted tag all the same.
fn onboarding_key_tag_removal(
  name: &str,
  id: &str,
) -> (Document, Document) {
  let names = || vec![name, id];
  (
    doc! { "tags": { "$in": names() } },
    doc! { "$pull": { "tags": { "$in": names() } } },
  )
}

/// A non admin owner may rename or delete a tag only when they can
/// write every resource it's on. Otherwise renaming or deleting it
/// changes resources they can't write, and what matches on the tag
/// (Alerter filters, Resource Sync `match_tags`) stops matching.
async fn check_tag_use(tag: &Tag, user: &User) -> anyhow::Result<()> {
  if user.admin {
    return Ok(());
  }
  let id = tag.id.as_str();
  let beyond_write = tokio::try_join!(
    tagged_beyond_write::<Swarm>(id, user),
    tagged_beyond_write::<Server>(id, user),
    tagged_beyond_write::<Stack>(id, user),
    tagged_beyond_write::<Deployment>(id, user),
    tagged_beyond_write::<Build>(id, user),
    tagged_beyond_write::<Repo>(id, user),
    tagged_beyond_write::<Procedure>(id, user),
    tagged_beyond_write::<Action>(id, user),
    tagged_beyond_write::<ResourceSync>(id, user),
    tagged_beyond_write::<Builder>(id, user),
    tagged_beyond_write::<Alerter>(id, user),
  )?;
  let (a, b, c, d, e, f, g, h, i, j, k) = beyond_write;
  tag_use_allowed([a, b, c, d, e, f, g, h, i, j, k])
}

/// The rule of [check_tag_use] for a non admin owner, given for each
/// resource type whether the tag is on a resource of it they can't
/// write ([beyond_write]): refused (`403`) when it is on any.
fn tag_use_allowed(
  beyond_write: impl IntoIterator<Item = bool>,
) -> anyhow::Result<()> {
  if beyond_write.into_iter().any(|beyond| beyond) {
    return Err(forbidden(
      "The tag is on resources you can't write. Only an admin can rename or delete it.",
    ));
  }
  Ok(())
}

/// Whether the tag is on any resource of type `T`
/// which the user can't write.
async fn tagged_beyond_write<T: KomodoResource>(
  tag_id: &str,
  user: &User,
) -> anyhow::Result<bool> {
  let tagged = doc! { "tags": tag_id };
  let Some(writable) = list_resource_ids_for_user::<T>(
    Some(tagged.clone()),
    user,
    PermissionLevel::Write.into(),
  )
  .await?
  else {
    // Write on every resource of the type.
    return Ok(false);
  };
  let total = T::coll()
    .count_documents(tagged)
    .await
    .context("Failed to count the tagged resources")?;
  Ok(beyond_write(total, writable.len()))
}

/// Whether a tag on `total` resources of a type is on one the user
/// can't write, `writable` being how many of them they can write.
fn beyond_write(total: u64, writable: usize) -> bool {
  total > writable as u64
}

#[cfg(test)]
mod tests {
  use mogh_error::StatusCode;

  use crate::helpers::status::marked_status;

  use super::*;

  /// K2-10: a non admin owner renames / deletes a tag only when they
  /// can write every resource it is on, of every type.
  #[test]
  fn tags_on_resources_beyond_write_are_refused() {
    // Write on every tagged one (or none tagged).
    assert!(!beyond_write(0, 0));
    assert!(!beyond_write(3, 3));
    // One tagged resource they can't write.
    assert!(beyond_write(3, 2));
    assert!(beyond_write(1, 0));

    tag_use_allowed([false; 11]).unwrap();
    let mut types = [false; 11];
    types[7] = true;
    let e = tag_use_allowed(types).unwrap_err();
    assert_eq!(marked_status(e.into()).status, StatusCode::FORBIDDEN);
  }

  /// K9-2: Onboarding Keys hold tag names, so RenameTag renames the
  /// name in them (every entry of it, nothing else) and DeleteTag
  /// pulls it (by name, and by id).
  #[test]
  fn onboarding_keys_follow_renamed_and_deleted_tags() {
    let (filter, update, array_filter) =
      onboarding_key_tag_rename("prod", "production");
    assert_eq!(filter, doc! { "tags": "prod" });
    assert_eq!(
      update,
      doc! { "$set": { "tags.$[tag]": "production" } }
    );
    assert_eq!(array_filter, doc! { "tag": "prod" });

    let (filter, update) =
      onboarding_key_tag_removal("prod", "6630f0c2a1b2c3d4e5f60718");
    assert_eq!(
      filter,
      doc! { "tags": { "$in": ["prod", "6630f0c2a1b2c3d4e5f60718"] } }
    );
    assert_eq!(
      update,
      doc! { "$pull": {
        "tags": { "$in": ["prod", "6630f0c2a1b2c3d4e5f60718"] }
      } }
    );
  }

  /// K9-2 on a real MongoDB: the rename reaches every entry of the
  /// name in every key and nothing else; the removal pulls the name
  /// (and the id) and leaves the other tags.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn onboarding_keys_follow_renamed_and_deleted_tags_on_mongodb()
   {
    let db =
      crate::helpers::index_use::live_database("onboarding_key_tags")
        .await;
    let keys = db.collection::<OnboardingKey>("OnboardingKey");
    let raw = keys.clone_with_type::<Document>();
    raw
      .insert_many([
        doc! { "public_key": "a", "tags": ["prod", "eu", "prod"] },
        doc! { "public_key": "b", "tags": ["eu"] },
        doc! { "public_key": "c", "tags": [] },
      ])
      .await
      .unwrap();
    let tags = async |public_key: &str| {
      raw
        .find_one(doc! { "public_key": public_key })
        .await
        .unwrap()
        .unwrap()
        .get_array("tags")
        .unwrap()
        .iter()
        .map(|tag| tag.as_str().unwrap().to_string())
        .collect::<Vec<_>>()
    };
    rename_tag_in_onboarding_keys(&keys, "prod", "production")
      .await
      .unwrap();
    assert_eq!(tags("a").await, ["production", "eu", "production"]);
    assert_eq!(tags("b").await, ["eu"]);
    assert!(tags("c").await.is_empty());

    let eu = Tag {
      id: String::from("6630f0c2a1b2c3d4e5f60718"),
      name: String::from("eu"),
      owner: String::new(),
      color: Default::default(),
    };
    raw
      .update_one(
        doc! { "public_key": "c" },
        doc! { "$set": { "tags": [&eu.id, "us"] } },
      )
      .await
      .unwrap();
    remove_tag_from_onboarding_keys(&keys, &eu).await.unwrap();
    assert_eq!(tags("a").await, ["production", "production"]);
    assert!(tags("b").await.is_empty());
    assert_eq!(tags("c").await, ["us"]);
  }
}
