use std::{
  io::Read as _,
  path::{Path, PathBuf},
};

use anyhow::Context;
use formatting::format_serror;
use komodo_client::entities::{EnvironmentVar, update::Log};

mod dotenv;

pub use dotenv::{parse_env, read_env_files};

/// The first line of every env file Komodo writes from an environment.
/// It tells the file apart from one the user keeps at the same path,
/// so only Komodo's own file is removed once the environment is
/// emptied (see [write_env_file]). Env file parsers skip it as a
/// comment.
pub const WRITTEN_BY_KOMODO: &str = "# Written by Komodo from the configured environment. Changes made here are overwritten.";

/// If the environment was written and needs to be passed to the compose command,
/// will return the env file PathBuf.
/// Should ensure all logs are successful after calling.
///
/// With an empty `environment`, nothing is written, and an env file
/// already at the path is used as it is: one committed in the repo,
/// or written on the host by the user (Files on Server mode). Except
/// one Komodo itself wrote on an earlier run ([WRITTEN_BY_KOMODO]),
/// in every mode: an untracked file survives a git pull, and neither
/// the run directory of a UI defined Stack nor the folder of a Files
/// on Server Stack is ever cleaned, so it would keep deploying the
/// variables just removed (secret values included), and override the
/// additional env files with them. It is removed and not used
/// (K3-4: Files on Server Stacks kept and used it).
pub async fn write_env_file(
  environment: &[EnvironmentVar],
  folder: &Path,
  env_file_path: &str,
  logs: &mut Vec<Log>,
) -> Option<PathBuf> {
  let env_file_path =
    folder.join(env_file_path).components().collect::<PathBuf>();

  if environment.is_empty() {
    return existing_env_file(env_file_path, logs);
  }

  if let Err(e) = mogh_secret_file::write_async(
    &env_file_path,
    env_file_contents(environment),
  )
  .await
  .with_context(|| {
    format!("Failed to write environment file to {env_file_path:?}")
  }) {
    logs.push(Log::error(
      "Write Environment File",
      format_serror(&e.into()),
    ));
    return None;
  }

  logs.push(Log::simple(
    "Write Environment File",
    format!("Environment file written to {env_file_path:?}"),
  ));

  Some(env_file_path)
}

/// The env file Komodo writes for a (non empty) environment.
fn env_file_contents(environment: &[EnvironmentVar]) -> String {
  let contents = environment
    .iter()
    .map(|env| format!("{}={}", env.variable, env.value))
    .collect::<Vec<_>>()
    .join("\n");

  let contents = if contents.is_empty() || contents.ends_with('\n') {
    contents
  } else {
    contents + "\n"
  };

  format!("{WRITTEN_BY_KOMODO}\n{contents}")
}

/// The env file to use with an empty environment,
/// see [write_env_file].
fn existing_env_file(
  env_file_path: PathBuf,
  logs: &mut Vec<Log>,
) -> Option<PathBuf> {
  if !env_file_path.is_file() {
    return None;
  }
  // A file the user keeps there (committed in the repo, or written
  // on the host in Files on Server mode) is used. One with Komodo's
  // marker line is Komodo's, whatever the mode.
  if !written_by_komodo(&env_file_path) {
    return Some(env_file_path);
  }
  match std::fs::remove_file(&env_file_path) {
    Ok(()) => logs.push(Log::simple(
      "Remove Environment File",
      format!(
        "The environment is empty, removed the environment file written earlier at {env_file_path:?}"
      ),
    )),
    Err(e) => logs.push(Log::error(
      "Remove Environment File",
      format_serror(
        &anyhow::Error::from(e)
          .context(format!(
            "Failed to remove the environment file written earlier at {env_file_path:?}"
          ))
          .into(),
      ),
    )),
  }
  None
}

