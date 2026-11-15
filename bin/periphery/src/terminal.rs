use std::{
  collections::VecDeque,
  fs::File,
  io::{Read as _, Write as _},
  os::fd::{AsRawFd as _, BorrowedFd, OwnedFd},
  sync::Arc,
  time::Duration,
};

use anyhow::{Context, anyhow};
use bytes::Bytes;
use encoding::{Decode as _, WithChannel};
use komodo_client::entities::{
  komodo_timestamp,
  terminal::{
    Terminal, TerminalMessage, TerminalRecreateMode,
    TerminalStdinMessage, TerminalTarget,
  },
};
use periphery_client::transport::EncodedTerminalMessage;
use portable_pty::{
  Child, CommandBuilder, MasterPty, PtySize, native_pty_system,
};
use tokio::{
  io::unix::AsyncFd,
  sync::{broadcast, mpsc},
};
use tokio_util::sync::CancellationToken;

use crate::{
  config::periphery_config,
  state::{terminal_channels, terminal_triggers, terminals},
};

pub async fn handle_message(message: EncodedTerminalMessage) {
  let WithChannel {
    channel: channel_id,
    data,
  } = match message.decode() {
    Ok(res) => res,
    Err(e) => {
      warn!(
        "Received invalid Terminal bytes | Channel decode | {e:#}"
      );
      return;
    }
  };

  let data = match data {
    Ok(data) => data,
    Err(_) => {
      // This means Core should disconnect.
      terminal_channels().remove(&channel_id).await;
      return;
    }
  };

  let message = match TerminalMessage::from_raw(data)
    .into_stdin_message()
  {
    Err(e) => {
      warn!(
        "Received invalid Terminal bytes | TerminalMessage decode | {e:#}"
      );
      return;
    }
    // Send 'begin' trigger for Terminal Executions
    Ok(TerminalStdinMessage::Begin) => {
      if let Err(e) = terminal_triggers().send(&channel_id).await {
        warn!("{e:#}")
      }
      return;
    }
    Ok(message) => message,
  };

  let Some(channel) = terminal_channels().get(&channel_id).await
  else {
    warn!("No terminal channel for {channel_id}");
    return;
  };

  // Never block the Core connection read loop on a single terminal
  // whose stdin is not being consumed, drop the message instead.
  if let Err(e) = channel.sender.try_send(message) {
    warn!("Failed to forward stdin for {channel_id} | {e:?}");
  };
}

#[instrument("CreateTerminalInner", skip_all, fields(name))]
pub async fn create_terminal(
  name: String,
  target: TerminalTarget,
  command: Option<String>,
  recreate: TerminalRecreateMode,
) -> anyhow::Result<Arc<PeripheryTerminal>> {
  let command = command.unwrap_or_else(|| {
    periphery_config().default_terminal_command.clone()
  });
  trace!(
    "CreateTerminal: {name} | command: {command} | recreate: {recreate:?}"
  );
  // Find, spawn and insert as one step per terminal: two concurrent
  // creates of a terminal (eg. two browser tabs opening the same
  // container terminal) both spawned a shell, and the second insert
  // cancelled the terminal the first caller got. Now the second one
  // finds the first one's terminal.
  let _creating = creation_lock(&target, &name).await;
  let terminals = terminals();
  use TerminalRecreateMode::*;
  if matches!(recreate, Never | DifferentCommand)
    && let Some(terminal) = terminals
      .find(|terminal| {
        terminal.target.matches_on_server(&target)
          && terminal.name == name
          // An exited terminal is replaced rather than returned
          && !terminal.cancel.is_cancelled()
      })
      .await
  {
    if terminal.command == command {
      return Ok(terminal.clone());
    } else if matches!(recreate, Never) {
      return Err(anyhow!(
        "Terminal {name} already exists, but has command {} instead of {command}",
        terminal.command
      ));
    }
  }
  let terminal = Arc::new(
    PeripheryTerminal::new(name.clone(), target.clone(), command)
      .await
      .context("Failed to init terminal")?,
  );
  if let Some(prev) = terminals
    .insert(
      |terminal| {
        terminal.target.matches_on_server(&target)
          && terminal.name == name
      },
      terminal.clone(),
    )
    .await
  {
    prev.cancel();
  }
  Ok(terminal)
}

