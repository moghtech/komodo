//! Module to handle common parts of deploying Compose and Swarm Stacks.

use std::{
  borrow::Cow,
  path::{Path, PathBuf},
};

use anyhow::{Context as _, anyhow};
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization,
};
use formatting::format_serror;
use interpolate::Interpolator;
use komodo_client::{
  entities::{
    FileContents, SystemCommand,
    repo::Repo,
    stack::{Stack, StackRemoteFileContents},
    update::Log,
  },
  parsers::parse_multiline_command,
};
use periphery_client::api::DeployStackResponse;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::{
  api::Args,
  config::periphery_config,
  docker::docker_login,
  stack::write::{WriteStackRes, write_stack},
};

pub mod write;

/// A Stack written to the host, ready to run.
pub struct StackRun {
  /// The run directory, canonical: it exists.
  pub run_directory: PathBuf,
  /// The env file Komodo wrote, relative to the run directory.
  pub env_file_path: Option<String>,
  /// Periphery's own secrets (value, name) interpolated into the
  /// compose file written from a UI defined Stack's
  /// `file_contents`, which [validate_files] puts back as
  /// `[[NAME]]` in what it returns to Core. Empty for a repo /
  /// files on host Stack: Periphery doesn't interpolate those files,
  /// and Core compares their text as it reads it itself.
  pub written_secrets: Vec<(String, String)>,
}

/// The start of every Stack run (ComposePull, ComposeUp, ComposeRun,
/// DeploySwarmStack): the Stack interpolated with Periphery's secrets
/// (the linked Repo is interpolated by its clone / pull), written to
/// the host (its files, or the clone of its repo), and its run
/// directory resolved.
///
/// - Err: the interpolation failed, before anything ran.
/// - Ok(None): writing the Stack, or finding its run directory,
///   failed. The error log is in `res`, with the logs of what ran
///   (the clone, On Clone / On Pull): an Err would only carry its
///   message.
pub async fn prepare_stack(
  stack: &mut Stack,
  repo: Option<&Repo>,
  git_token: Option<String>,
  replacers: &mut Vec<(String, String)>,
  res: &mut impl WriteStackRes,
  args: &Args,
) -> anyhow::Result<Option<StackRun>> {
  let mut interpolator =
    Interpolator::new(None, &periphery_config().secrets);
  interpolator.interpolate_stack(stack)?.push_logs(res.logs());
  // Mirrors the source `write_stack` picks.
  let ui_defined = !stack.config.files_on_host
    && repo.is_none()
    && stack.config.repo.is_empty();
  let written_secrets = if ui_defined {
    interpolator.secret_replacers.iter().cloned().collect()
  } else {
    Vec::new()
  };
  replacers.extend(interpolator.secret_replacers);

  let (run_directory, env_file_path) = match write_stack(
    stack,
    repo,
    git_token,
    replacers.clone(),
    res,
    args,
  )
  .await
  {
    Ok(written) => written,
    Err(e) => {
      res
        .logs()
        .push(Log::error("Write Stack", format_serror(&e.into())));
      return Ok(None);
    }
  };
  let env_file_path = env_file_path.map(str::to_string);

  let Some(run_directory) =
    validate_run_directory(&run_directory, res.logs())
  else {
    return Ok(None);
  };

  Ok(Some(StackRun {
    run_directory,
    env_file_path,
    written_secrets,
  }))
}

/// Canonicalizes the run directory: it exists after the stack write,
/// and this is the cleanest path to it. A failure is an error log.
fn validate_run_directory(
  run_directory: &Path,
  logs: &mut Vec<Log>,
) -> Option<PathBuf> {
  match run_directory.canonicalize().with_context(|| {
    format!(
      "Failed to validate run directory on host after stack write (canonicalize error), path={}",
      run_directory.to_string_lossy()
    )
  }) {
    Ok(run_directory) => Some(run_directory),
    Err(e) => {
      logs.push(Log::error(
        "Validate Run Directory",
        format_serror(&e.into()),
      ));
      None
    }
  }
}

