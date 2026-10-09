//! km stopped by a signal exits non-zero, saying what it left
//! unfinished.

// The test runs the km binary, it uses none of km's dependencies.
#![allow(unused_crate_dependencies)]

use std::{
  path::PathBuf,
  process::{Child, Command, Stdio},
  time::Duration,
};

/// km in an empty home and working directory, so no config file of
/// the machine running the tests is picked up.
fn km(dir: &PathBuf, args: &[&str]) -> Command {
  let mut command = Command::new(env!("CARGO_BIN_EXE_km"));
  command
    .args(args)
    .env_clear()
    .env("PATH", std::env::var("PATH").unwrap_or_default())
    .env("HOME", dir)
    .env("KOMODO_CLI_LOGGING_ANSI", "false")
    .current_dir(dir)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  command
}

fn temp_dir(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("km-signals-test-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  dir
}

/// Sends `signal` once km had the time to start (and handle it).
fn stop(child: &Child, signal: &str) {
  std::thread::sleep(Duration::from_secs(1));
  let status = Command::new("kill")
    .args([&format!("-{signal}"), &child.id().to_string()])
    .status()
    .unwrap();
  assert!(status.success());
}

/// Ctrl-C while km waits for a secret on stdin.
#[test]
fn interrupted_km_exits_130() {
  let dir = temp_dir("int");
  let mut child =
    km(&dir, &["encryption-key", "id"]).spawn().unwrap();
  // Kept open until km exited: closing it would end km's read
  // (an empty key, exit 1) in a race with the signal.
  let stdin = child.stdin.take();
  stop(&child, "INT");
  let output = child.wait_with_output().unwrap();
  drop(stdin);
  let _ = std::fs::remove_dir_all(&dir);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(output.status.code(), Some(130), "{stderr}");
  assert!(stderr.contains("Stopped by SIGINT"), "{stderr}");
}

/// SIGTERM (eg. `docker stop`) in the middle of a backup: the
/// database here never answers.
#[test]
fn terminated_backup_exits_143_and_says_so() {
  let dir = temp_dir("term");
  let backups = dir.join("backups");
  let child = km(
    &dir,
    &[
      "database",
      "backup",
      "-y",
      "--backups-folder",
      backups.to_str().unwrap(),
    ],
  )
  // Nothing listens on port 1.
  .env("KOMODO_DATABASE_ADDRESS", "127.0.0.1:1")
  .spawn()
  .unwrap();
  stop(&child, "TERM");
  let output = child.wait_with_output().unwrap();
  let _ = std::fs::remove_dir_all(&dir);
  let stderr = String::from_utf8_lossy(&output.stderr);
  assert_eq!(output.status.code(), Some(143), "{stderr}");
  assert!(stderr.contains("Stopped by SIGTERM"), "{stderr}");
  assert!(stderr.contains("The backup is unfinished"), "{stderr}");
}
