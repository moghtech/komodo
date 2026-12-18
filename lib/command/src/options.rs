use std::{
  path::Path,
  sync::{Arc, Mutex},
  time::Duration,
};

use komodo_client::entities::update::Log;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// How long a cancelled command gets to stop after `SIGTERM`, before
/// its process group is killed with `SIGKILL`: the default of
/// [CommandOptions::cancel_grace], as `docker stop` gives a container.
pub const CANCEL_GRACE: Duration = Duration::from_secs(10);

/// Controls for how a command is executed.
///
/// When either timeout or cancel is set, the child is spawned in its own process group so
/// that, on timeout or cancellation, the entire group (the command and any
/// descendants it spawned) is stopped together — not just the direct child.
#[derive(Clone)]
pub struct CommandOptions<'a> {
  /// Run the command at a particular path
  pub path: Option<&'a Path>,
  /// Kill the command (and its process group) if this duration elapses
  /// before it finishes.
  pub timeout: Option<Duration>,
  /// Stop the command (and its process group) when this token is
  /// cancelled, allowing cancellation from elsewhere: see
  /// [Self::cancel_grace].
  pub cancel: Option<CancellationToken>,
  /// How a cancelled command is stopped: its process group gets
  /// `SIGTERM`, and `SIGKILL` once the command exited (whatever of
  /// the group is left) or at the latest after this grace. So a
  /// command can stop cleanly (eg. a script removing what it wrote,
  /// a `docker run` passing the signal on to its container).
  /// [CANCEL_GRACE] by default; zero sends `SIGKILL` at once. A
  /// timeout always kills at once.
  pub cancel_grace: Duration,
  /// Write this to the command's standard input. Without it,
  /// the command gets no input at all.
  ///
  /// Use this to hand a secret to a command which reads it from stdin,
  /// such as `docker login --password-stdin`. Unlike interpolating the
  /// secret into the command, it never appears in the process arguments,
  /// where any user on the host could read it out of `ps`.
  pub stdin: Option<&'a str>,
  /// Variables added to the command's environment, on top of the
  /// environment it inherits. A later entry wins over an earlier one
  /// with the same name.
  pub env: &'a [(String, String)],
  /// Set by the command runners for [Self::live_log].
  pub(crate) live_output: Option<LiveOutput>,
  /// Send the sanitized log of the command to this channel when it
  /// starts, while it runs, and once more when it finishes. Only used by
  /// [crate::run_komodo_command_with_sanitization].
  pub live_log: Option<mpsc::Sender<Log>>,
}

impl Default for CommandOptions<'_> {
  fn default() -> Self {
    CommandOptions {
      path: None,
      timeout: None,
      cancel: None,
      cancel_grace: CANCEL_GRACE,
      stdin: None,
      env: &[],
      live_output: None,
      live_log: None,
    }
  }
}

/// Raw (stdout, stderr) of a running command, so far.
pub(crate) type LiveOutput = Arc<Mutex<(LiveStream, LiveStream)>>;

/// The end of a stream of a running command: `bytes` holds at least
/// its last [crate::LIVE_LOG_MAX_LENGTH] bytes, of `total` so far.
#[derive(Default)]
pub(crate) struct LiveStream {
  pub bytes: Vec<u8>,
  pub total: usize,
}

impl LiveStream {
  pub fn push(&mut self, bytes: &[u8]) {
    self.total += bytes.len();
    self.bytes.extend_from_slice(bytes);
    if self.bytes.len() > 2 * crate::LIVE_LOG_MAX_LENGTH {
      self
        .bytes
        .drain(..self.bytes.len() - crate::LIVE_LOG_MAX_LENGTH);
    }
  }

  /// Whether the start of the stream was dropped.
  pub fn cut(&self) -> bool {
    self.total > self.bytes.len()
  }
}

impl<'a> CommandOptions<'a> {
  pub fn path(mut self, path: impl Into<Option<&'a Path>>) -> Self {
    self.path = path.into();
    self
  }

  pub fn stdin(mut self, stdin: impl Into<Option<&'a str>>) -> Self {
    self.stdin = stdin.into();
    self
  }

  pub fn env(mut self, env: &'a [(String, String)]) -> Self {
    self.env = env;
    self
  }
}

impl CommandOptions<'_> {
  pub fn timeout(
    mut self,
    timeout: impl Into<Option<Duration>>,
  ) -> Self {
    self.timeout = timeout.into();
    self
  }

  pub fn cancel(
    mut self,
    cancel: impl Into<Option<CancellationToken>>,
  ) -> Self {
    self.cancel = cancel.into();
    self
  }

  pub fn cancel_grace(mut self, grace: Duration) -> Self {
    self.cancel_grace = grace;
    self
  }

  pub fn live_log(
    mut self,
    live_log: impl Into<Option<mpsc::Sender<Log>>>,
  ) -> Self {
    self.live_log = live_log.into();
    self
  }
}
