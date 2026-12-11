//! Secrets given to km: passwords, the api secret, secret Variable
//! values, swarm secret data, private and encryption keys.
//!
//! km never takes one as the value of a command line argument: every
//! local user can read the arguments of a running process (`ps`,
//! `/proc/<pid>/cmdline`), and shells keep them in their history. A
//! secret argument instead says where to read the secret from:
//! - `-`: stdin. On a terminal, a prompt which doesn't show what is
//!   typed, otherwise what is piped in (`km .. - < secret.txt`).
//! - `file:/path/to/file`: the contents of the file.
//!
//! One trailing line ending (as `echo` and editors add) is dropped.

use std::{
  io::{BufRead as _, IsTerminal as _, Read, Write as _},
  path::Path,
  sync::Mutex,
};

use anyhow::{Context, anyhow};

/// Reads the secret `source` points to (`-` or `file:/path`).
/// `what` names the secret in prompts and errors, eg. "api secret".
/// `confirm`: on a terminal, the secret is asked for twice (for one
/// which is being set, where a typo would go unnoticed).
///
/// Any other `source` is refused, without repeating it: it is most
/// likely the secret itself.
pub fn read_secret(
  source: &str,
  what: &str,
  confirm: bool,
) -> anyhow::Result<String> {
  match parse_source(source, what)? {
    SecretSource::Stdin => read_stdin(what, confirm),
    SecretSource::File(path) => read_file(Path::new(path), what),
  }
}

/// [read_secret] for a database uri, which only holds a secret when
/// it has credentials (`mongodb://user:password@host`). One without
/// is taken as given.
pub fn read_uri(uri: &str, what: &str) -> anyhow::Result<String> {
  if uri == "-" || uri.starts_with("file:") || uri.contains('@') {
    read_secret(uri, what, false)
  } else {
    Ok(uri.to_string())
  }
}

#[derive(Debug, PartialEq)]
enum SecretSource<'a> {
  Stdin,
  File(&'a str),
}

fn parse_source<'a>(
  source: &'a str,
  what: &str,
) -> anyhow::Result<SecretSource<'a>> {
  if source == "-" {
    return Ok(SecretSource::Stdin);
  }
  if let Some(path) = source.strip_prefix("file:") {
    let path = path.trim();
    if path.is_empty() {
      return Err(anyhow!("No file given for the {what}: 'file:'"));
    }
    return Ok(SecretSource::File(path));
  }
  // The value isn't in the error: it is most likely the secret.
  Err(anyhow!(
    "km doesn't take the {what} on the command line, where the process list \
    and the shell history show it. Pass `-` to type it (hidden) or pipe it in, \
    or `file:/path/to/file` to read it from a file"
  ))
}

/// Reads a secret from stdin: a hidden prompt on a terminal,
/// otherwise everything piped in.
pub fn read_stdin(
  what: &str,
  confirm: bool,
) -> anyhow::Result<String> {
  let stdin = std::io::stdin();
  if !stdin.is_terminal() {
    return read_piped(stdin.lock(), what);
  }
  let secret = prompt_hidden(&format!("{what}: "))?;
  if confirm {
    let again = prompt_hidden(&format!("{what} (again): "))?;
    if secret != again {
      return Err(anyhow!("The two entries of the {what} differ"));
    }
  }
  Ok(secret)
}

fn read_piped(
  mut reader: impl Read,
  what: &str,
) -> anyhow::Result<String> {
  let mut input = String::new();
  reader.read_to_string(&mut input).with_context(|| {
    format!("Failed to read the {what} from stdin")
  })?;
  Ok(strip_line_ending(input))
}

fn read_file(path: &Path, what: &str) -> anyhow::Result<String> {
  let contents =
    std::fs::read_to_string(path).with_context(|| {
      format!("Failed to read the {what} from {path:?}")
    })?;
  Ok(strip_line_ending(contents))
}

/// Without one trailing line ending, as `echo` and editors add.
fn strip_line_ending(mut input: String) -> String {
  if input.ends_with('\n') {
    input.pop();
    if input.ends_with('\r') {
      input.pop();
    }
  }
  input
}

/// The terminal settings to restore while the echo is turned off for
/// a hidden prompt, also read by [restore_terminal] when km is
/// stopped by a signal in the middle of the prompt.
static ECHO_OFF: Mutex<Option<rustix::termios::Termios>> =
  Mutex::new(None);

