use std::{
  collections::VecDeque,
  io,
  os::unix::process::ExitStatusExt,
  process::{ExitStatus, Output},
};

/// How much of the start of each output stream is kept.
pub const CAPTURE_HEAD_BYTES: usize = 64 * 1024;
/// How much of the end of each output stream is kept.
pub const CAPTURE_TAIL_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CommandOutput {
  pub status: ExitStatus,
  pub stdout: String,
  pub stderr: String,
}

impl CommandOutput {
  /// The output, each stream capped like [Capture].
  pub fn from(output: io::Result<Output>) -> Self {
    match output {
      Ok(output) => Self {
        status: output.status,
        stdout: Capture::of(&output.stdout).into_string(),
        stderr: Capture::of(&output.stderr).into_string(),
      },
      Err(e) => CommandOutput::from_err(e),
    }
  }

  pub(crate) fn captured(
    status: ExitStatus,
    stdout: Capture,
    stderr: Capture,
  ) -> Self {
    Self {
      status,
      stdout: stdout.into_string(),
      stderr: stderr.into_string(),
    }
  }

  /// A command killed by its timeout or cancel token: what it
  /// printed until then, with the reason it was killed appended to
  /// stderr.
  pub(crate) fn killed(
    stdout: Capture,
    stderr: Capture,
    reason: &str,
  ) -> Self {
    let mut stderr = stderr.into_string();
    if !stderr.is_empty() && !stderr.ends_with('\n') {
      stderr.push('\n');
    }
    stderr.push_str(reason);
    Self {
      status: ExitStatus::from_raw(1),
      stdout: stdout.into_string(),
      stderr,
    }
  }

  pub fn from_err(e: io::Error) -> Self {
    Self {
      status: ExitStatus::from_raw(1),
      stdout: "".to_string(),
      stderr: format!("{e:?}"),
    }
  }

  pub fn from_err_message(e: String) -> Self {
    Self {
      status: ExitStatus::from_raw(1),
      stdout: "".to_string(),
      stderr: e,
    }
  }

  pub fn success(&self) -> bool {
    self.status.success()
  }
}

/// The first [CAPTURE_HEAD_BYTES] and the last [CAPTURE_TAIL_BYTES]
/// of an output stream, and how much was left out between them.
///
/// Uncapped, one verbose command (a build printing 20 MiB with
/// `--progress=plain`, a large `docker logs --tail`) made the response
/// carrying its log larger than the 16 MiB transport message cap (and
/// the Mongo document Core stores the Update in): the finished run
/// came back as "message too large", its success and logs lost. The
/// start shows the command's context, the end its outcome. Fed as the
/// command runs, so no more than this is held in memory.
#[derive(Default)]
pub struct Capture {
  head: Vec<u8>,
  tail: VecDeque<u8>,
  omitted: u64,
}

impl Capture {
  pub fn of(bytes: &[u8]) -> Self {
    let mut capture = Capture::default();
    capture.push(bytes);
    capture
  }

  pub fn push(&mut self, mut bytes: &[u8]) {
    let head_room = CAPTURE_HEAD_BYTES - self.head.len();
    if head_room > 0 {
      let to_head = head_room.min(bytes.len());
      self.head.extend_from_slice(&bytes[..to_head]);
      bytes = &bytes[to_head..];
    }
    // More than the tail holds: only its end can stay.
    if bytes.len() > CAPTURE_TAIL_BYTES {
      let skipped = bytes.len() - CAPTURE_TAIL_BYTES;
      self.omitted += (self.tail.len() + skipped) as u64;
      self.tail.clear();
      bytes = &bytes[skipped..];
    }
    self.tail.extend(bytes);
    let excess = self.tail.len().saturating_sub(CAPTURE_TAIL_BYTES);
    if excess > 0 {
      self.tail.drain(..excess);
      self.omitted += excess as u64;
    }
  }

  pub fn into_string(self) -> String {
    let Capture {
      mut head,
      tail,
      omitted,
    } = self;
    if omitted == 0 {
      head.extend(tail);
      return String::from_utf8_lossy(&head).into_owned();
    }
    let (front, back) = tail.as_slices();
    let mut tail = Vec::with_capacity(front.len() + back.len());
    tail.extend_from_slice(front);
    tail.extend_from_slice(back);
    format!(
      "{}\n\n... {omitted} bytes of output omitted, the start and the end are kept ...\n\n{}",
      String::from_utf8_lossy(&head),
      String::from_utf8_lossy(&tail)
    )
  }
}