/// Whether the file at `path` is an env file Komodo wrote,
/// starting with [WRITTEN_BY_KOMODO].
fn written_by_komodo(path: &Path) -> bool {
  if !path.is_file() {
    return false;
  }
  let Ok(file) = std::fs::File::open(path) else {
    return false;
  };
  // Only the first line is needed.
  let first_line = format!("{WRITTEN_BY_KOMODO}\n");
  let mut start = Vec::with_capacity(first_line.len());
  if file
    .take(first_line.len() as u64)
    .read_to_end(&mut start)
    .is_err()
  {
    return false;
  }
  start == first_line.as_bytes()
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A directory of its own for each test, removed when dropped.
  struct TestDir(PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let dir = std::env::temp_dir().join(format!(
        "komodo-environment-test-{}-{name}",
        std::process::id()
      ));
      let _ = std::fs::remove_dir_all(&dir);
      std::fs::create_dir_all(&dir).unwrap();
      TestDir(dir)
    }
  }

  impl Drop for TestDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  fn var(variable: &str, value: &str) -> EnvironmentVar {
    EnvironmentVar {
      variable: variable.to_string(),
      value: value.to_string(),
    }
  }

  #[test]
  fn written_env_file_is_marked_and_parses_the_same() {
    let contents =
      env_file_contents(&[var("A", "1"), var("B", "\"two words\"")]);
    assert!(
      contents.starts_with(&format!("{WRITTEN_BY_KOMODO}\nA=1\n"))
    );
    let mut env = Vec::new();
    parse_env(&contents, &mut env, &|_| None).unwrap();
    assert_eq!(
      env,
      [
        (String::from("A"), String::from("1")),
        (String::from("B"), String::from("two words"))
      ]
    );
  }

  #[test]
  fn empty_environment_removes_only_komodos_env_file() {
    let dir = TestDir::new("remove");
    let written = dir.0.join("written.env");
    let user = dir.0.join("user.env");
    std::fs::write(&written, env_file_contents(&[var("A", "1")]))
      .unwrap();
    std::fs::write(&user, "A=1\n").unwrap();

    // Not used, Komodo's own file is removed.
    let mut logs = Vec::new();
    assert_eq!(existing_env_file(written.clone(), &mut logs), None);
    assert!(!written.exists());
    assert!(logs.iter().all(|log| log.success));
    assert_eq!(logs.len(), 1);

    // A file Komodo didn't write (eg. committed in the repo) is used.
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(user.clone(), &mut logs),
      Some(user.clone())
    );
    assert!(user.exists());
    assert!(logs.is_empty());

    // Nothing there, or a directory at the path.
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(dir.0.join("missing.env"), &mut logs),
      None
    );
    assert_eq!(existing_env_file(dir.0.clone(), &mut logs), None);
    assert!(dir.0.is_dir());
    assert!(logs.is_empty());
  }

  /// A Files on Server Stack (K3-4): the environment written on a
  /// deploy, then cleared. The file Komodo wrote is removed and not
  /// passed to compose, so the removed variables (and the secret
  /// value in them) stop reaching it: it was kept and passed in this
  /// mode. A file the user keeps on the host is used as it is. The
  /// mode makes no difference any more: it isn't given.
  #[test]
  fn a_cleared_environment_removes_komodos_env_file_on_the_host() {
    let dir = TestDir::new("files-on-host");
    let written = dir.0.join(".env");
    std::fs::write(
      &written,
      env_file_contents(&[var("DB_PASSWORD", "hunter2")]),
    )
    .unwrap();
    let mut logs = Vec::new();
    assert_eq!(existing_env_file(written.clone(), &mut logs), None);
    assert!(!written.exists());
    assert_eq!(logs.len(), 1);
    assert!(logs[0].success);
    assert_eq!(logs[0].stage, "Remove Environment File");

    let user = dir.0.join("user.env");
    std::fs::write(&user, "A=1\n").unwrap();
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(user.clone(), &mut logs),
      Some(user.clone())
    );
    assert_eq!(std::fs::read_to_string(&user).unwrap(), "A=1\n");
    assert!(logs.is_empty());
  }
}