/// Runs the Stack's Pre Deploy / Post Deploy command (`stage`) in its
/// path, relative to the run directory, its log sanitized. None when
/// no command is set (or it is only comments). `cancel` is the
/// deploy's ([crate::deploy::RunningDeploy::cancel]). See
/// [CommandOptions::live_log] for `live_log`.
pub async fn run_deploy_hook(
  stage: &str,
  hook: &SystemCommand,
  run_directory: &Path,
  replacers: &[(String, String)],
  cancel: CancellationToken,
  live_log: Option<mpsc::Sender<Log>>,
) -> Option<Log> {
  if hook.is_none() {
    return None;
  }
  let path = run_directory.join(&hook.path);
  run_komodo_command_with_sanitization(
    stage,
    &hook.command,
    CommandOptions::default()
      .path(path.as_path())
      .cancel(cancel)
      .live_log(live_log),
    if hook.shell_mode {
      KomodoCommandMode::Shell
    } else {
      KomodoCommandMode::Multiline
    },
    replacers,
  )
  .instrument(info_span!("ExecuteDeployHook", stage))
  .await
}

/// The Stack's `compose_cmd_wrapper`, and the subcommands it wraps.
pub struct ComposeWrapper<'a> {
  wrapper: String,
  include: Cow<'a, [String]>,
}

impl<'a> ComposeWrapper<'a> {
  /// `default_subcommand` is wrapped when the Stack names none
  /// (`up` for compose, `deploy` for swarm).
  pub fn new(stack: &'a Stack, default_subcommand: &str) -> Self {
    let wrapper =
      parse_multiline_command(&stack.config.compose_cmd_wrapper);
    let include = wrapper_include(
      &stack.config.compose_cmd_wrapper_include,
      &wrapper,
      default_subcommand,
    );
    ComposeWrapper { wrapper, include }
  }

  /// See [maybe_wrap_command].
  pub fn wrap(
    &self,
    command: String,
    subcommand: &str,
  ) -> Result<(String, bool), Log> {
    maybe_wrap_command(
      command,
      &self.wrapper,
      &self.include,
      subcommand,
    )
  }
}

/// Runs a `docker compose` step: wrapped with the Stack's
/// compose_cmd_wrapper when it applies to `subcommand`, in a shell
/// when wrapped (or when `shell`), with `options` (the run directory
/// as its path, and a deploy's cancel token), its log sanitized.
/// Err: the wrapper is invalid (the log says why), and nothing ran.
pub async fn run_compose_step(
  stage: &str,
  subcommand: &str,
  command: String,
  wrapper: &ComposeWrapper<'_>,
  shell: bool,
  options: CommandOptions<'_>,
  replacers: &[(String, String)],
) -> Result<Log, Log> {
  let (command, wrapped) = wrapper.wrap(command, subcommand)?;
  let mode = if wrapped || shell {
    KomodoCommandMode::Shell
  } else {
    KomodoCommandMode::Standard
  };
  let log = run_komodo_command_with_sanitization(
    stage, command, options, mode, replacers,
  )
  .instrument(info_span!("RunComposeStep", stage))
  .await
  // Only None for an empty command, which these never are.
  .unwrap_or_else(|| {
    Log::error(stage, String::from("The command is empty"))
  });
  Ok(log)
}

#[instrument(
  "MaybeLoginRegistry",
  skip_all,
  fields(stack = stack.name)
)]
pub async fn maybe_login_registry(
  stack: &Stack,
  registry_token: Option<String>,
  logs: &mut Vec<Log>,
) -> bool {
  if !stack.config.registry_provider.is_empty()
    && !stack.config.registry_account.is_empty()
  {
    if let Err(e) = docker_login(
      &stack.config.registry_provider,
      &stack.config.registry_account,
      registry_token.as_deref(),
    )
    .await
    .with_context(|| {
      format!(
        "Domain: '{}' | Account: '{}'",
        stack.config.registry_provider, stack.config.registry_account
      )
    })
    .context("Failed to login to image registry")
    {
      logs.push(Log::error(
        "Login to Registry",
        format_serror(&e.into()),
      ));
    }
    true
  } else {
    false
  }
}

