use std::{fmt::Write as _, sync::OnceLock, time::Duration};

use anyhow::{Context, anyhow};
use command::{CommandOptions, run_komodo_standard_command};
use database::{
  bson::{Document, doc},
  mungos::find::find_collect,
};
use formatting::{bold, format_serror};
use futures_util::{StreamExt, stream::FuturesOrdered};
use komodo_client::{
  api::execute::{
    BackupCoreDatabase, ClearRepoCache, GlobalAutoUpdate,
    RotateAllServerKeys, RotateCoreKeys, RotateEncryptionKey,
  },
  entities::{
    SwarmOrServer, deployment::DeploymentState, server::ServerState,
    stack::StackState, swarm::SwarmState, update::Update,
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use periphery_client::api;
use reqwest::StatusCode;
use tokio::sync::Mutex;

use crate::{
  api::{
    execute::ExecuteArgs,
    write::{
      check_deployment_for_update_inner, check_stack_for_update_inner,
    },
  },
  config::{core_config, core_keys},
  encryption::{self, KeptAt, RemainingValues, RotationReport},
  helpers::{
    maintenance::key_rotation_lock, periphery_client,
    query::find_swarm_or_server, update::update_update,
  },
  resource::rotate_server_keys,
  state::{
    db_client, deployment_status_cache, server_status_cache,
    stack_status_cache, swarm_status_cache,
  },
};

/// Makes sure the method can only be called once at a time
fn clear_repo_cache_lock() -> &'static Mutex<()> {
  static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
}

impl Resolve<ExecuteArgs> for ClearRepoCache {
  #[instrument(
    "ClearRepoCache",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let _lock = clear_repo_cache_lock()
      .try_lock()
      .context("Clear already in progress...")?;

    let mut update = update.clone();

    let mut contents =
      tokio::fs::read_dir(&core_config().repo_directory)
        .await
        .context("Failed to read repo cache directory")?;

    loop {
      let path = match contents
        .next_entry()
        .await
        .context("Failed to read contents at path")
      {
        Ok(Some(contents)) => contents.path(),
        Ok(None) => break,
        Err(e) => {
          update.push_error_log(
            "Read Directory",
            format_serror(&e.into()),
          );
          continue;
        }
      };
      if path.is_dir() {
        match tokio::fs::remove_dir_all(&path)
          .await
          .context("Failed to clear contents at path")
        {
          Ok(_) => {}
          Err(e) => {
            update.push_error_log(
              "Clear Directory",
              format_serror(&e.into()),
            );
          }
        };
      }
    }

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

//

/// Makes sure the method can only be called once at a time
fn backup_database_lock() -> &'static Mutex<()> {
  static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
}

impl Resolve<ExecuteArgs> for BackupCoreDatabase {
  #[instrument(
    "BackupCoreDatabase",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let _lock = backup_database_lock()
      .try_lock()
      .context("Backup already in progress...")?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    let res = run_komodo_standard_command(
      "Backup Core Database",
      "km database backup --yes",
      CommandOptions::default(),
    )
    .await;

    update.logs.push(res);
    update.finalize();

    update_update(update.clone()).await?;

    Ok(update)
  }
}

//

/// Makes sure the method can only be called once at a time
fn global_update_lock() -> &'static Mutex<()> {
  static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
}

/// How long GlobalAutoUpdate waits on a Stack / Deployment, which
/// includes waiting for its auto update deploy to finish. An execution
/// which never finishes mustn't hold `global_update_lock` forever,
/// failing every later run. It goes on, it's just not waited for.
const AUTO_UPDATE_CHECK_TIMEOUT: Duration =
  Duration::from_secs(60 * 60);

impl Resolve<ExecuteArgs> for GlobalAutoUpdate {
  #[instrument(
    "GlobalAutoUpdate",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let _lock = global_update_lock()
      .try_lock()
      .context("Global update already in progress...")?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    // This is all done in sequence because there is no rush,
    // the pulls / deploys happen spaced out to ease the load on system.
    let servers = find_collect(&db_client().servers, None, None)
      .await
      .context("Failed to query for servers from database")?;
    let swarms = find_collect(&db_client().swarms, None, None)
      .await
      .context("Failed to query for swarms from database")?;

    let query = doc! {
      "$or": [
        { "config.poll_for_updates": true },
        { "config.auto_update": true }
      ]
    };

    let stacks =
      find_collect(&db_client().stacks, query.clone(), None)
        .await
        .context("Failed to query for stacks from database")?;

    let server_status_cache = server_status_cache();
    let swarm_status_cache = swarm_status_cache();
    let stack_status_cache = stack_status_cache();

    // Will be edited later at update.logs[0]
    update.push_simple_log("Auto Pull", String::new());

