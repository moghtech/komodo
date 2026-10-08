use std::str::FromStr;

use anyhow::{Context, anyhow};
use database::mungos::{
  by_id::{delete_one_by_id, update_one_by_id},
  mongodb::bson::{doc, oid::ObjectId},
};
use komodo_client::{
  api::write::{CreateTag, DeleteTag, RenameTag, UpdateTagColor},
  entities::{
    action::Action, alerter::Alerter, build::Build, builder::Builder,
    deployment::Deployment, permission::PermissionLevel,
    procedure::Procedure, repo::Repo, server::Server, stack::Stack,
    swarm::Swarm, sync::ResourceSync, tag::Tag, user::User,
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  config::core_config,
  helpers::{
    query::{get_tag, get_tag_check_owner},
    status::forbidden,
  },
  permission::list_resource_ids_for_user,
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
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    if core_config().disable_non_admin_create && !user.admin {
      return Err(
        anyhow!("Non admins cannot create tags")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    if ObjectId::from_str(&self.name).is_ok() {
      return Err(
        anyhow!("Tag name cannot be ObjectId")
          .status_code(StatusCode::BAD_REQUEST),
      );
    }

    let mut tag = Tag {
      id: Default::default(),
      name: self.name,
      color: self.color.unwrap_or_default(),
      owner: user.id.clone(),
    };

    tag.id = db_client()
      .tags
      .insert_one(&tag)
      .await
      .context("failed to create tag on db")?
      .inserted_id
      .as_object_id()
      .context("inserted_id is not ObjectId")?
      .to_string();

    Ok(tag)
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
    WriteArgs { user }: &WriteArgs,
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
      doc! { "$set": { "name": self.name } },
      None,
    )
    .await
    .context("failed to rename tag on db")?;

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
    WriteArgs { user }: &WriteArgs,
  ) -> mogh_error::Result<Tag> {
    let tag = get_tag_check_owner(&self.tag, user).await?;

    update_one_by_id(
      &db_client().tags,
      &tag.id,
      doc! { "$set": { "color": self.color.as_ref() } },
      None,
    )
    .await
    .context("failed to rename tag on db")?;

    Ok(get_tag(&self.tag).await?)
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
    WriteArgs { user }: &WriteArgs,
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
    )?;

    delete_one_by_id(&db_client().tags, &tag.id, None).await?;

    Ok(tag)
  }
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
  if [a, b, c, d, e, f, g, h, i, j, k]
    .into_iter()
    .any(|beyond| beyond)
  {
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
    None,
    None,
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
  Ok(total > writable.len() as u64)
}
