use anyhow::Context;
use database::encryption::FieldId;
use database::mungos::mongodb::Collection;
use formatting::format_serror;
use indexmap::IndexSet;
use komodo_client::entities::{
  Operation, ResourceTarget, ResourceTargetVariant, SwarmOrServer,
  permission::{PermissionLevel, SpecificPermission},
  repo::Repo,
  resource::Resource,
  stack::{
    PartialStackConfig, Stack, StackConfig, StackConfigDiff,
    StackInfo, StackListItem, StackListItemInfo, StackQuerySpecifics,
    StackServiceWithUpdate, StackState,
  },
  to_docker_compatible_name,
  update::Update,
  user::User,
};
use periphery_client::api::{
  compose::ComposeExecution, swarm::RemoveSwarmStacks,
};

use crate::{
  config::core_config,
  encryption::{
    STACK_DEPLOYED_CONFIG, STACK_DEPLOYED_CONTENTS,
    STACK_ENVIRONMENT, STACK_FILE_CONTENTS, STACK_INLINE_FILES,
    STACK_REMOTE_CONTENTS, STACK_REMOTE_ERRORS, STACK_WEBHOOK_SECRET,
  },
  helpers::{
    periphery_client,
    query::{
      get_cached_stack_state, get_stack_state, get_swarm_or_server,
    },
    status::bad_request,
    swarm::swarm_request,
  },
  stack::services::service_update_available,
  state::{
    action_states, all_resources_cache, db_client,
    server_status_cache, stack_status_cache,
  },
};

use super::git_source::{
  GitSource, ListedGitSource, listed_git_source,
};

use super::{
  get_check_permissions,
  host::{
    after_host_update, host_creator_permissions, host_target,
    on_disabled_server, poll_host, refresh_host_cache,
    state_for_teardown, validate_host_attach,
  },
};

impl super::KomodoResource for Stack {
  type Config = StackConfig;
  type PartialConfig = PartialStackConfig;
  type ConfigDiff = StackConfigDiff;
  type Info = StackInfo;
  type ListItem = StackListItem;
  type QuerySpecifics = StackQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Stack
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Stack(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(STACK_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (STACK_WEBHOOK_SECRET, secret))
      .collect()
  }

  fn config_contents(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    let mut contents = vec![
      (STACK_ENVIRONMENT, &mut config.environment),
      (STACK_FILE_CONTENTS, &mut config.file_contents),
    ];
    contents.extend(
      config
        .inline_files
        .iter_mut()
        .map(|file| (STACK_INLINE_FILES, &mut file.contents)),
    );
    contents
  }

  fn partial_config_contents(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .environment
      .iter_mut()
      .map(|value| (STACK_ENVIRONMENT, value))
      .chain(
        config
          .file_contents
          .iter_mut()
          .map(|value| (STACK_FILE_CONTENTS, value)),
      )
      .chain(
        config
          .inline_files
          .iter_mut()
          .flatten()
          .map(|file| (STACK_INLINE_FILES, &mut file.contents)),
      )
      .collect()
  }

  fn restore_keyed_contents(
    config: &mut Self::Config,
    current: &Self::Config,
  ) {
    restore_inline_contents(
      &mut config.inline_files,
      &current.inline_files,
    );
  }

  fn restore_keyed_partial_contents(
    config: &mut Self::PartialConfig,
    current: &Self::Config,
  ) {
    if let Some(files) = &mut config.inline_files {
      restore_inline_contents(files, &current.inline_files);
    }
  }

  fn info_contents(
    info: &mut Self::Info,
  ) -> Vec<(FieldId, &mut String)> {
    let mut contents = Vec::new();
    contents.extend(
      info
        .deployed_contents
        .iter_mut()
        .flatten()
        .map(|file| (STACK_DEPLOYED_CONTENTS, &mut file.contents)),
    );
    contents.extend(
      info
        .deployed_config
        .iter_mut()
        .map(|config| (STACK_DEPLOYED_CONFIG, config)),
    );
    contents.extend(
      info
        .remote_contents
        .iter_mut()
        .flatten()
        .map(|file| (STACK_REMOTE_CONTENTS, &mut file.contents)),
    );
    contents.extend(
      info
        .remote_errors
        .iter_mut()
        .flatten()
        .map(|file| (STACK_REMOTE_ERRORS, &mut file.contents)),
    );
    contents
  }

  fn validated_name(name: &str) -> String {
    to_docker_compatible_name(name)
  }

