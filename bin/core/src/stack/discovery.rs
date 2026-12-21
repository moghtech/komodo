use anyhow::Context;
use database::bson::{self, Document, doc, oid::ObjectId};
use komodo_client::entities::{
  FileContents,
  repo::Repo,
  stack::{
    AcceptedComposeResolution, ComposeResolutionError,
    ComposeResolutionErrorKind, ComposeResolutionSource,
    ComposeResolutionStage, ComposeResolutionState,
    ComposeSourceIdentity, ResolutionRequestIdentity, Stack,
    StackInfo, StackRemoteFileContents,
  },
};
use periphery_client::api::compose::{
  GetComposeContentsOnHost, ResolveComposeStack,
  ResolveComposeStackResponse,
};
use sha2::{Digest, Sha256};
use std::{
  collections::HashMap,
  sync::{LazyLock, Weak},
};
use tokio::sync::Mutex;

static SLOTS: LazyLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> =
  LazyLock::new(Mutex::default);

async fn acquire_slot(
  stack: &str,
) -> tokio::sync::OwnedMutexGuard<()> {
  let slot = {
    let mut slots = SLOTS.lock().await;
    slots.retain(|_, slot| slot.strong_count() > 0);
    if let Some(slot) = slots.get(stack).and_then(Weak::upgrade) {
      slot
    } else {
      let slot = std::sync::Arc::new(Mutex::new(()));
      slots.insert(stack.into(), std::sync::Arc::downgrade(&slot));
      slot
    }
  };
  slot.lock_owned().await
}

pub fn uses_discovery(stack: &Stack, repo: Option<&Repo>) -> bool {
  stack.config.swarm_id.is_empty()
    && (stack.config.files_on_host
      || !stack.config.repo.is_empty()
      || !stack.config.linked_repo.is_empty()
      || repo.is_some()
      || !stack.config.inline_files.is_empty()
      || (!stack.config.file_contents.trim().is_empty()
        && !legacy_ui_source(stack)))
}

fn legacy_ui_source(stack: &Stack) -> bool {
  stack.config.inline_files.is_empty()
    && !refresh_uses_wrapper(stack)
    && stack.compose_file_paths().len() == 1
    && self_contained_source(&stack.config.file_contents)
}

fn refresh_uses_wrapper(stack: &Stack) -> bool {
  !stack.config.compose_cmd_wrapper.trim().is_empty()
    && stack
      .config
      .compose_cmd_wrapper_include
      .iter()
      .any(|command| command == "config")
}

fn self_contained_source(source: &str) -> bool {
  fn self_contained(value: &serde_yaml_ng::Value) -> bool {
    use serde_yaml_ng::Value;
    match value {
      Value::Mapping(map) => map.iter().all(|(key, value)| {
        key.as_str().is_some_and(|key| {
          !matches!(key, "include" | "extends" | "<<")
        }) && self_contained(value)
      }),
      Value::Sequence(items) => items.iter().all(self_contained),
      Value::Tagged(_) => false,
      _ => true,
    }
  }

  !source.contains("[[")
    && serde_yaml_ng::from_str::<serde_yaml_ng::Value>(source)
      .is_ok_and(|value| value.is_mapping() && self_contained(&value))
}

fn legacy_files_source(
  stack: &Stack,
  files: &[StackRemoteFileContents],
  errors: &[FileContents],
) -> bool {
  let roots = stack.compose_file_paths();
  if refresh_uses_wrapper(stack)
    || !errors.is_empty()
    || !stack.all_file_dependencies().iter().all(|dependency| {
      files
        .iter()
        .filter(|file| file.path == dependency.path)
        .count()
        == 1
    })
  {
    return false;
  }
  let mut services = std::collections::HashSet::new();
  roots.iter().all(|root| {
    let Some(file) = files.iter().find(|file| &file.path == root)
    else {
      return false;
    };
    if !self_contained_source(&file.contents) {
      return false;
    }
    let Ok(value) =
      serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&file.contents)
    else {
      return false;
    };
    match value.get("services") {
      None => true,
      Some(serde_yaml_ng::Value::Mapping(mapping)) => {
        mapping.keys().all(|key| {
          key
            .as_str()
            .is_some_and(|name| services.insert(name.to_owned()))
        })
      }
      _ => false,
    }
  })
}

pub async fn ensure_companion_capability(
  stack: &Stack,
) -> anyhow::Result<()> {
  if stack.config.files_on_host
    || !stack.config.repo.is_empty()
    || !stack.config.linked_repo.is_empty()
    || stack.config.inline_files.is_empty()
  {
    return Ok(());
  }
  anyhow::ensure!(
    stack.config.swarm_id.is_empty(),
    "UI companion sources require a Compose server target"
  );
  // Probe the additive operation again before sending input an older agent would ignore.
  refresh(stack.clone(), None).await?;
  let current = crate::resource::get::<Stack>(&stack.id).await?;
  anyhow::ensure!(
    generation(stack, None)? == generation(&current, None)?,
    "Stack source configuration changed before execution"
  );
  ensure_current(&current).await
}

pub fn generation(
  stack: &Stack,
  repo: Option<&Repo>,
) -> anyhow::Result<String> {
  let bytes = serde_json::to_vec(&(
    &stack.name,
    &stack.config,
    repo.map(|repo| (&repo.id, &repo.name, &repo.config)),
  ))?;
  Ok(data_encoding::HEXLOWER.encode(&Sha256::digest(bytes)))
}