/// The terminals on this Periphery are told apart by name and target,
/// as [TerminalTarget::matches_on_server] compares targets.
#[derive(PartialEq, Eq, Hash)]
enum TerminalKey {
  Server(String),
  Container(String, String),
  Stack(String, String),
  Deployment(String, String),
}

impl TerminalKey {
  fn new(target: &TerminalTarget, name: &str) -> TerminalKey {
    let name = name.to_string();
    match target {
      TerminalTarget::Server { .. } => TerminalKey::Server(name),
      TerminalTarget::Container { container, .. } => {
        TerminalKey::Container(container.clone(), name)
      }
      TerminalTarget::Stack { stack, .. } => {
        TerminalKey::Stack(stack.clone(), name)
      }
      TerminalTarget::Deployment { deployment } => {
        TerminalKey::Deployment(deployment.clone(), name)
      }
    }
  }
}

/// Holds the creation of the terminal `name` on `target` (see
/// [create_terminal]). Each key's lock is dropped from the map
/// once nobody holds it.
async fn creation_lock(
  target: &TerminalTarget,
  name: &str,
) -> CreationGuard {
  let key = Arc::new(TerminalKey::new(target, name));
  let lock = creation_locks()
    .lock()
    .unwrap()
    .entry(key.clone())
    .or_default()
    .clone();
  CreationGuard {
    _guard: Some(lock.lock_owned().await),
    key,
  }
}

type CreationLocks = std::sync::Mutex<
  std::collections::HashMap<
    Arc<TerminalKey>,
    Arc<tokio::sync::Mutex<()>>,
  >,
>;

fn creation_locks() -> &'static CreationLocks {
  static CREATION_LOCKS: std::sync::OnceLock<CreationLocks> =
    std::sync::OnceLock::new();
  CREATION_LOCKS.get_or_init(Default::default)
}

struct CreationGuard {
  _guard: Option<tokio::sync::OwnedMutexGuard<()>>,
  key: Arc<TerminalKey>,
}

impl Drop for CreationGuard {
  fn drop(&mut self) {
    // Released first, so an unused lock is held by the map only.
    self._guard.take();
    let mut locks = creation_locks().lock().unwrap();
    if locks
      .get(&self.key)
      .is_some_and(|lock| Arc::strong_count(lock) == 1)
    {
      locks.remove(&self.key);
    }
  }
}

#[instrument("DeleteTerminalInner")]
pub async fn delete_terminal(target: &TerminalTarget, name: &str) {
  if let Some(terminal) = terminals()
    .remove(|terminal| {
      terminal.target.matches_on_server(target)
        && name == terminal.name.as_str()
    })
    .await
  {
    terminal.cancel.cancel();
  }
}

pub async fn list_terminals(
  target: Option<&TerminalTarget>,
) -> Vec<Terminal> {
  let mut terminals = terminals()
    .list()
    .await
    .iter()
    .filter(|terminal| {
      // If no target passed, returns all
      let Some(target) = target else {
        return true;
      };
      match (target, &terminal.target) {
        (
          TerminalTarget::Server { .. },
          TerminalTarget::Server { .. },
        ) => true,
        (
          TerminalTarget::Container {
            container: target_container,
            ..
          },
          TerminalTarget::Container { container, .. },
        ) => target_container == container,
        (
          TerminalTarget::Stack {
            stack: target_stack,
            service: target_service,
          },
          TerminalTarget::Stack { stack, service },
        ) => {
          target_stack == stack
            // If no service passed, only match on stack
            && (target_service.is_none() || target_service == service)
        }
        (
          TerminalTarget::Deployment {
            deployment: target_deployment,
          },
          TerminalTarget::Deployment { deployment },
        ) => target_deployment == deployment,
        _ => false,
      }
    })
    .map(|terminal| Terminal {
      name: terminal.name.clone(),
      target: terminal.target.clone(),
      target_name: None,
      command: terminal.command.clone(),
      stored_size_kb: terminal.history.size_kb(),
      created_at: terminal.created_at,
    })
    .collect::<Vec<_>>();
  terminals.sort_by(|a, b| a.name.cmp(&b.name));
  terminals
}

