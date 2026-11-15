//! km prints the whole chain of an error: what went wrong, and why.

// The test runs the km binary, it uses none of km's dependencies.
#![allow(unused_crate_dependencies)]

use std::{
  path::PathBuf,
  process::{Command, Stdio},
};

/// km in an empty home and working directory, reading its config
/// from there only, so no config file, profile or credentials of the
/// machine running the tests are picked up.
fn km(dir: &PathBuf, args: &[&str]) -> Command {
  let mut command = Command::new(env!("CARGO_BIN_EXE_km"));
  command
    .args(args)
    .env_clear()
    .env("PATH", std::env::var("PATH").unwrap_or_default())
    .env("HOME", dir)
    .env("KOMODO_CLI_CONFIG_PATHS", dir)
    .env("KOMODO_CLI_LOGGING_ANSI", "false")
    .current_dir(dir)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  command
}

fn temp_dir(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("km-errors-test-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  dir
}

/// A Core which can't be reached: the error says so, and why.
#[test]
fn unreachable_core_errors_tell_the_cause() {
  let dir = temp_dir("unreachable");
  let output = km(&dir, &["core-info"])
    // Nothing listens on port 1.
    .env("KOMODO_CLI_HOST", "http://127.0.0.1:1")
    .env("KOMODO_CLI_KEY", "K_test_K")
    .env("KOMODO_CLI_SECRET", "S_test_S")
    .output()
    .unwrap();
  let _ = std::fs::remove_dir_all(&dir);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(output.status.code(), Some(1), "{stderr}");
  assert!(stderr.contains("failed to reach Komodo API"), "{stderr}");
  // The cause, which the outermost context alone left out.
  assert!(stderr.contains("Connection refused"), "{stderr}");
  assert!(!stderr.contains("S_test_S"), "{stderr}");
}