pub fn request(
  stack: Stack,
  repo: Option<Repo>,
  commit_id: Option<&str>,
) -> anyhow::Result<ResolveComposeStack> {
  let source = if stack.config.files_on_host {
    ComposeResolutionSource::Host {
      server_id: stack.config.server_id.clone(),
      run_directory: stack.config.run_directory.clone(),
    }
  } else if repo.is_some() || !stack.config.repo.is_empty() {
    let (provider, repository) = repo
      .as_ref()
      .map(|repo| (&repo.config.git_provider, &repo.config.repo))
      .unwrap_or((&stack.config.git_provider, &stack.config.repo));
    ComposeResolutionSource::Repository {
      provider: provider.clone(),
      repository: repository.clone(),
      run_directory: stack.config.run_directory.clone(),
      commit_id: commit_id
        .ok_or_else(|| {
          ComposeResolutionError::new(
            ComposeResolutionErrorKind::InvalidIdentity,
            ComposeResolutionStage::Identity,
          )
        })?
        .into(),
    }
  } else {
    ComposeResolutionSource::Ui
  };
  let request = ResolveComposeStack {
    request_identity: ResolutionRequestIdentity {
      stack_id: stack.id.clone(),
      config_generation: generation(&stack, repo.as_ref())?,
      source,
    },
    stack,
    repo,
    git_token: None,
    replacers: Vec::new(),
  };
  request.validate()?;
  Ok(request)
}

fn safe_error(
  kind: ComposeResolutionErrorKind,
  stage: ComposeResolutionStage,
) -> ComposeResolutionError {
  ComposeResolutionError::new(kind, stage)
}

fn resolver_request_error(
  _: anyhow::Error,
) -> ComposeResolutionError {
  let mut error = safe_error(
    ComposeResolutionErrorKind::UnsupportedCapability,
    ComposeResolutionStage::Prepare,
  );
  error.message = "Compose discovery is unavailable; verify the server connection and use a compatible Periphery version".into();
  error
}

fn discovery_cache_unchanged(
  before: &Document,
  after: &Document,
) -> bool {
  let before = before.get_document("info").ok();
  let after = after.get_document("info").ok();
  [
    "resolution",
    "remote_contents",
    "remote_errors",
    "missing_files",
    "latest_hash",
    "latest_message",
  ]
  .iter()
  .all(|field| {
    before.and_then(|info| info.get(*field))
      == after.and_then(|info| info.get(*field))
  })
}

fn accept(
  mut info: StackInfo,
  expected: Option<&ResolutionRequestIdentity>,
  result: Result<ResolveComposeStackResponse, ComposeResolutionError>,
  current_generation: &str,
) -> anyhow::Result<StackInfo> {
  if expected.is_some_and(|identity| {
    identity.config_generation != current_generation
  }) {
    return Err(
      safe_error(
        ComposeResolutionErrorKind::StaleGeneration,
        ComposeResolutionStage::Identity,
      )
      .into(),
    );
  }
  let result = result.and_then(|response| {
    let expected = expected.ok_or_else(|| {
      safe_error(
        ComposeResolutionErrorKind::InvalidIdentity,
        ComposeResolutionStage::Identity,
      )
    })?;
    response.validate_current(expected, current_generation)?;
    Ok(response)
  });
  info.missing_files.clear();
  match result {
    Ok(ResolveComposeStackResponse::Success {
      request_identity,
      observed_snapshot,
      mut services,
      dependencies,
      contents,
      commit_hash,
      commit_message,
    }) => {
      for service in &mut services {
        service.image_digest = info
          .latest_services
          .iter()
          .find(|previous| {
            previous.service_name == service.service_name
          })
          .and_then(|previous| previous.image_digest.clone());
      }
      info.latest_services = services;
      info.remote_contents = Some(contents);
      info.remote_errors = Some(Vec::new());
      info.latest_hash = commit_hash;
      info.latest_message = commit_message;
      info.resolution = Some(ComposeResolutionState::Success(
        AcceptedComposeResolution {
          source_identity: ComposeSourceIdentity {
            request_identity,
            observed_snapshot,
          },
          dependencies,
        },
      ));
    }
    Ok(ResolveComposeStackResponse::Failure { .. }) => unreachable!(
      "Failure responses are rejected by validate_current"
    ),
    Err(error) => {
      if error.category == ComposeResolutionErrorKind::MissingSource
        && let Some(path) = &error.path
      {
        info.missing_files.push(path.clone());
      }
      info.latest_services.clear();
      info.remote_contents = None;
      info.remote_errors = Some(vec![FileContents {
        path: error
          .path
          .clone()
          .unwrap_or_else(|| "Compose resolution".into()),
        contents: error.message.clone(),
      }]);
      info.latest_hash = None;
      info.latest_message = None;
      info.resolution = Some(ComposeResolutionState::Failed {
        source_identity: expected.cloned(),
        error,
      });
    }
  }
  Ok(info)
}