pub async fn get_terminal(
  name: &str,
  target: &TerminalTarget,
) -> anyhow::Result<Arc<PeripheryTerminal>> {
  terminals()
    .find(|terminal| {
      terminal.target.matches_on_server(target)
        && terminal.name.as_str() == name
    })
    .await
    .with_context(|| format!("No terminal for {target:?} at {name}"))
}

pub async fn clean_up_terminals() {
  terminals()
    .retain(|terminal| !terminal.cancel.is_cancelled())
    .await;
}

pub async fn delete_all_terminals() {
  terminals()
    .retain(|terminal| {
      terminal.cancel();
      false
    })
    .await;
  // Each terminal's child task kills its shell once cancelled (a
  // SIGHUP, and a SIGKILL 250 ms on). Periphery may be shutting down:
  // give them the time to.
  tokio::time::sleep(Duration::from_millis(500)).await;
}

pub type StdinSender = mpsc::Sender<TerminalStdinMessage>;
pub type StdoutReceiver = broadcast::Receiver<Bytes>;

/// How many chunks of output (one PTY read each, up to 8 KiB) a
/// subscriber may fall behind before it skips ahead, see
/// [next_output].
const STDOUT_CAPACITY: usize = 8192;

pub struct PeripheryTerminal {
  /// The name of the terminal.
  pub name: String,
  /// The target resource of the Terminal.
  pub target: TerminalTarget,
  /// The command used to init the shell.
  pub command: String,
  /// When the Terminal was created.
  pub created_at: i64,

  pub cancel: CancellationToken,
  pub stdin: StdinSender,
  /// The output broadcast, which each connection / execution
  /// subscribes to (see [PeripheryTerminal::subscribe]).
  ///
  /// The terminal holds no receiver of its own: a broadcast keeps
  /// each chunk until every receiver read it, and the never read
  /// receiver it held kept the last 8192 chunks (up to 64 MiB) alive
  /// for the terminal's whole life, connected or not. Weak, so the
  /// output task holds the only sender: when the PTY output ends,
  /// every subscriber reads what was sent and then sees the end.
  pub stdout: broadcast::WeakSender<Bytes>,
  pub history: Arc<History>,
  /// Executions on the terminal run one at a time: a command is only
  /// sent to the shell once the one before it ended, so it starts right
  /// away, and is never left queued in the shell (to run later with
  /// nobody watching) by a request which gave up waiting for it.
  pub executions: Arc<tokio::sync::Mutex<()>>,
}

