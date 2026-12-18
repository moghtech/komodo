//! The export of resources (and variables / user groups) as sync
//! TOML: for ExportAllResourcesToToml / ExportResourcesToToml, the
//! update logs of resource writes, and CommitSync.

use anyhow::Context;
use database::{
  bson::doc,
  encryption::is_sealed,
  mungos::{find::find_collect, mongodb::options::FindOptions},
};
use komodo_client::{
  api::read::{ExportAllResourcesToToml, ExportResourcesToToml},
  entities::{
    ResourceTarget, action::Action, alerter::Alerter, build::Build,
    builder::Builder, deployment::Deployment,
    permission::PermissionLevel, procedure::Procedure, repo::Repo,
    resource::ResourceQuery, server::Server, stack::Stack,
    swarm::Swarm, sync::ResourceSync, toml::ResourcesToml,
    user::User, variable::Variable,
  },
};

use crate::{
  helpers::mask::{SecretMasker, mask_variable_value},
  helpers::query::{
    get_all_tags, get_id_to_tags, get_user_user_group_ids,
    list_user_groups_for,
  },
  permission::get_check_permissions,
  resource::{
    self,
    secrets::{
      open_or_redact_for_export, redact_config, redact_partial_config,
    },
  },
  state::db_client,
  sync::{
    replace_ids::ReplaceIds,
    toml::{ToToml, convert_resource},
    user_groups::{convert_user_groups, user_group_to_toml},
    variables::variable_to_toml,
  },
  variables::{open_variable_or_redact, stored_is_secret},
};

async fn get_all_targets(
  tags: &[String],
  user: &User,
) -> anyhow::Result<Vec<ResourceTarget>> {
  let mut targets = Vec::<ResourceTarget>::new();

  let all_tags = if tags.is_empty() {
    vec![]
  } else {
    get_all_tags(None).await?
  };

  macro_rules! extend_targets {
    ($($Type:ident),* $(,)?) => {
      $(
        targets.extend(
          resource::list_full_for_user::<$Type>(
            ResourceQuery::builder().tags(tags).build(),
            None,
            None,
            user,
            PermissionLevel::Read.into(),
            &all_tags,
          )
          .await?
          .into_iter()
          .map(|resource| ResourceTarget::$Type(resource.id)),
        );
      )*
    };
  }

  extend_targets!(
    Alerter,
    Builder,
    Server,
    Swarm,
    Stack,
    Deployment,
    Build,
    Repo,
    Procedure,
    Action,
    ResourceSync,
  );

  Ok(targets)
}

/// How the resource config secrets (webhook secrets, alerter
/// endpoint urls), the config contents (environments, files, a
/// Build's secret args) and secret variables are exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportSecrets {
  /// Resource secrets and config contents as they are for admins and
  /// users with write permissions on the resource, otherwise the
  /// secrets redacted, and so is each config content holding a known
  /// secret, as a whole (and a Build's secret args, see
  /// [super::contents::redact_masked_config]): a Sync of the export
  /// leaves what is redacted unchanged.
  /// Secret variables are masked for non admins.
  ForUser,
  /// Resource secrets and a Build's secret args are redacted, the
  /// secrets in Stack file contents and secret variables masked, eg.
  /// for update logs (stored encrypted, and masked when read without
  /// Write, see [crate::helpers::update]).
  Redact,
}

/// [ExportAllResourcesToToml], with the secrets exported as chosen.
pub async fn export_all_resources(
  ExportAllResourcesToToml {
    include_resources,
    tags,
    include_variables,
    encrypt_secret_variables,
    include_user_groups,
    existing,
  }: ExportAllResourcesToToml,
  user: &User,
  secrets: ExportSecrets,
) -> anyhow::Result<ResourcesToml> {
  let targets = if include_resources {
    get_all_targets(&tags, user).await?
  } else {
    Vec::new()
  };

  let user_groups = if include_user_groups {
    if user.admin {
      find_collect(&db_client().user_groups, None, None)
        .await
        .context("failed to query db for user groups")?
        .into_iter()
        .map(|user_group| user_group.id)
        .collect()
    } else {
      get_user_user_group_ids(&user.id).await?
    }
  } else {
    Vec::new()
  };

  export_resources(
    ExportResourcesToToml {
      targets,
      user_groups,
      include_variables,
      encrypt_secret_variables,
      existing,
    },
    user,
    secrets,
  )
  .await
}

