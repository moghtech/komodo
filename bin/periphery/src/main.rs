use futures_util::{StreamExt, stream::FuturesUnordered};
use komodo_client::entities::{
  config::periphery::Command, logger::LOG_APP,
};
use tracing::Instrument;

use crate::{
  config::periphery_args,
  keys::{core_public_keys, periphery_keys},
};

#[macro_use]
extern crate tracing;

mod api;
mod config;
mod connection;
mod deploy;
mod docker;
mod health;
mod helpers;
mod keys;
mod stack;
mod state;
mod stats;
mod terminal;
#[cfg(test)]
mod test_dir;

async fn app() -> anyhow::Result<()> {
  let config = config::periphery_config();
  mogh_logger::init(config.logging.with_app(LOG_APP))?;

  let startup_span = info_span!("PeripheryStartup");

  let mut handles = async {
    info!("Komodo Periphery version: v{}", env!("CARGO_PKG_VERSION"));

    if config.pretty_startup_config {
      info!("{:#?}", config.sanitized());
    } else {
      info!("{:?}", config.sanitized());
    }
    // Loaded before the logger (the config sets it up).
    config::log_unknown_config_keys();

    // Init + log public key. Will crash if invalid private key here.
    let keys = periphery_keys();
    // A key file from before v2.4 gets its post-quantum key.
    keys::add_post_quantum_key(keys);
    // With the fingerprint of the post-quantum key behind it: the
    // form Core shows for the Server once it pinned both.
    match keys::hybrid_public_key(&keys.load()) {
      Ok(public_key) => info!("Public Key: {public_key}"),
      Err(e) => {
        warn!("{e:#}");
        info!("Public Key: {}", keys.load().public);
      }
    }

    // Init core public keys. Will crash if invalid core public keys here.
    core_public_keys();

    // Clear any stale health file before connections are made.
    health::init().await;

    rustls::crypto::aws_lc_rs::default_provider()
      .install_default()
      .expect("Failed to install default crypto provider");

    stats::spawn_polling_thread();
    docker::stats::spawn_polling_thread();

    let handles = FuturesUnordered::new();

    // Spawn client side connections
    if !config.core_addresses.is_empty() && config.connect_as.is_empty()
    {
      warn!(
        "'core_addresses' are defined for outbound connection, but missing 'connect_as' (PERIPHERY_CONNECT_AS)."
      );
    } else {
      for address in &config.core_addresses {
        match connection::client::handler(address).await {
          Ok(handle) => handles.push(handle),
          Err(e) => {
            error!("Failed to start outbound connection to {address} | {e:#}");
          }
        }
      }
    }

    // Spawn server connection handler.
    if config.server_enabled() {
      match connection::server::run().await {
        Ok(handle) => handles.push(handle),
        Err(e) => {
          error!("Failed to run inbound connection server | {e:#}");
        }
      }
    }

    handles
  }.instrument(startup_span).await;

  // Watch the threads
  while let Some(res) = handles.next().await {
    match res {
      Ok(Err(e)) => {
        error!("CONNECTION ERROR: {e:#}");
      }
      Err(e) => {
        error!("SPAWN ERROR: {e:#}");
      }
      Ok(Ok(())) => {}
    }
  }

  Ok(())
}

fn main() -> anyhow::Result<()> {
  let mode = std::env::args_os().nth(1);
  if mode.as_deref()
    == Some(std::ffi::OsStr::new(stack::resolve::WORKER_FLAG))
  {
    let runtime = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()?;
    return runtime.block_on(stack::resolve::worker_entry());
  }
  dotenvy::dotenv().ok();
  let runtime = tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()?;
  // Handle `periphery key gen` and `periphery key compute [file:<path> | -]`
  // (compute reads the private key from stdin by default).
  if let Some(Command::Key { command }) = &periphery_args().command {
    return runtime.block_on(mogh_pki::cli::handle(
      command,
      mogh_pki::PkiKind::Mutual,
    ));
  }
  // The config loads with blocking I/O (a `cicada:` source fetches it
  // with a blocking http client), which must not run on the async
  // runtime: loaded here, outside of it.
  let _ = config::periphery_config();
  runtime.block_on(run())
}

async fn run() -> anyhow::Result<()> {
  let mut term_signal = tokio::signal::unix::signal(
    tokio::signal::unix::SignalKind::terminate(),
  )?;
  let res = tokio::select! {
    res = tokio::spawn(app()) => res.map_err(Into::into).and_then(|res| res),
    _ = term_signal.recv() => {
      info!("Exiting all active Terminals for shutdown");
      terminal::delete_all_terminals().await;
      Ok(())
    },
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
