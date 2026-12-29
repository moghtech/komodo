//! The environments and Build secret args stored as the list of
//! pairs Core wrote before they became multiline strings (v1.13).

use database::mungos::{by_id::update_one_by_id, mongodb::bson::doc};
use komodo_client::entities::{
  build::Build, deployment::Deployment, repo::Repo,
  resource::Resource, stack::Stack,
};

use crate::resource::{self, KomodoResource};

/// Rewrites the environments (Deployments, Stacks, Repos) and Build
/// secret args still stored as a list of pairs
/// (`[{ variable, value }]`, the form before v1.13) as the multiline
/// strings they read as, so the encryption sweep, which seals these
/// string fields, covers them (a list would be reported as
/// malformed, and left in plaintext). Runs before
/// [crate::encryption::init]: reads the documents as stored, and
/// opens nothing.
pub async fn migrate_legacy_pair_lists() {
  tokio::join!(
    rewrite::<Deployment>("config.environment", |config| config
      .environment
      .clone()),
    rewrite::<Stack>("config.environment", |config| config
      .environment
      .clone()),
    rewrite::<Repo>("config.environment", |config| config
      .environment
      .clone()),
    rewrite::<Build>("config.secret_args", |config| config
      .secret_args
      .clone()),
  );
}

/// Writes the string form of `path` (as the typed config reads the
/// stored list) on every resource of the type storing a list there.
async fn rewrite<T: KomodoResource>(
  path: &'static str,
  string: fn(&T::Config) -> String,
) {
  let resource_type = T::resource_type();
  // Read as stored, not with the resource module's reads, which
  // open the encrypted config contents (none are encrypted yet
  // when this runs, and the keys aren't loaded).
  let resources = match resource::find_skipping_invalid::<
    T,
    Resource<T::Config, T::Info>,
  >(doc! { path: { "$type": "array" } }, None)
  .await
  {
    Ok(resources) => resources,
    Err(e) => {
      error!(
        "Failed to read the {resource_type}s with a {path} stored as a list of pairs | {e:#}"
      );
      return;
    }
  };
  let mut rewritten = 0;
  for resource in resources {
    match update_one_by_id(
      T::coll(),
      &resource.id,
      doc! { "$set": { path: string(&resource.config) } },
      None,
    )
    .await
    {
      Ok(_) => rewritten += 1,
      Err(e) => error!(
        "Failed to rewrite the {path} of {resource_type} {} ({}) as a string | {e:#}",
        resource.name, resource.id
      ),
    }
  }
  if rewritten > 0 {
    info!(
      "Rewrote the {path} of {rewritten} {resource_type}(s) from the list of pairs stored before v1.13 to the multiline string it reads as"
    );
  }
}
