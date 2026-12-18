use std::{
  path::PathBuf, process::Stdio, sync::OnceLock, time::Duration,
};

use komodo_client::{
  entities::{komodo_timestamp, update::Log},
  parsers::parse_multiline_command,
};
use tokio::{
  io::{AsyncRead, AsyncReadExt as _},
  process::Command,
  sync::mpsc,
  time::MissedTickBehavior,
};
use tokio_util::sync::CancellationToken;

mod options;
mod output;

pub use options::*;
pub use output::*;

/// While a command runs with [CommandOptions::live_log], its log is sent
/// at most this often, and only when there is new output.
const LIVE_LOG_INTERVAL: Duration = Duration::from_secs(1);

/// Live logs only include the end of longer output.
/// The final log includes all of it.
const LIVE_LOG_MAX_LENGTH: usize = 64 * 1024;

/// Commands are run directly, and cannot include '&&'
pub async fn run_komodo_standard_command(
  stage: &str,
  command: impl Into<String>,
  options: CommandOptions<'_>,
) -> Log {
  let command = command.into();
  let start_ts = komodo_timestamp();
  let output = run_standard_command(&command, options).await;
  output_into_log(stage, command, start_ts, output)
}

/// Commands are wrapped in 'sh -c', and can include '&&'
pub async fn run_komodo_shell_command(
  stage: &str,
  command: impl Into<String>,
  options: CommandOptions<'_>,
) -> Log {
  let command = command.into();
  let start_ts = komodo_timestamp();
  let output = run_shell_command(&command, options).await;
  output_into_log(stage, command, start_ts, output)
}

/// Parses commands out of multiline string
/// and chains them together with '&&'.
/// Supports full line and end of line comments.
/// See [parse_multiline_command].
///
/// The result may be None if the command is empty after parsing,
/// ie if all the lines are commented out.
pub async fn run_komodo_multiline_command(
  stage: &str,
  command: impl AsRef<str>,
  options: CommandOptions<'_>,
) -> Option<Log> {
  let command = parse_multiline_command(command);
  if command.is_empty() {
    return None;
  }
  Some(run_komodo_shell_command(stage, command, options).await)
}

pub enum KomodoCommandMode {
  Standard,
  Shell,
  Multiline,
}

/// Executes the command, and sanitizes the output to avoid exposing secrets in the log.
///
/// Checks to make sure the command is non-empty after being multiline-parsed.
///
/// If `parse_multiline: true`, parses commands out of multiline string
/// and chains them together with '&&'.
/// Supports full line and end of line comments.
/// See [parse_multiline_command].
///
/// With [CommandOptions::live_log], the sanitized log is also sent
/// there when the command starts, while it runs, and once more when it
/// finishes.
pub async fn run_komodo_command_with_sanitization(
  stage: &str,
  command: impl AsRef<str>,
  mut options: CommandOptions<'_>,
  mode: KomodoCommandMode,
  replacers: &[(String, String)],
) -> Option<Log> {
  let command = match mode {
    KomodoCommandMode::Multiline => {
      let command = parse_multiline_command(command);
      if command.is_empty() {
        return None;
      }
      command
    }
    _ => command.as_ref().to_string(),
  };
  let start_ts = komodo_timestamp();
  let live = options.live_log.take().map(|live_log| {
    let live_output = LiveOutput::default();
    options.live_output = Some(live_output.clone());
    (live_log, live_output)
  });

  let output = {
    let run = async {
      match mode {
        KomodoCommandMode::Standard => {
          run_standard_command(&command, options).await
        }
        _ => run_shell_command(&command, options).await,
      }
    };
    match &live {
      Some((live_log, live_output)) => {
        let log = Log {
          stage: stage.to_string(),
          command: replace_secrets(&command, replacers),
          success: true,
          start_ts,
          ..Default::default()
        };
        send_live_log(run, live_log, live_output, log, replacers)
          .await
      }
      None => run.await,
    }
  };

  let mut log = output_into_log(stage, command, start_ts, output);

  // Sanitize the command and output
  log.command = replace_secrets(&log.command, replacers);
  log.stdout = replace_secrets(&log.stdout, replacers);
  log.stderr = replace_secrets(&log.stderr, replacers);

  if let Some((live_log, _)) = live {
    let tail = |output: &str| {
      output[output.len() - live_tail(output.as_bytes()).len()..]
        .to_string()
    };
    let _ = live_log.try_send(Log {
      stage: log.stage.clone(),
      command: log.command.clone(),
      stdout: tail(&log.stdout),
      stderr: tail(&log.stderr),
      ..log
    });
  }

  Some(log)
}

/// Replaces each secret value in `text` with its `<NAME>`
/// placeholder, like [svi::replace_in_string], but longest value
/// first. The replacers come out of sets, in any order, and a secret
/// replaced before a longer one containing it (`admin` before
/// `admin:<password hash>`) leaves the rest of the longer one in
/// plaintext.
pub fn replace_secrets<'a>(
  text: &str,
  replacers: impl IntoIterator<Item = &'a (String, String)>,
) -> String {
  svi::replace_in_string(text, longest_first(replacers))
}