/// A terminal is three async tasks, none of which holds a thread:
/// - the child task polls the shell's exit (`try_wait`, every 500 ms),
///   and kills it once the terminal is cancelled,
/// - the input task writes what Core sends to the PTY,
/// - the output task reads the PTY, into the history and the stdout
///   broadcast.
///
/// The PTY is read and written through a non-blocking copy of its
/// master fd, registered with tokio's reactor ([AsyncPty]). Before,
/// the three loops ran as `spawn_blocking` tasks for the terminal's
/// whole life: each terminal pinned three of the 512 threads of
/// tokio's blocking pool, and once ~170 terminals were open, every
/// `tokio::fs` call in Periphery (which runs on that pool) waited
/// forever. Only the kill at the end takes a blocking thread, briefly.
impl PeripheryTerminal {
  async fn new(
    name: String,
    target: TerminalTarget,
    command: String,
  ) -> anyhow::Result<PeripheryTerminal> {
    trace!("Creating Terminal | Command: {command}");

    let terminal = native_pty_system()
      .openpty(PtySize::default())
      .context("Failed to open terminal")?;

    let mut lexed = shlex::split(&command)
      .context("Invalid command: empty")?
      .into_iter();

    let cmd = lexed.next().context("Command cannot be empty")?;

    let mut cmd = CommandBuilder::new(cmd);

    for arg in lexed {
      cmd.arg(arg);
    }

    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");

    let mut child = terminal
      .slave
      .spawn_command(cmd)
      .context("Failed to spawn child command")?;

    // The shell has its own copies. Without Periphery's, reading the
    // PTY fails once the shell (and whatever it started) exited.
    drop(terminal.slave);

    // Check the child didn't stop immediately (after a little wait) with error
    tokio::time::sleep(Duration::from_millis(100)).await;
    if let Some(status) = child
      .try_wait()
      .context("Failed to check child process exit status")?
    {
      return Err(anyhow!(
        "Child process exited immediately with code {}",
        status.exit_code()
      ));
    }

    let pty = match AsyncPty::new(terminal.master.as_ref()) {
      Ok(pty) => Arc::new(pty),
      Err(e) => {
        kill_child(child).await;
        return Err(e);
      }
    };

    let cancel = CancellationToken::new();

    tokio::spawn(wait_child(child, cancel.clone()));

    // WS (channel) -> STDIN
    // Theres only one consumer here, so use mpsc
    let (stdin, stdin_read) = mpsc::channel(8192);
    tokio::spawn(write_input(
      terminal.master,
      pty.clone(),
      stdin_read,
      cancel.clone(),
    ));

    // PTY -> WS (channel)
    // Uses broadcast to output to multiple client simultaneously
    let (write_stdout, _) =
      broadcast::channel::<Bytes>(STDOUT_CAPACITY);
    let stdout = write_stdout.downgrade();
    let history = Arc::new(History::default());
    tokio::spawn(read_output(
      pty,
      write_stdout,
      history.clone(),
      cancel.clone(),
    ));

    trace!("terminal tasks spawned");

    Ok(PeripheryTerminal {
      name,
      target,
      command,
      cancel,
      stdin,
      stdout,
      history,
      executions: Default::default(),
      created_at: komodo_timestamp(),
    })
  }

  pub fn cancel(&self) {
    trace!("Cancel called");
    self.cancel.cancel();
  }

  /// A receiver of the output from now on, read with [next_output].
  /// None once the output ended: the shell exited.
  pub fn subscribe(&self) -> Option<StdoutReceiver> {
    self.stdout.upgrade().map(|stdout| stdout.subscribe())
  }
}

/// The next chunk of a terminal's output, or None once the output
/// ended (the shell exited) and everything sent was read.
///
/// A subscriber which fell behind by more than [STDOUT_CAPACITY]
/// chunks (a slow Core connection under a lot of output) skips ahead
/// to the oldest chunk still held and goes on: the terminal is still
/// running, it is not reported as exited.
pub async fn next_output(
  stdout: &mut StdoutReceiver,
) -> Option<Bytes> {
  loop {
    match stdout.recv().await {
      Ok(bytes) => return Some(bytes),
      Err(broadcast::error::RecvError::Lagged(skipped)) => {
        debug!(
          "Terminal output subscriber fell behind, skipped {skipped} chunks"
        );
      }
      Err(broadcast::error::RecvError::Closed) => return None,
    }
  }
}

/// Polls the shell's exit, and kills it once the terminal is cancelled.
async fn wait_child(
  mut child: Box<dyn Child + Send + Sync>,
  cancel: CancellationToken,
) {
  let mut poll = tokio::time::interval(Duration::from_millis(500));
  loop {
    tokio::select! {
      _ = cancel.cancelled() => {
        trace!("child wait handle cancelled from outside");
        kill_child(child).await;
        return;
      }
      _ = poll.tick() => match child.try_wait() {
        Ok(None) => {}
        Ok(Some(code)) => {
          debug!("child exited with code {code}");
          break;
        }
        Err(e) => {
          debug!("failed to wait for child | {e:?}");
          break;
        }
      }
    }
  }
  cancel.cancel();
}