/// Checks every file the Stack depends on exists after the write,
/// and reads them into `res.file_contents`, which Core records as the
/// deployed contents. Periphery's own secrets interpolated into the
/// compose file it wrote (`written_secrets`, see [StackRun]) are put
/// back as `[[NAME]]` in that file's contents: Core never gets their
/// values (as the resolved config is sanitized), and the contents
/// read as Core sent them.
#[instrument(
  "ValidateStackFiles",
  skip(stack, written_secrets, res),
  fields(stack = stack.name)
)]
pub async fn validate_files(
  stack: &Stack,
  run_directory: &Path,
  written_secrets: &[(String, String)],
  res: &mut DeployStackResponse,
) {
  // The one file written from `file_contents` (write_stack).
  let written_file = stack.compose_file_paths().first().cloned();
  let file_paths = stack
    .all_file_dependencies()
    .into_iter()
    .map(|file| {
      (
        // This will remove any intermediate uneeded '/./' in the path
        run_directory
          .join(&file.path)
          .components()
          .collect::<PathBuf>(),
        file,
      )
    })
    .collect::<Vec<_>>();

  // First validate no missing files
  for (full_path, file) in &file_paths {
    if !full_path.exists() {
      res.missing_files.push(file.path.clone());
    }
  }
  if log_missing_files(&res.missing_files, &mut res.logs) {
    return;
  }

  for (full_path, file) in file_paths {
    // Only a regular file up to 1 MiB is read: Core keeps the
    // contents as the Stack's deployed contents.
    let file_contents = match git::read_capped_file(&full_path).await
    {
      Ok(res) => res,
      Err(e) => {
        let error = format_serror(&e.into());
        res
          .logs
          .push(Log::error("Read Compose File", error.clone()));
        // This should only happen for repo stacks, ie remote error
        res.remote_errors.push(FileContents {
          path: file.path,
          contents: error,
        });
        return;
      }
    };
    let file_contents = if !written_secrets.is_empty()
      && written_file.as_ref() == Some(&file.path)
    {
      restore_secret_placeholders(&file_contents, written_secrets)
    } else {
      file_contents
    };
    res.file_contents.push(StackRemoteFileContents {
      path: file.path,
      contents: file_contents,
      services: file.services,
      requires: file.requires,
    });
  }
}

/// Replaces each secret value (of `secrets`, value -> name) in
/// `contents` with its `[[NAME]]` placeholder, undoing the
/// interpolation. One pass, the longest value first at each position,
/// so a placeholder put back is never matched again by a shorter
/// value (which replacing one value after the other would do).
/// Empty values are left out: they match everywhere.
fn restore_secret_placeholders(
  contents: &str,
  secrets: &[(String, String)],
) -> String {
  let mut secrets = secrets
    .iter()
    .filter(|(value, _)| !value.is_empty())
    .collect::<Vec<_>>();
  if secrets.is_empty() {
    return contents.to_string();
  }
  secrets
    .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b)));
  let mut restored = String::with_capacity(contents.len());
  let mut rest = contents;
  'rest: while let Some(next) = rest.chars().next() {
    for (value, name) in &secrets {
      if let Some(after) = rest.strip_prefix(value.as_str()) {
        restored.push_str("[[");
        restored.push_str(name);
        restored.push_str("]]");
        rest = after;
        continue 'rest;
      }
    }
    restored.push(next);
    rest = &rest[next.len_utf8()..];
  }
  restored
}