/// The replacers to apply in order, longest value first. Empty
/// values are left out: they would put the placeholder between
/// every char.
fn longest_first<'a>(
  replacers: impl IntoIterator<Item = &'a (String, String)>,
) -> Vec<&'a (String, String)> {
  let mut replacers = replacers
    .into_iter()
    .filter(|(value, _)| !value.is_empty())
    .collect::<Vec<_>>();
  // Equal lengths are ordered too, so the result
  // never depends on the order they came in.
  replacers
    .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
  replacers
}

/// Awaits `run`, sending `log` to `live_log` when it starts, and with
/// the sanitized output so far every [LIVE_LOG_INTERVAL] while there is
/// new output.
async fn send_live_log(
  run: impl Future<Output = CommandOutput>,
  live_log: &mpsc::Sender<Log>,
  live_output: &LiveOutput,
  mut log: Log,
  replacers: &[(String, String)],
) -> CommandOutput {
  tokio::pin!(run);
  let mut interval = tokio::time::interval(LIVE_LOG_INTERVAL);
  interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
  // Shows the command as running before it has output. Its end_ts
  // stays 0 until it finishes.
  let _ = live_log.try_send(log.clone());
  let mut len = (0, 0);
  loop {
    tokio::select! {
      output = &mut run => return output,
      _ = interval.tick() => {
        let (stdout, stderr) = {
          let live_output = live_output.lock().unwrap();
          let prev_len = len;
          len = (live_output.0.total, live_output.1.total);
          if len == prev_len {
            continue;
          }
          (
            sanitize_live_output(&live_output.0, replacers),
            sanitize_live_output(&live_output.1, replacers),
          )
        };
        if stdout == log.stdout && stderr == log.stderr {
          continue;
        }
        log.stdout = stdout;
        log.stderr = stderr;
        // Only for display, so dropped when the receiver is behind.
        let _ = live_log.try_send(log.clone());
      }
    }
  }
}

/// Sanitizes the output of a running command. Only complete lines are
/// kept, so a secret which isn't fully written yet is not sent partially.
/// For secrets spanning multiple lines, as many lines are held back.
fn sanitize_live_output(
  output: &LiveStream,
  replacers: &[(String, String)],
) -> String {
  // Replacements never include newlines, so they only remove lines.
  let hold_back = replacers
    .iter()
    .map(|(secret, _)| secret.matches('\n').count())
    .max()
    .unwrap_or_default();
  let tail = live_tail(&output.bytes);
  let cut = output.cut() || tail.len() < output.bytes.len();
  let output =
    replace_secrets(&String::from_utf8_lossy(tail), replacers);
  let lines = || output.match_indices('\n').map(|(i, _)| i + 1);
  let end = lines().nth_back(hold_back).unwrap_or_default();
  // The start of a multi-line secret may have been cut off with the
  // beginning of the output, so as many lines are dropped there.
  let start = match hold_back.checked_sub(1) {
    Some(n) if cut => lines().nth(n).unwrap_or(end),
    _ => 0,
  };
  output.get(start..end).unwrap_or_default().to_string()
}

/// The end of the output, from the first line starting
/// in its last [LIVE_LOG_MAX_LENGTH] bytes.
fn live_tail(output: &[u8]) -> &[u8] {
  let Some(start) = output.len().checked_sub(LIVE_LOG_MAX_LENGTH)
  else {
    return output;
  };
  let start = output[start..]
    .iter()
    .position(|b| *b == b'\n')
    .map_or(output.len(), |i| start + i + 1);
  &output[start..]
}

pub fn output_into_log(
  stage: &str,
  command: String,
  start_ts: i64,
  output: CommandOutput,
) -> Log {
  let success = output.success();
  Log {
    stage: stage.to_string(),
    stdout: output.stdout,
    stderr: output.stderr,
    command,
    success,
    start_ts,
    end_ts: komodo_timestamp(),
  }
}

/// Commands are run directly, and cannot include '&&'.
///
/// See [CommandOptions] for the available `timeout` / `cancel` / `stdin`
/// controls.
pub async fn run_standard_command(
  command: &str,
  options: CommandOptions<'_>,
) -> CommandOutput {
  let lexed = if let Some(lexed) = shlex::split(command)
    && !lexed.is_empty()
  {
    lexed
  } else {
    return CommandOutput::from_err(std::io::Error::other(
      "Command lexed into empty args",
    ));
  };

  let mut cmd = Command::new(&lexed[0]);

  cmd.args(&lexed[1..]).kill_on_drop(true);

  run_command(cmd, options).await
}

fn shell() -> &'static str {
  static DEFAULT_SHELL: OnceLock<String> = OnceLock::new();
  DEFAULT_SHELL.get_or_init(|| {
    if PathBuf::from("/bin/bash").exists() {
      String::from("/bin/bash")
    } else if PathBuf::from("/usr/bin/bash").exists() {
      String::from("/usr/bin/bash")
    } else if PathBuf::from("/bin/sh").exists() {
      String::from("/bin/sh")
    } else if PathBuf::from("/usr/bin/sh").exists() {
      String::from("/usr/bin/sh")
    } else {
      // try to use sh wherever it is on host by name.
      String::from("sh")
    }
  })
}