/// portable_pty's kill sends SIGHUP, waits up to 250 ms (blocking) for
/// the shell to exit, then sends SIGKILL. Then the exit status is
/// reaped, so no zombie is left. A short blocking task.
async fn kill_child(mut child: Box<dyn Child + Send + Sync>) {
  let killed = tokio::task::spawn_blocking(move || {
    if let Err(e) = child.kill() {
      debug!("Failed to kill child | {e:?}");
    }
    let _ = child.wait();
  })
  .await;
  if let Err(e) = killed {
    debug!("Failed to kill child | {e:?}");
  }
}

/// Writes what Core sends to the PTY, and resizes it.
async fn write_input(
  master: Box<dyn MasterPty + Send>,
  pty: Arc<AsyncPty>,
  mut input: mpsc::Receiver<TerminalStdinMessage>,
  cancel: CancellationToken,
) {
  loop {
    let message = tokio::select! {
      message = input.recv() => message,
      _ = cancel.cancelled() => {
        trace!("terminal write: cancelled from outside");
        break;
      }
    };
    match message {
      // Handled in self::handle_message
      Some(TerminalStdinMessage::Begin) => {}
      Some(TerminalStdinMessage::Forward(bytes)) => {
        // A shell which doesn't read its input fills the PTY
        // buffer, so the write may wait: until cancelled at most.
        let written = tokio::select! {
          written = pty.write_all(&bytes) => written,
          _ = cancel.cancelled() => break,
        };
        if let Err(e) = written {
          debug!("Failed to write to PTY: {e:?}");
          break;
        }
      }
      Some(TerminalStdinMessage::Resize(dimensions)) => {
        if let Err(e) = master.resize(PtySize {
          cols: dimensions.cols,
          rows: dimensions.rows,
          pixel_width: 0,
          pixel_height: 0,
        }) {
          debug!("Failed to resize | {e:?}");
          break;
        };
      }
      None => {
        debug!("WS -> PTY channel read error: Disconnected");
        break;
      }
    }
  }
  // Cancel if loop broken
  cancel.cancel();
}

/// Reads the PTY into the history and the stdout broadcast.
async fn read_output(
  pty: Arc<AsyncPty>,
  stdout: broadcast::Sender<Bytes>,
  history: Arc<History>,
  cancel: CancellationToken,
) {
  let mut buf = vec![0u8; 8192];
  loop {
    let read = tokio::select! {
      read = pty.read(&mut buf) => read,
      _ = cancel.cancelled() => {
        trace!("terminal read: cancelled from outside");
        break;
      }
    };
    match read {
      Ok(0) => break, // EOF
      Ok(n) => {
        let slice = &buf[..n];
        history.push(slice);
        // Fails only when nobody is subscribed, which is fine: the
        // output is in the history for whoever connects next.
        let _ = stdout.send(Bytes::copy_from_slice(slice));
      }
      // EIO: nothing has the terminal open any more, the shell exited.
      Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
      Err(e) => {
        debug!("Failed to read for PTY: {e:?}");
        break;
      }
    }
  }
  // Cancel if loop broken
  cancel.cancel();
}

/// The master side of a PTY, read and written without blocking a
/// thread: a copy of its fd, non-blocking, polled by tokio's reactor.
struct AsyncPty(AsyncFd<File>);

impl AsyncPty {
  fn new(master: &dyn MasterPty) -> anyhow::Result<AsyncPty> {
    let fd = master
      .as_raw_fd()
      .context("The PTY has no file descriptor")?;
    // SAFETY: the fd is the master pty's, open while `master` lives,
    // which it does for this call.
    let fd = unsafe { BorrowedFd::borrow_raw(fd) }
      .try_clone_to_owned()
      .context("Failed to duplicate the PTY file descriptor")?;
    set_nonblocking(&fd).context(
      "Failed to make the PTY file descriptor non blocking",
    )?;
    let file = File::from(fd);
    // SAFETY: `file` is the only owner of its fd, a fresh dup, so
    // `File::as_raw_fd` always returns that fd, open and on the same
    // file description until the `File` drops. That happens inside
    // the `AsyncFd`'s drop, after it deregistered the fd: nothing
    // here calls `into_inner` or forgets the `AsyncFd`.
    let fd = unsafe { AsyncFd::register(file) }
      .map_err(std::io::Error::from)
      .context("Failed to register the PTY with the runtime")?;
    Ok(AsyncPty(fd))
  }