/// Apply compose_cmd_wrapper to command if the subcommand is in wrapper_include list.
/// Returns Ok((command, wrapped)) where `wrapped` indicates if wrapper was applied.
/// Returns Err(Log) if wrapper is invalid (missing placeholder).
pub fn maybe_wrap_command(
  command: String,
  wrapper: &str,
  wrapper_include: &[String],
  subcommand: &str,
) -> Result<(String, bool), Log> {
  // Skip wrapping if wrapper is empty or subcommand is not in include list
  if wrapper.is_empty()
    || !wrapper_include.iter().any(|c| c == subcommand)
  {
    return Ok((command, false));
  }

  // Validate wrapper contains placeholder
  if !wrapper.contains("[[COMPOSE_COMMAND]]") {
    return Err(Log::error(
      "Compose Command Wrapper",
      "compose_cmd_wrapper is configured but does not contain [[COMPOSE_COMMAND]] placeholder. The placeholder is required to inject the compose command.".to_string(),
    ));
  }

  Ok((wrapper.replace("[[COMPOSE_COMMAND]]", &command), true))
}

/// Resolve the effective `compose_cmd_wrapper_include` list.
/// If it is empty but a wrapper is set, fall back to the given
/// default subcommand for backward compatibility.
pub fn wrapper_include<'a>(
  configured: &'a [String],
  wrapper: &str,
  default_subcommand: &str,
) -> std::borrow::Cow<'a, [String]> {
  if configured.is_empty() && !wrapper.is_empty() {
    std::borrow::Cow::Owned(vec![default_subcommand.to_string()])
  } else {
    std::borrow::Cow::Borrowed(configured)
  }
}

