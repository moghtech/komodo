use std::{net::IpAddr, str::FromStr};

use anyhow::Context;
use database::mungos::{
  find::find_collect,
  mongodb::bson::{
    Document, doc, oid::ObjectId, to_bson, to_document,
  },
};
use futures_util::future::join_all;
use komodo_client::{
  api::{
    execute::{
      BackupCoreDatabase, Execution, GlobalAutoUpdate,
      RotateAllServerKeys, RunAction,
    },
    write::{
      CreateBuilder, CreateProcedure, CreateServer, CreateTag,
      UpdateResourceMeta,
    },
  },
  entities::{
    ResourceTarget, ResourceTargetVariant,
    alert::{Alert, AlertDataVariant},
    builder::{PartialBuilderConfig, PartialServerBuilderConfig},
    config::core::CoreConfig,
    deployment::{Deployment, DeploymentInfo},
    komodo_timestamp,
    procedure::{EnabledExecution, ProcedureConfig, ProcedureStage},
    server::{PartialServerConfig, Server, ServerInfo},
    stack::Stack,
    swarm::Swarm,
    sync::ResourceSync,
    tag::TagColor,
    update::Log,
    user::{action_user, system_user},
  },
};
use mogh_auth_server::{
  api::login::local::sign_up_local_user,
  middleware::verify_api_key_secret_async,
};
use mogh_resolver::Resolve;
use uuid::Uuid;

use crate::{
  api::{
    execute::{ExecuteArgs, ExecuteRequest, init_execution_update},
    write::WriteArgs,
  },
  auth::KomodoAuthImpl,
  config::core_config,
  helpers::{status::NotFound, update::handle_resolve_result},
  network,
  resource::{self, KomodoResource},
  state::db_client,
};

mod dangling_references;
mod external_logins;
mod init_admin;
mod legacy_pairs;

pub use external_logins::migrate_v2_user_logins;
pub use legacy_pairs::migrate_legacy_pair_lists;

/// Runs the Actions with `run_at_startup: true`
pub async fn run_startup_actions() {
  let startup_actions = match find_collect(
    &db_client().actions,
    doc! { "config.run_at_startup": true },
    None,
  )
  .await
  {
    Ok(actions) => actions,
    Err(e) => {
      error!("Failed to fetch actions for startup | {e:#?}");
      return;
    }
  };

  for action in startup_actions {
    let name = action.name;
    let id = action.id;
    let update = match init_execution_update(
      &ExecuteRequest::RunAction(RunAction {
        action: name.clone(),
        args: Default::default(),
      }),
      action_user(),
    )
    .await
    {
      Ok(update) => update,
      Err(e) => {
        error!(
          "Failed to initialize update for action {name} ({id}) | {e:#?}"
        );
        continue;
      }
    };

    let update_id = update.id.clone();
    // Finalize the update on Err, it is not
    // going through the /execute handler monitor.
    if let Err(e) = handle_resolve_result(
      (RunAction {
        action: name.clone(),
        args: Default::default(),
      })
      .resolve(&ExecuteArgs {
        user: action_user().to_owned(),
        update,
        task_id: Uuid::new_v4(),
      })
      .await
      .map_err(|e| e.error),
      &update_id,
    )
    .await
    {
      error!(
        "Failed to execute startup action {name} ({id}) | {e:#?}"
      );
    }
  }
}

/// The longest one of Core's git commands which reach the remote
/// (clone, fetch, pull, push) may take.
const CORE_GIT_NETWORK_TIMEOUT: std::time::Duration =
  std::time::Duration::from_secs(5 * 60);

/// This function should be run on startup,
/// after the db client has been initialized
pub async fn on_startup() {
  // Before anything clones or pulls a repo: one stuck git remote
  // must not hold up the refreshes of every other resource.
  git::set_network_timeout(CORE_GIT_NETWORK_TIMEOUT);

  // Configure manual network interface if specified
  network::configure_internet_gateway().await;

  // Run legacy database fixes
  tokio::join!(
    clean_up_server_templates(),
    v2_init_missing_resource_info(),
    dangling_references::clean_up_dangling_references(),
    remove_legacy_passkeys(),
    clear_projects_of_failed_deploys(),
  );

  // Standard startup tasks
  tokio::join!(
    in_progress_update_cleanup(),
    open_alert_cleanup(),
    action_api_key_cleanup(),
    ensure_first_server_and_builder(),
    async {
      ensure_init_user_and_resources(core_config()).await;
      warn_example_init_admin_password().await;
      // With the signing key of the init admin.
      crate::auth::signing_key::log_keys_without_post_quantum().await;
    },
    crate::auth::startup_checks(),
  );
}

