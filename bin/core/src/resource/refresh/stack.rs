//! The refresh of a Stack's cached contents: what its files (on the
//! host, in its repo, or in the UI) and their services are now.

use std::collections::HashMap;

use anyhow::Context as _;
use formatting::format_serror;
use komodo_client::entities::{
  FileContents,
  repo::Repo,
  stack::{Stack, StackInfo},
};
use periphery_client::api::compose::{
  GetComposeContentsOnHost, GetComposeContentsOnHostResponse,
};

use crate::{
  helpers::{query::get_swarm_or_server, swarm_or_server_request},
  resource::{self, contents},
  stack::{
    remote::{RemoteComposeContents, get_repo_compose_contents},
    services::extract_services_into_res,
  },
};

/// Refreshes the Stack's cached contents (RefreshStackCache, after a
/// create / update, and the refresh loop). Writes only the info
/// fields it computes, and only when they changed.
pub async fn refresh_stack_cache(
  mut stack: Stack,
) -> anyhow::Result<()> {
  // The stored contents are encrypted (resource::contents): opened
  // to compare with the fresh ones, as a sealed value never compares
  // equal, and sealed again before the changed ones are written.
  contents::open_info::<Stack>(&stack.id, &mut stack.info);
  let previous_info = stack.info.clone();

  let repo = if !stack.config.files_on_host
    && !stack.config.linked_repo.is_empty()
  {
    crate::resource::get_stored::<Repo>(&stack.config.linked_repo)
      .await?
      .into()
  } else {
    None
  };

  let file_contents_empty = stack.config.file_contents.is_empty();
  let repo_empty =
    stack.config.repo.is_empty() && repo.as_ref().is_none();

  if !stack.config.files_on_host && file_contents_empty && repo_empty
  {
    // Nothing to do without one of these
    return Ok(());
  }

  let mut missing_files = Vec::new();
  let service_image_digests = stack
    .info
    .latest_services
    .iter()
    .filter_map(|s| {
      let digest = s.image_digest.clone()?;
      Some((s.service_name.clone(), digest))
    })
    .collect::<HashMap<_, _>>();

  let (
    latest_services,
    remote_contents,
    remote_errors,
    latest_hash,
    latest_message,
  ) = if stack.config.files_on_host {
    // =============
    // FILES ON HOST
    // =============
    if let Ok(swarm_or_server) = get_swarm_or_server(
      &stack.config.swarm_id,
      &stack.config.server_id,
    )
    .await
    {
      let GetComposeContentsOnHostResponse { contents, errors } =
        match swarm_or_server_request(
          &swarm_or_server,
          GetComposeContentsOnHost {
            file_paths: stack.all_file_dependencies(),
            name: stack.name.clone(),
            run_directory: stack.config.run_directory.clone(),
          },
        )
        .await
        {
          Ok(res) => res,
          Err(e) => GetComposeContentsOnHostResponse {
            contents: Default::default(),
            errors: vec![FileContents {
              path: stack.config.run_directory.clone(),
              contents: format_serror(&e.into()),
            }],
          },
        };
      let project_name = stack.project_name(true);

      let mut services = Vec::new();

      for contents in &contents {
        // Don't include additional files in service parsing
        if !stack.is_compose_file(&contents.path) {
          continue;
        }
        if let Err(e) = extract_services_into_res(
          &project_name,
          &contents.contents,
          &service_image_digests,
          &mut services,
        ) {
          warn!(
            stack = stack.id,
            stack_name = stack.name,
            "Failed to extract stack services | {e:#}",
          );
        }
      }

      (services, Some(contents), Some(errors), None, None)
    } else {
      // This path is reached if the swarm / server is not available.
      // It carries over the last successful poll.
      (
        stack.info.latest_services,
        stack.info.remote_contents,
        stack.info.remote_errors,
        // Files on host can set hash / message back to None.
        None,
        None,
      )
    }
  } else if !repo_empty {
    // ================
    // REPO BASED STACK
    // ================
    let RemoteComposeContents {
      successful: remote_contents,
      errored: remote_errors,
      hash: latest_hash,
      message: latest_message,
      ..
    } = get_repo_compose_contents(
      &stack,
      repo.as_ref(),
      Some(&mut missing_files),
    )
    .await?;

    let project_name = stack.project_name(true);

    let mut services = Vec::new();

    for contents in &remote_contents {
      // Don't include additional files in service parsing
      if !stack.is_compose_file(&contents.path) {
        continue;
      }
      if let Err(e) = extract_services_into_res(
        &project_name,
        &contents.contents,
        &service_image_digests,
        &mut services,
      ) {
        warn!(
          "failed to extract stack services, things won't works correctly. stack: {} | {e:#}",
          stack.name
        );
      }
    }

    (
      services,
      Some(remote_contents),
      Some(remote_errors),
      latest_hash,
      latest_message,
    )
  } else {
    // =============
    // UI BASED FILE
    // =============
    let mut services = Vec::new();
    if let Err(e) = extract_services_into_res(
      // this should latest (not deployed), so make the project name fresh.
      &stack.project_name(true),
      &stack.config.file_contents,
      &service_image_digests,
      &mut services,
    ) {
      warn!(
        "Failed to extract Stack services for {}, things may not work correctly. | {e:#}",
        stack.name
      );
      services.extend(stack.info.latest_services.clone());
    };
    (services, None, None, None, None)
  };

  let info = StackInfo {
    missing_files,
    deployed_services: stack.info.deployed_services.clone(),
    deployed_project_name: stack.info.deployed_project_name.clone(),
    deployed_contents: stack.info.deployed_contents.clone(),
    deployed_config: stack.info.deployed_config.clone(),
    deployed_hash: stack.info.deployed_hash.clone(),
    deployed_message: stack.info.deployed_message.clone(),
    latest_services,
    remote_contents,
    remote_errors,
    latest_hash,
    latest_message,
  };

  // Only the fields computed by this refresh are written.
  // The `deployed_*` fields are owned by DeployStack, and a deploy
  // may have finished while the remote contents were fetched above.
  let changed = resource::changed_info_fields(
    &previous_info,
    &info,
    &[
      "missing_files",
      "latest_services",
      "remote_contents",
      "remote_errors",
      "latest_hash",
      "latest_message",
    ],
  )?;
  if changed.is_empty() {
    return Ok(());
  }
  let mut info = info;
  contents::seal_info::<Stack>(&stack.id, &mut info)?;
  resource::update_info_fields::<Stack>(&stack.id, &info, &changed)
    .await
    .context("failed to update stack info on db")?;

  Ok(())
}
