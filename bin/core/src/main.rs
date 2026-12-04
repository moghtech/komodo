#![recursion_limit = "256"]

#[macro_use]
extern crate tracing;

use anyhow::{Context as _, anyhow};
use komodo_client::entities::logger::LOG_APP;
use mogh_server::axum_server::Handle;
use tracing::Instrument;

use crate::config::{core_config, core_keys};

mod alert;
mod api;
mod auth;
mod cloud;
mod config;
mod connection;
mod encryption;
mod helpers;
mod monitor;
mod network;
mod periphery;
mod permission;
mod resource;
mod schedule;
mod stack;
mod startup;
mod state;
mod supporter;
mod sync;
mod ts_client;
mod variables;

async fn app() -> anyhow::Result<()> {
  let config = core_config();
  mogh_logger::init(config.logging.with_app(LOG_APP))?;

  let startup_span = info_span!("CoreStartup");

  async {
    info!("Komodo Core version: v{}", env!("CARGO_PKG_VERSION"));

    // Login provider urls carrying credentials are refused over the
    // auth api, and here for the Core config: before the config is
    // logged below.
    auth::check_static_provider_urls(&config.oidc)
      .context("[FATAL] Invalid OIDC config")?;

    match (
      config.pretty_startup_config,
      config.unsafe_unsanitized_startup_config,
    ) {
      (true, true) => info!("{:#?}", config),
      (true, false) => info!("{:#?}", config.sanitized()),
      (false, true) => info!("{:?}", config),
      (false, false) => info!("{:?}", config.sanitized()),
    }
    // Loaded before the logger (the config sets it up).
    config::log_unknown_config_keys();

    // Zero max attempts would refuse every authentication attempt,
    // locking the instance out. A zero window turns the limiter off
    // while the config says it is on: warned about.
    if let Some(warning) = auth::check_auth_rate_limit(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts,
      config.auth_rate_limit_window_seconds,
    )
    .context("[FATAL] Invalid 'auth_rate_limit_max_attempts' config")?
    {
      warn!("{warning}");
    }

    // The session store would hold a single session,
    // so logins in progress would push each other out.
    if config.max_sessions < 1 {
      return Err(anyhow::Error::msg(
        "[FATAL] Invalid 'max_sessions' config: must be at least 1",
      ));
    }

    // Init the key pair. Will crash if invalid private key here.
    let _ = core_keys();
    resolve_interrupted_core_key_rotation();
    // A key file from before v2.4 gets its post-quantum key.
    config::add_core_post_quantum_key();
    // With the fingerprint of the post-quantum key behind it: the
    // form to give a Periphery's 'core_public_keys'.
    info!("Public Key: {}", config::core_public_key());

    if config::example_webhook_secret_dropped() {
      error!(
        "'webhook_secret' (KOMODO_WEBHOOK_SECRET) is the example value from the bundled config, which anyone can sign webhooks with. It is not used: incoming webhooks are rejected unless the resource configures a custom webhook secret. Set it to a random secret, eg. 'openssl rand -hex 32'."
      );
    } else if config.webhook_secret.is_empty() {
      warn!(
        "'webhook_secret' is not configured. Incoming webhooks will be rejected unless the resource configures a custom webhook secret."
      );
    }

    // The session cookie ('Secure' for an https host), passkeys and
    // oauth redirects all go by 'host'.
    if matches!(
      config.host.as_str(),
      "https://komodo.example.com" | "https://example.komodo.com"
    ) {
      warn!(
        "'host' (KOMODO_HOST) is set to the example placeholder value. Set it to the url users open Komodo at, scheme included (eg. 'http://192.168.1.10:9120'), or logins with 2fa, passkeys or external providers fail."
      );
    }

    rustls::crypto::aws_lc_rs::default_provider()
      .install_default()
      .map_err(|e| anyhow!("[FATAL] Failed to install default crypto provider | {e:?}"))?;

    // A 'jwt_secret' under 32 bytes stops Core here, and the
    // example one is logged about.
    auth::check_jwt_provider()
      .context("[FATAL] Invalid 'jwt_secret'")?;

    // The tolerance is the replay window of a captured signed
    // request as much as the clock skew allowed: at most a minute.
    mogh_auth_server::replay::check_timestamp_tolerance(
      &auth::KomodoAuthImpl,
    )
    .context(
      "[FATAL] Invalid 'signed_request_timestamp_tolerance_ms' config",
    )?;
    // The hosts requests signed with a signing key are accepted for
    // ('host' and 'extra_hosts'): one no host can be read from only
    // shows once clients sign requests for it (refused, 401).
    if let Err(e) = auth::check_signed_request_hosts() {
      warn!(
        "Requests signed with a signing key can't be verified for every configured address: each of 'host' (KOMODO_HOST) and 'extra_hosts' (KOMODO_EXTRA_HOSTS) needs an origin like 'https://komodo.example.com' | {e:#}"
      );
    }
    // Init db_client check to crash on db init failure
    state::init_db_client().await;
    // Must run before anything reads users.
    startup::migrate_v2_user_logins().await.context(
      "[FATAL] Failed to migrate user logins to external logins",
    )?;
    // Before the encryption sweep: the environments it seals
    // must be strings, not the lists stored before v1.13.
    startup::migrate_legacy_pair_lists().await;
    // Must run before anything reads or writes encrypted values.
    encryption::init()
      .await
      .context("[FATAL] Failed to initialize database encryption")?;
    // The supporter key in use: the one stored from the UI, else
    // the config's. Logged, with what the badge shows.
    mogh_supporter::server::init::<auth::KomodoAuthImpl>()
      .await
      .context("[FATAL] Failed to load the supporter key")?;
    // Run after db connection.
    startup::on_startup().await;

    // Before anything runs an Action (schedules, startup Actions):
    // their scripts reach Core on this listener only.
    api::action_listener::serve()
      .await
      .context("[FATAL] Failed to start the Action listener")?;

    // Spawn background tasks
    monitor::spawn_monitoring_loops();
    resource::spawn_resource_refresh_loop();
    resource::spawn_all_resources_cache_refresh_loop();
    resource::spawn_build_state_refresh_loop();
    resource::spawn_repo_state_refresh_loop();
    resource::spawn_procedure_state_refresh_loop();
    resource::spawn_action_state_refresh_loop();
    schedule::spawn_schedule_executor();
    helpers::prune::spawn_prune_loop();

    anyhow::Ok(())
  }
  .instrument(startup_span)
  .await?;

  let handle = Handle::new();
  tokio::spawn({
    // Cannot run actions until the server is available.
    // We can use a handle for the server, and wait until
    // the handle is listening before running actions
    let handle = handle.clone();
    async move {
      handle.listening().await;
      startup::run_startup_actions().await;
    }
  });
  tokio::spawn({
    // The texts of the Updates stored in plaintext (before 2.4) or
    // still encrypted with a previous key: encrypted with the current
    // key in the background, once Core is up. The Updates which
    // 'keep_updates_for_days' prunes go first.
    let handle = handle.clone();
    async move {
      handle.listening().await;
      helpers::prune::prune_updates_on_startup().await;
      encryption::spawn_update_pass();
    }
  });

  mogh_server::serve_app(api::app(), config, handle).await
}