/// The default `init_admin_password`, which anyone can look up.
const EXAMPLE_INIT_ADMIN_PASSWORD: &str = "changeme";

/// Warns while the init admin user can still log in with the example
/// password: anyone reaching Komodo could log in as super admin.
/// Checked against the user's password hash, as the password is
/// usually changed in the UI, not in the config.
async fn warn_example_init_admin_password() {
  let config = core_config();
  // Without local auth, no password logs in.
  if !config.local_auth {
    return;
  }
  let Some(username) = &config.init_admin_username else {
    return;
  };
  let user = match db_client()
    .users
    .find_one(doc! { "username": username })
    .await
  {
    Ok(Some(user)) => user,
    Ok(None) => return,
    Err(e) => {
      warn!(
        "Failed to query the init admin user to check its password | {e:#}"
      );
      return;
    }
  };
  // A disabled user can't log in.
  if !user.enabled {
    return;
  }
  let Some(hashed_password) = user.hashed_password() else {
    return;
  };
  if is_example_init_admin_password(hashed_password).await {
    warn!(
      "The init admin user ('init_admin_username') still logs in with the example password '{EXAMPLE_INIT_ADMIN_PASSWORD}'. Anyone who can reach Komodo can log in with it as super admin: change the password now."
    );
  }
}

async fn in_progress_update_cleanup() {
  let log = Log::error(
    "Komodo shutdown",
    String::from(
      "Komodo shutdown during execution. If this is a build, the builder may not have been terminated.",
    ),
  );
  let log = match to_document(&log)
    .context("Failed to serialize log to document")
  {
    Ok(log) => log,
    Err(e) => {
      error!("Failed to clean up in progress update | {e:#}");
      return;
    }
  };
  if let Err(e) = db_client()
    .updates
    .update_many(
      doc! { "status": "InProgress" },
      doc! {
        "$set": {
          "status": "Complete",
          "success": false,
        },
        "$push": {
          "logs": log
        }
      },
    )
    .await
  {
    error!(
      "Failed to clean up in progress updates on startup | {e:?}"
    )
  }
}

/// Run on startup, ensure open alerts pointing to invalid resources are closed.
async fn open_alert_cleanup() {
  let db = db_client();
  let Ok(alerts) =
    find_collect(&db.alerts, doc! { "resolved": false }, None)
      .await
      .inspect_err(|e| {
        error!(
          "failed to list all alerts for startup open alert clean up | {e:?}"
        )
      })
  else {
    return;
  };
  let futures = alerts.into_iter().map(|alert| async move {
    let (variant, id) = monitored_alert_target(&alert)?;
    let gone = match variant {
      ResourceTargetVariant::Server => {
        target_gone::<Server>(id).await
      }
      ResourceTargetVariant::Swarm => target_gone::<Swarm>(id).await,
      // Their unhealthy alerts stay open while still unhealthy.
      ResourceTargetVariant::Stack => target_gone::<Stack>(id).await,
      ResourceTargetVariant::Deployment => {
        target_gone::<Deployment>(id).await
      }
      ResourceTargetVariant::ResourceSync => {
        target_gone::<ResourceSync>(id).await
      }
      _ => false,
    };
    if !gone {
      return None;
    }
    ObjectId::from_str(&alert.id)
      .inspect_err(|e| {
        warn!(
          "failed to clean up alert - id is invalid ObjectId | {e:?}"
        )
      })
      .ok()
  });
  let to_update_ids = join_all(futures)
    .await
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
  if to_update_ids.is_empty() {
    return;
  }
  if let Err(e) = db
    .alerts
    .update_many(
      doc! { "_id": { "$in": to_update_ids } },
      doc! { "$set": {
        "resolved": true,
        "resolved_ts": komodo_timestamp()
      } },
    )
    .await
  {
    error!(
      "failed to clean up invalid open alerts on startup | {e:#}"
    )
  }
}