  fn creator_specific_permissions() -> IndexSet<SpecificPermission> {
    host_creator_permissions()
  }

  fn inherit_specific_permissions_from(
    stack: &Resource<Self::Config, Self::Info>,
  ) -> Option<ResourceTarget> {
    host_target(&stack.config.swarm_id, &stack.config.server_id)
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().stacks
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.stacks
  }

  async fn to_list_item(
    stack: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let status = stack_status_cache().get(&stack.id).await;
    let state = get_cached_stack_state(&stack).await;
    let project_name = stack.project_name(false);
    let services = status
      .as_ref()
      .map(|s| {
        s.curr
          .services
          .iter()
          .map(|current_service| {
            let latest_service = stack
              .info
              .latest_services
              .iter()
              .find(|latest_service| {
                current_service.service == latest_service.service_name
              });
            let latest_image = if let Some(latest_image) =
              latest_service.as_ref().map(|s| &s.image)
              && latest_image != &current_service.image
            {
              Some(latest_image.to_string())
            } else {
              None
            };
            let update_available = service_update_available(
              current_service,
              &stack.info.latest_services,
            );
            StackServiceWithUpdate {
              service: current_service.service.clone(),
              image: current_service.image.clone(),
              latest_image,
              update_available,
            }
          })
          .collect::<Vec<_>>()
      })
      .unwrap_or_default();

    let ListedGitSource {
      git_provider,
      repo,
      branch,
      repo_link,
      linked_repo_name,
    } = listed_git_source(
      &stack.config.linked_repo,
      GitSource {
        git_provider: stack.config.git_provider,
        repo: stack.config.repo,
        branch: stack.config.branch,
        git_https: stack.config.git_https,
      },
    );

    // This is only true if it is KNOWN to be true. so other cases are false.
    let (project_missing, status) =
      if matches!(state, StackState::Down | StackState::Unknown) {
        (false, None)
      } else if stack.config.swarm_id.is_empty()
        && !stack.config.server_id.is_empty()
        && let Some(status) = server_status_cache()
          .get(&stack.config.server_id)
          .await
          .as_ref()
      {
        if let Some(docker) = &status.docker {
          if let Some(project) = docker
            .projects
            .iter()
            .find(|project| project.name == project_name)
          {
            (false, project.status.clone())
          } else {
            // The project doesn't exist
            (true, None)
          }
        } else {
          (false, None)
        }
      } else {
        (false, None)
      };

    let all = all_resources_cache().load();
    let server_name = all
      .servers
      .get(&stack.config.server_id)
      .map(|server| server.name.clone())
      .unwrap_or_default();
    let swarm_name = all
      .swarms
      .get(&stack.config.swarm_id)
      .map(|swarm| swarm.name.clone())
      .unwrap_or_default();

    StackListItem {
      name: stack.name,
      id: stack.id,
      template: stack.template,
      tags: stack.tags,
      resource_type: ResourceTargetVariant::Stack,
      info: StackListItemInfo {
        state,
        status,
        services,
        project_missing,
        file_contents: !stack.config.file_contents.is_empty(),
        swarm_id: stack.config.swarm_id,
        swarm_name,
        server_id: stack.config.server_id,
        server_name,
        linked_repo: stack.config.linked_repo,
        linked_repo_name,
        missing_files: stack.info.missing_files,
        files_on_host: stack.config.files_on_host,
        repo_link,
        git_provider,
        repo,
        branch,
        latest_hash: stack.info.latest_hash,
        deployed_hash: stack.info.deployed_hash,
        auto_update_all_services: stack
          .config
          .auto_update_all_services,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .stack
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateStack
  }

  fn user_can_create(user: &User) -> bool {
    user.admin || !core_config().disable_non_admin_create
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await?;
    validate_inline_sources(&config.clone().into())
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_contents(created, update).await;
    refresh_host_cache(
      &created.config.swarm_id,
      &created.config.server_id,
      &ResourceTarget::Stack(created.id.clone()),
    )
    .await;
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateStack
  }

  async fn validate_update_config(
    id: &str,
    config: &mut Self::PartialConfig,
    user: &User,
  ) -> anyhow::Result<()> {
    validate_config(config, user).await?;
    let existing = super::get::<Stack>(id).await?;
    let mut candidate = serde_json::to_value(&existing.config)?;
    let update = serde_json::to_value(config)?;
    candidate
      .as_object_mut()
      .context("Stack config must be an object")?
      .extend(
        update
          .as_object()
          .context("Stack config update must be an object")?
          .clone(),
      );
    let candidate =
      serde_json::from_value(candidate).map_err(|_| {
        anyhow::anyhow!("Invalid Stack source configuration")
      })?;
    validate_inline_sources(&candidate)
  }

  async fn post_update(
    updated: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    refresh_contents(updated, update).await;
    after_host_update(
      &updated.config.swarm_id,
      &updated.config.server_id,
      ResourceTarget::Stack(updated.id.clone()),
    )
    .await;
    Ok(())
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameStack
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteStack
  }

  async fn pre_delete(
    stack: &Resource<Self::Config, Self::Info>,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    let StackConfig {
      swarm_id,
      server_id,
      ..
    } = &stack.config;
    // If it is Up, it should be taken down
    let state = state_for_teardown(
      StackState::Unknown,
      || async { anyhow::Ok(get_stack_state(stack).await) },
      poll_host(swarm_id, server_id),
    )
    .await?;
    match state {
      StackState::Down => return Ok(()),
      StackState::Unknown => {
        if on_disabled_server(swarm_id, server_id).await {
          update.push_simple_log(
            "Destroy Stack",
            "Skipping stack destroy, Server is disabled.",
          );
        } else {
          update.push_error_log(
            "Destroy Stack",
            String::from(
              "Could not tell whether the Stack is deployed, as its Swarm / Server can't be reached, or its Docker doesn't list the containers. \
              Its containers / services were not removed: remove them on the host if they still run.",
            ),
          );
        }
        return Ok(());
      }
      _ => {}
    }
    // stack needs to be destroyed
    let swarm_or_server = match get_swarm_or_server(
      &stack.config.swarm_id,
      &stack.config.server_id,
    )
    .await
    {
      Ok(res) => res,
      Err(e) => {
        update.push_error_log(
          "Destroy Stack",
          format_serror(
            &e.context(
              "Failed to retrieve Swarm or Server from database.",
            )
            .into(),
          ),
        );
        return Ok(());
      }
    };

    match swarm_or_server {
      SwarmOrServer::None => {}
      SwarmOrServer::Swarm(swarm) => {
        match swarm_request(
          &swarm.config.server_ids,
          RemoveSwarmStacks {
            stacks: vec![stack.project_name(false)],
            detach: true,
          },
        )
        .await
        {
          Ok(log) => update.logs.push(log),
          Err(e) => update.push_error_log(
            "Destroy Stack",
            format_serror(
              &e.context(
                "Failed to destroy Stack on Swarm before delete",
              )
              .into(),
            ),
          ),
        }
      }
      SwarmOrServer::Server(server) => {
        if !server.config.enabled {
          update.push_simple_log(
            "Destroy Stack",
            "Skipping stack destroy, Server is disabled.",
          );
          return Ok(());
        }

        let periphery = match periphery_client(&server).await {
          Ok(periphery) => periphery,
          Err(e) => {
            // Eg. an inbound Server which isn't connected.
            update.push_error_log(
              "Destroy Stack",
              format_serror(
                &e.context("Failed to get periphery client").into(),
              ),
            );
            return Ok(());
          }
        };

        match periphery
          .request(ComposeExecution {
            project: stack.project_name(false),
            command: String::from("down --remove-orphans"),
          })
          .await
        {
          Ok(log) => update.logs.push(log),
          Err(e) => update.push_error_log(
            "Destroy Stack",
            format_serror(
              &e.context(
                "failed to destroy stack on periphery server before delete",
              )
              .into(),
            ),
          ),
        };
      }
    }

    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    // No monitoring loop reaches it any more.
    super::clear_detached_status(ResourceTarget::Stack(
      resource.id.clone(),
    ))
    .await;
    Ok(())
  }
}

/// Refreshes the Stack's cached contents (files, services), after a
/// create or an update.
async fn refresh_contents(stack: &Stack, update: &mut Update) {
  if let Err(e) = super::refresh_stack_cache(stack.clone()).await {
    update.push_error_log(
      "Refresh stack cache",
      format_serror(&e.context("The stack cache has failed to refresh. This may be due to a misconfiguration of the Stack").into())
    );
  };
}

fn restore_inline_contents(
  files: &mut [komodo_client::entities::FileContents],
  current: &[komodo_client::entities::FileContents],
) {
  for file in files {
    if super::secrets::is_redacted_content(&file.contents) {
      file.contents = current
        .iter()
        .find(|existing| existing.path == file.path)
        .map(|existing| existing.contents.clone())
        .unwrap_or_default();
    }
  }
}

fn validate_inline_sources(
  config: &StackConfig,
) -> anyhow::Result<()> {
  if !config.files_on_host
    && config.repo.is_empty()
    && config.linked_repo.is_empty()
    && (!config.file_contents.is_empty()
      || !config.inline_files.is_empty())
  {
    config
      .inline_sources()
      .map_err(|error| bad_request(error.to_string()))?;
  }
  Ok(())
}

#[instrument("ValidateStackConfig", skip_all)]
async fn validate_config(
  config: &mut PartialStackConfig,
  user: &User,
) -> anyhow::Result<()> {
  validate_host_attach(
    &mut config.swarm_id,
    &mut config.server_id,
    user,
    ResourceTargetVariant::Stack,
  )
  .await?;
  if let Some(linked_repo) = &config.linked_repo
    && !linked_repo.is_empty()
  {
    let repo = get_check_permissions::<Repo>(
      linked_repo,
      user,
      PermissionLevel::Read.attach(),
    )
    .await
    .context("Cannot attach Repo to this Stack")?;
    // in case it comes in as name
    config.linked_repo = Some(repo.id);
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use komodo_client::entities::FileContents;

  #[test]
  fn compose_include_inline_validation_respects_active_source_precedence()
  -> anyhow::Result<()> {
    let mut config = StackConfig::default();
    config.file_contents = "services: {}".into();
    config.inline_files = vec![FileContents {
      path: "../escape".into(),
      contents: String::new(),
    }];
    assert!(validate_inline_sources(&config).is_err());
    config.files_on_host = true;
    validate_inline_sources(&config)?;
    config.files_on_host = false;
    config.repo = "synthetic/repository".into();
    validate_inline_sources(&config)?;
    config.repo.clear();
    config.linked_repo = "linked".into();
    validate_inline_sources(&config)?;
    config.linked_repo.clear();
    assert!(validate_inline_sources(&config).is_err());
    config.inline_files[0].path = "child.yaml".into();
    validate_inline_sources(&config)?;
    Ok(())
  }

  #[test]
  fn compose_include_invalid_inline_sources_are_bad_requests() {
    let file = |path: &str| FileContents {
      path: path.into(),
      contents: "services: {}".into(),
    };
    for (files, expected) in [
      (vec![file("../escape.yaml")], "normalized relative paths"),
      (
        vec![file("child.yaml"), file("child.yaml")],
        "paths must be unique",
      ),
    ] {
      let config = StackConfig {
        file_contents: "services: {}".into(),
        inline_files: files,
        ..Default::default()
      };
      let error = validate_inline_sources(&config)
        .unwrap_err()
        .context("Failed to validate Stack configuration");
      let error = crate::helpers::status::marked_status(error.into());
      assert_eq!(error.status, mogh_error::StatusCode::BAD_REQUEST);
      assert!(format!("{:#}", error.error).contains(expected));
    }
  }

  #[test]
  fn compose_include_redacted_companions_restore_by_path() {
    let file = |path: &str, contents: &str| FileContents {
      path: path.into(),
      contents: contents.into(),
    };
    let current = StackConfig {
      inline_files: vec![
        file("a.yaml", "first"),
        file("b.yaml", "second"),
      ],
      ..Default::default()
    };
    let redacted = database::encryption::REDACTED;
    let mut config = StackConfig {
      inline_files: vec![
        file("b.yaml", redacted),
        file("missing.yaml", redacted),
        file("a.yaml", redacted),
      ],
      ..Default::default()
    };
    let mut partial: PartialStackConfig = config.clone().into();
    super::super::secrets::restore_redacted_config::<Stack>(
      &mut config,
      &current,
    );
    super::super::secrets::restore_redacted_partial::<Stack>(
      &mut partial,
      &current,
    );
    let expected = ["second", "", "first"];
    assert_eq!(
      config
        .inline_files
        .iter()
        .map(|file| file.contents.as_str())
        .collect::<Vec<_>>(),
      expected
    );
    assert_eq!(
      partial
        .inline_files
        .unwrap()
        .iter()
        .map(|file| file.contents.clone())
        .collect::<Vec<_>>(),
      expected
    );
  }
}
