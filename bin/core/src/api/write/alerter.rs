use komodo_client::{
  api::write::*,
  entities::{
    alerter::Alerter, permission::PermissionLevel, update::Update,
  },
};
use mogh_resolver::Resolve;

use crate::{permission::get_check_permissions, resource};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateAlerter {
  #[instrument(
    "CreateAlerter",
    skip_all,
    fields(
      operator = user.id,
      alerter = self.name,
      config = resource::secrets::redacted_partial_json::<Alerter>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Alerter> {
    resource::create::<Alerter>(&self.name, self.config, None, user)
      .await
  }
}

impl Resolve<WriteArgs> for CopyAlerter {
  #[instrument(
    "CopyAlerter",
    skip_all,
    fields(
      operator = user.id,
      alerter = self.name,
      copy_alerter = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Alerter> {
    let mut source = get_check_permissions::<Alerter>(
      &self.id,
      user,
      PermissionLevel::Write.into(),
    )
    .await?;
    // The secrets are copied if the user can write to the source,
    // otherwise they are redacted (and cleared on create).
    resource::secrets::open_or_redact_for_user::<Alerter>(
      &mut source,
      user,
    )
    .await?;
    let Alerter { config, .. } = source;
    resource::create::<Alerter>(&self.name, config.into(), None, user)
      .await
  }
}

impl Resolve<WriteArgs> for DeleteAlerter {
  #[instrument(
    "DeleteAlerter",
    skip_all,
    fields(
      operator = user.id,
      alerter = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Alerter> {
    Ok(resource::delete::<Alerter>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateAlerter {
  #[instrument(
    "UpdateAlerter",
    skip_all,
    fields(
      operator = user.id,
      alerter = self.id,
      update = resource::secrets::redacted_partial_json::<Alerter>(
        &self.config
      )
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Alerter> {
    Ok(
      resource::update::<Alerter>(&self.id, self.config, user)
        .await?,
    )
  }
}

impl Resolve<WriteArgs> for RenameAlerter {
  #[instrument(
    "RenameAlerter",
    skip_all,
    fields(
      operator = user.id,
      alerter = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(resource::rename::<Alerter>(&self.id, &self.name, user).await?)
  }
}
