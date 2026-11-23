use std::{fmt::Write as _, sync::OnceLock, time::Duration};

use anyhow::{Context, anyhow};
use command::{CommandOptions, run_komodo_standard_command};
use database::{
  bson::{Document, doc},
  encryption::updates::UpdatesRewrap,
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
    SwarmOrServer,
    deployment::DeploymentState,
    server::{Server, ServerState},
    stack::StackState,
    swarm::{Swarm, SwarmState},
    update::Update,
  },
};
use mogh_resolver::Resolve;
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
    core_key_rotation::{
      CoreKeyRotation, CoreKeyRotationPlan, PeripherySteps,
      rotate_core_keys,
    },
    query::find_swarm_or_server,
    update::update_update,
  },
  resource::{
    ServerKeyRotation, lock_key_rotation, rotate_server_keys,
  },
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
    let _lock = global_update_lock()
      .try_lock()
      .context("Global update already in progress...")?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    // This is all done in sequence because there is no rush,
    // the pulls / deploys happen spaced out to ease the load on system.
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

    let stack_status_cache = stack_status_cache();

    // Will be edited later at update.logs[0]
    update.push_simple_log("Auto Pull", String::new());

    let targets = AutoUpdateTargets::load().await?;
    for stack in stacks {
      let Some(status) = stack_status_cache.get(&stack.id).await
      else {
        continue;
      };

      // Only check running stacks (ignoring healthcheck results).
      if status.curr.lifecycle_state != StackState::Running {
        continue;
      }

      let Some(swarm_or_server) = targets.find(
        &format!("Check Stack {}", stack.name),
        &stack.config.swarm_id,
        &stack.config.server_id,
        &mut update,
      ) else {
        continue;
      };

      if !reachable(&swarm_or_server).await {
        continue;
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

    // Read again: the Stack phase can take hours (each check waits
    // for its auto update deploy), and a Server / Swarm created or
    // assigned meanwhile must be found.
    let targets = AutoUpdateTargets::load().await?;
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

      let Some(swarm_or_server) = targets.find(
        &format!("Check Deployment {}", deployment.name),
        &deployment.config.swarm_id,
        &deployment.config.server_id,
        &mut update,
      ) else {
        continue;
      };

      if !reachable(&swarm_or_server).await {
        continue;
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

/// The Servers and Swarms a phase of GlobalAutoUpdate finds the
/// targets of its Stacks / Deployments in, read right before the
/// phase.
struct AutoUpdateTargets {
  servers: Vec<Server>,
  swarms: Vec<Swarm>,
}

impl AutoUpdateTargets {
  async fn load() -> anyhow::Result<AutoUpdateTargets> {
    let servers = find_collect(&db_client().servers, None, None)
      .await
      .context("Failed to query for servers from database")?;
    let swarms = find_collect(&db_client().swarms, None, None)
      .await
      .context("Failed to query for swarms from database")?;
    Ok(AutoUpdateTargets { servers, swarms })
  }

  /// The Swarm / Server of a Stack / Deployment. One which can't be
  /// found (eg. created after the read) is an error log under
  /// `stage` and None: that resource isn't checked, and the run goes
  /// on with the others, as for a check which fails.
  fn find(
    &self,
    stage: &str,
    swarm_id: &str,
    server_id: &str,
    update: &mut Update,
  ) -> Option<SwarmOrServer> {
    find_swarm_or_server(
      swarm_id,
      &self.swarms,
      server_id,
      &self.servers,
    )
    .inspect_err(|e| {
      update.push_error_log(stage, format_serror(&e.into()))
    })
    .ok()
  }
}

/// Whether GlobalAutoUpdate checks the Stacks / Deployments on the
/// target: a Server which is Ok, or a Swarm which answers (Healthy
/// or Unhealthy).
async fn reachable(swarm_or_server: &SwarmOrServer) -> bool {
  match swarm_or_server {
    SwarmOrServer::None => false,
    SwarmOrServer::Server(server) => server_status_cache()
      .get(&server.id)
      .await
      .map(|s| matches!(s.state, ServerState::Ok))
      .unwrap_or_default(),
    SwarmOrServer::Swarm(swarm) => swarm_status_cache()
      .get(&swarm.id)
      .await
      .map(|s| {
        matches!(s.state, SwarmState::Healthy | SwarmState::Unhealthy)
      })
      .unwrap_or_default(),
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
    let _lock = lock_key_rotation()?;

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
      let rotation = rotate_server_keys(&server).await;
      record_server_key_rotation(
        &mut update,
        &mut log,
        &server.name,
        rotation,
      );
    }

    update.push_simple_log("Rotate Server Keys", log);
    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

/// Records how the rotation of the Server `name`'s keys went, in
/// RotateAllServerKeys: a line of `log`, or an error log of `update`
/// for a rotation which failed. A key which isn't rotated (given
/// inline, or a key file Periphery can't rotate where it is, eg. a
/// read-only secret mount) is a skip with why, never a failure: the
/// daily "Rotate Server Keys" Procedure asks again every day.
fn record_server_key_rotation(
  update: &mut Update,
  log: &mut String,
  name: &str,
  rotation: anyhow::Result<ServerKeyRotation>,
) {
  match rotation {
    Ok(ServerKeyRotation::Rotated(_)) => {
      let _ = write!(log, "\nRotated keys for {} ✅", bold(name));
    }
    Ok(ServerKeyRotation::NotRotatable) => {
      let _ = write!(
        log,
        "\nSkipping {}: Private Key Given Inline ⚙️",
        bold(name)
      );
    }
    Ok(ServerKeyRotation::KeyFileNotRotatable(reason)) => {
      let _ = write!(
        log,
        "\nSkipping {}: Key File Not Rotatable ⚙️ {reason}",
        bold(name)
      );
    }
    Err(e) => {
      update.push_error_log(
        "Key Rotation Failure",
        format_serror(
          &e.context(format!("Failed to rotate {} keys", bold(name)))
            .into(),
        ),
      );
    }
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
    let _lock = lock_key_rotation()?;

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

    let plan = CoreKeyRotationPlan::new(&servers, self.force)
      .map_err(|server| {
        anyhow!(
          "Server {} is NotOk, stopping key rotation (nothing changed). Pass `force: true` to continue anyways.",
          server.name
        )
      })?;

    let rotation =
      rotate_core_keys(core_keys, &plan, &PeripherySteps).await?;

    let mut log = String::new();
    for server in &plan.disabled {
      let _ = write!(
        &mut log,
        "\nSkipping {}: Server Disabled ⚙️",
        bold(&server.name)
      );
    }
    let disabled = plan
      .disabled
      .iter()
      .filter(|server| !server.template)
      .copied()
      .collect::<Vec<_>>();

    match rotation {
      CoreKeyRotation::Committed {
        next,
        prepared,
        cleanup_failed,
      } => {
        update.push_simple_log(
          "New Core Public Key",
          format!("New Public Key: {next}"),
        );
        for server in prepared {
          let _ = write!(
            &mut log,
            "\nRotated key for {} ✅",
            bold(&server.name)
          );
        }
        for (server, e) in cleanup_failed {
          let _ = write!(
            &mut log,
            "\n{}: wasn't told to drop the previous Core key ({e:#}). It drops it at Core's next login with the new key ⚠️",
            bold(&server.name)
          );
        }
        if !plan.unreachable.is_empty() {
          update.push_error_log(
            "Servers Not Reached",
            not_reached_log(
              "These Servers weren't reachable",
              &plan.unreachable,
              &next,
            ),
          );
        }
        if !disabled.is_empty() {
          update.push_simple_log(
            "Disabled Servers",
            not_reached_log(
              "These Servers are disabled",
              &disabled,
              &next,
            ),
          );
        }
      }
      CoreKeyRotation::Aborted {
        failed,
        abort_failed,
      } => {
        let mut reasons = String::from(PREPARE_FAILED);
        for (server, e) in failed {
          let _ = write!(
            &mut reasons,
            "\n\n{}: {}",
            bold(&server.name),
            format_serror(&e.into())
          );
        }
        update.push_error_log("Key Rotation Aborted", reasons);
        push_abort_failed_log(&mut log, abort_failed);
      }
      CoreKeyRotation::SwitchFailed {
        error,
        abort_failed,
      } => {
        update.push_error_log(
          "Key Rotation Aborted",
          format_serror(
            &error
              .context(
                "Every Server prepared, but Core failed to switch to its new key, so it keeps its key",
              )
              .into(),
          ),
        );
        push_abort_failed_log(&mut log, abort_failed);
      }
    }

    update.push_simple_log("Rotate Core Keys", log);
    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

/// What an aborted Core key rotation says of the Servers which
/// couldn't prepare it, before each one's error: the ways out which
/// work. Core keeps its key, so there is no new key to add anywhere
/// yet.
const PREPARE_FAILED: &str = "These Servers couldn't prepare the rotation, so Core keeps its key (nothing changed). A Periphery older than Core doesn't know the request: upgrade it, or disable the Server for the rotation. A Periphery which pins Core's key inline in its config ('core_public_keys') can't take a next key: move its pin to a file, which rotations update (write Core's current public key to <root_directory>/keys/core.pub and remove 'core_public_keys', or set it to 'file:<path>'), or disable the Server for the rotation, then put Core's new key in its 'core_public_keys', restart its Periphery and enable the Server again.";

/// The Update log naming the Servers a committed Core key rotation
/// didn't reach (not reachable with `force`, or disabled), and what to
/// do for each: their Peripheries still pin the previous Core key
/// only, and refuse the new one.
fn not_reached_log(
  why: &str,
  servers: &[&Server],
  public_key: &str,
) -> String {
  let mut log = format!(
    "{why}, so their Peripheries still pin the previous Core key and will refuse Core's new one. For each, put the new Core public key ({public_key}, also on the Settings page) where its Periphery pins Core's key: its Core public key file (by default <root_directory>/keys/core.pub, or the file its 'core_public_keys' names), or 'core_public_keys' itself when it holds the key inline. Then restart Periphery, and enable a disabled Server again:"
  );
  for server in servers {
    let _ = write!(&mut log, "\n{}", bold(&server.name));
  }
  log
}

/// Notes the prepared Servers an aborted Core key rotation couldn't
/// tell to forget the next key: harmless, nobody holds it, and the
/// next rotation replaces it.
fn push_abort_failed_log(
  log: &mut String,
  abort_failed: Vec<(&Server, anyhow::Error)>,
) {
  for (server, e) in abort_failed {
    let _ = write!(
      log,
      "\n{}: wasn't told to forget the aborted next Core key ({e:#}). Harmless: nobody holds it, and the next rotation replaces it ⚠️",
      bold(&server.name)
    );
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
    let mut update = update.clone();

    update_update(update.clone()).await?;

    // Guarded by its own lock inside.
    match encryption::rotate_file_key().await {
      Ok(report) => {
        push_rotation_logs(&mut update, &report);
        // The rotation is done: shown before its Update pass, which
        // can take a while on a large Update history.
        update_update(update.clone()).await?;
        push_updates_rewrap_log(
          &mut update,
          &report,
          encryption::rewrap_updates_after_rotation().await,
        );
      }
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

/// The counts of a pass over the Updates: how many had their texts
/// re-encrypted, by the id of the key they were encrypted with.
fn describe_updates_rewrap(report: &UpdatesRewrap) -> String {
  let mut text =
    format!("the texts of {} Updates", report.rewrapped_total());
  if !report.rewrapped.is_empty() {
    let _ = write!(
      &mut text,
      " ({})",
      UpdatesRewrap::describe(&report.rewrapped)
    );
  }
  if report.failed_total() > 0 || report.malformed > 0 {
    let _ = write!(
      &mut text,
      "; the texts of {} Updates failed to decrypt ({}) and of {} they \
      are malformed, left as they are",
      report.failed_total(),
      UpdatesRewrap::describe(&report.failed),
      report.malformed
    );
  }
  text
}

/// The rotation's step re-encrypting the Update texts under the new
/// key: counts by key id, never key material.
fn push_updates_rewrap_log(
  update: &mut Update,
  rotation: &RotationReport,
  pass: anyhow::Result<UpdatesRewrap>,
) {
  match pass {
    Ok(report) if report.documents == 0 => update.push_simple_log(
      "Re-encrypt Updates",
      String::from("No Update text to re-encrypt."),
    ),
    // Updates the database refused still need the previous key: said
    // as a failed step, with which ones and what the operator can do
    // (the next rotation refuses to replace the key until they are
    // gone).
    Ok(report) if report.refused_holding_previous > 0 => update
      .push_error_log(
        "Re-encrypt Updates",
        format!(
          "Re-encrypted under the new key: {}\
          \nThe database refused to write {} Update(s), which still hold texts \
          the previous key (id {}) opens: {}.\
          \n{}. Keep {} until then: the next rotation refuses to replace it \
          while they remain.",
          describe_updates_rewrap(&report),
          report.refused_holding_previous,
          rotation.from,
          report.describe_refused(),
          encryption::REFUSED_UPDATES_WAY_OUT,
          rotation.old_key_file.display(),
        ),
      ),
    Ok(report) => update.push_simple_log(
      "Re-encrypt Updates",
      format!(
        "Re-encrypted under the new key: {}",
        describe_updates_rewrap(&report)
      ),
    ),
    Err(e) => update.push_error_log(
      "Re-encrypt Updates",
      format!(
        "Re-encrypting the texts of the Updates under the new key stopped: {e:#}\
        \nThe next startup goes on with them (in the background). Keep {} until \
        then: the previous key (id {}) still opens them.",
        rotation.old_key_file.display(),
        rotation.from,
      ),
    ),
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
    prepared_updates,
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
  if prepared_updates.documents > 0 {
    let _ = write!(
      &mut log,
      "\nBefore rotating, re-encrypted the Update texts an earlier \
      rotation left under previous keys: {}",
      describe_updates_rewrap(prepared_updates)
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

#[cfg(test)]
mod tests {
  use super::*;

  /// The rotation's Update: the prepare step's counts (no
  /// "decrypted" count any more: the sweep never decrypts), the
  /// Update texts it brought under the current key, and the step
  /// re-encrypting the Update texts after the rotation, by key id.
  #[test]
  fn rotation_logs_report_the_update_texts() {
    use database::encryption::{
      FieldSweep, SweepReport, fields, key_id,
    };
    use mogh_encryption::Key;
    let (old, from, to) = (
      key_id(&Key::generate()),
      key_id(&Key::generate()),
      key_id(&Key::generate()),
    );
    let report = RotationReport {
      from,
      to,
      key_file: "/config/keys/encryption.key".into(),
      old_key_file: "/config/keys/encryption.key.old".into(),
      replaced_old: Some(old),
      prepared: SweepReport {
        by_field: vec![FieldSweep {
          field: fields::VARIABLE_VALUE,
          encrypted: 2,
          rotated: 0,
          verified: 3,
          conflicts: 0,
          auth_failures: Vec::new(),
          malformed: Vec::new(),
          sealed_not_desired: vec![String::from("FLIPPED")],
        }],
      },
      prepared_updates: UpdatesRewrap {
        documents: 7,
        rewrapped: [(old, 7)].into(),
        ..Default::default()
      },
      rotated: Vec::new(),
      passes: 1,
      remaining: Vec::new(),
      conflicts: 0,
      auth_failures: 0,
      malformed: 0,
      sweep_error: None,
    };
    let mut update = Update::default();
    push_rotation_logs(&mut update, &report);
    let log = &update.logs[0].stdout;
    assert!(log.contains("2 encrypted"), "{log}");
    assert!(!log.contains("decrypted"), "{log}");
    assert!(
      log.contains(&format!("the texts of 7 Updates ({old}: 7)")),
      "{log}"
    );

    let pass = UpdatesRewrap {
      documents: 11,
      rewrapped: [(from, 10)].into(),
      failed: [(from, 1)].into(),
      ..Default::default()
    };
    push_updates_rewrap_log(&mut update, &report, Ok(pass));
    let step = update.logs.last().unwrap();
    assert_eq!(step.stage, "Re-encrypt Updates");
    assert!(step.success);
    assert!(
      step
        .stdout
        .contains(&format!("the texts of 10 Updates ({from}: 10)")),
      "{}",
      step.stdout
    );
    assert!(
      step
        .stdout
        .contains("the texts of 1 Updates failed to decrypt"),
      "{}",
      step.stdout
    );
    push_updates_rewrap_log(
      &mut update,
      &report,
      Ok(UpdatesRewrap::default()),
    );
    assert_eq!(
      update.logs.last().unwrap().stdout,
      "No Update text to re-encrypt."
    );
    push_updates_rewrap_log(
      &mut update,
      &report,
      Err(anyhow!("connection reset")),
    );
    let failed = update.logs.last().unwrap();
    assert!(!failed.success);
    assert!(failed.stderr.contains("connection reset"));
    assert!(failed.stderr.contains("encryption.key.old"));
    assert!(failed.stderr.contains(&from.to_string()));

    // K-A-1: Updates the database refused to write: a failed step
    // naming them and the way out, the previous key kept.
    let id = database::mungos::mongodb::bson::oid::ObjectId::new();
    let refused = UpdatesRewrap {
      documents: 9,
      rewrapped: [(from, 8)].into(),
      refused: 1,
      refused_holding_previous: 1,
      refused_updates: vec![
        database::encryption::updates::RefusedUpdate {
          id,
          code: 10334,
          code_name: String::from("BSONObjectTooLarge"),
          holds_previous: true,
        },
      ],
      ..Default::default()
    };
    push_updates_rewrap_log(&mut update, &report, Ok(refused));
    let step = update.logs.last().unwrap();
    assert!(!step.success);
    assert!(
      step.stderr.contains("the texts of 8 Updates"),
      "{}",
      step.stderr
    );
    assert!(
      step.stderr.contains(&format!(
        "{} (BSONObjectTooLarge 10334)",
        id.to_hex()
      )),
      "{}",
      step.stderr
    );
    assert!(step.stderr.contains("deleteOne"), "{}", step.stderr);
    assert!(
      step.stderr.contains("encryption.key.old"),
      "{}",
      step.stderr
    );
    assert!(
      step.stderr.contains(&from.to_string()),
      "{}",
      step.stderr
    );
  }

  /// A Stack / Deployment whose Server or Swarm isn't in the phase's
  /// read is logged and skipped, the run goes on (K3-5): it used to
  /// end the whole run with an error.
  #[test]
  fn auto_update_skips_a_target_it_cannot_find() {
    let targets = AutoUpdateTargets {
      servers: vec![Server {
        id: String::from("server-1"),
        ..Default::default()
      }],
      swarms: vec![Swarm {
        id: String::from("swarm-1"),
        ..Default::default()
      }],
    };
    let mut update = Update::default();

    let found =
      targets.find("Check Stack web", "", "server-1", &mut update);
    assert!(matches!(found, Some(SwarmOrServer::Server(_))));
    let found =
      targets.find("Check Stack swarmed", "swarm-1", "", &mut update);
    assert!(matches!(found, Some(SwarmOrServer::Swarm(_))));
    assert!(update.logs.is_empty());

    assert!(
      targets
        .find("Check Deployment api", "", "server-new", &mut update)
        .is_none()
    );
    assert!(
      targets
        .find("Check Stack moved", "swarm-new", "", &mut update)
        .is_none()
    );
    assert_eq!(update.logs.len(), 2);
    assert_eq!(update.logs[0].stage, "Check Deployment api");
    assert!(!update.logs[0].success);
    assert!(
      update.logs[0].stderr.contains("server-new"),
      "{}",
      update.logs[0].stderr
    );
    assert_eq!(update.logs[1].stage, "Check Stack moved");
  }

  /// K-C-4: an aborted Core key rotation names the ways out which
  /// work for a Periphery pinning Core's key inline (a `file:` pin,
  /// or the Server disabled for the rotation), never a new key to add
  /// (Core keeps its key). The Servers it didn't reach get the new
  /// key in their pin file, or inline where they pin it inline.
  #[test]
  fn core_key_rotation_logs_name_the_ways_out() {
    for says in [
      "Core keeps its key",
      "inline",
      "<root_directory>/keys/core.pub",
      "'file:<path>'",
      "disable the Server for the rotation, then put Core's new key",
      "enable the Server again",
    ] {
      assert!(PREPARE_FAILED.contains(says), "{says}");
    }
    assert!(!PREPARE_FAILED.contains("add the new key"));

    let server = Server {
      name: String::from("edge-1"),
      ..Default::default()
    };
    let log =
      not_reached_log("These Servers are disabled", &[&server], "K");
    for says in [
      "(K, also on the Settings page)",
      "<root_directory>/keys/core.pub",
      "'core_public_keys' itself when it holds the key inline",
      "enable a disabled Server again",
      "edge-1",
    ] {
      assert!(log.contains(says), "{log}");
    }
  }

  /// K-C-1: in the rotation of all Servers' keys, a key file Periphery
  /// can't rotate where it is is a skip line with why, as a key given
  /// inline: the Update (and the daily Procedure) doesn't fail. Only
  /// a rotation which failed does.
  #[test]
  fn key_files_which_cannot_be_rotated_are_skipped() {
    let mut update = Update::default();
    let mut log = String::new();
    record_server_key_rotation(
      &mut update,
      &mut log,
      "web-1",
      Ok(ServerKeyRotation::KeyFileNotRotatable(String::from(
        "Periphery can't write beside its key file",
      ))),
    );
    record_server_key_rotation(
      &mut update,
      &mut log,
      "web-2",
      Ok(ServerKeyRotation::NotRotatable),
    );
    record_server_key_rotation(
      &mut update,
      &mut log,
      "web-3",
      Ok(ServerKeyRotation::Rotated(String::from("K"))),
    );
    assert!(update.logs.is_empty());
    update.push_simple_log("Rotate Server Keys", log.clone());
    update.finalize();
    assert!(update.success);
    assert!(
      log.contains("Key File Not Rotatable ⚙️ Periphery can't write beside its key file"),
      "{log}"
    );
    assert!(log.contains("Private Key Given Inline"), "{log}");

    record_server_key_rotation(
      &mut update,
      &mut log,
      "web-4",
      Err(anyhow!("no response")),
    );
    assert_eq!(
      update.logs.last().unwrap().stage,
      "Key Rotation Failure"
    );
    update.finalize();
    assert!(!update.success);
  }
}