/// The resource of an open alert of a kind the monitoring derives
/// again (the Server / Swarm / Stack / Deployment states, the pending
/// updates of a Resource Sync): the startup cleanup resolves it when
/// that resource is gone, as nothing would resolve it then. None for
/// every other open alert, which is left open: eg. a failed AWS
/// builder termination, kept open until an admin closes it, as the
/// instance may still run (and be billed).
fn monitored_alert_target(
  alert: &Alert,
) -> Option<(ResourceTargetVariant, &str)> {
  use AlertDataVariant::*;
  let monitored = match AlertDataVariant::from(&alert.data) {
    ServerUnreachable
    | ServerDockerUnavailable
    | ServerCpu
    | ServerMem
    | ServerDisk
    | ServerVersionMismatch => ResourceTargetVariant::Server,
    SwarmUnhealthy => ResourceTargetVariant::Swarm,
    StackStateChange
    | StackUnhealthy
    | StackImageUpdateAvailable
    | StackAutoUpdated => ResourceTargetVariant::Stack,
    ContainerStateChange
    | ContainerUnhealthy
    | DeploymentImageUpdateAvailable
    | DeploymentAutoUpdated => ResourceTargetVariant::Deployment,
    ResourceSyncPendingUpdates => ResourceTargetVariant::ResourceSync,
    None
    | Test
    | AwsBuilderTerminationFailed
    | BuildFailed
    | RepoBuildFailed
    | ProcedureFailed
    | ActionFailed
    | ScheduleRun
    | Custom => return Option::None,
  };
  let (variant, id) = alert.target.extract_variant_id();
  (variant == monitored).then_some((variant, id.as_str()))
}

/// Whether the target of an open alert no longer exists. A failed
/// query (eg. the database briefly unavailable) isn't a deleted target.
async fn target_gone<T: KomodoResource>(id: &str) -> bool {
  match resource::get::<T>(id).await {
    Ok(_) => false,
    Err(e) => e.downcast_ref::<NotFound>().is_some(),
  }
}

/// Action runs used to store their api key on the database, left
/// behind when Core stopped during a run. They now hold it only in
/// memory ([crate::auth::action_key]), and Core refuses database api
/// keys of built in users. Removes the ones older versions left.
async fn action_api_key_cleanup() {
  if let Err(e) = db_client()
    .api_keys
    .delete_many(doc! { "user_id": &action_user().id })
    .await
  {
    warn!(
      "Failed to clean up dangling action api keys on startup | {e:?}"
    )
  }
}

/// Ensures a default server / builder exists with the defined address
async fn ensure_first_server_and_builder() {
  let config = core_config();
  if config.first_server_name.is_none()
    && config.first_server_address.is_none()
  {
    // If neither defined, early return
    return;
  }
  // Maybe create first Server / Builder
  let db = db_client();
  // If any Server exists, exit early.
  let Ok(None) =
    db.servers.find_one(Document::new()).await.inspect_err(|e| {
      error!(
        "Failed to initialize first Server. Failed to query db. {e:?}"
      )
    })
  else {
    return;
  };
  // Use the same name for Server and Builder
  let name = config.first_server_name.as_deref().unwrap_or("Local");
  let server = match (CreateServer {
    name: name.to_string(),
    config: PartialServerConfig {
      address: config.first_server_address.clone(),
      enabled: Some(true),
      ..Default::default()
    },
    public_key: None,
  })
  .resolve(&WriteArgs {
    user: system_user().to_owned(),
    authenticated_at: None,
  })
  .await
  {
    Ok(server) => server,
    Err(e) => {
      error!(
        "Failed to initialize first Server. Failed to CreateServer. {:#}",
        e.error
      );
      return;
    }
  };
  // If any builder exists, exit early.
  let Ok(None) = db.builders
    .find_one(Document::new()).await
    .inspect_err(|e| error!("Failed to initialize 'first_builder' | Failed to query db | {e:?}")) else {
      return;
    };
  if let Err(e) = (CreateBuilder {
    // Same name as Server
    name: name.to_string(),
    config: PartialBuilderConfig::Server(
      PartialServerBuilderConfig {
        server_ids: Some(vec![server.id]),
      },
    ),
  })
  .resolve(&WriteArgs {
    user: system_user().to_owned(),
    authenticated_at: None,
  })
  .await
  {
    error!(
      "Failed to initialize 'first_builder' | Failed to CreateBuilder | {:#}",
      e.error
    );
  }
}