  async fn read(&self, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
      let mut ready = self.0.readable().await?;
      if let Ok(read) = ready.try_io(|pty| pty.get_ref().read(buf)) {
        return read;
      }
    }
  }

  async fn write_all(&self, mut bytes: &[u8]) -> std::io::Result<()> {
    while !bytes.is_empty() {
      let mut ready = self.0.writable().await?;
      match ready.try_io(|pty| pty.get_ref().write(bytes)) {
        Ok(Ok(0)) => {
          return Err(std::io::ErrorKind::WriteZero.into());
        }
        Ok(Ok(written)) => bytes = &bytes[written..],
        Ok(Err(e)) => return Err(e),
        // Not writable after all, wait again.
        Err(_) => {}
      }
    }
    Ok(())
  }
}

fn set_nonblocking(fd: &OwnedFd) -> std::io::Result<()> {
  // SAFETY: fcntl on an open fd, reading and setting its flags.
  let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
  if flags == -1 {
    return Err(std::io::Error::last_os_error());
  }
  // SAFETY: as above.
  let res = unsafe {
    libc::fcntl(
      fd.as_raw_fd(),
      libc::F_SETFL,
      flags | libc::O_NONBLOCK,
    )
  };
  if res == -1 {
    return Err(std::io::Error::last_os_error());
  }
  Ok(())
}

/// 1 MiB rolling max history size per terminal
const MAX_BYTES: usize = 1024 * 1024;

pub struct History {
  buf: std::sync::RwLock<VecDeque<u8>>,
}

impl Default for History {
  fn default() -> Self {
    History {
      buf: VecDeque::with_capacity(MAX_BYTES).into(),
    }
  }
}

impl History {
  /// Push some bytes, evicting the oldest when full.
  fn push(&self, bytes: &[u8]) {
    let mut buf = self.buf.write().unwrap();
    for byte in bytes {
      if buf.len() == MAX_BYTES {
        buf.pop_front();
      }
      buf.push_back(*byte);
    }
  }

  pub fn bytes_parts(&self) -> (Bytes, Bytes) {
    let buf = self.buf.read().unwrap();
    let (a, b) = buf.as_slices();
    (Bytes::copy_from_slice(a), Bytes::copy_from_slice(b))
  }

