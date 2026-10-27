use std::{
  collections::HashMap, path::PathBuf, str::FromStr as _,
  sync::OnceLock, time::Duration,
};

use anyhow::{Context, anyhow};
use database::{
  bson::{Document, from_bson, oid::ObjectId, to_bson},
  mungos::mongodb::{Collection, bson::doc},
};
use formatting::format_serror;
use futures_util::{StreamExt as _, stream::FuturesOrdered};
use komodo_client::{
  api::{execute::DeployStack, write::*},
  entities::{
    ImageDigest, NoData, Operation, RepoExecutionArgs,
    ResourceTarget, SwarmOrServer,
    alert::{Alert, AlertData, SeverityLevel},
    all_logs_success,
    deployment::extract_registry_domain,
    komodo_timestamp,
    permission::PermissionLevel,
    repo::Repo,
    resource::ResourceQuery,
    stack::{
      Stack, StackServiceNames, StackServiceWithUpdate, StackState,
    },
    update::Update,
    user::{auto_redeploy_user, stack_user, system_user},
  },
};
use mogh_cache::SetCache;
use mogh_error::{AddStatusCode as _, StatusCode};
use mogh_resolver::Resolve;
use periphery_client::api::compose::WriteComposeContentsToHost;

use crate::helpers::mask::SecretMasker;
use crate::{
  alert::send_alerts,
  api::execute::{self, ExecuteRequest, ExecutionResult},
  config::core_config,
  helpers::{
    git_token_for,
    query::{get_all_tags, get_swarm_or_server},
    swarm_or_server_request,
    update::{add_update, make_update, poll_update_until_complete},
    validations::contained_write_path,
  },
  permission::get_check_permissions,
  resource::{self, list_full_for_user_using_pattern},
  stack::{
    services::extract_services_from_stack, setup_stack_execution,
  },
  state::{db_client, image_digest_cache, stack_status_cache},
};

use super::WriteArgs;

/// How long an auto update waits for its DeployStack to finish, to
/// send the StackAutoUpdated alert. A deploy which never finishes (eg.
/// a hung Docker daemon) mustn't hold up whatever waits for the auto
/// update, like GlobalAutoUpdate. The deploy itself goes on, it's
/// just not waited for.
const AUTO_UPDATE_WAIT: Duration = Duration::from_secs(60 * 60);