async fn ensure_init_user_and_resources(config: &CoreConfig) {
  let db = db_client();

  // Assumes if there are any existing users, procedures, or tags,
  // the default procedures do not need to be set up.
  let Ok((None, procedures, tags)) = tokio::try_join!(
    db.users.find_one(Document::new()),
    db.procedures.find_one(Document::new()),
    db.tags.find_one(Document::new()),
  ).inspect_err(|e| error!("Failed to initialize default procedures | Failed to query db | {e:?}")) else {
    return
  };

  ensure_init_admin(config).await;

  // Also when the init admin wasn't created: the system user creates
  // these, and once somebody signs up through the UI instead, a user
  // exists and no later start gets here.
  if config.disable_init_resources
    || procedures.is_some()
    || tags.is_some()
  {
    info!("Skipping initial system resource creation");
    return;
  }

  create_init_resources().await;
}

/// Creates the init admin user if set in the config, with its signing
/// key. One which can't be created is logged, and the next start
/// tries again, as long as no user exists.
async fn ensure_init_admin(config: &CoreConfig) {
  if let Some(username) = &config.init_admin_username {
    // Its signing key settings are checked before the user is
    // created: a setting Core refuses creates neither, so a fixed
    // config and a restart give both (nothing is created once a
    // user exists). See [init_admin].
    let signing_key =
      match init_admin::InitAdminSigningKey::from_config(config)
        .map(init_admin::InitAdminSigningKey::validated)
        .transpose()
      {
        Ok(signing_key) => signing_key,
        Err(e) => {
          error!(
            "Failed to create the init admin user '{username}' and its \
          signing key: fix the 'init_admin_signing_key*' settings \
          (KOMODO_INIT_ADMIN_SIGNING_KEY*) and restart, or sign up \
          through the UI instead | {e:#}"
          );
          return;
        }
      };
    info!("Creating init admin user...");
    if let Err(e) = sign_up_local_user(
      &KomodoAuthImpl,
      IpAddr::from([127, 0, 0, 1]),
      username.to_string(),
      &config.init_admin_password,
    )
    .await
    {
      error!("Failed to create init admin user | {:#}", e.error);
      return;
    }
    match db_client()
      .users
      .find_one(doc! { "username": username })
      .await
      .context(
        "Failed to query database for init admin user after creation",
      ) {
      Ok(Some(user)) => {
        info!("Successfully created init admin user.");
        if let Some(signing_key) = signing_key {
          init_admin::create_init_admin_signing_key(
            username,
            user.id,
            signing_key,
          )
          .await;
        }
      }
      Ok(None) => {
        error!("Failed to find init admin user after creation");
      }
      Err(e) => {
        error!("{e:#}");
      }
    }
  } else if config.init_admin_signing_key.is_some() {
    warn!(
      "'init_admin_signing_key' is set, but 'init_admin_username' is \
      not, so no init admin user, and no signing key, is created: set \
      'init_admin_username' (KOMODO_INIT_ADMIN_USERNAME) to have both \
      created"
    );
  }
}

