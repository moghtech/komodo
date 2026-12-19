use database::encryption::FieldId;
use database::mungos::mongodb::Collection;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant,
  action::Action,
  alerter::{
    Alerter, AlerterConfig, AlerterConfigDiff, AlerterEndpoint,
    AlerterListItem, AlerterListItemInfo, AlerterQuerySpecifics,
    CustomAlerterEndpoint, DiscordAlerterEndpoint,
    NtfyAlerterEndpoint, PartialAlerterConfig,
    PushoverAlerterEndpoint, SlackAlerterEndpoint,
  },
  build::Build,
  builder::Builder,
  deployment::Deployment,
  permission::{PermissionLevel, PermissionLevelAndSpecifics},
  procedure::Procedure,
  repo::Repo,
  resource::Resource,
  server::Server,
  stack::Stack,
  swarm::Swarm,
  sync::ResourceSync,
  update::Update,
  user::User,
};

use crate::{encryption::ALERTER_ENDPOINT_URL, state::db_client};

use super::get_check_permissions;

impl super::KomodoResource for Alerter {
  type Config = AlerterConfig;
  type PartialConfig = PartialAlerterConfig;
  type ConfigDiff = AlerterConfigDiff;
  type Info = ();
  type ListItem = AlerterListItem;
  type QuerySpecifics = AlerterQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Alerter
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Alerter(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(ALERTER_ENDPOINT_URL, endpoint_url(&mut config.endpoint))]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .endpoint
      .iter_mut()
      .map(|endpoint| (ALERTER_ENDPOINT_URL, endpoint_url(endpoint)))
      .collect()
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().alerters
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.alerters
  }

  async fn to_list_item(
    alerter: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    AlerterListItem {
      name: alerter.name,
      id: alerter.id,
      template: alerter.template,
      tags: alerter.tags,
      resource_type: ResourceTargetVariant::Alerter,
      info: AlerterListItemInfo {
        endpoint_type: alerter.config.endpoint.into(),
        enabled: alerter.config.enabled,
      },
    }
  }

  async fn busy(_id: &String) -> anyhow::Result<bool> {
    Ok(false)
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateAlerter
  }

  fn user_can_create(user: &User) -> bool {
    user.admin
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_create(
    _created: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateAlerter
  }

  async fn validate_update_config(
    _id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await
  }

  async fn post_update(
    _updated: &Self,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameAlerter
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteAlerter
  }

  async fn pre_delete(
    _resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    // The alerts already queued are still sent,
    // then the queue's task ends.
    crate::alert::forget_alerter(&resource.id);
    Ok(())
  }
}

/// The endpoint url, which may carry credentials (eg. a Slack /
/// Discord webhook url, or Pushover tokens), for every endpoint type.
/// The ntfy email is not a secret.
fn endpoint_url(endpoint: &mut AlerterEndpoint) -> &mut String {
  match endpoint {
    AlerterEndpoint::Custom(CustomAlerterEndpoint { url })
    | AlerterEndpoint::Slack(SlackAlerterEndpoint { url })
    | AlerterEndpoint::Discord(DiscordAlerterEndpoint { url })
    | AlerterEndpoint::Ntfy(NtfyAlerterEndpoint { url, .. })
    | AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }) => {
      url
    }
  }
}

/// The alert resource filters are matched against alert targets by id,
/// but may be given by name (eg. from sync toml). Resolve them to ids.
#[instrument("ValidateAlerterConfig", skip_all)]
async fn validate_config(
  config: &mut PartialAlerterConfig,
  user: &User,
) -> anyhow::Result<()> {
  if let Some(windows) = &config.maintenance_windows {
    crate::helpers::maintenance::validate_maintenance_windows(
      windows,
    )?;
  }
  if let Some(resources) = &mut config.resources {
    resolve_targets(resources, user).await?;
  }
  if let Some(resources) = &mut config.except_resources {
    resolve_targets(resources, user).await?;
  }
  Ok(())
}

/// What listing a resource in an Alerter's `resources` /
/// `except_resources` needs on it: plain Read (K7-14). A filter only
/// narrows which alerts the Alerter sends, and an Alerter without one
/// sends the alerts of every resource, so asking more of a listed
/// resource (it was Attach) kept nothing from the Alerter's writers,
/// while Attach can't be granted on most resource types (the
/// permission editor offers it where a resource is used by another:
/// Servers, Swarms, Builds, Repos, Builders).
fn filter_target_permission() -> PermissionLevelAndSpecifics {
  PermissionLevel::Read.into()
}

/// Resolves the targets to their ids, checking the user may list
/// each ([filter_target_permission]).
async fn resolve_targets(
  targets: &mut [ResourceTarget],
  user: &User,
) -> anyhow::Result<()> {
  for target in targets {
    macro_rules! resolve_target_id {
      ($(($Variant:ident, $Type:ty)),* $(,)?) => {
        match target {
          $(
            ResourceTarget::$Variant(id) => {
              *id = get_check_permissions::<$Type>(
                id,
                user,
                filter_target_permission(),
              )
              .await?
              .id;
            }
          )*
          ResourceTarget::System(_) => {}
        }
      };
    }
    // New resource types need to be added here manually.
    resolve_target_id!(
      (Server, Server),
      (Swarm, Swarm),
      (Stack, Stack),
      (Deployment, Deployment),
      (Build, Build),
      (Repo, Repo),
      (Procedure, Procedure),
      (Action, Action),
      (ResourceSync, ResourceSync),
      (Builder, Builder),
      (Alerter, Alerter),
    );
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::permission::SpecificPermission;

  use super::*;

  /// Plain Read on a resource is enough to list it in an Alerter's
  /// filters; it took Attach, which the permission editor can't
  /// grant on a Stack, Deployment, Procedure, Action, Resource Sync
  /// or Alerter. No permission is still refused.
  #[test]
  fn alerter_filters_need_read_on_the_resource() {
    let read =
      PermissionLevelAndSpecifics::from(PermissionLevel::Read);
    assert!(read.fulfills(&filter_target_permission()));
    let write =
      PermissionLevelAndSpecifics::from(PermissionLevel::Write);
    assert!(write.fulfills(&filter_target_permission()));
    let none =
      PermissionLevelAndSpecifics::from(PermissionLevel::None);
    assert!(!none.fulfills(&filter_target_permission()));
    // Nothing specific is asked.
    assert!(filter_target_permission().specific.is_empty());
    assert!(
      !filter_target_permission()
        .specific
        .contains(&SpecificPermission::Attach)
    );
  }
}