    for stack in stacks {
      let Some(status) = stack_status_cache.get(&stack.id).await
      else {
        continue;
      };

      // Only check running stacks (ignoring healthcheck results).
      if status.curr.lifecycle_state != StackState::Running {
        continue;
      }

      let swarm_or_server = find_swarm_or_server(
        &stack.config.swarm_id,
        &swarms,
        &stack.config.server_id,
        &servers,
      )?;

      // Ensure server / swarm is reachable
      match &swarm_or_server {
        SwarmOrServer::None => continue,
        SwarmOrServer::Server(server) => {
          if !server_status_cache
            .get(&server.id)
            .await
            .map(|s| matches!(s.state, ServerState::Ok))
            .unwrap_or_default()
          {
            continue;
          }
        }
        SwarmOrServer::Swarm(swarm) => {
          if !swarm_status_cache
            .get(&swarm.id)
            .await
            .map(|s| {
              matches!(
                s.state,
                SwarmState::Healthy | SwarmState::Unhealthy
              )
            })
            .unwrap_or_default()
          {
            continue;
          }
        }
      }

      let check = check_stack_for_update_inner(
        stack.id,
        &swarm_or_server,
        self.skip_auto_update,
        true,
        false,
      );
      if let Err(e) =
        tokio::time::timeout(AUTO_UPDATE_CHECK_TIMEOUT, check)
          .await
          .unwrap_or_else(|_| Err(auto_update_check_timed_out()))
      {
        update.push_error_log(
          &format!("Check Stack {}", stack.name),
          format_serror(&e.into()),
        );
      } else {
        if !update.logs[0].stdout.is_empty() {
          update.logs[0].stdout.push('\n');
        }

        update.logs[0].stdout.push_str(&format!(
          "Checked Stack {} ✅",
          bold(&stack.name)
        ));
      }
    }

    let deployment_status_cache = deployment_status_cache();
    let deployments =
      find_collect(&db_client().deployments, query, None)
        .await
        .context("Failed to query for deployments from database")?;

    for deployment in deployments {
      let Some(status) =
        deployment_status_cache.get(&deployment.id).await
      else {
        continue;
      };

      // Only check running deployments (ignoring healthcheck results).
      if status.curr.lifecycle_state != DeploymentState::Running {
        continue;
      }

      let swarm_or_server = find_swarm_or_server(
        &deployment.config.swarm_id,
        &swarms,
        &deployment.config.server_id,
        &servers,
      )?;

      // Ensure server / swarm is reachable
      match &swarm_or_server {
        SwarmOrServer::None => continue,
        SwarmOrServer::Server(server) => {
          if !server_status_cache
            .get(&server.id)
            .await
            .map(|s| matches!(s.state, ServerState::Ok))
            .unwrap_or_default()
          {
            continue;
          }
        }
        SwarmOrServer::Swarm(swarm) => {
          if !swarm_status_cache
            .get(&swarm.id)
            .await
            .map(|s| {
              matches!(
                s.state,
                SwarmState::Healthy | SwarmState::Unhealthy
              )
            })
            .unwrap_or_default()
          {
            continue;
          }
        }
      }

      let name = deployment.name.clone();

      let check = check_deployment_for_update_inner(
        deployment,
        &swarm_or_server,
        self.skip_auto_update,
        true,
      );
      if let Err(e) =
        tokio::time::timeout(AUTO_UPDATE_CHECK_TIMEOUT, check)
          .await
          .unwrap_or_else(|_| Err(auto_update_check_timed_out()))
      {
        update.push_error_log(
          &format!("Check Deployment {name}"),
          format_serror(&e.into()),
        );
      } else {
        if !update.logs[0].stdout.is_empty() {
          update.logs[0].stdout.push('\n');
        }
        update.logs[0]
          .stdout
          .push_str(&format!("Checked Deployment {} ✅", bold(name)));
      }
    }

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

fn auto_update_check_timed_out() -> anyhow::Error {
  anyhow!(
    "Still running after {AUTO_UPDATE_CHECK_TIMEOUT:?}, moved on without waiting for it"
  )
}

//

impl Resolve<ExecuteArgs> for RotateAllServerKeys {
  #[instrument(
    "RotateAllServerKeys",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let _lock = key_rotation_lock()
      .try_lock()
      .context("Key rotation already in progress...")?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    let mut servers = db_client()
      .servers
      .find(Document::new())
      .await
      .context("Failed to query servers from database")?;

    let server_status_cache = server_status_cache();

    let mut log = String::new();