/// Creates the default tag and Procedures.
async fn create_init_resources() {
  info!("Creating initial system resources...");

  let write_args = WriteArgs {
    user: system_user().to_owned(),
    authenticated_at: None,
  };

  // Create default 'system' tag
  let default_tags = match (CreateTag {
    name: String::from("system"),
    color: Some(TagColor::Red),
  })
  .resolve(&write_args)
  .await
  {
    Ok(tag) => vec![tag.id],
    Err(e) => {
      warn!("Failed to create default tag | {:#}", e.error);
      Vec::new()
    }
  };

  // Backup Core Database
  async {
    let Ok(config) = ProcedureConfig::builder()
      .stages(vec![ProcedureStage {
        name: String::from("Stage 1"),
        enabled: true,
        executions: vec![
          EnabledExecution {
            execution: Execution::BackupCoreDatabase(BackupCoreDatabase {}),
            enabled: true
          }
        ]
      }])
      .schedule(String::from("Every day at 01:00"))
      .build()
      .inspect_err(|e| error!("Failed to initialize backup core database procedure | Failed to build Procedure | {e:?}")) else {
      return;
    };
    let procedure = match (CreateProcedure {
      name: String::from("Backup Core Database"),
      config: config.into()
    }).resolve(&write_args).await {
      Ok(procedure) => procedure,
      Err(e) => {
        error!(
          "Failed to initialize default database backup Procedure | Failed to create Procedure | {:#}",
          e.error
        );
        return;
      }
    };
    if let Err(e) = (UpdateResourceMeta {
      target: ResourceTarget::Procedure(procedure.id),
      tags: Some(default_tags.clone()),
      description: Some(String::from(
        "Triggers the Core database backup at the scheduled time.",
      )),
      template: None,
    }).resolve(&write_args).await {
      warn!("Failed to update default database backup Procedure tags / description | {:#}", e.error);
    }
  }.await;

  // GlobalAutoUpdate
  async {
    let Ok(config) = ProcedureConfig::builder()
      .stages(vec![ProcedureStage {
        name: String::from("Stage 1"),
        enabled: true,
        executions: vec![
          EnabledExecution {
            execution: Execution::GlobalAutoUpdate(GlobalAutoUpdate { skip_auto_update: false }),
            enabled: true
          }
        ]
      }])
      .schedule(String::from("Every day at 03:00"))
      .build()
      .inspect_err(|e| error!("Failed to initialize global auto update procedure | Failed to build Procedure | {e:?}")) else {
      return;
    };
    let procedure = match (CreateProcedure {
      name: String::from("Global Auto Update"),
      config: config.into(),
    })
    .resolve(&write_args)
    .await
    {
      Ok(procedure) => procedure,
      Err(e) => {
        error!(
          "Failed to initialize global auto update Procedure | Failed to create Procedure | {:#}",
          e.error
        );
        return;
      }
    };
    if let Err(e) = (UpdateResourceMeta {
      target: ResourceTarget::Procedure(procedure.id),
      tags: Some(default_tags.clone()),
      description: Some(String::from(
        "Pulls and auto updates Stacks and Deployments using 'poll_for_updates' or 'auto_update'.",
      )),
      template: None,
    })
    .resolve(&write_args)
    .await
    {
      warn!(
        "Failed to update global auto update Procedure tags / description | {:#}",
        e.error
      );
    }
  }.await;

  // RotateAllServerKeys
  async {
    let Ok(config) = ProcedureConfig::builder()
      .stages(vec![ProcedureStage {
        name: String::from("Stage 1"),
        enabled: true,
        executions: vec![
          EnabledExecution {
            execution: Execution::RotateAllServerKeys(RotateAllServerKeys {}),
            enabled: true
          }
        ]
      }])
      .schedule(String::from("Every day at 06:00"))
      .build()
      .inspect_err(|e| error!("Failed to initialize Server key rotation Procedure | Failed to build Procedure | {e:?}")) else {
      return;
    };
    let procedure = match (CreateProcedure {
      name: String::from("Rotate Server Keys"),
      config: config.into(),
    })
    .resolve(&write_args)
    .await
    {
      Ok(procedure) => procedure,
      Err(e) => {
        error!(
          "Failed to initialize Server key rotation Procedure | Failed to create Procedure | {:#}",
          e.error
        );
        return;
      }
    };
    if let Err(e) = (UpdateResourceMeta {
      target: ResourceTarget::Procedure(procedure.id),
      tags: Some(default_tags.clone()),
      description: Some(String::from(
        "Rotates all currently connected Server keys.",
      )),
      template: None,
    })
    .resolve(&write_args)
    .await
    {
      warn!(
        "Failed to update Server key rotation Procedure tags / description | {:#}",
        e.error
      );
    }
  }.await;
}

/// Whether the password hash is the one of the example
/// init admin password.
async fn is_example_init_admin_password(
  hashed_password: &str,
) -> bool {
  // The public bcrypt verification, run off the async runtime.
  verify_api_key_secret_async(
    &KomodoAuthImpl,
    EXAMPLE_INIT_ADMIN_PASSWORD.to_string(),
    Some(hashed_password.to_string()),
  )
  .await
  .is_ok()
}

