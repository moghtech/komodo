use database::mongo_indexed::doc;
use database::mungos::{
  find::find_collect, mongodb::options::FindOptions,
};
use komodo_client::{
  api::read::{GetTag, ListTags},
  entities::tag::Tag,
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::{
    check_user_query, get_tag, user_query_error, user_query_max_time,
  },
  state::db_client,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetTag {
  async fn resolve(self, _: &ReadArgs) -> mogh_error::Result<Tag> {
    Ok(get_tag(&self.tag).await?)
  }
}

impl Resolve<ReadArgs> for ListTags {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<Tag>> {
    if !user.admin
      && let Some(query) = &self.query
    {
      check_user_query(query)?;
    }
    let res = find_collect(
      &db_client().tags,
      self.query,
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