    while let Some(server) = servers.next().await {
      let server = match server {
        Ok(server) => server,
        Err(e) => {
          warn!("Failed to parse Server | {e:#}");
          continue;
        }
      };
      if !server.config.auto_rotate_keys {
        let _ = write!(
          &mut log,
          "\nSkipping {}: Key Rotation Disabled ⚙️",
          bold(&server.name)
        );
        continue;
      }
      let Some(status) = server_status_cache.get(&server.id).await
      else {
        let _ = write!(
          &mut log,
          "\nSkipping {}: No Status ⚠️",
          bold(&server.name)
        );
        continue;
      };
      match status.state {
        ServerState::Disabled => {
          let _ = write!(
            &mut log,
            "\nSkipping {}: Server Disabled ⚙️",
            bold(&server.name)
          );
          continue;
        }
        ServerState::NotOk => {
          let _ = write!(
            &mut log,
            "\nSkipping {}: Server Not Ok ⚠️",
            bold(&server.name)
          );
          continue;
        }
        _ => {}
      }
      match rotate_server_keys(&server).await {
        Ok(_) => {
          let _ = write!(
            &mut log,
            "\nRotated keys for {} ✅",
            bold(&server.name)
          );
        }
        Err(e) => {
          update.push_error_log(
            "Key Rotation Failure",
            format_serror(
              &e.context(format!(
                "Failed to rotate {} keys",
                bold(&server.name)
              ))
              .into(),
            ),
          );
        }
      }
    }

    update.push_simple_log("Rotate Server Keys", log);
    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

impl Resolve<ExecuteArgs> for RotateCoreKeys {
  #[instrument(
    "RotateCoreKeys",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      force = self.force,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let _lock = key_rotation_lock()
      .try_lock()
      .context("Key rotation already in progress...")?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    let core_keys = core_keys();

    if !core_keys.rotatable() {
      return Err(anyhow!("Core `private_key` must be pointing to file, for example 'file:/config/keys/core.key'").into());
    };

    let server_status_cache = server_status_cache();
    let servers =
      find_collect(&db_client().servers, Document::new(), None)
        .await
        .context("Failed to query servers from database")?
        .into_iter()
        .map(|server| async move {
          let state = server_status_cache
            .get(&server.id)
            .await
            .map(|s| s.state)
            .unwrap_or(ServerState::NotOk);
          (server, state)
        })
        .collect::<FuturesOrdered<_>>()
        .collect::<Vec<_>>()
        .await;

    if !self.force
      && let Some((server, _)) = servers
        .iter()
        .find(|(_, state)| matches!(state, ServerState::NotOk))
    {
      return Err(
        anyhow!("Server {} is NotOk, stopping key rotation. Pass `force: true` to continue anyways.", server.name).into(),
      );
    }

    let public_key = core_keys.rotate().await?.into_inner();

    info!("New Public Key: {public_key}");

    // Persist the new public key immediately, so it is
    // available for manual recovery even if the rest fails.
    update.push_simple_log(
      "New Core Public Key",
      format!("New Public Key: {public_key}"),
    );
    update_update(update.clone()).await?;

    let mut log = String::new();

    for (server, state) in servers {
      match state {
        ServerState::Disabled => {
          let _ = write!(
            &mut log,
            "\nSkipping {}: Server Disabled ⚙️",
            bold(&server.name)
          );
          continue;
        }
        ServerState::NotOk => {
          // Shouldn't be reached unless 'force: true'
          let _ = write!(
            &mut log,
            "\nSkipping {}: Server Not Ok ⚠️",
            bold(&server.name)
          );
          continue;
        }
        _ => {}
      }
      let periphery = match periphery_client(&server).await {
        Ok(periphery) => periphery,
        Err(e) => {
          update.push_error_log(
            "Key Rotation Failure",
            format_serror(
              &e.context(format!(
                "Failed to connect to {}. The new Core public key will have to be added manually.",
                bold(&server.name)
              ))
              .into(),
            ),
          );
          continue;
        }
      };
      let res = periphery
        .request(api::keys::RotateCorePublicKey {
          public_key: public_key.clone(),
        })
        .await;
      match res {
        Ok(_) => {
          let _ = write!(
            &mut log,
            "\nRotated key for {} ✅",
            bold(&server.name)
          );
        }
        Err(e) => {
          update.push_error_log(
            "Key Rotation Failure",
            format_serror(
              &e.context(format!(
                "Failed to rotate for {}. The new Core public key will have to be added manually.",
                bold(&server.name)
              ))
              .into(),
            ),
          );
        }
      }
    }