pub async fn refresh(
  mut stack: Stack,
  mut repo: Option<Repo>,
) -> anyhow::Result<()> {
  #[derive(Clone)]
  enum RefreshResult {
    Resolved(ResolveComposeStackResponse),
    LegacyFiles {
      contents: Vec<StackRemoteFileContents>,
      hash: Option<String>,
      message: Option<String>,
    },
  }
  use ComposeResolutionErrorKind as Kind;
  use ComposeResolutionStage as Stage;
  let _slot = acquire_slot(&stack.id).await;
  let expected_generation = generation(&stack, repo.as_ref())?;
  let mut identity = None;
  let result = async {
    crate::resource::contents::ensure_opened::<Stack>(
      &mut stack.config,
    )
    .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
    if let Some(repo) = repo.as_mut() {
      crate::resource::contents::ensure_opened::<Repo>(
        &mut repo.config,
      )
      .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
    }
    let revision = if stack.config.files_on_host
      || (stack.config.repo.is_empty() && repo.is_none())
    {
      None
    } else {
      Some(
        super::remote::select_repo_revision(&stack, repo.as_ref())
          .await
          .map_err(|_| {
            safe_error(Kind::SourceAccess, Stage::Prepare)
          })?,
      )
    };
    let mut request = request(
      stack.clone(),
      repo.clone(),
      revision.as_ref().map(|revision| revision.id.as_str()),
    )
    .map_err(|_| {
      safe_error(Kind::InvalidIdentity, Stage::Identity)
    })?;
    identity = Some(request.request_identity.clone());
    if matches!(
      &request.request_identity.source,
      ComposeResolutionSource::Repository { .. }
    ) {
      request.git_token = crate::helpers::git_token_for(
        &request.stack.config.git_provider,
        &request.stack.config.git_account,
        &mut request.stack.config.git_https,
        request.repo.as_mut(),
      )
      .await
      .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
    }
    if !request.stack.config.skip_secret_interp
      || request
        .repo
        .as_ref()
        .is_some_and(|repo| !repo.config.skip_secret_interp)
    {
      let context = crate::variables::get_variables_and_secrets()
        .await
        .map_err(|_| {
          safe_error(Kind::Interpolation, Stage::Prepare)
        })?;
      interpolate_request(
        &mut request,
        &context.variables,
        &context.secrets,
      )
      .map_err(|_| safe_error(Kind::Interpolation, Stage::Prepare))?;
    }
    if let Some(selected) = revision.as_ref()
      && !refresh_uses_wrapper(&stack)
    {
      let remote = super::remote::get_repo_compose_contents(
        &stack,
        repo.as_ref(),
        None,
      )
      .await
      .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
      let observed = remote.revision.ok_or_else(|| {
        safe_error(Kind::SourceAccess, Stage::Prepare)
      })?;
      if observed.id != selected.id {
        return Err(safe_error(Kind::SourceChanged, Stage::Verify));
      }
      if legacy_files_source(
        &stack,
        &remote.successful,
        &remote.errored,
      ) {
        return Ok(RefreshResult::LegacyFiles {
          contents: remote.successful,
          hash: Some(observed.display.hash),
          message: Some(observed.display.message),
        });
      }
    }
    let target = crate::helpers::query::get_swarm_or_server(
      &stack.config.swarm_id,
      &stack.config.server_id,
    )
    .await
    .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
    let komodo_client::entities::SwarmOrServer::Server(server) =
      target
    else {
      return Err(safe_error(
        Kind::UnsupportedCapability,
        Stage::Prepare,
      ));
    };
    let periphery = crate::helpers::periphery_client(&server)
      .await
      .map_err(|_| safe_error(Kind::SourceAccess, Stage::Prepare))?;
    if stack.config.files_on_host && !refresh_uses_wrapper(&stack) {
      match periphery
        .request(GetComposeContentsOnHost {
          file_paths: stack.all_file_dependencies(),
          name: stack.name.clone(),
          run_directory: stack.config.run_directory.clone(),
        })
        .await
      {
        Ok(response)
          if legacy_files_source(
            &stack,
            &response.contents,
            &response.errors,
          ) =>
        {
          return Ok(RefreshResult::LegacyFiles {
            contents: response.contents,
            hash: None,
            message: None,
          });
        }
        Ok(_) => {}
        Err(_) => {
          warn!(stack = stack.id, "Legacy host source inspection failed; using Compose discovery");
        }
      }
    }
    periphery
      .request(request)
      .await
      .map(RefreshResult::Resolved)
      .map_err(resolver_request_error)
  }
  .await;
  let collection = crate::state::db_client()
    .stacks
    .clone_with_type::<Document>();
  let id = ObjectId::parse_str(&stack.id)?;
  // Rebase on concurrent cache writes without rerunning Compose.
  let mut initial_document: Option<Document> = None;
  for _ in 0..3 {
    let document = collection
      .find_one(doc! { "_id": id })
      .await?
      .context("Stack was removed during Compose discovery")?;
    if let Some(initial) = &initial_document {
      anyhow::ensure!(
        discovery_cache_unchanged(initial, &document),
        "Compose discovery changed before its result could be accepted"
      );
    } else {
      initial_document = Some(document.clone());
    }
    let mut current: Stack = bson::from_document(document.clone())?;
    crate::resource::contents::open_config::<Stack>(
      &current.id,
      &mut current.config,
    );
    crate::resource::contents::ensure_opened::<Stack>(
      &mut current.config,
    )?;
    crate::resource::contents::open_info::<Stack>(
      &current.id,
      &mut current.info,
    );
    let current_repo = if !current.config.files_on_host
      && !current.config.linked_repo.is_empty()
    {
      Some(
        crate::resource::get::<Repo>(&current.config.linked_repo)
          .await?,
      )
    } else {
      None
    };
    let current_generation =
      generation(&current, current_repo.as_ref())?;
    anyhow::ensure!(
      expected_generation == current_generation,
      "Compose resolution belongs to a stale configuration"
    );
    let mut info = match result.clone() {
      Ok(RefreshResult::LegacyFiles {
        contents,
        hash,
        message,
      }) => {
        let source_identity = identity
          .clone()
          .context("Legacy source has no request identity")?;
        let mut info = current.info.clone();
        info.latest_services = super::services::declared_services(
          &current,
          &current.project_name(true),
          contents
            .iter()
            .map(|file| (file.path.as_str(), file.contents.as_str())),
          &super::services::latest_image_digests(&current),
        );
        info.missing_files.clear();
        info.remote_contents = Some(contents);
        info.remote_errors = Some(Vec::new());
        info.latest_hash = hash;
        info.latest_message = message;
        info.resolution =
          Some(ComposeResolutionState::Legacy { source_identity });
        info
      }
      result => accept(
        current.info,
        identity.as_ref(),
        result.map(|result| match result {
          RefreshResult::Resolved(response) => response,
          RefreshResult::LegacyFiles { .. } => unreachable!(),
        }),
        &current_generation,
      )?,
    };
    let failure = match &info.resolution {
      Some(ComposeResolutionState::Failed { error, .. }) => {
        Some(error.clone())
      }
      _ => None,
    };
    crate::resource::contents::seal_info::<Stack>(
      &current.id,
      &mut info,
    )?;
    let mut filter = doc! { "_id": id, "name": &current.name };
    for field in ["config", "info"] {
      filter.insert(
        field,
        document.get(field).cloned().unwrap_or(bson::Bson::Null),
      );
    }
    let updated = collection
      .update_one(
        filter,
        doc! { "$set": { "info": info.to_document()? } },
      )
      .await?;
    if updated.matched_count == 0 {
      continue;
    }
    if let Some(error) = failure {
      warn!(stack = stack.id, category = ?error.category, stage = ?error.stage, "Compose discovery failed");
      return Err(error.into());
    }
    return Ok(());
  }
  anyhow::bail!(
    "Stack changed before Compose discovery could be accepted"
  )
}