/// [ExportResourcesToToml] serialized, with the
/// secrets exported as chosen.
pub async fn export_resources_toml_string(
  request: ExportResourcesToToml,
  user: &User,
  secrets: ExportSecrets,
) -> anyhow::Result<String> {
  let resources = export_resources(request, user, secrets).await?;
  serialize_resources_toml(resources)
    .context("failed to serialize resources to toml")
}

/// [ExportResourcesToToml], with the secrets exported as chosen.
pub async fn export_resources(
  ExportResourcesToToml {
    targets,
    user_groups,
    include_variables,
    encrypt_secret_variables,
    existing,
  }: ExportResourcesToToml,
  user: &User,
  secrets: ExportSecrets,
) -> anyhow::Result<ResourcesToml> {
  let mut res = ResourcesToml::default();
  let id_to_tags = get_id_to_tags(None).await?;
  // Loaded for the first resource with config contents to redact
  // ([ExportSecrets::ForUser]), or the first Stack with file contents
  // to mask ([ExportSecrets::Redact]).
  let mut masker = None::<SecretMasker>;
  macro_rules! get_target {
    ($id:expr, $Type:ident) => {{
      let mut resource = get_check_permissions::<$Type>(
        &$id,
        user,
        PermissionLevel::Read.into(),
      )
      .await?;
      match secrets {
        ExportSecrets::ForUser => {
          open_or_redact_for_export::<$Type>(
            &mut resource,
            user,
            &mut masker,
          )
          .await?
        }
        ExportSecrets::Redact => {
          redact_config::<$Type>(&mut resource.config)
        }
      }
      resource
    }};
  }
  macro_rules! push_target {
    ($resource:expr, $Type:ident, $field:ident) => {{
      let mut resource = $resource;
      $Type::replace_ids(&mut resource.config);
      let (deploy, after) = existing
        .as_ref()
        .and_then(|e| {
          e.$field.iter().find(|r| r.name == resource.name)
        })
        .map(|r| (r.deploy, r.after.clone()))
        .unwrap_or_default();
      res.$field.push(convert_resource::<$Type>(
        resource,
        deploy,
        after,
        &id_to_tags,
      ));
    }};
  }
  macro_rules! convert_target {
    ($id:expr, $Type:ident, $field:ident) => {
      push_target!(get_target!($id, $Type), $Type, $field)
    };
  }
  for target in targets {
    match target {
      ResourceTarget::Server(id) => {
        convert_target!(id, Server, servers)
      }
      ResourceTarget::Swarm(id) => {
        convert_target!(id, Swarm, swarms)
      }
      ResourceTarget::Stack(id) => {
        let mut stack = get_target!(id, Stack);
        // The compose file can hold secrets in plaintext: masked in
        // the update logs ([ExportSecrets::ForUser] redacts it without
        // Write, as the environment).
        if secrets == ExportSecrets::Redact
          && !stack.config.file_contents.is_empty()
        {
          if masker.is_none() {
            masker = SecretMasker::load()
              .await
              // The update logs (eg. of a delete) leave the file
              // contents out rather than failing the operation.
              .inspect_err(|e| {
                warn!(
                  "Stack {} | Failed to load secrets to mask the file contents, left out of the export | {e:#}",
                  stack.name
                )
              })
              .ok();
          }
          match &masker {
            Some(masker) => {
              stack.config.file_contents =
                masker.mask(&stack.config.file_contents)
            }
            None => stack.config.file_contents.clear(),
          }
        }
        push_target!(stack, Stack, stacks)
      }
      ResourceTarget::Deployment(id) => {
        convert_target!(id, Deployment, deployments)
      }
      ResourceTarget::Build(id) => {
        convert_target!(id, Build, builds)
      }
      ResourceTarget::Repo(id) => convert_target!(id, Repo, repos),
      ResourceTarget::Procedure(id) => {
        convert_target!(id, Procedure, procedures)
      }
      ResourceTarget::Action(id) => {
        convert_target!(id, Action, actions)
      }
      ResourceTarget::Builder(id) => {
        convert_target!(id, Builder, builders)
      }
      ResourceTarget::Alerter(id) => {
        convert_target!(id, Alerter, alerters)
      }
      ResourceTarget::ResourceSync(id) => {
        let mut sync = get_target!(id, ResourceSync);
        // Only Syncs without file contents (the UI defined ones)
        // are exported, so there are no contents to mask.
        if sync.config.file_contents.is_empty()
          && (sync.config.files_on_host
            || !sync.config.repo.is_empty()
            || !sync.config.linked_repo.is_empty())
        {
          ResourceSync::replace_ids(&mut sync.config);
          res.resource_syncs.push(convert_resource::<ResourceSync>(
            sync,
            false,
            vec![],
            &id_to_tags,
          ))
        }
      }
      ResourceTarget::System(_) => continue,
    };
  }

  add_user_groups(user_groups, &mut res, user)
    .await
    .context("failed to add user groups")?;

  if include_variables {
    let mask = match secrets {
      ExportSecrets::ForUser => !user.admin,
      ExportSecrets::Redact => true,
    };
    res.variables = find_collect(
      &db_client().variables,
      None,
      FindOptions::builder().sort(doc! { "name": 1 }).build(),
    )
    .await
    .context("Failed to query database for variables")?
    .into_iter()
    .map(|stored| {
      export_variable(stored, mask, encrypt_secret_variables)
    })
    .collect();
  }

  Ok(res)
}

