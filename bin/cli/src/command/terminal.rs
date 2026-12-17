use anyhow::{Context, anyhow};
use colored::Colorize;
use komodo_client::{
  api::{read::ListAllContainers, terminal::InitTerminal},
  entities::{
    config::cli::args::terminal::{Attach, Connect, Exec},
    docker::container::ContainerListItem,
    terminal::{
      ContainerTerminalMode, TerminalRecreateMode,
      TerminalResizeMessage, TerminalStdinMessage,
    },
  },
  ws::terminal::TerminalWebsocket,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_util::sync::CancellationToken;

pub async fn handle_connect(
  Connect {
    server,
    name,
    command,
    recreate,
  }: &Connect,
) -> anyhow::Result<()> {
  handle_terminal_forwarding(server, async {
    super::komodo_client()
      .await?
      .connect_server_terminal(
        server.to_string(),
        Some(name.to_string()),
        Some(InitTerminal {
          command: command.clone(),
          recreate: if *recreate {
            TerminalRecreateMode::Always
          } else {
            TerminalRecreateMode::DifferentCommand
          },
          mode: None,
        }),
      )
      .await
  })
  .await
}

pub async fn handle_exec(
  Exec {
    server,
    container,
    shell,
    stack,
    deployment,
    recreate,
  }: &Exec,
) -> anyhow::Result<()> {
  let target =
    ContainerTarget::resolve(server, stack, *deployment, container)
      .await?;
  let label = target.label();
  handle_terminal_forwarding(
    &label,
    target.connect(InitTerminal {
      command: Some(shell.to_string()),
      recreate: if *recreate {
        TerminalRecreateMode::Always
      } else {
        TerminalRecreateMode::DifferentCommand
      },
      mode: Some(ContainerTerminalMode::Exec),
    }),
  )
  .await
}

pub async fn handle_attach(
  Attach {
    server,
    container,
    stack,
    deployment,
    recreate,
  }: &Attach,
) -> anyhow::Result<()> {
  let target =
    ContainerTarget::resolve(server, stack, *deployment, container)
      .await?;
  let label = format!("{}-attach", target.label());
  handle_terminal_forwarding(
    &label,
    target.connect(InitTerminal {
      command: None,
      recreate: if *recreate {
        TerminalRecreateMode::Always
      } else {
        TerminalRecreateMode::DifferentCommand
      },
      mode: Some(ContainerTerminalMode::Attach),
    }),
  )
  .await
}

/// The container a `km exec` / `km attach` terminal connects to.
/// Core checks the terminal permission on what it is addressed by:
/// the Server for a container, the Stack / Deployment otherwise.
/// So users with terminal permission on a Stack or Deployment, but
/// not on its Server, can connect with `--stack` / `--deployment`.
enum ContainerTarget {
  Container { server: String, container: String },
  StackService { stack: String, service: String },
  Deployment { deployment: String },
}

impl ContainerTarget {
  /// `name` is the container, the Stack service with `--stack`,
  /// or the Deployment with `--deployment`.
  async fn resolve(
    server: &Option<String>,
    stack: &Option<String>,
    deployment: bool,
    name: &str,
  ) -> anyhow::Result<Self> {
    if let Some(stack) = stack {
      return Ok(Self::StackService {
        stack: stack.clone(),
        service: name.to_string(),
      });
    }
    if deployment {
      return Ok(Self::Deployment {
        deployment: name.to_string(),
      });
    }
    Ok(Self::Container {
      server: get_server(server.clone(), name).await?,
      container: name.to_string(),
    })
  }

  fn label(&self) -> String {
    match self {
      Self::Container { server, container } => {
        format!("{server}/{container}")
      }
      Self::StackService { stack, service } => {
        format!("{stack}/{service}")
      }
      Self::Deployment { deployment } => deployment.clone(),
    }
  }

  async fn connect(
    self,
    init: InitTerminal,
  ) -> anyhow::Result<TerminalWebsocket> {
    let client = super::komodo_client().await?;
    match self {
      Self::Container { server, container } => {
        client
          .connect_container_terminal(
            server,
            container,
            None,
            Some(init),
          )
          .await
      }
      Self::StackService { stack, service } => {
        client
          .connect_stack_service_terminal(
            stack,
            service,
            None,
            Some(init),
          )
          .await
      }
      Self::Deployment { deployment } => {
        client
          .connect_deployment_terminal(deployment, None, Some(init))
          .await
      }
    }
  }
}

async fn get_server(
  server: Option<String>,
  container: &str,
) -> anyhow::Result<String> {
  // Don't need to find server for terminal,
  // user provided it, early return.
  if let Some(server) = server {
    return Ok(server);
  }

  let client = super::komodo_client().await?;

  let containers = client
    .read(ListAllContainers {
      servers: Default::default(),
      tags: Default::default(),
      terms: vec![container.to_string()],
      state: Default::default(),
      limit: Some(0),
      page: 0,
      sort_by: Default::default(),
      sort_desc: false,
    })
    .await?;

  server_for_container(container, containers)
}

/// The Server running the container named `container`, given the
/// containers whose name contains it (the `terms` search matches
/// substrings, case insensitively). Core connects the terminal to
/// the container with exactly this name, so only those count, and
/// the others are only listed as suggestions.
fn server_for_container(
  container: &str,
  containers: Vec<ContainerListItem>,
) -> anyhow::Result<String> {
  let (exact, similar): (Vec<_>, Vec<_>) =
    containers.into_iter().partition(|c| c.name == container);

  if !exact.is_empty() {
    let mut servers = exact
      .into_iter()
      .map(|c| {
        c.server_name.context("Container doesn't have server_name")
      })
      .collect::<anyhow::Result<Vec<_>>>()?;
    servers.sort();
    servers.dedup();
    if servers.len() == 1 {
      return Ok(servers.remove(0));
    }
    let servers = servers
      .iter()
      .map(|name| format!("\t- {}", name.bold()))
      .collect::<Vec<_>>()
      .join("\n");
    return Err(anyhow!(
      "Containers named '{}' run on multiple Servers, choose one with --server:\n{servers}",
      container.bold(),
    ));
  }

  if similar.is_empty() {
    return Err(anyhow!(
      "Did not find any container matching {container}"
    ));
  }

  let mut similar = similar
    .into_iter()
    .map(|c| match c.server_name {
      Some(server) => format!("\t- {} (on {server})", c.name.bold()),
      None => format!("\t- {}", c.name.bold()),
    })
    .collect::<Vec<_>>();
  similar.sort();
  similar.dedup();
  Err(anyhow!(
    "No container named '{}'. Containers with similar names:\n{}",
    container.bold(),
    similar.join("\n")
  ))
}

async fn handle_terminal_forwarding<
  C: Future<Output = anyhow::Result<TerminalWebsocket>>,
>(
  label: &str,
  connect: C,
) -> anyhow::Result<()> {
  // Need to forward multiple sources into ws write
  let (write_tx, mut write_rx) =
    tokio::sync::mpsc::channel::<TerminalStdinMessage>(1024);

  // ================
  //  SETUP RESIZING
  // ================

  // Subscribe to SIGWINCH for resize messages
  let mut sigwinch = tokio::signal::unix::signal(
    tokio::signal::unix::SignalKind::window_change(),
  )
  .context("failed to register SIGWINCH handler")?;

  // Send first resize messsage, bailing if it fails to get the size.
  write_tx.send(resize_message()?).await?;

  let cancel = CancellationToken::new();

  let forward_resize = async {
    while future_or_cancel(sigwinch.recv(), &cancel)
      .await
      .flatten()
      .is_some()
    {
      if let Ok(resize_message) = resize_message()
        && write_tx.send(resize_message).await.is_err()
      {
        break;
      }
    }
    cancel.cancel();
  };

  let forward_stdin = async {
    let mut stdin = tokio::io::stdin();
    let mut buf = [0u8; 8192];
    let mut detached = false;
    while let Some(Ok(n)) =
      future_or_cancel(stdin.read(&mut buf), &cancel).await
    {
      // EOF
      if n == 0 {
        break;
      }
      let (bytes, detach) = split_detach(&buf[..n]);
      // Forward bytes
      if !bytes.is_empty()
        && write_tx
          .send(TerminalStdinMessage::Forward(bytes.to_vec()))
          .await
          .is_err()
      {
        break;
      };
      if detach {
        detached = true;
        break;
      }
    }
    cancel.cancel();
    detached
  };

  // =====================
  //  CONNECT AND FORWARD
  // =====================

  let (mut ws_write, mut ws_read) = connect.await?.split();

  let forward_write = async {
    while let Some(message) =
      future_or_cancel(write_rx.recv(), &cancel).await.flatten()
    {
      if let Err(e) = ws_write.send_stdin_message(message).await {
        cancel.cancel();
        return Some(e);
      };
    }
    cancel.cancel();
    None
  };

  let forward_read = async {
    let mut stdout = tokio::io::stdout();

    // Write connection message
    if let Err(e) = write_connection_message(&mut stdout, label)
      .await
      .context("Failed to write text to stdout")
    {
      cancel.cancel();
      return Some(e);
    }

    while let Some(msg) =
      future_or_cancel(ws_read.receive_stdout(), &cancel).await
    {
      let bytes = match msg {
        Ok(Some(bytes)) => bytes,
        Ok(None) => break,
        Err(e) => {
          cancel.cancel();
          return Some(e.context("Websocket read error"));
        }
      };
      if let Err(e) = stdout
        .write_all(&bytes)
        .await
        .context("Failed to write text to stdout")
      {
        cancel.cancel();
        return Some(e);
      }
      let _ = stdout.flush().await;
    }
    cancel.cancel();
    None
  };

  let guard = RawModeGuard::enable_raw_mode()?;

  let (_, detached, write_error, read_error) = tokio::join!(
    forward_resize,
    forward_stdin,
    forward_write,
    forward_read
  );

  drop(guard);

  let failed = write_error.is_some() || read_error.is_some();

  if let Some(e) = write_error {
    eprintln!("\nFailed to forward stdin | {e:#}");
  }

  if let Some(e) = read_error {
    eprintln!("\nFailed to forward stdout | {e:#}");
  }

  if detached {
    println!(
      "\n\n{}: the terminal keeps running, connect again to resume it",
      "detached".bold()
    );
  } else {
    println!("\n\n{} {}", "connection".bold(), "closed".red().bold());
  }

  // Exits right away: the read of stdin runs on a blocking thread,
  // which the runtime would wait for until the next key press.
  std::process::exit(if failed { 1 } else { 0 })
}

/// What terminals send for the detach shortcut, Alt+Q: `ESC q` when
/// Alt (Option on macOS) acts as Meta (Linux and Windows terminals,
/// tmux, iTerm2 / Terminal.app with "Option as Meta"), and `œ` from
/// macOS's default Option key.
const DETACH_SEQUENCES: [&[u8]; 2] = [b"\x1bq", "œ".as_bytes()];

/// The bytes of a stdin read to forward, and whether the read ends
/// with the detach shortcut (which is not forwarded). Only at the
/// end: the shortcut arrives as the last bytes of a read, also when
/// typed right after other keys, while the same bytes in the middle
/// of a read are part of something else (eg. pasted text).
fn split_detach(bytes: &[u8]) -> (&[u8], bool) {
  for sequence in DETACH_SEQUENCES {
    if let Some(rest) = bytes.strip_suffix(sequence) {
      return (rest, true);
    }
  }
  (bytes, false)
}

async fn write_connection_message(
  stdout: &mut tokio::io::Stdout,
  label: &str,
) -> anyhow::Result<()> {
  // Use message without ansi for correct length
  let message_clean = format!("# Connected to {label} (km) #");
  let bounder = "=".repeat(message_clean.chars().count());

  let message = format!(
    "# {} to {} {} #",
    "Connected".green().bold(),
    label.bold(),
    "(km)".dimmed()
  );

  stdout
    .write_all(
      format!("\n{bounder}\r\n{message}\r\n{bounder}\r\n").as_bytes(),
    )
    .await?;
  let _ = stdout.flush().await;

  Ok(())
}

fn resize_message() -> anyhow::Result<TerminalStdinMessage> {
  let (cols, rows) = crossterm::terminal::size()
    .context("Failed to get terminal size")?;
  Ok(TerminalStdinMessage::Resize(TerminalResizeMessage {
    rows,
    cols,
  }))
}

struct RawModeGuard;

impl RawModeGuard {
  fn enable_raw_mode() -> anyhow::Result<Self> {
    crossterm::terminal::enable_raw_mode()
      .context("Failed to enable terminal raw mode")?;
    Ok(Self)
  }
}
impl Drop for RawModeGuard {
  fn drop(&mut self) {
    if let Err(e) = crossterm::terminal::disable_raw_mode() {
      eprintln!("Failed to disable terminal raw mode | {e:?}");
    }
  }
}

async fn future_or_cancel<T, F: Future<Output = T>>(
  fut: F,
  cancel: &CancellationToken,
) -> Option<T> {
  tokio::select! {
    res = fut => Some(res),
    _ = cancel.cancelled() => None
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn containers(
    containers: &[(&str, &str)],
  ) -> Vec<ContainerListItem> {
    containers
      .iter()
      .map(|(name, server)| ContainerListItem {
        name: name.to_string(),
        server_name: Some(server.to_string()),
        ..Default::default()
      })
      .collect()
  }

  #[test]
  fn alt_q_detaches_as_esc_q_or_the_macos_character() {
    // Linux / Windows (Alt as Meta), and macOS's default Option layer.
    assert_eq!(split_detach(b"\x1bq"), (&b""[..], true));
    assert_eq!(split_detach("œ".as_bytes()), (&b""[..], true));
    // Typed right after other keys, in the same read.
    assert_eq!(split_detach(b"ls\x1bq"), (&b"ls"[..], true));
    // Anything else is forwarded as is.
    assert_eq!(split_detach(b"q"), (&b"q"[..], false));
    assert_eq!(split_detach(b"\x1b"), (&b"\x1b"[..], false));
    assert_eq!(split_detach(b"\x1bQ"), (&b"\x1bQ"[..], false));
    assert_eq!(split_detach(b"\x1bqx"), (&b"\x1bqx"[..], false));
  }

  #[test]
  fn exact_name_wins_over_names_containing_it() {
    let found = server_for_container(
      "postgres",
      containers(&[
        ("postgres-backup", "server-b"),
        ("postgres", "server-a"),
        ("my-postgres", "server-a"),
      ]),
    )
    .unwrap();
    assert_eq!(found, "server-a");
  }

  #[test]
  fn exact_name_on_several_servers_is_ambiguous() {
    let e = server_for_container(
      "postgres",
      containers(&[
        ("postgres", "server-a"),
        ("postgres", "server-b"),
        ("postgres-backup", "server-c"),
      ]),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("--server"), "{e}");
    assert!(e.contains("server-a") && e.contains("server-b"), "{e}");
    assert!(!e.contains("server-c"), "{e}");
  }

  #[test]
  fn similar_names_are_only_suggested() {
    let e = server_for_container(
      "postgres",
      containers(&[("postgres-backup", "server-a")]),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("No container named"), "{e}");
    assert!(e.contains("postgres-backup"), "{e}");
    assert!(e.contains("server-a"), "{e}");
    // The search is case insensitive, container names aren't.
    assert!(
      server_for_container(
        "postgres",
        containers(&[("Postgres", "server-a")])
      )
      .is_err()
    );
    let e = server_for_container("postgres", Vec::new())
      .unwrap_err()
      .to_string();
    assert!(e.contains("Did not find any container"), "{e}");
  }
}
