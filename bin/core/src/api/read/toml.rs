use anyhow::Context;
use komodo_client::api::read::{
  ExportAllResourcesToToml, ExportAllResourcesToTomlResponse,
  ExportResourcesToToml, ExportResourcesToTomlResponse,
};
use mogh_resolver::Resolve;

use crate::resource::toml_export::{
  ExportSecrets, export_all_resources, export_resources_toml_string,
  serialize_resources_toml,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for ExportAllResourcesToToml {
  async fn resolve(
    self,
    args: &ReadArgs,
  ) -> mogh_error::Result<ExportAllResourcesToTomlResponse> {
    let resources =
      export_all_resources(self, &args.user, ExportSecrets::ForUser)
        .await?;
    let toml = serialize_resources_toml(resources)
      .context("failed to serialize resources to toml")?;
    Ok(ExportAllResourcesToTomlResponse { toml })
  }
}

impl Resolve<ReadArgs> for ExportResourcesToToml {
  async fn resolve(
    self,
    args: &ReadArgs,
  ) -> mogh_error::Result<ExportResourcesToTomlResponse> {
    let toml = export_resources_toml_string(
      self,
      &args.user,
      ExportSecrets::ForUser,
    )
    .await?;
    Ok(ExportResourcesToTomlResponse { toml })
  }
}