fn main() -> anyhow::Result<()> {
  dotenvy::dotenv().ok();
  // The config loads with blocking I/O (a `cicada:` source fetches it
  // with a blocking http client), which must not run on the async
  // runtime: loaded here, before it starts.
  let _ = core_config();
  tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()?
    .block_on(run())
}

/// Resolves a Core key rotation (RotateCoreKeys) a restart
/// interrupted: Core runs on whichever key its key file holds, which
/// every Periphery accepts (see [helpers::core_key_rotation]).
fn resolve_interrupted_core_key_rotation() {
  use helpers::core_key_rotation::{
    InterruptedRotation, resolve_interrupted_rotation,
  };
  match resolve_interrupted_rotation(core_keys()) {
    Ok(InterruptedRotation::None) => {}
    Ok(InterruptedRotation::Committed) => warn!(
      "A Core key rotation was interrupted after Core switched to its new key: removed the previous key. The Peripheries which prepared the rotation accept the new key, and drop the previous one at Core's first login"
    ),
    Ok(InterruptedRotation::Aborted) => warn!(
      "A Core key rotation was interrupted before Core switched keys: aborted it, Core keeps its key, which every Periphery accepts. Run RotateCoreKeys again to rotate it"
    ),
    Err(e) => warn!(
      "Failed to resolve an interrupted Core key rotation (RotateCoreKeys finishes it) | {e:#}"
    ),
  }
}

async fn run() -> anyhow::Result<()> {
  let mut term_signal = tokio::signal::unix::signal(
    tokio::signal::unix::SignalKind::terminate(),
  )?;
  let res = tokio::select! {
    res = tokio::spawn(app()) => res.map_err(Into::into).and_then(|res| res),
    _ = term_signal.recv() => Ok(()),
  };
  flush_traces().await;
  res
}

/// Exports the spans still queued for the OTLP endpoint before the
/// process exits ([mogh_logger::shutdown], a no-op without one):
/// the exporter sends in batches, and whatever is queued at exit is
/// lost otherwise. It blocks, so it runs off the async runtime.
async fn flush_traces() {
  match tokio::task::spawn_blocking(mogh_logger::shutdown).await {
    Ok(Ok(())) => {}
    Ok(Err(e)) => warn!("Failed to flush traces | {e:#}"),
    Err(e) => warn!("Failed to flush traces | {e:?}"),
  }
}