/// v2.4 removes the legacy passkey login to Periphery, and with it
/// the `passkey` of Servers and Url Builders. Removes the ones still
/// stored (in plaintext when written before v2.4), so the unused
/// credentials don't stay on the database.
async fn remove_legacy_passkeys() {
  let db = db_client();
  // Every Server / Url Builder stored the field, mostly empty:
  // only the ones which held a passkey are worth a log line.
  let holds_passkey = doc! { "$exists": true, "$nin": ["", null] };
  let (servers, builders) = tokio::join!(
    async {
      let held = db
        .servers
        .count_documents(
          doc! { "config.passkey": holds_passkey.clone() },
        )
        .await?;
      db.servers
        .update_many(
          doc! { "config.passkey": { "$exists": true } },
          doc! { "$unset": { "config.passkey": "" } },
        )
        .await?;
      anyhow::Ok(held)
    },
    async {
      let held = db
        .builders
        .count_documents(
          doc! { "config.params.passkey": holds_passkey.clone() },
        )
        .await?;
      db.builders
        .update_many(
          doc! { "config.params.passkey": { "$exists": true } },
          doc! { "$unset": { "config.params.passkey": "" } },
        )
        .await?;
      anyhow::Ok(held)
    },
  );
  for (kind, held) in [("Server", servers), ("Builder", builders)] {
    match held {
      Ok(0) => {}
      Ok(held) => info!(
        "Removed the passkey of {held} {kind}(s) from the database: the passkey login to Periphery was removed in v2.4"
      ),
      Err(e) => error!(
        "Failed to remove the legacy {kind} passkeys from the database | {e:#}"
      ),
    }
  }
}

/// Before v2.4, every deploy attempt of a Stack wrote the project it
/// went to (`info.deployed_project_name`), failed ones included, and
/// only a successful one its services (`info.deployed_services`).
/// v2.4 reads a deployed project as "Komodo deployed this Stack": the
/// monitor then finds its containers only by what a deploy recorded,
/// and its executions don't count it as claiming another Stack's
/// project. So a Stack whose deploys all failed before the upgrade
/// (eg. an imported project, where Deploy was tried once) is made one
/// Komodo never deployed: found by the services its files declare,
/// within its compose project, until a deploy succeeds.
///
/// Only a Core before v2.4 leaves that shape: v2.4 writes both on a
/// successful deploy, and keeps an emptied record as an empty list.
/// One could also leave it after a Stack's first successful deploy,
/// when a cache refresh overlapped the deploy and wrote back what it
/// had read before it: that Stack is read the same way, until its
/// next deploy records it again. Runs on every start, and changes
/// nothing once done.
async fn clear_projects_of_failed_deploys() {
  match clear_failed_deploy_projects(&db_client().stacks).await {
    Ok(0) => {}
    Ok(cleared) => info!(
      "Cleared the deployed project name of {cleared} Stack(s) without a successful deploy (as Komodo wrote it before v2.4): they are treated as never deployed by Komodo"
    ),
    Err(e) => error!(
      "Failed to clear the deployed project name of the Stacks without a successful deploy | {e:#}"
    ),
  }
}

/// [clear_projects_of_failed_deploys] on `stacks`: how many Stacks it
/// changed.
async fn clear_failed_deploy_projects(
  stacks: &database::mungos::mongodb::Collection<Stack>,
) -> anyhow::Result<u64> {
  let res = stacks
    .update_many(
      doc! {
        "info.deployed_project_name": { "$type": "string" },
        "$or": [
          { "info.deployed_services": null },
          { "info.deployed_services": { "$exists": false } },
        ],
      },
      doc! { "$unset": { "info.deployed_project_name": "" } },
    )
    .await
    .context("Failed to update the Stacks")?;
  Ok(res.modified_count)
}

/// v1.17.5 removes the ServerTemplate resource.
/// References to this resource type need to be cleaned up
/// to avoid type errors reading from the database.
async fn clean_up_server_templates() {
  let db = db_client();
  tokio::join!(
    async {
      if let Err(e) = db
        .permissions
        .delete_many(doc! {
          "resource_target.type": "ServerTemplate",
        })
        .await
      {
        error!(
          "Failed to clean up server template permissions on database | {e:#}"
        );
      }
    },
    async {
      if let Err(e) = db
        .updates
        .delete_many(doc! { "target.type": "ServerTemplate" })
        .await
      {
        error!(
          "Failed to clean up server template updates on database | {e:#}"
        );
      }
    },
    async {
      if let Err(e) = db.users
        .update_many(
          Document::new(),
          doc! { "$unset": { "recents.ServerTemplate": 1, "all.ServerTemplate": 1 } }
        )
        .await
      {
        error!(
          "Failed to clean up server template user references on database | {e:#}"
        );
      }
    },
    async {
      if let Err(e) = db
        .user_groups
        .update_many(
          Document::new(),
          doc! { "$unset": { "all.ServerTemplate": 1 } },
        )
        .await
      {
        error!(
          "Failed to clean up server template user group references on database | {e:#}"
        );
      }
    },
  );
}