    update.push_simple_log("Rotate Core Keys", log);
    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

//

impl Resolve<ExecuteArgs> for RotateEncryptionKey {
  #[instrument(
    "RotateEncryptionKey",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    if !user.admin {
      return Err(
        anyhow!("This method is admin only.")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let mut update = update.clone();

    update_update(update.clone()).await?;

    // Guarded by its own lock inside.
    match encryption::rotate_file_key().await {
      Ok(report) => push_rotation_logs(&mut update, &report),
      Err(e) => update.push_error_log(
        "Rotate Encryption Key",
        format_serror(&e.into()),
      ),
    }

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

/// The rotation's outcome, by key id. Never any key material.
fn push_rotation_logs(update: &mut Update, report: &RotationReport) {
  let RotationReport {
    from,
    to,
    key_file,
    old_key_file,
    replaced_old,
    prepared,
    rotated,
    passes,
    remaining,
    conflicts,
    auth_failures,
    malformed,
    sweep_error,
  } = report;

  let mut log = format!(
    "Rotated the database encryption key: {} -> {}",
    bold(from.to_string()),
    bold(to.to_string())
  );
  let prepared_counts = [
    ("encrypted", prepared.encrypted_total()),
    ("rotated from previous keys", prepared.rotated_total()),
    ("decrypted (not secret)", prepared.decrypted_total()),
  ]
  .into_iter()
  .filter(|(_, count)| *count > 0)
  .map(|(name, count)| format!("{count} {name}"))
  .collect::<Vec<_>>();
  if !prepared_counts.is_empty() {
    let _ = write!(
      &mut log,
      "\nBefore rotating, brought values under the current key: {}",
      prepared_counts.join(", ")
    );
  }
  if report.rotated_total() == 0 {
    log.push_str("\nNo encrypted values to re-encrypt.");
  } else {
    log.push_str("\nRe-encrypted under the new key:");
    for (field, count) in
      rotated.iter().filter(|(_, count)| *count > 0)
    {
      let _ = write!(&mut log, "\n  {field}: {count}");
    }
  }
  let _ = write!(
    &mut log,
    "\nSweeps: {passes}, documents changed concurrently: {conflicts} (skipped by their sweep, covered by the final count)"
  );
  if *auth_failures > 0 || *malformed > 0 {
    let _ = write!(
      &mut log,
      "\n{auth_failures} documents hold values which failed to decrypt, \
      {malformed} hold malformed values. They are left as they are, see the \
      Core logs for which."
    );
  }
  update.push_simple_log("Rotate Encryption Key", log);

  let mut keys = format!(
    "Back up the new key file {} now: the encrypted values can't be recovered without it.\
    \nThe previous key (id {from}) is kept at {}. Database backups taken before \
    this rotation need it to be restored: back it up with them. Only delete it \
    once those backups are no longer needed, and a Core restart has logged that \
    no values remain encrypted with it.",
    bold(key_file.display()),
    bold(old_key_file.display()),
  );
  if let Some(replaced) = replaced_old {
    let _ = write!(
      &mut keys,
      "\nThe key previously kept at {} (id {replaced}) was replaced. \
      Database backups taken before the previous rotation need it: \
      make sure a copy is kept with them.",
      old_key_file.display()
    );
  }
  keys.push_str(
    "\nIf other Core replicas share this key file, restart them now: \
    they keep using the previous key until restarted, and can't \
    decrypt values under the new one.",
  );
  update.push_simple_log("Back Up Keys", keys);

  if let Some(error) = sweep_error {
    update.push_error_log(
      "Re-encrypt Failed",
      format!(
        "The new key is in use, but re-encrypting the stored values failed: {error}\
        \nValues still under the previous key are re-encrypted on the next \
        startup. Keep {} until then.",
        old_key_file.display()
      ),
    );
  }
  let mut stored = Vec::new();
  let mut missing = Vec::new();
  for RemainingValues {
    kid,
    count,
    by_field,
    kept_at,
  } in remaining
  {
    match kept_at {
      KeptAt::OldKeyFile => stored.push(format!(
        "{count} values are still encrypted with the previous key \
        (id {kid}): {by_field}. Keep {} until the next startup has \
        re-encrypted them.",
        old_key_file.display()
      )),
      KeptAt::LastEncryptionKey => stored.push(format!(
        "{count} values are still encrypted with 'last_encryption_key' \
        (id {kid}): {by_field}. Keep it configured until the next startup \
        has re-encrypted them."
      )),
      KeptAt::Nowhere => missing.push(format!(
        "{count} values are encrypted with key id {kid}: {by_field}.{}",
        if Some(kid) == replaced_old.as_ref() {
          format!(
            " This is the key {} held before this rotation.",
            old_key_file.display()
          )
        } else {
          String::new()
        }
      )),
    }
  }
  if !stored.is_empty() {
    update.push_error_log(
      "Values Remaining",
      format!(
        "{}\nThey are re-encrypted on the next startup.",
        stored.join("\n")
      ),
    );
  }
  if !missing.is_empty() {
    update.push_error_log(
      "Previous Key Missing",
      format!(
        "{}\nNeither the key files nor 'last_encryption_key' hold these keys \
        any more (Core still has them in memory until it restarts), so Core \
        refuses to start while values need them. Restore each key from your \
        key backups and configure it as 'last_encryption_key' before \
        restarting Core: the next startup then re-encrypts the values.",
        missing.join("\n")
      ),
    );
  }
}