/// Pushes the "Validate Files" error log if any files are missing.
/// Returns whether any files were missing.
pub fn log_missing_files(
  missing_files: &[String],
  logs: &mut Vec<Log>,
) -> bool {
  if missing_files.is_empty() {
    return false;
  }
  logs.push(Log::error(
    "Validate Files",
    format_serror(
      &anyhow!("Missing files: {}", missing_files.join(", "))
        .context(
          "Ensure the run_directory and all file paths are correct.",
        )
        .context("A file doesn't exist after writing stack.")
        .into(),
    ),
  ));
  true
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::stack::{
    StackConfig, StackFileDependency,
  };

  use super::*;

  fn stack_with_wrapper(wrapper: &str, include: &[&str]) -> Stack {
    Stack {
      config: StackConfig {
        compose_cmd_wrapper: wrapper.to_string(),
        compose_cmd_wrapper_include: include
          .iter()
          .map(|s| s.to_string())
          .collect(),
        ..Default::default()
      },
      ..Default::default()
    }
  }

  /// A compose step is wrapped for the subcommands the wrapper names
  /// (then run in a shell), its log sanitized either way, and an
  /// invalid wrapper runs nothing.
  #[tokio::test]
  async fn compose_steps_are_wrapped_and_sanitized() {
    let dir = std::env::temp_dir();
    let replacers =
      [(String::from("hunter2"), String::from("PASSWORD"))];
    let stack = stack_with_wrapper(
      "echo wrapped: [[COMPOSE_COMMAND]] | tr a-z A-Z",
      &["pull"],
    );
    let wrapper = ComposeWrapper::new(&stack, "up");

    let log = run_compose_step(
      "Compose Pull",
      "pull",
      String::from("echo pulling hunter2"),
      &wrapper,
      false,
      CommandOptions::default().path(dir.as_path()),
      &replacers,
    )
    .await
    .unwrap();
    assert!(log.success, "{log:?}");
    // The pipe only works in a shell.
    assert_eq!(log.stdout.trim(), "WRAPPED: ECHO PULLING HUNTER2");
    assert!(log.command.contains("<PASSWORD>"), "{}", log.command);

    let log = run_compose_step(
      "Compose Build",
      "build",
      String::from("echo building hunter2"),
      &wrapper,
      false,
      CommandOptions::default().path(dir.as_path()),
      &replacers,
    )
    .await
    .unwrap();
    assert_eq!(log.stdout.trim(), "building <PASSWORD>");

    let invalid = stack_with_wrapper("no placeholder", &["pull"]);
    let log = run_compose_step(
      "Compose Pull",
      "pull",
      String::from("touch should-not-exist"),
      &ComposeWrapper::new(&invalid, "up"),
      false,
      CommandOptions::default().path(dir.as_path()),
      &replacers,
    )
    .await
    .unwrap_err();
    assert!(!log.success);
    assert!(!dir.join("should-not-exist").exists());
  }

  /// A deploy hook runs in its path below the run directory, its log
  /// sanitized; an empty one doesn't run.
  #[tokio::test]
  async fn deploy_hooks_run_in_their_path() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-deploy-hook-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("hooks")).unwrap();
    let replacers =
      [(String::from("hunter2"), String::from("SECRET"))];
    let hook = SystemCommand {
      path: String::from("hooks"),
      command: String::from("pwd\necho hunter2"),
      shell_mode: false,
    };
    let cancel = CancellationToken::new();
    let log = run_deploy_hook(
      "Pre Deploy",
      &hook,
      &dir,
      &replacers,
      cancel.clone(),
      None,
    )
    .await
    .unwrap();
    assert!(log.success, "{log:?}");
    assert_eq!(log.stage, "Pre Deploy");
    assert!(log.stdout.contains("/hooks\n"), "{}", log.stdout);
    assert!(log.stdout.contains("<SECRET>"), "{}", log.stdout);
    let none = SystemCommand::default();
    assert!(
      run_deploy_hook(
        "Post Deploy",
        &none,
        &dir,
        &replacers,
        cancel.clone(),
        None,
      )
      .await
      .is_none()
    );
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// The steps of a cancelled deploy stop: a hook running is stopped
  /// (with what it printed until then), and one after it doesn't
  /// start. A compose step takes the token in its options.
  #[tokio::test]
  async fn a_cancelled_deploy_stops_its_steps() {
    let dir = std::env::temp_dir().join(format!(
      "komodo-cancelled-deploy-steps-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let replacers =
      [(String::from("hunter2"), String::from("SECRET"))];
    let cancel = CancellationToken::new();
    tokio::spawn({
      let cancel = cancel.clone();
      async move {
        tokio::time::sleep(std::time::Duration::from_millis(300))
          .await;
        cancel.cancel();
      }
    });
    let hook = SystemCommand {
      path: String::new(),
      command: String::from(
        "echo migrating hunter2; sleep 30; touch finished",
      ),
      shell_mode: true,
    };
    let start = std::time::Instant::now();
    let log = run_deploy_hook(
      "Pre Deploy",
      &hook,
      &dir,
      &replacers,
      cancel.clone(),
      None,
    )
    .await
    .unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    assert!(!log.success, "{log:?}");
    assert_eq!(log.stdout, "migrating <SECRET>\n");
    // It stopped on SIGTERM, within its grace.
    assert!(
      log
        .stderr
        .ends_with("Command cancelled (process group terminated)"),
      "{}",
      log.stderr
    );

    // The steps after it don't start.
    let stack = Stack::default();
    let log = run_compose_step(
      "Compose Up",
      "up",
      String::from("touch started"),
      &ComposeWrapper::new(&stack, "up"),
      true,
      CommandOptions::default()
        .path(dir.as_path())
        .cancel(cancel.clone()),
      &replacers,
    )
    .await
    .unwrap();
    assert!(!log.success, "{log:?}");
    assert_eq!(log.stage, "Compose Up");
    assert_eq!(log.stderr, "Command cancelled before it started");
    let post = SystemCommand {
      command: String::from("touch started"),
      ..hook
    };
    let log = run_deploy_hook(
      "Post Deploy",
      &post,
      &dir,
      &replacers,
      cancel,
      None,
    )
    .await
    .unwrap();
    assert!(!log.success, "{log:?}");
    assert!(!dir.join("started").exists());
    assert!(!dir.join("finished").exists());
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// A Stack file over the 1 MiB cap stops the deploy with an error
  /// naming the file and its size: it isn't read, nor sent to Core as
  /// the deployed contents.
  #[tokio::test]
  async fn stack_files_over_the_cap_are_not_read() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-capped-stack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("compose.yaml"), "services: {}\n")
      .unwrap();
    std::fs::write(
      dir.join("big.yaml"),
      vec![b'#'; git::MAX_READ_FILE_BYTES as usize + 1],
    )
    .unwrap();
    let stack = Stack {
      config: StackConfig {
        file_paths: vec![
          String::from("compose.yaml"),
          String::from("big.yaml"),
        ],
        ..Default::default()
      },
      ..Default::default()
    };
    let mut res = DeployStackResponse::default();
    validate_files(&stack, &dir, &[], &mut res).await;
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(res.missing_files.is_empty(), "{:?}", res.missing_files);
    assert!(
      !komodo_client::entities::all_logs_success(&res.logs),
      "{:?}",
      res.logs
    );
    assert_eq!(res.remote_errors.len(), 1, "{:?}", res.remote_errors);
    assert_eq!(res.remote_errors[0].path, "big.yaml");
    let error = &res.remote_errors[0].contents;
    assert!(error.contains("big.yaml"), "{error}");
    assert!(error.contains("is 1048577 bytes"), "{error}");
    assert!(
      res.file_contents.iter().all(|file| file.path != "big.yaml")
    );
  }

  /// Periphery's own secrets interpolated into the compose file it
  /// wrote go back to Core as `[[NAME]]` (K3-1): Core never gets
  /// their values, and the deployed contents read as Core sent them.
  /// The Stack's other files are returned as they are.
  #[tokio::test]
  async fn written_compose_file_returns_secrets_as_placeholders() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-written-secrets-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // As written: Core's secret (CORE_TOKEN) was interpolated by
    // Core and stays, Periphery's (DB_PASS) by Periphery.
    std::fs::write(
      dir.join("compose.yaml"),
      "services:\n  db:\n    environment:\n      PASSWORD: hunter2\n      TOKEN: core-value\n",
    )
    .unwrap();
    std::fs::write(dir.join("app.conf"), "password = hunter2\n")
      .unwrap();
    let stack = Stack {
      config: StackConfig {
        file_contents: String::from("services: {}"),
        config_files: vec![StackFileDependency::full_redeploy(
          String::from("app.conf"),
        )],
        ..Default::default()
      },
      ..Default::default()
    };
    let written_secrets =
      [(String::from("hunter2"), String::from("DB_PASS"))];
    let mut res = DeployStackResponse::default();
    validate_files(&stack, &dir, &written_secrets, &mut res).await;
    std::fs::remove_dir_all(&dir).unwrap();

    assert!(
      komodo_client::entities::all_logs_success(&res.logs),
      "{:?}",
      res.logs
    );
    let contents = |path: &str| {
      res
        .file_contents
        .iter()
        .find(|file| file.path == path)
        .map(|file| file.contents.as_str())
        .unwrap()
    };
    assert_eq!(
      contents("compose.yaml"),
      "services:\n  db:\n    environment:\n      PASSWORD: [[DB_PASS]]\n      TOKEN: core-value\n"
    );
    assert_eq!(contents("app.conf"), "password = hunter2\n");
  }

  #[test]
  fn secret_placeholders_are_restored_in_one_pass() {
    let secrets = [
      (String::from("ab"), String::from("SHORT")),
      (String::from("abcd"), String::from("LONG")),
      // Would match inside a placeholder put back before it.
      (String::from("L"), String::from("LETTER")),
      (String::new(), String::from("EMPTY")),
      (String::from("пароль"), String::from("UNICODE")),
    ];
    assert_eq!(
      restore_secret_placeholders(
        "x=abcd y=ab z=abc L пароль!",
        &secrets
      ),
      "x=[[LONG]] y=[[SHORT]] z=[[SHORT]]c [[LETTER]] [[UNICODE]]!"
    );
    assert_eq!(restore_secret_placeholders("abcd", &[]), "abcd");
  }
}