pub async fn ensure_current(stack: &Stack) -> anyhow::Result<()> {
  let repo = if !stack.config.files_on_host
    && !stack.config.linked_repo.is_empty()
  {
    Some(
      crate::resource::get::<Repo>(&stack.config.linked_repo).await?,
    )
  } else {
    None
  };
  if !uses_discovery(stack, repo.as_ref()) {
    return Ok(());
  }
  if let Some(ComposeResolutionState::Legacy { source_identity }) =
    &stack.info.resolution
  {
    let mut info = stack.info.clone();
    crate::resource::contents::open_info::<Stack>(
      &stack.id, &mut info,
    );
    let commit = match &source_identity.source {
      ComposeResolutionSource::Host { .. } => None,
      ComposeResolutionSource::Repository { commit_id, .. } => {
        Some(commit_id.as_str())
      }
      ComposeResolutionSource::Ui => {
        anyhow::bail!("Invalid legacy Compose source identity")
      }
    };
    anyhow::ensure!(
      *source_identity
        == request(stack.clone(), repo.clone(), commit)?
          .request_identity
        && info.remote_contents.as_deref().is_some_and(|files| {
          legacy_files_source(
            stack,
            files,
            info.remote_errors.as_deref().unwrap_or(&[]),
          )
        })
        && info.remote_errors.is_some(),
      "Legacy Compose source refresh is stale or incomplete"
    );
    return Ok(());
  }
  let Some(ComposeResolutionState::Success(accepted)) =
    &stack.info.resolution
  else {
    anyhow::bail!(
      "A successful Compose source refresh is required before comparing or updating this stack"
    );
  };
  anyhow::ensure!(
    accepted.source_identity.request_identity.config_generation
      == generation(stack, repo.as_ref())?,
    "Compose resolution belongs to a stale configuration"
  );
  accepted.source_identity.observed_snapshot.validate(
    &accepted.source_identity.request_identity,
    &accepted.dependencies,
  )?;
  Ok(())
}

pub async fn ensure_change_comparable(
  stack: &Stack,
) -> anyhow::Result<()> {
  ensure_current(stack).await
}