/// The Variable as exported, from the one stored: a secret value
/// masked (`mask`), or as it is stored, sealed under Core's key for
/// the Variable of its name (`encrypt`), which a Sync opens
/// ([crate::sync::variables]). Otherwise opened, as the API returns
/// it.
pub fn export_variable(
  stored: Variable,
  mask: bool,
  encrypt: bool,
) -> Variable {
  if encrypt
    && !mask
    && stored_is_secret(&stored)
    && is_sealed(&stored.value)
  {
    return Variable {
      is_secret: true,
      ..stored
    };
  }
  let mut variable = stored;
  open_variable_or_redact(&mut variable);
  if mask && variable.is_secret {
    variable.value = mask_variable_value(&variable.value);
  }
  variable
}

/// Redacts the resource secrets and masks the secret
/// variables of exported resources, eg. for a log of
/// contents exported with [ExportSecrets::ForUser].
pub fn redact_resources_toml(resources: &mut ResourcesToml) {
  macro_rules! redact {
    ($(($Type:ident, $field:ident)),* $(,)?) => {
      $(
        for resource in &mut resources.$field {
          redact_partial_config::<$Type>(&mut resource.config);
        }
      )*
    };
  }
  redact!(
    (Server, servers),
    (Swarm, swarms),
    (Stack, stacks),
    (Deployment, deployments),
    (Build, builds),
    (Repo, repos),
    (Procedure, procedures),
    (Action, actions),
    (Alerter, alerters),
    (Builder, builders),
    (ResourceSync, resource_syncs),
  );
  for variable in &mut resources.variables {
    if variable.is_secret {
      variable.value = mask_variable_value(&variable.value);
    }
  }
}

async fn add_user_groups(
  user_groups: Vec<String>,
  res: &mut ResourcesToml,
  user: &User,
) -> anyhow::Result<()> {
  if user_groups.is_empty() {
    return Ok(());
  }
  let user_groups =
    list_user_groups_for(user).await?.into_iter().filter(|ug| {
      user_groups.contains(&ug.name) || user_groups.contains(&ug.id)
    });
  let mut ug = Vec::with_capacity(user_groups.size_hint().0);
  convert_user_groups(user_groups, &mut ug).await?;
  res.user_groups = ug.into_iter().map(|ug| ug.1).collect();

  Ok(())
}

pub fn serialize_resources_toml(
  resources: ResourcesToml,
) -> anyhow::Result<String> {
  let mut toml = String::new();

  macro_rules! serialize_resources {
    ($(($Type:ident, $field:ident, $header:literal)),* $(,)?) => {
      $(
        for resource in resources.$field {
          if !toml.is_empty() {
            toml.push_str("\n\n##\n\n");
          }
          toml.push_str(concat!("[[",$header,"]]\n"));
          $Type::push_to_toml_string(resource, &mut toml)?;
        }
      )*
    };
  }
  serialize_resources!(
    (Server, servers, "server"),
    (Swarm, swarms, "swarm"),
    (Stack, stacks, "stack"),
    (Deployment, deployments, "deployment"),
    (Build, builds, "build"),
    (Repo, repos, "repo"),
    (Procedure, procedures, "procedure"),
    (Action, actions, "action"),
    (Alerter, alerters, "alerter"),
    (Builder, builders, "builder"),
    (ResourceSync, resource_syncs, "resource_sync"),
  );

  for variable in &resources.variables {
    if !toml.is_empty() {
      toml.push_str("\n\n##\n\n");
    }
    toml.push_str(&variable_to_toml(variable)?);
  }

  for user_group in resources.user_groups {
    if !toml.is_empty() {
      toml.push_str("\n\n##\n\n");
    }
    toml.push_str(&user_group_to_toml(user_group)?);
  }

  Ok(toml)
}
