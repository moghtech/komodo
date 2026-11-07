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
/// or written on the host by the user (Files on Server mode).
/// Except, outside Files on Server mode, one Komodo itself wrote on
/// an earlier run ([WRITTEN_BY_KOMODO]): an untracked file survives
/// a git pull, and the run directory of a UI defined Stack is never
/// cleaned, so it would keep deploying the variables just removed,
/// and override the additional env files with them. It is removed
/// and not used.
pub async fn write_env_file(
  environment: &[EnvironmentVar],
  folder: &Path,
  env_file_path: &str,
  files_on_host: bool,
  logs: &mut Vec<Log>,
) -> Option<PathBuf> {
  let env_file_path =
    folder.join(env_file_path).components().collect::<PathBuf>();

  if environment.is_empty() {
    return existing_env_file(env_file_path, files_on_host, logs);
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
  files_on_host: bool,
  logs: &mut Vec<Log>,
) -> Option<PathBuf> {
  if !env_file_path.is_file() {
    return None;
  }
  // A file the user keeps there (committed in the repo, or written
  // on the host in Files on Server mode) is used.
  if files_on_host || !written_by_komodo(&env_file_path) {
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
    assert_eq!(
      existing_env_file(written.clone(), false, &mut logs),
      None
    );
    assert!(!written.exists());
    assert!(logs.iter().all(|log| log.success));
    assert_eq!(logs.len(), 1);

    // A file Komodo didn't write (eg. committed in the repo) is used.
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(user.clone(), false, &mut logs),
      Some(user.clone())
    );
    assert!(user.exists());
    assert!(logs.is_empty());

    // Nothing there, or a directory at the path.
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(dir.0.join("missing.env"), false, &mut logs),
      None
    );
    assert_eq!(
      existing_env_file(dir.0.clone(), false, &mut logs),
      None
    );
    assert!(dir.0.is_dir());
    assert!(logs.is_empty());
  }

  #[test]
  fn files_on_host_uses_the_existing_env_file() {
    let dir = TestDir::new("files-on-host");
    let user = dir.0.join("user.env");
    let written = dir.0.join("written.env");
    std::fs::write(&user, "A=1\n").unwrap();
    std::fs::write(&written, env_file_contents(&[var("A", "1")]))
      .unwrap();
    let mut logs = Vec::new();
    assert_eq!(
      existing_env_file(user.clone(), true, &mut logs),
      Some(user)
    );
    assert_eq!(
      existing_env_file(written.clone(), true, &mut logs),
      Some(written)
    );
    assert_eq!(
      existing_env_file(dir.0.join("missing.env"), true, &mut logs),
      None
    );
    assert!(logs.is_empty());
  }
}