/// v2 adds ServerInfo to ServerSchema and DeploymentInfo to DeploymentSchema.
/// Need to ensure it is initialized from null to avoid de/serialization issues.
async fn v2_init_missing_resource_info() {
  let default_server_info = match to_bson(&ServerInfo::default()) {
    Ok(info) => info,
    Err(e) => {
      error!("Failed to serialize ServerInfo to bson | {e:?}");
      return;
    }
  };
  if let Err(e) = db_client()
    .servers
    .update_many(
      doc! { "info": null },
      doc! { "$set": { "info": default_server_info } },
    )
    .await
  {
    error!("Failed to migrate ServerInfo to v2 | {e:?}");
  }
  let default_deployment_info =
    match to_bson(&DeploymentInfo::default()) {
      Ok(info) => info,
      Err(e) => {
        error!("Failed to serialize DeploymentInfo to bson | {e:?}");
        return;
      }
    };
  if let Err(e) = db_client()
    .deployments
    .update_many(
      doc! { "info": null },
      doc! { "$set": { "info": default_deployment_info } },
    )
    .await
  {
    error!("Failed to migrate DeploymentInfo to v2 | {e:?}");
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::alert::AlertData;

  use super::*;

  /// On a real MongoDB: the deployed project name is cleared on the
  /// Stacks a Core before v2.4 left with one but without a record of
  /// deployed services (every deploy failed), and on no other. Run
  /// again, it changes nothing.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn projects_of_failed_deploys_are_cleared_on_mongodb() {
    use futures_util::TryStreamExt as _;
    let db = crate::helpers::index_use::live_database(
      "failed_deploy_projects",
    )
    .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let raw = client.stacks.clone_with_type::<Document>();
    let service = doc! {
      "service_name": "web",
      "container_name": "deployed-web",
      "image": "web:1",
    };
    raw
      .insert_many([
        // Every deploy failed (before v2.4).
        doc! { "name": "failed", "info": {
          "deployed_project_name": "failed",
        } },
        doc! { "name": "failed-null", "info": {
          "deployed_project_name": "failed-null",
          "deployed_services": null,
        } },
        // Deployed: a record, also one emptied by destroys (v2.4).
        doc! { "name": "deployed", "info": {
          "deployed_project_name": "deployed",
          "deployed_services": [service],
        } },
        doc! { "name": "emptied", "info": {
          "deployed_project_name": "emptied",
          "deployed_services": [],
        } },
        // Never deployed at all.
        doc! { "name": "never", "info": {} },
        doc! { "name": "never-null", "info": {
          "deployed_project_name": null,
        } },
      ])
      .await
      .unwrap();
    assert_eq!(
      clear_failed_deploy_projects(&client.stacks).await.unwrap(),
      2
    );
    let mut projects = raw
      .find(doc! {})
      .await
      .unwrap()
      .try_collect::<Vec<_>>()
      .await
      .unwrap()
      .into_iter()
      .map(|stack| {
        let name = stack.get_str("name").unwrap().to_string();
        let info = stack.get_document("info").unwrap();
        // Present or not, as stored.
        let project = info.get("deployed_project_name").map(|p| {
          p.as_str().map(str::to_string).unwrap_or_default()
        });
        (name, project)
      })
      .collect::<Vec<_>>();
    projects.sort();
    let project = |name: &str, project: Option<&str>| {
      (name.to_string(), project.map(str::to_string))
    };
    assert_eq!(
      projects,
      [
        project("deployed", Some("deployed")),
        project("emptied", Some("emptied")),
        project("failed", None),
        project("failed-null", None),
        project("never", None),
        // A null stays as it is: there is nothing to clear.
        project("never-null", Some("")),
      ]
    );
    assert_eq!(
      clear_failed_deploy_projects(&client.stacks).await.unwrap(),
      0
    );
    db.drop().await.unwrap();
  }

  /// K-B-7 on a real MongoDB: the default Procedures (the scheduled
  /// database backup) are created also when Core refuses the init
  /// admin: its signing key's setting, or its sign up (here as local
  /// auth is off). Before, they were skipped with it, and signing up
  /// through the UI, as the log offers, left Komodo without them: a
  /// user exists then, and no later start creates them. A restart
  /// creates none a second time.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn a_refused_init_admin_skips_no_default_resources_on_mongodb()
   {
    crate::encryption::init_test_keys();
    let db =
      crate::state::init_test_db_client("refused_init_admin").await;
    let sign_up_refused = CoreConfig {
      init_admin_username: Some(String::from("admin")),
      ..Default::default()
    };
    let key_refused = CoreConfig {
      init_admin_signing_key: Some(String::from("no public key")),
      ..sign_up_refused.clone()
    };
    for config in [key_refused, sign_up_refused] {
      db.procedures.delete_many(doc! {}).await.unwrap();
      db.tags.delete_many(doc! {}).await.unwrap();
      for start in ["first", "restart"] {
        ensure_init_user_and_resources(&config).await;
        assert_eq!(
          db.users.count_documents(doc! {}).await.unwrap(),
          0
        );
        let mut procedures =
          find_collect(&db.procedures, doc! {}, None)
            .await
            .unwrap()
            .into_iter()
            .map(|procedure| procedure.name)
            .collect::<Vec<_>>();
        procedures.sort();
        assert_eq!(
          procedures,
          [
            "Backup Core Database",
            "Global Auto Update",
            "Rotate Server Keys",
          ],
          "{start}"
        );
      }
    }
  }

  /// K4-1: the startup cleanup resolves only the open alerts the
  /// monitoring derives again, once their resource is gone; a failed
  /// AWS builder termination (on the System target) stays open.
  #[test]
  fn only_monitored_alerts_are_cleaned_up_on_startup() {
    let alert = |target: ResourceTarget, data: AlertData| Alert {
      target,
      data,
      ..Default::default()
    };
    let server = || ResourceTarget::Server(String::from("server-1"));
    let unreachable = || AlertData::ServerUnreachable {
      id: String::from("server-1"),
      name: String::from("web-1"),
      region: None,
      err: None,
    };
    assert_eq!(
      monitored_alert_target(&alert(server(), unreachable())),
      Some((ResourceTargetVariant::Server, "server-1"))
    );
    // K-B-6: re-derived by the monitoring as well.
    assert_eq!(
      monitored_alert_target(&alert(
        server(),
        AlertData::ServerDockerUnavailable {
          id: String::from("server-1"),
          name: String::from("web-1"),
          region: None,
          err: None,
        },
      )),
      Some((ResourceTargetVariant::Server, "server-1"))
    );
    assert_eq!(
      monitored_alert_target(&alert(
        ResourceTarget::Stack(String::from("stack-1")),
        AlertData::StackUnhealthy {
          id: String::from("stack-1"),
          name: String::from("app"),
          server_id: None,
          server_name: None,
          swarm_id: None,
          swarm_name: None,
          services: Vec::new(),
        },
      )),
      Some((ResourceTargetVariant::Stack, "stack-1"))
    );
    assert_eq!(
      monitored_alert_target(&alert(
        ResourceTarget::ResourceSync(String::from("sync-1")),
        AlertData::ResourceSyncPendingUpdates {
          id: String::from("sync-1"),
          name: String::from("sync"),
        },
      )),
      Some((ResourceTargetVariant::ResourceSync, "sync-1"))
    );
    // Kept open whatever the target: never re-derived.
    let termination = || AlertData::AwsBuilderTerminationFailed {
      instance_id: String::from("i-0123"),
      message: String::from("UnauthorizedOperation"),
    };
    assert_eq!(
      monitored_alert_target(&alert(
        ResourceTarget::system(),
        termination()
      )),
      None
    );
    assert_eq!(
      monitored_alert_target(&alert(server(), termination())),
      None
    );
    assert_eq!(
      monitored_alert_target(&alert(
        ResourceTarget::Build(String::from("build-1")),
        AlertData::Custom {
          message: String::from("custom"),
          details: String::new(),
        },
      )),
      None
    );
    // A monitored kind on a target it isn't about is left alone too.
    assert_eq!(
      monitored_alert_target(&alert(
        ResourceTarget::system(),
        unreachable()
      )),
      None
    );
  }

  #[tokio::test]
  async fn the_example_init_admin_password_is_recognized() {
    let example =
      database::hash_password(EXAMPLE_INIT_ADMIN_PASSWORD).unwrap();
    assert!(is_example_init_admin_password(&example).await);
    let changed =
      database::hash_password("a-real-password-for-admin").unwrap();
    assert!(!is_example_init_admin_password(&changed).await);
    // Not a hash at all.
    assert!(!is_example_init_admin_password("changeme").await);
  }
}