/// Commands are wrapped in 'sh -c', and can include '&&'.
///
/// See [CommandOptions] for the available `timeout` / `cancel` / `stdin`
/// controls.
pub async fn run_shell_command(
  command: &str,
  options: CommandOptions<'_>,
) -> CommandOutput {
  let mut cmd = Command::new(shell());

  cmd.args(["-c", command]).kill_on_drop(true);

  run_command(cmd, options).await
}

/// Runs the command to completion, returning its output, each stream
/// capped to its start and end (see [Capture]).
///
/// With a `timeout` and/or `cancel` token, the child is spawned in its own
/// process group (via `process_group(0)`, so the child's pid is also its
/// process group id). If the timeout elapses before the command finishes,
/// the entire process group is killed with `SIGKILL` — not just the direct
/// child — so any descendants the command spawned (e.g. processes started
/// by a `sh -c` wrapper) are torn down too. If the token is cancelled, the
/// group gets `SIGTERM` first, and `SIGKILL` once the command exited and
/// its output closed, or at the latest after its `cancel_grace`
/// ([CommandOptions::cancel_grace]): as `docker stop` stops a container.
/// `kill_on_drop(true)` remains set as a backstop to reap the direct child.
/// A stopped command fails with what it printed until then, the reason
/// it was stopped appended to its stderr. A command whose token is
/// cancelled already isn't started: it fails the same way, having
/// printed nothing.
async fn run_command(
  mut cmd: Command,
  options: CommandOptions<'_>,
) -> CommandOutput {
  let CommandOptions {
    path,
    timeout,
    cancel,
    cancel_grace,
    stdin,
    env,
    live_output,
    live_log: _,
  } = options;

  // The steps of a cancelled run (a build, a deploy) share its token:
  // the ones after the step which was killed don't start, rather
  // than run for the moment it takes to kill them.
  if cancel.as_ref().is_some_and(CancellationToken::is_cancelled) {
    return CommandOutput::killed(
      Capture::default(),
      Capture::default(),
      CANCELLED_BEFORE_START,
    );
  }

  cmd.envs(env.iter().map(|(key, value)| (key, value)));

  // Attach the path to cmd as current dir
  if let Some(path) = path {
    match path.canonicalize() {
      Ok(path) => {
        cmd.current_dir(path);
      }
      Err(e) => return CommandOutput::from_err(e),
    }
  }

  // Anything to write needs a pipe, otherwise the command gets no input.
  cmd.stdin(if stdin.is_some() {
    Stdio::piped()
  } else {
    Stdio::null()
  });

  // The output is read as the command runs, into a bounded [Capture].
  cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

  // Place the child in a new process group so the whole group can be
  // signalled together. Only needed when there is something to signal on.
  if timeout.is_some() || cancel.is_some() {
    cmd.process_group(0);
  }

  let mut child = match cmd.spawn() {
    Ok(child) => child,
    Err(e) => return CommandOutput::from_err(e),
  };

  // Written from a task, so that a payload larger than the pipe buffer
  // cannot deadlock against a child which is filling up its stdout.
  if let Some(stdin) = stdin
    && let Some(mut pipe) = child.stdin.take()
  {
    let stdin = stdin.to_string();
    tokio::spawn(async move {
      use tokio::io::AsyncWriteExt;
      let _ = pipe.write_all(stdin.as_bytes()).await;
      // Dropping the pipe closes the child's stdin, so it stops reading.
      let _ = pipe.shutdown().await;
    });
  }

  // Because of `process_group(0)`, the child's pid equals its pgid.
  let pid = child.id();

  // Read both while waiting: a full pipe would block the child. The
  // reads live out here, not in the future raced against the timeout
  // / cancel below, so a killed command still returns what it printed
  // until then: the step a cancelled build was stuck on, git's own
  // error lines of a clone killed by its timeout.
  let stop_reading = CancellationToken::new();
  let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
  let mut reads = std::pin::pin!(async {
    tokio::join!(
      capture(stdout, &stop_reading, live_output.as_ref(), false),
      capture(stderr, &stop_reading, live_output.as_ref(), true)
    )
  });
  let mut wait = std::pin::pin!(child.wait());

  // Nothing to signal on, so just wait for it to finish.
  if timeout.is_none() && cancel.is_none() {
    let (status, (stdout, stderr)) = tokio::join!(wait, reads);
    return match status {
      Ok(status) => CommandOutput::captured(status, stdout, stderr),
      Err(e) => CommandOutput::from_err(e),
    };
  }

  // Resolve to `()` only when the relevant control fires; otherwise stay
  // pending forever so it never wins the `select!`.
  let mut on_timeout = std::pin::pin!(async {
    match timeout {
      Some(timeout) => tokio::time::sleep(timeout).await,
      None => std::future::pending().await,
    }
  });
  let mut on_cancel = std::pin::pin!(async {
    match &cancel {
      Some(cancel) => cancel.cancelled().await,
      None => std::future::pending().await,
    }
  });

  // Each of `wait` and `reads` is polled until it is done and never
  // after, so neither result is lost when a control fires in between.
  let mut status = None;
  let mut output = None;
  let cancelled = loop {
    tokio::select! {
      res = &mut wait, if status.is_none() => status = Some(res),
      res = &mut reads, if output.is_none() => output = Some(res),
      _ = &mut on_timeout => break false,
      _ = &mut on_cancel => break true,
    }
    match (status.take(), output.take()) {
      (Some(Ok(status)), Some((stdout, stderr))) => {
        return CommandOutput::captured(status, stdout, stderr);
      }
      (Some(Err(e)), _) => return CommandOutput::from_err(e),
      // Not both done yet.
      (still_waiting, still_reading) => {
        status = still_waiting;
        output = still_reading;
      }
    }
  };

  let killed_reason = if !cancelled {
    signal_process_group(pid, libc::SIGKILL);
    format!(
      "Command timed out after {:.1}s (process group killed)",
      // `timeout` is `Some` here, since `on_timeout` only fires when set.
      timeout.map(|t| t.as_secs_f64()).unwrap_or_default(),
    )
  } else if cancel_grace.is_zero() {
    signal_process_group(pid, libc::SIGKILL);
    String::from("Command cancelled (process group killed)")
  } else {
    // The command gets the grace to stop on `SIGTERM` (eg. a script
    // cleaning up, a `docker run` passing it on to its container):
    // until its process exited and its output closed, which also
    // waits for the processes it started which still write there.
    // The reads go on meanwhile, so one with much to print doesn't
    // block on a full pipe.
    signal_process_group(pid, libc::SIGTERM);
    let stopped = tokio::time::timeout(cancel_grace, async {
      loop {
        tokio::select! {
          res = &mut wait, if status.is_none() => status = Some(res),
          res = &mut reads, if output.is_none() => output = Some(res),
          else => break,
        }
      }
    })
    .await
    .is_ok();
    // Whatever is left of the group (it ignored `SIGTERM`, or
    // doesn't write to the output) is killed, as `docker stop` kills
    // what is left of a container once its main process exited.
    signal_process_group(pid, libc::SIGKILL);
    if stopped {
      String::from("Command cancelled (process group terminated)")
    } else {
      format!(
        "Command cancelled (process group killed after {:.1}s)",
        cancel_grace.as_secs_f64()
      )
    }
  };

  // The pipes close once the killed group is gone. A process which
  // left the group (eg. through `setsid`) may hold them open: read
  // for a moment more at most, then keep what was read.
  let (stdout, stderr) = match output {
    Some(output) => output,
    None => {
      match tokio::time::timeout(KILLED_OUTPUT_GRACE, &mut reads)
        .await
      {
        Ok(output) => output,
        Err(_) => {
          stop_reading.cancel();
          reads.await
        }
      }
    }
  };
  CommandOutput::killed(stdout, stderr, &killed_reason)
}