/// Asks for one line on the terminal without echoing it.
fn prompt_hidden(prompt: &str) -> anyhow::Result<String> {
  let mut stderr = std::io::stderr();
  write!(stderr, "{prompt}")
    .and_then(|_| stderr.flush())
    .context("Failed to write the prompt")?;
  let stdin = std::io::stdin();
  let res = {
    let _echo_off = EchoOff::enable(&stdin)?;
    let mut line = String::new();
    stdin.lock().read_line(&mut line).map(|_| line)
  };
  let line = res.context("Failed to read from the terminal")?;
  Ok(strip_line_ending(line))
}

/// Turns the terminal echo off while it lives. The typed line ending
/// is still echoed (`ECHONL`), so the next output starts on a new line.
struct EchoOff;

impl EchoOff {
  fn enable(stdin: &std::io::Stdin) -> anyhow::Result<EchoOff> {
    use rustix::termios::{LocalModes, OptionalActions};
    let original = rustix::termios::tcgetattr(stdin)
      .context("Failed to read the terminal settings")?;
    let mut hidden = original.clone();
    hidden.local_modes.remove(LocalModes::ECHO);
    hidden.local_modes.insert(LocalModes::ECHONL);
    *lock_echo_off() = Some(original);
    if let Err(e) =
      rustix::termios::tcsetattr(stdin, OptionalActions::Now, &hidden)
    {
      lock_echo_off().take();
      return Err(e).context("Failed to turn off the terminal echo");
    }
    Ok(EchoOff)
  }
}

impl Drop for EchoOff {
  fn drop(&mut self) {
    restore_terminal();
  }
}

fn lock_echo_off()
-> std::sync::MutexGuard<'static, Option<rustix::termios::Termios>> {
  ECHO_OFF.lock().unwrap_or_else(|e| e.into_inner())
}

/// Turns the terminal echo back on, if a hidden prompt turned it off.
/// For km stopped by a signal in the middle of one: the process exits
/// without running the prompt's cleanup.
pub fn restore_terminal() {
  if let Some(original) = lock_echo_off().take() {
    let _ = rustix::termios::tcsetattr(
      std::io::stdin(),
      rustix::termios::OptionalActions::Now,
      &original,
    );
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sources_are_stdin_or_a_file() {
    assert_eq!(parse_source("-", "x").unwrap(), SecretSource::Stdin);
    assert_eq!(
      parse_source("file:/run/secrets/pw", "x").unwrap(),
      SecretSource::File("/run/secrets/pw")
    );
    assert!(parse_source("file:", "x").is_err());
  }

  /// A secret given as the argument itself is refused, and the
  /// error doesn't repeat it.
  #[test]
  fn inline_secrets_are_refused_without_echo() {
    for inline in ["hunter2", "S_abc_S", "--", "file"] {
      let e = read_secret(inline, "api secret", false)
        .unwrap_err()
        .to_string();
      assert!(e.contains("api secret"), "{e}");
      assert!(e.contains("`-`") && e.contains("file:"), "{e}");
      if inline != "file" {
        assert!(!e.contains(inline), "{e}");
      }
    }
  }

  #[test]
  fn one_trailing_line_ending_is_dropped() {
    let read =
      |input: &str| read_piped(input.as_bytes(), "x").unwrap();
    assert_eq!(read("hunter2\n"), "hunter2");
    assert_eq!(read("hunter2\r\n"), "hunter2");
    assert_eq!(read("hunter2"), "hunter2");
    // Only one: the rest is part of the secret.
    assert_eq!(read("line 1\nline 2\n\n"), "line 1\nline 2\n");
    assert_eq!(read(" spaced \n"), " spaced ");
  }

  #[test]
  fn file_sources_are_read() {
    let path = std::env::temp_dir()
      .join(format!("km-secret-test-{}", std::process::id()));
    std::fs::write(&path, "from-file\n").unwrap();
    let source = format!("file:{}", path.display());
    let secret = read_secret(&source, "password", true);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(secret.unwrap(), "from-file");
    let e = read_secret("file:/does/not/exist", "password", false)
      .unwrap_err();
    assert!(format!("{e:#}").contains("/does/not/exist"), "{e:#}");
  }

  #[test]
  fn uris_hold_a_secret_only_with_credentials() {
    assert_eq!(
      read_uri("mongodb://ferretdb:27017", "uri").unwrap(),
      "mongodb://ferretdb:27017"
    );
    let e = read_uri("mongodb://admin:hunter2@mongo:27017", "uri")
      .unwrap_err()
      .to_string();
    assert!(!e.contains("hunter2"), "{e}");
  }
}