impl Resolve<WriteArgs> for CreateStack {
  #[instrument(
    "CreateStack",
    skip_all,
    fields(
      operator = user.id,
      stack = self.name,
      config = resource::secrets::redacted_partial_json::<Stack>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Stack> {
    resource::create::<Stack>(&self.name, self.config, None, user)
      .await
  }
}

impl Resolve<WriteArgs> for CopyStack {
  #[instrument(
    "CopyStack",
    skip_all,
    fields(
      operator = user.id,
      stack = self.name,
      copy_stack = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Stack> {
    let mut source = get_check_permissions::<Stack>(
      &self.id,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The secrets and file contents are copied if the user can write
    // to the source. Otherwise the secrets are redacted (and cleared on
    // create), and the secrets in the compose file contents masked.
    let open = resource::secrets::user_can_open_secrets::<Stack>(
      user, &source.id,
    )
    .await?;
    resource::secrets::open_or_redact_config::<Stack>(
      &source.id,
      &mut source.config,
      open,
    );
    if !open && !source.config.file_contents.is_empty() {
      source.config.file_contents = SecretMasker::load()
        .await
        .context("Failed to load secrets to mask the file contents")?
        .mask(&source.config.file_contents);
    }
    let Stack { config, .. } = source;

    resource::create::<Stack>(&self.name, config.into(), None, user)
      .await
  }
}

impl Resolve<WriteArgs> for DeleteStack {
  #[instrument(
    "DeleteStack",
    skip_all,
    fields(
      operator = user.id,
      stack = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Stack> {
    Ok(resource::delete::<Stack>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateStack {
  #[instrument(
    "UpdateStack",
    skip_all,
    fields(
      operator = user.id,
      stack = self.id,
      update = resource::secrets::redacted_partial_json::<Stack>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Stack> {
    let compose_update = self.config.linked_repo.is_some()
      || self.config.repo.is_some()
      || self.config.files_on_host.is_some()
      || self.config.file_contents.is_some();

    let stack =
      resource::update::<Stack>(&self.id, self.config, user).await?;

    if compose_update {
      tokio::spawn(async move {
        let _ = (CheckStackForUpdate {
          stack: self.id,
          skip_auto_update: false,
          wait_for_auto_update: false,
          skip_cache_refresh: true,
        })
        .resolve(&WriteArgs {
          user: system_user().to_owned(),
          authenticated_at: None,
        })
        .await;
      });
    }

    Ok(stack)
  }
}

impl Resolve<WriteArgs> for RenameStack {
  #[instrument(
    "RenameStack",
    skip_all,
    fields(
      operator = user.id,
      stack = self.id,
      new_name = self.name
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(resource::rename::<Stack>(&self.id, &self.name, user).await?)
  }
}

impl Resolve<WriteArgs> for WriteStackFileContents {
  #[instrument(
    "WriteStackFileContents",
    skip_all,
    fields(
      operator = user.id,
      stack = self.stack,
      path = self.file_path,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let WriteStackFileContents {
      stack,
      file_path,
      contents,
    } = self;
    let stack = get_check_permissions::<Stack>(
      &stack,
      user,
      PermissionLevel::Write.into(),
    )
    .await?;

    if !stack.config.files_on_host
      && stack.config.repo.is_empty()
      && stack.config.linked_repo.is_empty()
    {
      return Err(anyhow!(
        "Stack is not configured to use Files on Host, Git Repo, or Linked Repo, can't write file contents"
      ).into());
    }

    let mut update =
      make_update(&stack, Operation::WriteStackContents, user);

    // Anyone who can read the Stack sees the Update.
    let masked = SecretMasker::load()
      .await
      .context("Failed to load secrets to mask the file contents")?
      .mask(&contents);
    update.push_simple_log("File contents to write", masked);

    let id = stack.id.clone();

    let update = if stack.config.files_on_host {
      write_stack_file_contents_on_host(
        stack, file_path, contents, update,
      )
      .await?
    } else {
      write_stack_file_contents_git(
        stack,
        &file_path,
        &contents,
        &user.username,
        update,
      )
      .await?
    };

    tokio::spawn(async move {
      let _ = (CheckStackForUpdate {
        stack: id,
        skip_auto_update: false,
        wait_for_auto_update: false,
        skip_cache_refresh: true,
      })
      .resolve(&WriteArgs {
        user: system_user().to_owned(),
        authenticated_at: None,
      })
      .await;
    });

    Ok(update)
  }
}

#[instrument("WriteStackFileContentsOnHost", skip_all)]
async fn write_stack_file_contents_on_host(
  stack: Stack,
  file_path: String,
  contents: String,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let swarm_or_server = get_swarm_or_server(
    &stack.config.swarm_id,
    &stack.config.server_id,
  )
  .await?;

  let res = swarm_or_server_request(
    &swarm_or_server,
    WriteComposeContentsToHost {
      name: stack.name,
      run_directory: stack.config.run_directory,
      file_path,
      contents,
    },
  )
  .await;

  match res {
    Ok(log) => {
      update.logs.push(log);
    }
    Err(e) => {
      update.push_error_log(
        "Write File Contents",
        format_serror(&e.into()),
      );
    }
  }

  if !all_logs_success(&update.logs) {
    update.finalize();
    update.id = add_update(update.clone()).await?;
    return Ok(update);
  }

  // Finish with a cache refresh
  if let Err(e) = (RefreshStackCache { stack: stack.id })
    .resolve(&WriteArgs {
      user: stack_user().to_owned(),
      authenticated_at: None,
    })
    .await
    .map_err(|e| e.error)
    .context(
      "Failed to refresh stack cache after writing file contents",
    )
  {
    update.push_error_log(
      "Refresh stack cache",
      format_serror(&e.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

#[instrument("WriteStackFileContentsGit", skip_all)]
async fn write_stack_file_contents_git(
  mut stack: Stack,
  file_path: &str,
  contents: &str,
  username: &str,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let mut repo = if !stack.config.linked_repo.is_empty() {
    crate::resource::get_stored::<Repo>(&stack.config.linked_repo)
      .await?
      .into()
  } else {
    None
  };
  let git_token = git_token_for(
    &stack.config.git_provider,
    &stack.config.git_account,
    &mut stack.config.git_https,
    repo.as_mut(),
  )
  .await?;

  let mut repo_args: RepoExecutionArgs = if let Some(repo) = &repo {
    repo.into()
  } else {
    (&stack).into()
  };
  let root = repo_args.unique_path(&core_config().repo_directory)?;
  repo_args.destination = Some(root.display().to_string());

  let file_path = stack
    .config
    .run_directory
    .parse::<PathBuf>()
    .context("Run directory is not a valid path")?
    .join(file_path);

  // Fail before touching the repo. The write
  // checks it again after the pull below.
  contained_write_path(&root, &file_path)
    .status_code(StatusCode::BAD_REQUEST)?;

  // The token for the push, given to git per command.
  let auth = git_token
    .as_deref()
    .map(|token| git::GitAuth::new(&repo_args, token))
    .transpose()?;

  // Ensure the folder is initialized as git repo.
  // This allows a new file to be committed on a branch that may not exist.
  if !root.join(".git").exists() {
    git::init_folder_as_repo(&root, &repo_args, &mut update.logs)
      .await;

    if !all_logs_success(&update.logs) {
      update.finalize();
      update.id = add_update(update.clone()).await?;
      return Ok(update);
    }
  }

  // Save this for later -- repo_args moved next.
  let branch = repo_args.branch.clone();
  // Pull latest changes to repo to ensure linear commit history
  match git::pull_or_clone(
    repo_args,
    &core_config().repo_directory,
    git_token,
  )
  .await
  .context("Failed to pull latest changes before commit")
  {
    Ok((res, _)) => update.logs.extend(res.logs),
    Err(e) => {
      update.push_error_log("Pull Repo", format_serror(&e.into()));
      update.finalize();
      update.id = add_update(update.clone()).await?;
      return Ok(update);
    }
  };

  if !all_logs_success(&update.logs) {
    update.finalize();
    update.id = add_update(update.clone()).await?;
    return Ok(update);
  }

  // This resets the local repo if the write / commit / push fails, so
  // the local changes don't mask the remote contents
  // when the stack cache is refreshed after.
  let commit_res = git::write_commit_file_or_reset(
    &format!("{username}: Write Stack File"),
    &root,
    &file_path,
    contents,
    &branch,
    auth.as_ref(),
  )
  .await;

  update.logs.extend(commit_res.logs);

  // Finish with a cache refresh
  if let Err(e) = (RefreshStackCache { stack: stack.id })
    .resolve(&WriteArgs {
      user: stack_user().to_owned(),
      authenticated_at: None,
    })
    .await
    .map_err(|e| e.error)
    .context(
      "Failed to refresh stack cache after writing file contents",
    )
  {
    update.push_error_log(
      "Refresh stack cache",
      format_serror(&e.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<WriteArgs> for RefreshStackCache {
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<NoData> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // stack should be able to do this.
    let stack = get_check_permissions::<Stack>(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;
    resource::refresh_stack_cache(stack).await?;
    Ok(NoData {})
  }
}

impl Resolve<WriteArgs> for CheckStackForUpdate {
  #[instrument(
    "CheckStackForUpdate",
    skip_all,
    fields(
      operator = user.id,
      stack = self.stack,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Self::Response> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // stack should be able to do this.
    let (stack, swarm_or_server) = setup_stack_execution(
      &self.stack,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    swarm_or_server.verify_has_target()?;

    check_stack_for_update_inner(
      stack.id,
      &swarm_or_server,
      self.skip_auto_update,
      self.wait_for_auto_update,
      self.skip_cache_refresh,
    )
    .await
    .map_err(Into::into)
  }
}

/// If it goes down the "update available" path,
/// only send alert if stack id + service is not in this cache.
/// If alert is sent, add ID to cache.
/// If later it goes down non "update available" path,
/// remove the id from cache, so next time it does another alert
/// will be sent.
fn stack_alert_sent_cache() -> &'static SetCache<(String, String)> {
  static CACHE: OnceLock<SetCache<(String, String)>> =
    OnceLock::new();
  CACHE.get_or_init(Default::default)
}

/// By service name: the image whose latest digest was checked, and
/// the digest (None when skipped, or when the check failed).
type CheckedDigests = HashMap<String, (String, Option<ImageDigest>)>;

/// The image a service's update check looks at: as deployed (after
/// any interpolation), or else as declared in the compose file.
fn image_to_check<'a>(
  deployed_services: Option<&'a [StackServiceNames]>,
  service: &'a StackServiceNames,
) -> &'a str {
  deployed_services
    .and_then(|deployed| {
      deployed.iter().find_map(|deployed| {
        (deployed.service_name == service.service_name)
          .then_some(deployed.image.as_str())
      })
    })
    .unwrap_or(&service.image)
}

/// The `latest_services` with the `checked` digests, on the services
/// whose image to check is still the one checked. The others keep
/// theirs (eg. a service added, or its image changed, by a refresh
/// meanwhile): the next check looks at them.
fn with_checked_digests(
  latest_services: &[StackServiceNames],
  deployed_services: Option<&[StackServiceNames]>,
  checked: &CheckedDigests,
) -> Vec<StackServiceNames> {
  latest_services
    .iter()
    .map(|service| {
      let mut service = service.clone();
      if let Some((image, digest)) =
        checked.get(&service.service_name)
        && image_to_check(deployed_services, &service) == image
      {
        service.image_digest = digest.clone();
      }
      service
    })
    .collect()
}

/// Stores the `checked` digests on the Stack's latest services as
/// they are now: read after the registry queries, as a refresh may
/// have replaced them meanwhile (eg. UpdateStack's, after a compose
/// edit, whose new service would otherwise be dropped again). Written
/// only when a digest changed, and only onto the very services read
/// (a refresh in between leaves the digests to the next check).
/// Returns the services with the digests.
async fn save_checked_digests(
  stacks: &Collection<Stack>,
  stack_id: &str,
  checked: &CheckedDigests,
) -> anyhow::Result<Vec<StackServiceNames>> {
  let id = ObjectId::from_str(stack_id)?;
  let stored = stacks
    .clone_with_type::<Document>()
    .find_one(doc! { "_id": id })
    .projection(doc! {
      "info.latest_services": 1,
      "info.deployed_services": 1,
    })
    .await
    .context("Failed to read the Stack services")?
    .context("Stack not found")?;
  let info = stored.get_document("info").ok();
  // As stored: the write is conditional on these exact services.
  let stored_latest =
    info.and_then(|info| info.get("latest_services"));
  let latest = stored_latest
    .map(|latest| from_bson::<Vec<StackServiceNames>>(latest.clone()))
    .transpose()
    .context("Failed to read the Stack latest services")?
    .unwrap_or_default();
  let deployed = info
    .and_then(|info| info.get("deployed_services"))
    .map(|deployed| {
      from_bson::<Option<Vec<StackServiceNames>>>(deployed.clone())
    })
    .transpose()
    .context("Failed to read the Stack deployed services")?
    .flatten();
  let updated =
    with_checked_digests(&latest, deployed.as_deref(), checked);
  let serialize = |services: &[StackServiceNames]| {
    to_bson(services)
      .context("Failed to serialize stack latest services to BSON")
  };
  let Some(stored_latest) = stored_latest else {
    return Ok(updated);
  };
  let updated_bson = serialize(&updated)?;
  if updated_bson == serialize(&latest)? {
    return Ok(updated);
  }
  let res = stacks
    .update_one(
      doc! { "_id": id, "info.latest_services": stored_latest },
      doc! { "$set": { "info.latest_services": updated_bson } },
    )
    .await
    .context("Failed to save the Stack latest image digests")?;
  if res.matched_count == 0 {
    debug!(
      "Stack {stack_id} services were replaced during the update check, the digests are left to the next check"
    );
  }
  Ok(updated)
}

/// First refresh stack cache, then save
/// latest available 'image_digest' for stack services
/// to database.
#[instrument(
  "CheckStackForUpdateInner",
  skip_all,
  fields(
    stack = stack,
  )
)]
pub async fn check_stack_for_update_inner(
  // ID or name.
  stack: String,
  swarm_or_server: &SwarmOrServer,
  skip_auto_update: bool,
  // Otherwise spawns task to run in background
  wait_for_auto_update: bool,
  skip_cache_refresh: bool,
) -> anyhow::Result<CheckStackForUpdateResponse> {
  if !skip_cache_refresh {
    (RefreshStackCache {
      stack: stack.clone(),
    })
    .resolve(&WriteArgs {
      user: system_user().to_owned(),
      authenticated_at: None,
    })
    .await
    .map_err(|e| e.error)
    .context("Failed to refresh stack cache before update check")?;
  }

  // Query again after refresh
  let mut stack = resource::get::<Stack>(&stack).await?;

  let cache = image_digest_cache();

  // The Stack's registry account (which the deploy logs in with)
  // applies to the images of its registry provider. Without it, the
  // check only works where the host already has a login for them.
  let registry_account = if stack.config.registry_provider.is_empty()
    || stack.config.registry_account.is_empty()
  {
    None
  } else {
    match crate::helpers::registry_token(
      &stack.config.registry_provider,
      &stack.config.registry_account,
    )
    .await
    {
      Ok(token) => {
        Some((stack.config.registry_account.clone(), token))
      }
      Err(e) => {
        warn!(
          "Failed to get registry token to check for update | Stack: {} | Error: {e:#}",
          stack.name
        );
        None
      }
    }
  };

  // By service: the image checked, and its latest digest (None when
  // skipped, or when the check failed).
  let mut checked = CheckedDigests::new();
  for service in &stack.info.latest_services {
    let image = image_to_check(
      stack.info.deployed_services.as_deref(),
      service,
    )
    .to_string();

    if image.is_empty() ||
      // Images with a hardcoded digest can't have update.
      image.contains('@') ||
      // Services explicitly excluded from global auto-update checks.
      // Manual checks should still evaluate all services.
      (wait_for_auto_update &&
        stack.config.auto_update_skip_services.contains(
          &service.service_name,
        ))
    {
      checked.insert(service.service_name.clone(), (image, None));
      continue;
    }
    let (account, token) = match &registry_account {
      Some((account, token))
        if extract_registry_domain(&image).is_ok_and(|domain| {
          domain == stack.config.registry_provider
        }) =>
      {
        (Some(account.clone()), token.clone())
      }
      _ => (None, None),
    };
    let digest = match cache
      .get(swarm_or_server, &image, account, token)
      .await
    {
      Ok(digest) => Some(digest),
      Err(e) => {
        warn!(
          "Failed to check for update | Stack: {} | Service: {} | Error: {e:#}",
          stack.name, service.service_name
        );
        None
      }
    };
    checked.insert(service.service_name.clone(), (image, digest));
  }

  stack.info.latest_services =
    save_checked_digests(&db_client().stacks, &stack.id, &checked)
      .await?;

  let alert_cache = stack_alert_sent_cache();

  let Some(status) = stack_status_cache().get(&stack.id).await else {
    alert_cache
      .retain(|(stack_id, _)| stack_id != &stack.id)
      .await;
    return Ok(CheckStackForUpdateResponse {
      services: extract_services_from_stack(&stack)
        .into_iter()
        .map(|service| StackServiceWithUpdate {
          latest_image: find_latest_image(
            &service.service_name,
            &service.image,
            &stack.info.latest_services,
          ),
          service: service.service_name,
          image: service.image,
          update_available: false,
        })
        .collect(),
      stack: stack.id,
    });
  };

  // Uses the lifecycle state (ignoring healthcheck results),
  // an update may be the fix for an unhealthy container.
  if status.curr.lifecycle_state != StackState::Running {
    alert_cache
      .retain(|(stack_id, _)| stack_id != &stack.id)
      .await;
    return Ok(CheckStackForUpdateResponse {
      stack: stack.id,
      services: status
        .curr
        .services
        .iter()
        .map(|service| StackServiceWithUpdate {
          latest_image: find_latest_image(
            &service.service,
            &service.image,
            &stack.info.latest_services,
          ),
          service: service.service.clone(),
          image: service.image.clone(),
          update_available: false,
        })
        .collect(),
    });
  }

  let mut services = Vec::new();

  for service in status.curr.services.iter() {
    let mut service_with_update = StackServiceWithUpdate {
      service: service.service.clone(),
      image: service.image.clone(),
      update_available: false,
      latest_image: find_latest_image(
        &service.service,
        &service.image,
        &stack.info.latest_services,
      ),
    };

    let Some(current_digests) = &service.image_digests else {
      services.push(service_with_update);
      continue;
    };

    let Some(latest_digest) =
      stack.info.latest_services.iter().find_map(|s| {
        if s.service_name == service.service {
          s.image_digest.clone()
        } else {
          None
        }
      })
    else {
      services.push(service_with_update);
      continue;
    };

    service_with_update.update_available =
      latest_digest.update_available(current_digests);

    if service_with_update.update_available
      && (skip_auto_update || !stack.config.auto_update)
      && !alert_cache
        .contains(&(stack.id.clone(), service.service.clone()))
        .await
    {
      // Send service update available alert
      alert_cache
        .insert((stack.id.clone(), service.service.clone()))
        .await;
      let ts = komodo_timestamp();
      let alert = Alert {
        id: Default::default(),
        ts,
        resolved: true,
        resolved_ts: ts.into(),
        level: SeverityLevel::Ok,
        target: ResourceTarget::Stack(stack.id.clone()),
        data: AlertData::StackImageUpdateAvailable {
          id: stack.id.clone(),
          name: stack.name.clone(),
          swarm_name: swarm_or_server
            .swarm_name()
            .map(str::to_string),
          swarm_id: swarm_or_server.swarm_id().map(str::to_string),
          server_name: swarm_or_server
            .server_name()
            .map(str::to_string),
          server_id: swarm_or_server.server_id().map(str::to_string),
          service: service.service.clone(),
          image: service.image.clone(),
        },
      };
      let res = db_client().alerts.insert_one(&alert).await;
      if let Err(e) = res {
        error!(
          "Failed to record StackImageUpdateAvailable to db | {e:#}"
        );
      }
      send_alerts(&[alert]).await;
    }

    services.push(service_with_update);
  }

  let services_with_update = services
    .iter()
    .filter(|service| service.update_available)
    .cloned()
    .collect::<Vec<_>>();

  if skip_auto_update
    || !stack.config.auto_update
    || services_with_update.is_empty()
  {
    return Ok(CheckStackForUpdateResponse {
      stack: stack.id,
      services,
    });
  }

  // Conservatively remove from alert cache so 'skip_auto_update'
  // doesn't cause alerts not to be sent on subsequent calls.
  alert_cache
    .retain(|(stack_id, _)| stack_id != &stack.id)
    .await;

  let deploy_services = if stack.config.auto_update_all_services
    // Swarm stacks don't support individual service deploy
    || !stack.config.swarm_id.is_empty()
  {
    Vec::new()
  } else {
    services_with_update
      .iter()
      .map(|service| service.service.clone())
      .collect()
  };

  let swarm_id = swarm_or_server.swarm_id().map(str::to_string);
  let swarm_name = swarm_or_server.swarm_name().map(str::to_string);
  let server_id = swarm_or_server.server_id().map(str::to_string);
  let server_name = swarm_or_server.server_name().map(str::to_string);

  let stack_id = stack.id.clone();

  let run = async move {
    match execute::inner_handler(
      ExecuteRequest::DeployStack(DeployStack {
        stack: stack.id.clone(),
        services: deploy_services,
        stop_time: None,
        // An auto update deploy has to pull, otherwise `compose up`
        // sees no change, the container keeps running the old digest,
        // and the very same update is found again on the next poll.
        // Only overridden when the Stack has `auto_pull` off, so the
        // override is logged just when it actually changes something.
        auto_pull: (!stack.config.auto_pull).then_some(true),
        force_recreate: None,
        destroy_before_deploy: None,
      }),
      auto_redeploy_user().to_owned(),
    )
    .await
    {
      Ok(res) => {
        let ExecutionResult::Single(update) = res else {
          unreachable!()
        };
        let update = match tokio::time::timeout(
          AUTO_UPDATE_WAIT,
          poll_update_until_complete(&update.id),
        )
        .await
        {
          Ok(Ok(update)) => update,
          Ok(Err(_)) => return,
          Err(_) => {
            warn!(
              "Auto update of Stack {} still running after {AUTO_UPDATE_WAIT:?}, not waiting for it",
              stack.name
            );
            return;
          }
        };
        if update.success {
          let ts = komodo_timestamp();
          let alert = Alert {
            id: Default::default(),
            ts,
            resolved: true,
            resolved_ts: ts.into(),
            level: SeverityLevel::Ok,
            target: ResourceTarget::Stack(stack.id.clone()),
            data: AlertData::StackAutoUpdated {
              id: stack.id.clone(),
              name: stack.name.clone(),
              swarm_id,
              swarm_name,
              server_id,
              server_name,
              images: services_with_update
                .iter()
                .map(|service| service.image.clone())
                .collect(),
            },
          };
          let res = db_client().alerts.insert_one(&alert).await;
          if let Err(e) = res {
            error!("Failed to record StackAutoUpdated to db | {e:#}");
          }
          send_alerts(&[alert]).await;
        }
      }
      Err(e) => {
        warn!("Failed to auto update Stack {} | {e:#}", stack.name)
      }
    }
  };

  if wait_for_auto_update {
    run.await
  } else {
    tokio::spawn(run);
  }

  Ok(CheckStackForUpdateResponse {
    stack: stack_id,
    services,
  })
}

fn find_latest_image(
  service_name: &str,
  current_image: &str,
  latest_services: &[StackServiceNames],
) -> Option<String> {
  latest_services.iter().find_map(|latest| {
    if latest.service_name == service_name
      && latest.image != current_image
    {
      Some(latest.image.clone())
    } else {
      None
    }
  })
}

//

impl Resolve<WriteArgs> for BatchCheckStackForUpdate {
  #[instrument(
    "BatchCheckStackForUpdate",
    skip_all,
    fields(
      operator = user.id,
      pattern = self.pattern,
      tags = self.tags.join(","),
      skip_auto_update = self.skip_auto_update,
      wait_for_auto_update = self.wait_for_auto_update,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let all_tags = if self.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };

    let stacks = list_full_for_user_using_pattern::<Stack>(
      &self.pattern,
      ResourceQuery {
        tags: self.tags,
        ..Default::default()
      },
      None,
      None,
      user,
      PermissionLevel::Execute.into(),
      &all_tags,
    )
    .await?;

    let res = stacks
      .into_iter()
      .map(|stack| async move {
        let swarm_or_server = get_swarm_or_server(
          &stack.config.swarm_id,
          &stack.config.server_id,
        )
        .await?;
        swarm_or_server.verify_has_target().map_err(|e| e.error)?;
        check_stack_for_update_inner(
          stack.id,
          &swarm_or_server,
          self.skip_auto_update,
          self.wait_for_auto_update,
          self.skip_cache_refresh,
        )
        .await
      })
      .collect::<FuturesOrdered<_>>()
      .collect::<Vec<_>>()
      .await
      .into_iter()
      .filter_map(|res| {
        res
          .inspect_err(|e| {
            warn!(
              "Failed to check stack for update in batch run | {e:#}"
            )
          })
          .ok()
      })
      .collect();
    Ok(res)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn service(
    name: &str,
    image: &str,
    digest: Option<&str>,
  ) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("stack-{name}"),
      image: image.to_string(),
      image_digest: digest
        .map(|digest| ImageDigest::new(image, digest)),
    }
  }

  fn digests(services: &[StackServiceNames]) -> Vec<Option<String>> {
    services
      .iter()
      .map(|service| {
        service.image_digest.as_ref().map(|d| format!("{d:?}"))
      })
      .collect()
  }

  /// The digests checked go to the services as they are after the
  /// registry queries: a service added meanwhile is kept (it was
  /// dropped again), one whose image changed keeps its digest.
  #[test]
  fn checked_digests_go_to_the_services_as_they_are_now() {
    let checked = CheckedDigests::from([
      (
        String::from("api"),
        (
          String::from("api:1"),
          Some(ImageDigest::new("api:1", "new")),
        ),
      ),
      (
        String::from("db"),
        (String::from("db:1"), Some(ImageDigest::new("db:1", "new"))),
      ),
      (String::from("skipped"), (String::from("x@sha"), None)),
    ]);
    let now = [
      service("api", "api:1", Some("old")),
      // Its compose image changed during the check.
      service("db", "db:2", Some("old")),
      // Added by a refresh during the check.
      service("worker", "worker:1", None),
      service("skipped", "x@sha", Some("stale")),
    ];
    let updated = with_checked_digests(&now, None, &checked);
    assert_eq!(
      updated
        .iter()
        .map(|s| s.service_name.as_str())
        .collect::<Vec<_>>(),
      ["api", "db", "worker", "skipped"]
    );
    assert_eq!(
      digests(&updated),
      digests(&[
        service("api", "api:1", Some("new")),
        service("db", "db:2", Some("old")),
        service("worker", "worker:1", None),
        service("skipped", "x@sha", None),
      ])
    );
    // The deployed image is the one checked, when deployed.
    let deployed = [service("db", "db:1", None)];
    let updated =
      with_checked_digests(&now, Some(&deployed), &checked);
    assert_eq!(
      digests(&updated[1..2]),
      digests(&[service("db", "db:1", Some("new"))])
    );
  }

  /// On a real MongoDB: the digests are written onto the services as
  /// stored, also when they were stored in an older shape (the write
  /// is conditional on the stored value itself), and not over services
  /// replaced meanwhile.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn checked_digests_are_saved_on_mongodb() {
    use komodo_client::entities::stack::StackInfo;
    let db =
      crate::helpers::index_use::live_database("checked_digests")
        .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let stack = Stack {
      name: String::from("stack"),
      info: StackInfo {
        latest_services: vec![
          service("api", "api:1", Some("old")),
          service("worker", "worker:1", None),
        ],
        ..Default::default()
      },
      ..Default::default()
    };
    let id = client
      .stacks
      .insert_one(&stack)
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap();
    let stored = async || {
      client
        .stacks
        .find_one(doc! { "_id": id })
        .await
        .unwrap()
        .unwrap()
        .info
        .latest_services
    };
    let checked = CheckedDigests::from([(
      String::from("api"),
      (
        String::from("api:1"),
        Some(ImageDigest::new("api:1", "new")),
      ),
    )]);
    let saved =
      save_checked_digests(&client.stacks, &id.to_hex(), &checked)
        .await
        .unwrap();
    let expected = digests(&[
      service("api", "api:1", Some("new")),
      service("worker", "worker:1", None),
    ]);
    assert_eq!(digests(&saved), expected);
    assert_eq!(digests(&stored().await), expected);

    // Stored in another shape than Komodo writes now (an explicit
    // null, a field it no longer has): still written.
    client
      .stacks
      .update_one(
        doc! { "_id": id },
        doc! { "$set": { "info.latest_services": [{
          "service_name": "api",
          "container_name": "stack-api",
          "image": "api:1",
          "image_digest": null,
          "removed_field": 1,
        }] } },
      )
      .await
      .unwrap();
    save_checked_digests(&client.stacks, &id.to_hex(), &checked)
      .await
      .unwrap();
    assert_eq!(
      digests(&stored().await),
      digests(&[service("api", "api:1", Some("new"))])
    );
    db.drop().await.unwrap();
  }

  /// A check which finds the digests the services hold changes
  /// nothing: no write.
  #[test]
  fn unchanged_digests_change_nothing() {
    let now = [service("api", "api:1", Some("same"))];
    let checked = CheckedDigests::from([(
      String::from("api"),
      (
        String::from("api:1"),
        Some(ImageDigest::new("api:1", "same")),
      ),
    )]);
    let updated = with_checked_digests(&now, None, &checked);
    assert_eq!(
      to_bson(&updated).unwrap(),
      to_bson(&now[..]).unwrap()
    );
  }
}