/// How long the output of a killed command is read on for, waiting
/// for its pipes to close.
const KILLED_OUTPUT_GRACE: Duration = Duration::from_secs(1);

/// The stderr of a command which wasn't started, as its cancel token
/// was cancelled already.
const CANCELLED_BEFORE_START: &str =
  "Command cancelled before it started";

/// Reads the pipe to its end into a [Capture], and into the stderr or
/// stdout of `live` as it arrives. A read error, or `stop`, ends the
/// capture with what was read.
async fn capture(
  pipe: Option<impl AsyncRead + Unpin>,
  stop: &CancellationToken,
  live: Option<&LiveOutput>,
  stderr: bool,
) -> Capture {
  let mut capture = Capture::default();
  let Some(mut pipe) = pipe else {
    return capture;
  };
  let mut buf = vec![0u8; 64 * 1024];
  loop {
    let read = tokio::select! {
      // First, so a pipe which always has more to read still stops.
      biased;
      _ = stop.cancelled() => return capture,
      read = pipe.read(&mut buf) => read,
    };
    match read {
      Ok(0) | Err(_) => return capture,
      Ok(n) => {
        capture.push(&buf[..n]);
        if let Some(live) = live {
          let mut live = live.lock().unwrap();
          let output = if stderr { &mut live.1 } else { &mut live.0 };
          output.push(&buf[..n]);
        }
      }
    }
  }
}

/// Sends `signal` to the entire process group led by `pid`.
///
/// A negative pid targets the whole group, so a child spawned with
/// `process_group(0)` (group leader) is signalled along with all of its
/// descendants.
fn signal_process_group(pid: Option<u32>, signal: libc::c_int) {
  let Some(pid) = pid else {
    return;
  };
  // SAFETY: `kill` is a simple syscall with no memory safety concerns;
  // we only signal our own child's process group.
  unsafe {
    libc::kill(-(pid as libc::pid_t), signal);
  }
}

#[cfg(test)]
mod tests {
  use std::time::Duration;

  use tokio_util::sync::CancellationToken;

  use super::*;

