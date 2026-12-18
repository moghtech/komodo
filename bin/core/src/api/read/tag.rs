use std::str::FromStr as _;

use database::mongo_indexed::{Document, doc};
use database::mungos::{
  find::find_collect,
  mongodb::{bson::oid::ObjectId, options::FindOptions},
};
use komodo_client::{
  api::read::{GetTag, ListTags},
  entities::tag::Tag,
};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    query::{
      check_user_query, get_tag, user_query_error,
      user_query_max_time,
    },
    status::not_found,
  },
  permission::readable_tag_object_ids_for_user,
  state::db_client,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetTag {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Tag> {
    let tag = get_tag(&self.tag).await?;
    if user.admin || (!user.id.is_empty() && tag.owner == user.id) {
      return Ok(tag);
    }
    if let Ok(tag_oid) = ObjectId::from_str(&tag.id) {
      let readable = readable_tag_object_ids_for_user(user).await?;
      if readable.binary_search(&tag_oid).is_ok() {
        return Ok(tag);
      }
    }
    Err(
      not_found(format!("no tag found matching {}", self.tag)).into(),
    )
  }
}

impl Resolve<ReadArgs> for ListTags {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<Tag>> {
    let filter = if user.admin {
      self.query
    } else {
      if let Some(query) = &self.query {
        check_user_query(query)?;
      }
      let tag_ids = readable_tag_object_ids_for_user(user).await?;
      let Some(filter) = build_non_admin_tag_filter(
        &user.id,
        tag_ids.as_slice(),
        self.query,
      ) else {
        return Ok(vec![]);
      };
      Some(filter)
    };
    let res = find_collect(
      &db_client().tags,
      filter,
      FindOptions::builder()
        .sort(doc! { "name": 1 })
        .max_time(user_query_max_time(user))
        .build(),
    )
    .await
    .map_err(|e| user_query_error(e, "failed to get tags from db"))?;
    Ok(res)
  }
}

/// Builds the MongoDB filter for a non-admin's `ListTags` request:
/// visible tags are those used on readable resources (`tag_ids`) or
/// owned by `user_id`, intersected via `$and` with any caller `query`
/// so caller predicates (including `_id`) are preserved.
/// Returns `None` when the user can see no tags at all.
fn build_non_admin_tag_filter(
  user_id: &str,
  tag_ids: &[ObjectId],
  query: Option<Document>,
) -> Option<Document> {
  let visible = match (tag_ids.is_empty(), user_id.is_empty()) {
    (true, true) => return None,
    (true, false) => doc! { "owner": user_id },
    (false, true) => doc! { "_id": { "$in": tag_ids.to_vec() } },
    (false, false) => doc! {
      "$or": [
        { "_id": { "$in": tag_ids.to_vec() } },
        { "owner": user_id },
      ]
    },
  };
  Some(match query {
    Some(query) if !query.is_empty() => {
      doc! { "$and": [visible, query] }
    }
    _ => visible,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn non_admin_tag_filter_includes_owned_object_ids_and_preserves_query()
   {
    let id = ObjectId::from_str("6630f0c2a1b2c3d4e5f60718").unwrap();
    let other_id =
      ObjectId::from_str("6630f0c2a1b2c3d4e5f60719").unwrap();

    // No readable tags and no user id -> short-circuit None.
    assert!(build_non_admin_tag_filter("", &[], None).is_none());

    // No readable tags on resources, but user still sees owned tags.
    assert_eq!(
      build_non_admin_tag_filter("user-1", &[], None),
      Some(doc! { "owner": "user-1" })
    );

    // Readable ObjectIds + owned tags combined with caller's _id query via $and.
    let caller_query = doc! { "_id": other_id, "name": "prod" };
    assert_eq!(
      build_non_admin_tag_filter(
        "user-1",
        &[id],
        Some(caller_query.clone()),
      ),
      Some(doc! {
        "$and": [
          {
            "$or": [
              { "_id": { "$in": [id] } },
              { "owner": "user-1" },
            ]
          },
          caller_query,
        ]
      })
    );

    // Empty caller query does not wrap in $and.
    assert_eq!(
      build_non_admin_tag_filter("user-1", &[id], Some(doc! {})),
      Some(doc! {
        "$or": [
          { "_id": { "$in": [id] } },
          { "owner": "user-1" },
        ]
      })
    );
  }
}