  pub fn size_kb(&self) -> f64 {
    self.buf.read().unwrap().len() as f64 / 1024.0
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Open terminals hold no thread of tokio's blocking pool: with a
  /// pool of two, three open terminals leave it to `tokio::fs`. Each
  /// terminal still runs commands, and ends when its shell exits.
  #[test]
  fn terminals_leave_the_blocking_pool_free() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)
      .max_blocking_threads(2)
      .enable_all()
      .build()
      .unwrap();
    runtime.block_on(async {
      let target = TerminalTarget::Server { server: None };
      let mut terminals = Vec::new();
      for i in 0..3 {
        terminals.push(
          create_terminal(
            format!("k5-6-{i}"),
            target.clone(),
            Some(String::from("sh")),
            TerminalRecreateMode::Always,
          )
          .await
          .unwrap(),
        );
      }

      tokio::time::timeout(
        Duration::from_secs(10),
        tokio::fs::metadata("/"),
      )
      .await
      .expect("the blocking pool is held by the terminals")
      .unwrap();

      for (i, terminal) in terminals.iter().enumerate() {
        let mut output = terminal.subscribe().unwrap();
        // The echo of the input shows `$((40 + i))`, not the result.
        terminal
          .stdin
          .send(TerminalStdinMessage::forward(
            format!("echo k5-6-out-$((40 + {i}))\n").into(),
          ))
          .await
          .unwrap();
        let expected = format!("k5-6-out-{}", 40 + i);
        let mut seen = String::new();
        tokio::time::timeout(Duration::from_secs(10), async {
          while !seen.contains(&expected) {
            let bytes = output.recv().await.unwrap();
            seen.push_str(&String::from_utf8_lossy(&bytes));
          }
        })
        .await
        .unwrap_or_else(|_| panic!("no output | {seen}"));
      }

      terminals[0]
        .stdin
        .send(TerminalStdinMessage::forward("exit\n".into()))
        .await
        .unwrap();
      tokio::time::timeout(
        Duration::from_secs(10),
        terminals[0].cancel.cancelled(),
      )
      .await
      .expect("the terminal outlived its shell");

      for i in 0..3 {
        delete_terminal(&target, &format!("k5-6-{i}")).await;
      }
    });
    runtime.shutdown_timeout(Duration::from_secs(5));
  }

  /// Waits up to 10 s for `done`.
  async fn wait_for(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
      while !done() {
        tokio::time::sleep(Duration::from_millis(20)).await;
      }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
  }

  /// Output nobody is subscribed to goes to the history only: the
  /// terminal keeps running, and the broadcast holds no chunk. A
  /// subscriber holds the chunks it didn't read yet, until it reads
  /// them or is dropped.
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn only_subscribers_hold_output() {
    let target = TerminalTarget::Server { server: None };
    let terminal = create_terminal(
      String::from("k5-2-output"),
      target.clone(),
      Some(String::from("sh")),
      TerminalRecreateMode::Always,
    )
    .await
    .unwrap();
    let history = || {
      let (a, b) = terminal.history.bytes_parts();
      String::from_utf8_lossy(&[a, b].concat()).into_owned()
    };
    let held = || terminal.stdout.upgrade().unwrap().len();

    // No subscriber.
    terminal
      .stdin
      .send(TerminalStdinMessage::forward(
        "echo k5-2-a-$((1 + 1))\n".into(),
      ))
      .await
      .unwrap();
    wait_for("the output in the history", || {
      history().contains("k5-2-a-2")
    })
    .await;
    assert!(!terminal.cancel.is_cancelled());
    assert_eq!(held(), 0);

    // A subscriber which doesn't read holds the chunks.
    let mut output = terminal.subscribe().unwrap();
    terminal
      .stdin
      .send(TerminalStdinMessage::forward(
        "echo k5-2-b-$((2 + 2))\n".into(),
      ))
      .await
      .unwrap();
    wait_for("the output in the history", || {
      history().contains("k5-2-b-4")
    })
    .await;
    wait_for("the output in the broadcast", || held() > 0).await;
    // Reading them out releases them.
    let mut seen = String::new();
    tokio::time::timeout(Duration::from_secs(10), async {
      while !seen.contains("k5-2-b-4") {
        let bytes = next_output(&mut output).await.unwrap();
        seen.push_str(&String::from_utf8_lossy(&bytes));
      }
    })
    .await
    .unwrap_or_else(|_| panic!("no output | {seen}"));
    // Dropping it releases the rest.
    drop(output);
    assert_eq!(held(), 0);
    assert!(!terminal.cancel.is_cancelled());

    delete_terminal(&target, "k5-2-output").await;
  }

  /// A subscriber which fell behind skips ahead to the oldest chunk
  /// still held and goes on, and sees the end once the output ended
  /// and it read everything sent.
  #[tokio::test]
  async fn a_subscriber_behind_skips_ahead() {
    let (stdout, _) = broadcast::channel::<Bytes>(2);
    let mut output = stdout.subscribe();
    for i in 0..5 {
      stdout.send(Bytes::from(format!("{i}"))).unwrap();
    }
    assert_eq!(next_output(&mut output).await.unwrap(), "3");
    assert_eq!(next_output(&mut output).await.unwrap(), "4");
    stdout.send(Bytes::from("5")).unwrap();
    drop(stdout);
    assert_eq!(next_output(&mut output).await.unwrap(), "5");
    assert!(next_output(&mut output).await.is_none());
  }
}