  fn replacers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
      .iter()
      .map(|(value, name)| (value.to_string(), name.to_string()))
      .collect()
  }

  /// A secret contained in another is replaced after it, whatever
  /// order the replacers come in, so none of the longer one stays.
  #[test]
  fn secrets_are_replaced_longest_first() {
    let user = ("admin", "BASIC_AUTH_USER");
    let auth = ("admin:$apr1$Qx..$hash", "BASIC_AUTH");
    let text = "user admin, auth admin:$apr1$Qx..$hash";
    let expected = "user <BASIC_AUTH_USER>, auth <BASIC_AUTH>";
    assert_eq!(
      replace_secrets(text, &replacers(&[user, auth])),
      expected
    );
    assert_eq!(
      replace_secrets(text, &replacers(&[auth, user])),
      expected
    );
    // The interpolator hands them over in a set.
    let set = replacers(&[user, auth])
      .into_iter()
      .collect::<std::collections::HashSet<_>>();
    assert_eq!(replace_secrets(text, &set), expected);
  }

  #[test]
  fn empty_secret_values_are_skipped() {
    assert_eq!(
      replace_secrets(
        "abc hunter2",
        &replacers(&[("", "EMPTY"), ("hunter2", "PASSWORD")])
      ),
      "abc <PASSWORD>"
    );
  }

  /// The command, stdout and stderr of a command log are all
  /// sanitized longest first.
  #[tokio::test]
  async fn command_logs_are_sanitized_longest_first() {
    let log = run_komodo_command_with_sanitization(
      "Echo",
      "echo id=key-id creds=key-id:key-secret; echo key-id:key-secret >&2",
      CommandOptions::default(),
      KomodoCommandMode::Shell,
      &replacers(&[
        ("key-id", "ACCESS_KEY_ID"),
        ("key-id:key-secret", "CREDENTIALS"),
      ]),
    )
    .await
    .unwrap();
    assert!(log.success, "{log:?}");
    assert_eq!(
      log.stdout.trim(),
      "id=<ACCESS_KEY_ID> creds=<CREDENTIALS>"
    );
    assert_eq!(log.stderr.trim(), "<CREDENTIALS>");
    assert!(!log.command.contains("key-secret"), "{}", log.command);
  }

  /// On timeout, a backgrounded grandchild (here `sleep 31337`, started
  /// with `&` so it is not the direct child of our spawned shell) must be
  /// killed along with the rest of the process group.
  #[tokio::test]
  async fn timeout_kills_process_group() {
    // Unique sleep duration so we can pgrep for exactly this process.
    let marker = "sleep 31337";
    let out = run_shell_command(
      &format!("{marker} & sleep 31336"),
      CommandOptions::default().timeout(Duration::from_millis(300)),
    )
    .await;

    // The command should have reported a timeout failure.
    assert!(!out.success(), "expected timeout failure, got: {out:?}");
    assert!(
      out.stderr.contains("timed out"),
      "expected timeout error, got: {out:?}"
    );

    // Give the kernel a moment to reap the killed group.
    tokio::time::sleep(Duration::from_millis(200)).await;

    let still_running = std::process::Command::new("pgrep")
      .args(["-f", marker])
      .output()
      .expect("pgrep should run");
    let pids = String::from_utf8_lossy(&still_running.stdout);
    let pids = pids.trim();
    assert!(
      pids.is_empty(),
      "backgrounded grandchild survived timeout: pids={pids:?}"
    );
  }

  /// Neither runner configures stdout/stderr itself, [run_command]
  /// does. Output must be captured with and without a timeout, rather
  /// than leaking to the parent.
  #[tokio::test]
  async fn output_is_captured_on_both_spawn_paths() {
    // No stdin, timeout or cancel.
    let fast =
      run_standard_command("echo out", CommandOptions::default())
        .await;
    assert!(fast.success(), "{fast:?}");
    assert_eq!(fast.stdout.trim(), "out");

    // With a timeout.
    let spawned = run_shell_command(
      "echo out; echo err >&2",
      CommandOptions::default().timeout(Duration::from_secs(10)),
    )
    .await;
    assert!(spawned.success(), "{spawned:?}");
    assert_eq!(spawned.stdout.trim(), "out");
    assert_eq!(spawned.stderr.trim(), "err");
  }

  /// A command printing more than a response can carry keeps the
  /// start and the end of each stream, saying how much was left out,
  /// with and without a timeout.
  #[tokio::test]
  async fn large_output_keeps_its_start_and_end() {
    // 5 MiB of 'a' between a start and an end marker, on both streams.
    let command = "echo START; head -c 5242880 /dev/zero | tr '\\0' a; echo; echo END; echo START >&2; head -c 5242880 /dev/zero | tr '\\0' b >&2; echo >&2; echo END >&2";
    for options in [
      CommandOptions::default(),
      CommandOptions::default().timeout(Duration::from_secs(60)),
    ] {
      let out = run_shell_command(command, options).await;
      assert!(out.success(), "{}", out.stderr.len());
      for stream in [&out.stdout, &out.stderr] {
        assert!(stream.starts_with("START\n"));
        assert!(stream.ends_with("\nEND\n"));
        let omitted = 6 + 5242880 + 1 + 4
          - CAPTURE_HEAD_BYTES
          - CAPTURE_TAIL_BYTES;
        assert!(
          stream.contains(&format!(
            "... {omitted} bytes of output omitted"
          )),
          "{}",
          &stream[CAPTURE_HEAD_BYTES..CAPTURE_HEAD_BYTES + 100]
        );
        assert!(
          stream.len()
            < CAPTURE_HEAD_BYTES + CAPTURE_TAIL_BYTES + 200
        );
      }
    }
  }

  #[test]
  fn captures_keep_start_and_end() {
    // Small: as is, across pushes.
    let mut capture = Capture::default();
    capture.push(b"hello ");
    capture.push(b"world");
    assert_eq!(capture.into_string(), "hello world");

    // Large, in pieces of every size.
    let total = CAPTURE_HEAD_BYTES + CAPTURE_TAIL_BYTES + 1000;
    let bytes = (0..total)
      .map(|i| b'a' + (i % 26) as u8)
      .collect::<Vec<_>>();
    for piece in [1, 7, 4096, CAPTURE_TAIL_BYTES + 5, total] {
      let mut capture = Capture::default();
      for chunk in bytes.chunks(piece) {
        capture.push(chunk);
      }
      let text = capture.into_string();
      let head =
        String::from_utf8_lossy(&bytes[..CAPTURE_HEAD_BYTES]);
      let tail =
        String::from_utf8_lossy(&bytes[total - CAPTURE_TAIL_BYTES..]);
      assert!(text.starts_with(head.as_ref()), "{piece}");
      assert!(text.ends_with(tail.as_ref()), "{piece}");
      assert!(
        text.contains("... 1000 bytes of output omitted"),
        "{piece}"
      );
    }
  }

  /// Data set as [CommandOptions::stdin] must reach the child on its
  /// standard input.
  #[tokio::test]
  async fn stdin_is_delivered_to_child() {
    let payload = "some-secret-token\nwith two lines";
    let out = run_standard_command(
      "cat",
      CommandOptions::default().stdin(payload),
    )
    .await;

    assert!(out.success(), "cat failed: {out:?}");
    assert_eq!(out.stdout, payload);
  }

  /// The whole point of [CommandOptions::stdin]: a secret passed this way
  /// must not be visible in the process arguments, where any user on the
  /// host could read it with `ps`. The shell equivalent, which interpolates
  /// the secret into the command, is checked alongside it to confirm the
  /// test would actually catch a regression.
  #[tokio::test]
  async fn stdin_secret_is_not_in_process_args() {
    let secret = "komodo-stdin-secret-marker";

    let visible_in_ps = |marker: &'static str| async move {
      // Give the child a moment to actually be running.
      tokio::time::sleep(Duration::from_millis(300)).await;
      let out = std::process::Command::new("pgrep")
        .args(["-f", marker])
        .output()
        .expect("pgrep should run");
      !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    };

    let (_, via_stdin) = tokio::join!(
      run_standard_command(
        "sleep 1",
        CommandOptions::default().stdin(secret)
      ),
      visible_in_ps(secret)
    );
    assert!(!via_stdin, "secret passed via stdin showed up in ps");

    // Control: interpolating it into the command does expose it.
    let interpolated = format!("echo {secret} | sleep 1");
    let (_, via_command) = tokio::join!(
      run_shell_command(&interpolated, CommandOptions::default()),
      visible_in_ps(secret)
    );
    assert!(
      via_command,
      "control failed: interpolated secret should be visible in ps"
    );
  }

  /// A command stopped by its timeout or its cancel token returns
  /// what it printed until then, the reason appended to stderr.
  #[tokio::test]
  async fn a_killed_command_keeps_its_output() {
    let command = "echo out-before; echo err-before >&2; sleep 30";
    let out = run_shell_command(
      command,
      CommandOptions::default().timeout(Duration::from_millis(500)),
    )
    .await;
    assert!(!out.success(), "{out:?}");
    assert_eq!(out.stdout, "out-before\n");
    assert_eq!(
      out.stderr,
      "err-before\nCommand timed out after 0.5s (process group killed)"
    );

    let cancel = CancellationToken::new();
    tokio::spawn({
      let cancel = cancel.clone();
      async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
      }
    });
    let out = run_shell_command(
      command,
      CommandOptions::default().cancel(cancel),
    )
    .await;
    assert!(!out.success(), "{out:?}");
    assert_eq!(out.stdout, "out-before\n");
    // It stopped on SIGTERM, within its grace.
    assert_eq!(
      out.stderr,
      "err-before\nCommand cancelled (process group terminated)"
    );

    // Without a grace, it is killed at once.
    let cancel = CancellationToken::new();
    tokio::spawn({
      let cancel = cancel.clone();
      async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
      }
    });
    let out = run_shell_command(
      command,
      CommandOptions::default()
        .cancel(cancel)
        .cancel_grace(Duration::ZERO),
    )
    .await;
    assert!(!out.success(), "{out:?}");
    assert_eq!(out.stdout, "out-before\n");
    assert_eq!(
      out.stderr,
      "err-before\nCommand cancelled (process group killed)"
    );

    // Nothing printed: the reason alone.
    let out = run_shell_command(
      "sleep 30",
      CommandOptions::default().timeout(Duration::from_millis(100)),
    )
    .await;
    assert_eq!(out.stdout, "");
    assert_eq!(
      out.stderr,
      "Command timed out after 0.1s (process group killed)"
    );
  }

  /// A command whose cancel token is cancelled already doesn't
  /// start: the steps after the one a cancel killed share its token.
  #[tokio::test]
  async fn a_cancelled_command_does_not_start() {
    let marker = std::env::temp_dir().join(format!(
      "komodo-cancelled-before-start-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let cancel = CancellationToken::new();
    cancel.cancel();
    let command = format!("touch {}", marker.display());
    for out in [
      run_shell_command(
        &command,
        CommandOptions::default().cancel(cancel.clone()),
      )
      .await,
      run_standard_command(
        &command,
        CommandOptions::default().cancel(cancel.clone()),
      )
      .await,
    ] {
      assert!(!out.success(), "{out:?}");
      assert_eq!(out.stdout, "");
      assert_eq!(out.stderr, CANCELLED_BEFORE_START);
    }
    assert!(!marker.exists());

    // As a log, it reads as a failed step.
    let log = run_komodo_shell_command(
      "Compose Up",
      command.as_str(),
      CommandOptions::default().cancel(cancel),
    )
    .await;
    assert!(!log.success);
    assert_eq!(log.stderr, CANCELLED_BEFORE_START);
    assert!(!marker.exists());

    // A token which isn't cancelled runs the command.
    let out = run_shell_command(
      &command,
      CommandOptions::default().cancel(CancellationToken::new()),
    )
    .await;
    assert!(out.success(), "{out:?}");
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();
  }

  /// The output of a killed command stays capped like any other.
  #[tokio::test]
  async fn a_killed_command_keeps_its_output_capped() {
    let out = run_shell_command(
      "echo START; head -c 5242880 /dev/zero | tr '\\0' a; echo; echo END; sleep 30",
      CommandOptions::default().timeout(Duration::from_secs(2)),
    )
    .await;
    assert!(!out.success());
    assert!(out.stdout.starts_with("START\n"));
    assert!(out.stdout.ends_with("\nEND\n"));
    assert!(out.stdout.contains("bytes of output omitted"));
    assert!(
      out.stdout.len()
        < CAPTURE_HEAD_BYTES + CAPTURE_TAIL_BYTES + 200
    );
    assert!(out.stderr.contains("timed out"), "{}", out.stderr);
  }

  /// A process which left the killed group (`setsid`) keeps the
  /// pipes open: the command still returns, shortly after the kill,
  /// with what was printed.
  #[tokio::test]
  async fn a_killed_command_returns_while_its_pipes_stay_open() {
    let start = std::time::Instant::now();
    let out = run_shell_command(
      "setsid sleep 4 & echo out-before; sleep 30",
      CommandOptions::default().timeout(Duration::from_millis(500)),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(
      elapsed < Duration::from_millis(500) + KILLED_OUTPUT_GRACE * 2,
      "{elapsed:?}"
    );
    assert_eq!(out.stdout, "out-before\n");
    assert!(
      out.stderr.ends_with("(process group killed)"),
      "{out:?}"
    );
  }

  /// A cancelled command gets SIGTERM first: one which handles it
  /// (eg. a script cleaning up after it) stops within the grace, and
  /// isn't waited for any longer than it takes.
  #[tokio::test]
  async fn a_cancelled_command_cleans_up_within_its_grace() {
    let marker = std::env::temp_dir()
      .join(format!("komodo-cancel-cleanup-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let cancel = CancellationToken::new();
    tokio::spawn({
      let cancel = cancel.clone();
      async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
      }
    });
    let start = std::time::Instant::now();
    let out = run_shell_command(
      &format!(
        "trap 'sleep 0.5; echo cleaning; touch {}; exit 0' TERM; \
        echo started; while true; do sleep 0.1; done",
        marker.display()
      ),
      CommandOptions::default()
        .cancel(cancel)
        .cancel_grace(Duration::from_secs(5)),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(marker.exists(), "the cleanup didn't run: {out:?}");
    let _ = std::fs::remove_file(&marker);
    assert!(elapsed < Duration::from_secs(4), "{elapsed:?}");
    assert!(!out.success(), "{out:?}");
    assert_eq!(out.stdout, "started\ncleaning\n");
    // After what the shell printed of its `sleep` the signal ended.
    assert!(
      out
        .stderr
        .ends_with("Command cancelled (process group terminated)"),
      "{out:?}"
    );
  }

  /// One which ignores SIGTERM is killed once the grace is over, the
  /// processes it started too.
  #[tokio::test]
  async fn a_cancelled_command_ignoring_sigterm_is_killed_after_its_grace()
   {
    let marker = "sleep 51337";
    let cancel = CancellationToken::new();
    tokio::spawn({
      let cancel = cancel.clone();
      async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        cancel.cancel();
      }
    });
    let start = std::time::Instant::now();
    let out = run_shell_command(
      &format!("trap '' TERM; echo started; {marker} & sleep 51336"),
      CommandOptions::default()
        .cancel(cancel)
        .cancel_grace(Duration::from_millis(700)),
    )
    .await;
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(1000), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert!(!out.success(), "{out:?}");
    assert_eq!(out.stdout, "started\n");
    assert_eq!(
      out.stderr,
      "Command cancelled (process group killed after 0.7s)"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;
    let still_running = std::process::Command::new("pgrep")
      .args(["-f", marker])
      .output()
      .expect("pgrep should run");
    let pids = String::from_utf8_lossy(&still_running.stdout);
    let pids = pids.trim();
    assert!(
      pids.is_empty(),
      "a process ignoring SIGTERM survived the grace: pids={pids:?}"
    );
  }

  /// Cancelling the token mid-run must stop the whole process group, just
  /// like a timeout does, and return promptly with a cancellation error.
  #[tokio::test]
  async fn cancel_kills_process_group() {
    let marker = "sleep 41337";
    let cancel = CancellationToken::new();

    // Cancel shortly after the command starts.
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
      tokio::time::sleep(Duration::from_millis(300)).await;
      cancel_clone.cancel();
    });

    let out = run_shell_command(
      &format!("{marker} & sleep 41336"),
      CommandOptions::default().cancel(cancel),
    )
    .await;

    assert!(!out.success(), "expected cancel failure, got: {out:?}");
    assert!(
      out.stderr.contains("cancelled"),
      "expected cancellation error, got: {out:?}"
    );

    tokio::time::sleep(Duration::from_millis(200)).await;

    let still_running = std::process::Command::new("pgrep")
      .args(["-f", marker])
      .output()
      .expect("pgrep should run");
    let pids = String::from_utf8_lossy(&still_running.stdout);
    let pids = pids.trim();
    assert!(
      pids.is_empty(),
      "backgrounded grandchild survived cancellation: pids={pids:?}"
    );
  }

  /// The log is sent when the command starts, then while it runs with
  /// only the sanitized lines written so far, and when it finishes.
  #[tokio::test]
  async fn live_log_is_sent_while_running() {
    let (live_log, mut live_logs) = mpsc::channel(10);
    let replacers =
      [(String::from("hunter2"), String::from("SECRET"))];
    let run = run_komodo_command_with_sanitization(
      "Test",
      "echo hunter2; sleep 2; echo done",
      CommandOptions::default().live_log(live_log),
      KomodoCommandMode::Shell,
      &replacers,
    );
    tokio::pin!(run);
    for stdout in ["", "<SECRET>\n"] {
      let live = tokio::select! {
        _ = &mut run => panic!("finished too early"),
        log = live_logs.recv() => log.unwrap(),
      };
      assert_eq!(live.stage, "Test");
      assert_eq!(live.stdout, stdout);
      assert_eq!(live.end_ts, 0);
    }
    let log = run.await.unwrap();
    assert_eq!(log.stdout, "<SECRET>\ndone\n");
    let last = live_logs.recv().await.unwrap();
    assert_eq!((last.stdout, last.end_ts), (log.stdout, log.end_ts));
  }

  fn stream(bytes: &[u8]) -> LiveStream {
    let mut stream = LiveStream::default();
    stream.push(bytes);
    stream
  }

  /// A line that is still being written, or that may end in the start
  /// of a secret, is held back.
  #[test]
  fn live_output_holds_back_partial_secrets() {
    let replacers =
      [(String::from("hunter2"), String::from("SECRET"))];
    let output = |raw: &str| {
      sanitize_live_output(&stream(raw.as_bytes()), &replacers)
    };
    assert_eq!(output("one\ntwo"), "one\n");
    assert_eq!(output("one\nhunter2\nhun"), "one\n<SECRET>\n");

    let replacers =
      [(String::from("BEGIN\nKEY\nEND"), String::from("KEY"))];
    let output = |raw: &str| {
      sanitize_live_output(&stream(raw.as_bytes()), &replacers)
    };
    assert_eq!(output("one\nBEGIN\nKEY\n"), "one\n");
    assert_eq!(output("one\nBEGIN\nKEY\nEND\ntwo\n"), "one\n");
    assert_eq!(
      output("one\nBEGIN\nKEY\nEND\ntwo\nthree\n"),
      "one\n<KEY>\n"
    );

    // Long output is cut to its last lines.
    let line = "x".repeat(1000) + "\n";
    let output =
      sanitize_live_output(&stream(line.repeat(100).as_bytes()), &[]);
    assert_eq!(output, line.repeat(LIVE_LOG_MAX_LENGTH / line.len()));

    // Nor is the end of a multi-line secret cut off at the start.
    let filler = "x".repeat(LIVE_LOG_MAX_LENGTH - 14);
    let raw = format!("BEGIN\nKEY\nEND\n{filler}\na\nb\n");
    assert_eq!(raw.len() - LIVE_LOG_MAX_LENGTH, 5);
    let output =
      sanitize_live_output(&stream(raw.as_bytes()), &replacers);
    assert_eq!(output, filler + "\n");
  }
}
