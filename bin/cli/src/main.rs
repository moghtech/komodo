#[macro_use]
extern crate tracing;

use anyhow::Context;
use colored::Colorize;
use komodo_client::entities::{config::cli::args, logger::LOG_APP};

use crate::config::cli_config;

mod command;
mod config;
mod secret;
mod timezone;

async fn app() -> anyhow::Result<()> {
  rustls::crypto::aws_lc_rs::default_provider()
    .install_default()
    .expect("Failed to install default crypto provider");
  mogh_logger::init(
    config::cli_config().cli_logging.with_app(LOG_APP),
  )?;
  let args = config::cli_args();
  let env = config::cli_env();
  let debug_load =
    args.debug_startup.unwrap_or(env.komodo_cli_debug_startup);

  match &args.command {
    args::Command::Config {
      all_profiles,
      unsanitized,
    } => {
      let mut config = if *unsanitized {
        cli_config().clone()
      } else {
        cli_config().sanitized()
      };
      if !*all_profiles {
        config.profile = Default::default();
      }
      if debug_load {
        println!("\n{config:#?}");
      } else {
        println!(
          "\nCLI Config {}",
          serde_json::to_string_pretty(&config)
            .context("Failed to serialize config for pretty print")?
        );
      }
      Ok(())
    }
    args::Command::CoreInfo => command::core_info::handle().await,
    args::Command::Container(container) => {
      command::container::handle(container).await
    }
    args::Command::Inspect(inspect) => {
      command::container::inspect_container(inspect).await
    }
    args::Command::List(list) => command::list::handle(list).await,
    args::Command::Execute(args) => {
      command::execute::handle(&args.execution, args.yes).await
    }
    args::Command::Create { command } => {
      command::create::handle(command).await
    }
    args::Command::Update { command } => {
      command::update::handle(command).await
    }
    args::Command::Connect(connect) => {
      command::terminal::handle_connect(connect).await
    }
    args::Command::Exec(exec) => {
      command::terminal::handle_exec(exec).await
    }
    args::Command::Attach(attach) => {
      command::terminal::handle_attach(attach).await
    }
    args::Command::Key { command } => {
      mogh_pki::cli::handle(command, mogh_pki::PkiKind::Mutual).await
    }
    args::Command::Database { command } => {
      command::database::handle(command).await
    }
    args::Command::EncryptionKey { command } => {
      command::encryption_key::handle(command)
    }
  }
}

fn main() -> anyhow::Result<()> {
  dotenvy::dotenv().ok();
  // The config loads with blocking I/O (a `cicada:` source fetches it
  // with a blocking http client), which must not run on the async
  // runtime: loaded here, before it starts.
  let _ = config::cli_config();
  tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()?
    .block_on(run())
}

async fn run() -> anyhow::Result<()> {
  use tokio::signal::unix::{SignalKind, signal};
  let mut term_signal = signal(SignalKind::terminate())?;
  let mut interrupt_signal = signal(SignalKind::interrupt())?;
  tokio::select! {
    res = tokio::spawn(app()) => match res {
      // The whole chain: Core's reason for refusing a request, the
      // network / TLS cause of a failed connection are its sources.
      // No source km can print holds a secret value: the errors of
      // the secret sources, keys and parsers km reads them with
      // never repeat one (see `parse_update`, and the database
      // lib's `redact_uri_parse_error`).
      Ok(Err(e)) => {
        eprintln!("{}: {e:#}", "ERROR".red());
        flush_traces().await;
        std::process::exit(1)
      }
      Err(e) => {
        eprintln!("{}: {e:#}", "ERROR".red());
        flush_traces().await;
        std::process::exit(1)
      },
      Ok(_) => {}
    },
    _ = term_signal.recv() => stopped_by("SIGTERM", 15).await,
    _ = interrupt_signal.recv() => stopped_by("SIGINT", 2).await,
  }
  flush_traces().await;
  Ok(())
}

/// What km leaves unfinished when it is stopped now, see [unfinished].
static UNFINISHED: std::sync::Mutex<Option<&'static str>> =
  std::sync::Mutex::new(None);

/// Tells what stopping km from now on leaves unfinished, for the
/// message when a signal stops it.
pub fn unfinished(note: &'static str) {
  *UNFINISHED.lock().unwrap_or_else(|e| e.into_inner()) = Some(note);
}

/// km was stopped by a signal before it finished (eg. `docker stop`,
/// a CI job cancelled, a Kubernetes node drained, Ctrl-C): it exits
/// with the shell's code for it (128 + the signal), so whatever runs
/// km doesn't take the stop for a success, and says what it left
/// unfinished.
async fn stopped_by(signal: &str, number: i32) -> ! {
  // A hidden prompt or a terminal session may be in the middle of
  // changing the terminal settings. Both only restore what they
  // changed (nothing otherwise).
  secret::restore_terminal();
  let _ = crossterm::terminal::disable_raw_mode();
  let unfinished =
    *UNFINISHED.lock().unwrap_or_else(|e| e.into_inner());
  eprintln!(
    "\n{}: Stopped by {signal} before finishing.{}",
    "ERROR".red(),
    unfinished
      .map(|note| format!(" {note}"))
      .unwrap_or_default()
  );
  flush_traces().await;
  std::process::exit(128 + number)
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