fn interpolate_request(
  request: &mut ResolveComposeStack,
  variables: &std::collections::HashMap<String, String>,
  secrets: &std::collections::HashMap<String, String>,
) -> anyhow::Result<()> {
  let mut interpolator =
    interpolate::Interpolator::new(Some(variables), secrets);
  if !request.stack.config.skip_secret_interp {
    interpolator.interpolate_string(
      &mut request.stack.config.compose_cmd_wrapper,
    )?;
    if !request.stack.config.files_on_host {
      interpolator
        .interpolate_string(&mut request.stack.config.environment)?;
    }
    if request.request_identity.source == ComposeResolutionSource::Ui
    {
      interpolator.interpolate_string(
        &mut request.stack.config.file_contents,
      )?;
      for file in &mut request.stack.config.inline_files {
        interpolator.interpolate_string(&mut file.contents)?;
      }
    }
  }
  if let Some(repo) = &mut request.repo
    && !repo.config.skip_secret_interp
  {
    interpolator.interpolate_string(&mut repo.config.environment)?;
  }
  request.replacers.extend(interpolator.secret_replacers);
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  use komodo_client::entities::{ImageDigest, stack::*};
  use periphery_client::api::compose::ResolveComposeStackResponse;

  #[test]
  fn compose_discovery_retry_rejects_changed_discovery_cache() {
    let before = doc! { "info": {
      "resolution": { "snapshot": "old" },
      "remote_contents": ["old"],
      "latest_services": [{ "image_digest": "old" }],
      "comparison_resolution": "old",
    }};
    let digest_update = doc! { "info": {
      "resolution": { "snapshot": "old" },
      "remote_contents": ["old"],
      "latest_services": [{ "image_digest": "new" }],
      "comparison_resolution": "new",
    }};
    assert!(discovery_cache_unchanged(&before, &digest_update));

    for (field, value) in [
      ("resolution", bson::Bson::String("new".into())),
      ("remote_contents", bson::Bson::Array(vec![])),
      ("remote_errors", bson::Bson::Array(vec![])),
      ("missing_files", bson::Bson::Array(vec![])),
      ("latest_hash", bson::Bson::String("new".into())),
      ("latest_message", bson::Bson::String("new".into())),
    ] {
      let mut changed = digest_update.clone();
      changed
        .get_document_mut("info")
        .unwrap()
        .insert(field, value);
      assert!(
        !discovery_cache_unchanged(&before, &changed),
        "{field}"
      );
    }
  }

  #[test]
  fn compose_include_legacy_ui_sources_do_not_require_new_operation()
  {
    let mut stack = Stack::default();
    stack.config.file_contents =
      "services:\n  web:\n    image: nginx\n".into();
    assert!(!uses_discovery(&stack, None));

    for source in [
      "include: [child.yaml]\nservices: {}",
      "services: {web: {extends: {file: other.yaml, service: web}}}",
      "[[COMPOSE]]",
      "not: [valid",
    ] {
      stack.config.file_contents = source.into();
      assert!(uses_discovery(&stack, None), "{source}");
    }
    stack.config.file_contents = "services: {}".into();
    stack.config.compose_cmd_wrapper =
      "wrapper [[COMPOSE_COMMAND]]".into();
    stack.config.compose_cmd_wrapper_include = vec!["up".into()];
    assert!(!uses_discovery(&stack, None));
    stack.config.compose_cmd_wrapper_include = vec!["config".into()];
    assert!(uses_discovery(&stack, None));
    stack.config.compose_cmd_wrapper.clear();
    stack.config.inline_files.push(FileContents {
      path: "child.yaml".into(),
      contents: "services: {}".into(),
    });
    assert!(uses_discovery(&stack, None));
  }

  #[test]
  fn compose_include_legacy_host_requires_complete_self_contained_roots()
   {
    use komodo_client::entities::stack::StackRemoteFileContents;
    let mut stack = Stack::default();
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    let mut files = vec![StackRemoteFileContents {
      path: "compose.yaml".into(),
      contents: "services:\n  web:\n    image: nginx\n".into(),
      ..Default::default()
    }];
    assert!(legacy_files_source(&stack, &files, &[]));
    for source in [
      "include: [child.yaml]\nservices: {}",
      "services: {web: {extends: {file: other.yaml, service: web}}}",
      "[[COMPOSE]]",
      "not: [valid",
    ] {
      files[0].contents = source.into();
      assert!(!legacy_files_source(&stack, &files, &[]), "{source}");
    }
    files[0].contents = "services: {}".into();
    stack.config.file_paths =
      vec!["compose.yaml".into(), "override.yaml".into()];
    assert!(!legacy_files_source(&stack, &files, &[]));
    files.push(StackRemoteFileContents {
      path: "override.yaml".into(),
      contents: "services:\n  second:\n    image: alpine\n".into(),
      ..Default::default()
    });
    assert!(legacy_files_source(&stack, &files, &[]));
    files[1].contents = "include: [child.yaml]".into();
    assert!(!legacy_files_source(&stack, &files, &[]));
    files[0].contents = "services: {web: {image: nginx}}".into();
    files[1].contents = "services: {web: {image: alpine}}".into();
    assert!(!legacy_files_source(&stack, &files, &[]));
    files[0].contents = "services: {}".into();
    files[1].contents = "services: {}".into();
    assert!(!legacy_files_source(&stack, &[], &[]));
    stack
      .config
      .config_files
      .push(StackFileDependency::full_redeploy("config.txt".into()));
    assert!(!legacy_files_source(&stack, &files, &[]));
    stack.config.config_files.clear();
    assert!(!legacy_files_source(
      &stack,
      &files,
      &[FileContents {
        path: "compose.yaml".into(),
        contents: "missing".into()
      }]
    ));
    stack.config.compose_cmd_wrapper = "[[COMPOSE_COMMAND]]".into();
    stack.config.compose_cmd_wrapper_include = vec!["up".into()];
    assert!(legacy_files_source(&stack, &files, &[]));
    stack.config.compose_cmd_wrapper_include = vec!["config".into()];
    assert!(!legacy_files_source(&stack, &files, &[]));
  }

  #[tokio::test]
  async fn compose_include_legacy_host_decisions_require_current_source()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    stack.info.resolution = Some(ComposeResolutionState::Legacy {
      source_identity: request(stack.clone(), None, None)?
        .request_identity,
    });
    stack.info.remote_contents =
      Some(vec![StackRemoteFileContents {
        path: "compose.yaml".into(),
        contents: "services: {web: {image: nginx}}".into(),
        ..Default::default()
      }]);
    stack.info.remote_errors = Some(Vec::new());
    ensure_change_comparable(&stack).await?;
    let mut changed = stack.clone();
    changed.config.run_directory = "other".into();
    assert!(ensure_change_comparable(&changed).await.is_err());
    let mut missing = stack.clone();
    missing.info.remote_contents = None;
    assert!(ensure_change_comparable(&missing).await.is_err());
    let mut includes = stack;
    includes.info.remote_contents.as_mut().unwrap()[0].contents =
      "include: [child.yaml]".into();
    assert!(ensure_change_comparable(&includes).await.is_err());
    Ok(())
  }

  #[tokio::test]
  async fn compose_include_legacy_host_accepts_sealed_cached_files()
  -> anyhow::Result<()> {
    crate::encryption::init_test_keys();
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    stack.info.resolution = Some(ComposeResolutionState::Legacy {
      source_identity: request(stack.clone(), None, None)?
        .request_identity,
    });
    stack.info.remote_contents =
      Some(vec![StackRemoteFileContents {
        path: "compose.yaml".into(),
        contents: "services: {web: {image: nginx}}".into(),
        ..Default::default()
      }]);
    stack.info.remote_errors = Some(Vec::new());
    crate::resource::contents::seal_info::<Stack>(
      &stack.id,
      &mut stack.info,
    )?;
    let sealed = stack.info.remote_contents.as_ref().unwrap()[0]
      .contents
      .clone();
    ensure_change_comparable(&stack).await?;
    assert_eq!(
      stack.info.remote_contents.as_ref().unwrap()[0].contents,
      sealed
    );

    crate::resource::contents::open_info::<Stack>(
      &stack.id,
      &mut stack.info,
    );
    stack.info.remote_contents.as_mut().unwrap()[0].contents =
      "include: [child.yaml]".into();
    crate::resource::contents::seal_info::<Stack>(
      &stack.id,
      &mut stack.info,
    )?;
    assert!(ensure_change_comparable(&stack).await.is_err());
    Ok(())
  }

  #[tokio::test]
  async fn compose_include_legacy_repository_decisions_require_current_source()
  -> anyhow::Result<()> {
    crate::encryption::init_test_keys();
    let mut stack = Stack::default();
    stack.id = "b".repeat(24);
    stack.config.repo = "fixture/project".into();
    stack.config.git_provider = "git.example.invalid".into();
    let revision = "c".repeat(40);
    let identity =
      request(stack.clone(), None, Some(&revision))?.request_identity;
    stack.info.resolution = Some(ComposeResolutionState::Legacy {
      source_identity: identity,
    });
    stack.info.remote_contents =
      Some(vec![StackRemoteFileContents {
        path: "compose.yaml".into(),
        contents: "services: {web: {image: nginx}}".into(),
        ..Default::default()
      }]);
    stack.info.remote_errors = Some(Vec::new());
    ensure_change_comparable(&stack).await?;
    let mut sealed = stack.clone();
    crate::resource::contents::seal_info::<Stack>(
      &sealed.id,
      &mut sealed.info,
    )?;
    ensure_change_comparable(&sealed).await?;
    let mut changed = stack.clone();
    changed.config.branch = "other".into();
    assert!(ensure_change_comparable(&changed).await.is_err());
    let mut includes = stack;
    includes.info.remote_contents.as_mut().unwrap()[0].contents =
      "include: [child.yaml]".into();
    assert!(ensure_change_comparable(&includes).await.is_err());
    Ok(())
  }

  #[test]
  fn compose_include_older_periphery_failure_is_actionable_and_redacted()
   {
    let error = resolver_request_error(anyhow::anyhow!(
      "Unknown operation; synthetic-secret"
    ));
    assert_eq!(
      error.category,
      ComposeResolutionErrorKind::UnsupportedCapability
    );
    assert_eq!(error.stage, ComposeResolutionStage::Prepare);
    assert!(error.message.contains("compatible Periphery version"));
    assert!(!error.message.contains("synthetic-secret"));
  }

  #[test]
  fn compose_include_inline_core_interpolates_sources_without_hooks_and_binds_generation()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.file_contents = "include: [child.yaml]".into();
    stack.config.inline_files = vec![FileContents {
      path: "child.yaml".into(),
      contents: "services: {child: {image: '[[IMAGE]]'}}".into(),
    }];
    stack.config.pre_deploy.command = "[[UNUSED_HOOK]]".into();
    let initial = generation(&stack, None)?;
    let mut request = super::request(stack.clone(), None, None)?;
    assert!(matches!(
      request.request_identity.source,
      ComposeResolutionSource::Ui
    ));
    interpolate_request(
      &mut request,
      &HashMap::new(),
      &HashMap::from([("IMAGE".into(), "synthetic-secret".into())]),
    )?;
    assert!(
      request.stack.config.inline_files[0]
        .contents
        .contains("synthetic-secret")
    );
    assert_eq!(
      request.stack.config.pre_deploy.command,
      "[[UNUSED_HOOK]]"
    );
    assert_eq!(request.request_identity.config_generation, initial);
    stack.config.inline_files[0].contents.push('\n');
    assert_ne!(generation(&stack, None)?, initial);
    Ok(())
  }

  #[test]
  fn compose_include_core_interpolates_only_effective_discovery_fields()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.repo = "synthetic/repository".into();
    stack.config.environment =
      "IMAGE=[[IMAGE]]\nTOKEN=[[TOKEN]]".into();
    stack.config.compose_cmd_wrapper =
      "TOKEN=[[TOKEN]] [[COMPOSE_COMMAND]]".into();
    stack.config.pre_deploy.command = "[[UNUSED_HOOK]]".into();
    let mut request = request(stack, None, Some(&"b".repeat(40)))?;
    let variables =
      HashMap::from([("IMAGE".into(), "synthetic/image".into())]);
    let secrets =
      HashMap::from([("TOKEN".into(), "synthetic-secret".into())]);
    interpolate_request(&mut request, &variables, &secrets)?;
    assert!(
      request
        .stack
        .config
        .environment
        .contains("IMAGE=synthetic/image")
    );
    assert!(
      request
        .stack
        .config
        .environment
        .contains("TOKEN=synthetic-secret")
    );
    assert!(
      request
        .stack
        .config
        .compose_cmd_wrapper
        .contains("[[COMPOSE_COMMAND]]")
    );
    assert_eq!(
      request.stack.config.pre_deploy.command,
      "[[UNUSED_HOOK]]"
    );
    assert!(
      request
        .replacers
        .iter()
        .any(|(value, _)| value == "synthetic-secret")
    );
    request.stack.config.files_on_host = true;
    request.stack.config.environment =
      "TOKEN=[[UNDEPLOYED_HOST_SECRET]]".into();
    request.stack.config.compose_cmd_wrapper.clear();
    interpolate_request(
      &mut request,
      &HashMap::new(),
      &HashMap::new(),
    )?;
    assert_eq!(
      request.stack.config.environment,
      "TOKEN=[[UNDEPLOYED_HOST_SECRET]]"
    );
    request.stack.config.skip_secret_interp = true;
    request.stack.config.compose_cmd_wrapper =
      "[[TOKEN]] [[COMPOSE_COMMAND]]".into();
    interpolate_request(&mut request, &variables, &secrets)?;
    assert_eq!(
      request.stack.config.compose_cmd_wrapper,
      "[[TOKEN]] [[COMPOSE_COMMAND]]"
    );
    Ok(())
  }

  #[tokio::test]
  async fn compose_include_core_decisions_require_current_success()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    assert!(ensure_current(&stack).await.is_err());
    let identity =
      request(stack.clone(), None, None)?.request_identity;
    let dependency = DerivedComposeDependency {
      path: "compose.yaml".into(),
      project_directory: ".".into(),
      kind: ComposeDependencyKind::Compose,
      fingerprint: "a".repeat(64),
      requires: StackFileRequires::Redeploy,
      services: Vec::new(),
    };
    stack.info.resolution = Some(ComposeResolutionState::Success(
      AcceptedComposeResolution {
        source_identity: ComposeSourceIdentity {
          request_identity: identity,
          observed_snapshot: ObservedComposeSnapshot {
            complete: true,
            commit_id: None,
            config_generation: None,
            dependency_fingerprints: vec![
              dependency.observed_fingerprint(),
            ],
          },
        },
        dependencies: vec![dependency],
      },
    ));
    ensure_current(&stack).await?;
    if let Some(ComposeResolutionState::Success(accepted)) =
      &mut stack.info.resolution
    {
      accepted.source_identity.observed_snapshot.complete = false;
    }
    ensure_current(&stack).await?;
    ensure_change_comparable(&stack).await?;
    let mut swarm = stack.clone();
    swarm.config.swarm_id = "swarm".into();
    ensure_change_comparable(&swarm).await?;
    let mut inactive = stack.clone();
    inactive.config.files_on_host = false;
    ensure_change_comparable(&inactive).await?;
    if let Some(ComposeResolutionState::Success(accepted)) =
      &mut stack.info.resolution
    {
      accepted.source_identity.observed_snapshot.complete = true;
    }
    stack.config.environment = "IMAGE=new".into();
    assert!(ensure_current(&stack).await.is_err());
    stack.info.resolution = Some(ComposeResolutionState::Failed {
      source_identity: None,
      error: safe_error(
        ComposeResolutionErrorKind::Timeout,
        ComposeResolutionStage::Config,
      ),
    });
    assert!(ensure_current(&stack).await.is_err());
    stack.config.swarm_id = "swarm".into();
    ensure_current(&stack).await?;
    Ok(())
  }

  #[tokio::test]
  async fn compose_include_core_serializes_refreshes_but_not_other_stacks()
   {
    let first = acquire_slot("same-stack").await;
    let other = acquire_slot("other-stack").await;
    let waiting = tokio::time::timeout(
      std::time::Duration::from_millis(20),
      acquire_slot("same-stack"),
    )
    .await;
    assert!(waiting.is_err());
    drop(first);
    let second = acquire_slot("same-stack").await;
    drop((second, other));
  }

  #[test]
  fn compose_include_core_accepts_snapshot_by_name_and_clears_failed_latest_only()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    stack.info.latest_services = vec![StackServiceNames {
      service_name: "app".into(),
      container_name: "old-app".into(),
      image: "synthetic/app".into(),
      image_digest: Some(ImageDigest::new(
        "synthetic/app",
        "sha256:old",
      )),
    }];
    stack.info.deployed_services =
      Some(stack.info.latest_services.clone());
    stack.info.deployed_contents =
      Some(vec![komodo_client::entities::FileContents {
        path: "compose.yaml".into(),
        contents: "deployed".into(),
      }]);
    stack.info.deployed_config = Some("deployed config".into());
    stack.info.deployed_hash = Some("deployed-hash".into());
    stack.info.deployed_message = Some("deployed message".into());
    stack.info.latest_hash = Some("latest-hash".into());
    stack.info.latest_message = Some("latest message".into());
    let root =
      komodo_client::entities::stack::StackRemoteFileContents {
        path: "compose.yaml".into(),
        contents: "include: [nested/compose.yaml]".into(),
        ..Default::default()
      };
    let nested =
      komodo_client::entities::stack::StackRemoteFileContents {
        path: "nested/compose.yaml".into(),
        contents: "services: {app: {image: synthetic/app}}".into(),
        ..Default::default()
      };
    stack.info.remote_contents = Some(vec![root.clone()]);
    let request = request(stack.clone(), None, None)?;
    let identity = request.request_identity;
    let dependency = DerivedComposeDependency {
      path: "compose.yaml".into(),
      project_directory: ".".into(),
      kind: ComposeDependencyKind::Compose,
      fingerprint: "a".repeat(64),
      requires: StackFileRequires::Redeploy,
      services: Vec::new(),
    };
    let response = ResolveComposeStackResponse::Success {
      request_identity: identity.clone(),
      observed_snapshot: ObservedComposeSnapshot {
        complete: true,
        commit_id: None,
        config_generation: None,
        dependency_fingerprints: vec![
          dependency.observed_fingerprint(),
        ],
      },
      services: vec![
        StackServiceNames {
          service_name: "new".into(),
          container_name: "p-new".into(),
          image: "synthetic/new".into(),
          image_digest: None,
        },
        StackServiceNames {
          service_name: "app".into(),
          container_name: "p-app".into(),
          image: "synthetic/app".into(),
          image_digest: None,
        },
      ],
      dependencies: vec![dependency],
      contents: vec![root, nested],
      commit_hash: None,
      commit_message: None,
    };
    let generation = &identity.config_generation;
    let info = accept(
      stack.info.clone(),
      Some(&identity),
      Ok(response.clone()),
      generation,
    )?;
    assert!(info.latest_services[0].image_digest.is_none());
    assert_eq!(
      info.latest_services[1]
        .image_digest
        .as_ref()
        .map(ImageDigest::as_str),
      stack.info.latest_services[0]
        .image_digest
        .as_ref()
        .map(ImageDigest::as_str)
    );
    assert!(matches!(
      info.resolution,
      Some(ComposeResolutionState::Success(_))
    ));
    assert_eq!(
      info
        .remote_contents
        .as_ref()
        .unwrap()
        .iter()
        .map(|file| file.path.as_str())
        .collect::<Vec<_>>(),
      ["compose.yaml", "nested/compose.yaml"]
    );
    assert_eq!(
      serde_json::to_value(&info.deployed_contents)?,
      serde_json::to_value(&stack.info.deployed_contents)?
    );
    assert!(
      accept(
        stack.info.clone(),
        Some(&identity),
        Ok(response),
        "new-generation"
      )
      .is_err()
    );
    for (kind, path, message) in [
      (
        ComposeResolutionErrorKind::MissingSource,
        Some("nested/missing.yaml"),
        "Required include is missing",
      ),
      (
        ComposeResolutionErrorKind::UnsupportedCapability,
        None,
        "Compose include capability is unavailable",
      ),
      (
        ComposeResolutionErrorKind::Timeout,
        None,
        "Compose discovery timed out",
      ),
    ] {
      let mut error = ComposeResolutionError::new(
        kind,
        ComposeResolutionStage::Config,
      );
      error.path = path.map(str::to_owned);
      error.message = message.into();
      let failed = accept(
        stack.info.clone(),
        Some(&identity),
        Err(error),
        generation,
      )?;
      assert!(failed.latest_services.is_empty());
      assert_eq!(
        serde_json::to_value(&failed.deployed_services)?,
        serde_json::to_value(&stack.info.deployed_services)?
      );
      assert_eq!(
        serde_json::to_value(&failed.deployed_contents)?,
        serde_json::to_value(&stack.info.deployed_contents)?
      );
      assert_eq!(failed.deployed_config, stack.info.deployed_config);
      assert_eq!(failed.deployed_hash, stack.info.deployed_hash);
      assert_eq!(
        failed.deployed_message,
        stack.info.deployed_message
      );
      assert!(failed.latest_hash.is_none());
      assert!(failed.latest_message.is_none());
      assert!(failed.remote_contents.is_none());
      assert_eq!(
        failed.missing_files,
        path.map(str::to_owned).into_iter().collect::<Vec<_>>()
      );
      assert!(failed.remote_errors.as_ref().is_some_and(|errors| {
        errors.len() == 1
          && errors[0].path == path.unwrap_or("Compose resolution")
          && errors[0].contents == message
      }));
      assert!(matches!(
        failed.resolution,
        Some(ComposeResolutionState::Failed { .. })
      ));
    }
    Ok(())
  }

  #[test]
  fn compose_include_core_request_uses_full_revision_and_effective_source()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.repo = "synthetic/stack".into();
    stack.config.file_contents = "services: {previous_ui: {}}".into();
    stack.config.file_paths =
      vec!["override.yaml".into(), "compose.yaml".into()];
    let selected = "b".repeat(40);
    let request = request(stack.clone(), None, Some(&selected))?;
    assert!(matches!(request.request_identity.source,
      ComposeResolutionSource::Repository { commit_id, repository, .. }
        if commit_id == selected && repository == "synthetic/stack"));
    assert_eq!(
      request.stack.compose_file_paths(),
      ["override.yaml", "compose.yaml"]
    );
    assert!(
      super::request(stack.clone(), None, Some(&selected[..7]))
        .is_err()
    );
    assert!(super::request(stack.clone(), None, None).is_err());
    let mut repo = Repo::default();
    repo.id = "c".repeat(24);
    repo.config.repo = "synthetic/linked".into();
    stack.config.linked_repo = repo.id.clone();
    let request = super::request(
      stack.clone(),
      Some(repo.clone()),
      Some(&selected),
    )?;
    assert!(matches!(request.request_identity.source,
      ComposeResolutionSource::Repository { repository, .. } if repository == "synthetic/linked"));
    let before = generation(&stack, Some(&repo))?;
    repo.config.environment = "IMAGE=changed".into();
    assert_ne!(before, generation(&stack, Some(&repo))?);
    Ok(())
  }

  #[test]
  fn compose_include_core_host_routing_and_generation_exclude_cache_state()
  -> anyhow::Result<()> {
    let mut stack = Stack::default();
    stack.id = "a".repeat(24);
    stack.config.files_on_host = true;
    stack.config.server_id = "server".into();
    assert!(uses_discovery(&stack, None));
    let before = generation(&stack, None)?;
    let request = request(stack.clone(), None, None)?;
    assert!(matches!(
      request.request_identity.source,
      ComposeResolutionSource::Host { .. }
    ));
    stack.info.latest_hash = Some("cache-only".into());
    assert_eq!(before, generation(&stack, None)?);
    stack.config.compose_cmd_wrapper_include = vec!["config".into()];
    assert_ne!(before, generation(&stack, None)?);
    stack.config.swarm_id = "swarm".into();
    assert!(!uses_discovery(&stack, None));
    stack.config.swarm_id.clear();
    stack.config.files_on_host = false;
    stack.config.file_contents = "services: {}".into();
    assert!(!uses_discovery(&stack, None));
    Ok(())
  }
}
