//! Module to handle common parts of deploying Compose and Swarm Stacks.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, anyhow};
use formatting::format_serror;
use komodo_client::entities::{
  FileContents,
  stack::{Stack, StackRemoteFileContents},
  update::Log,
};
use periphery_client::api::DeployStackResponse;

use crate::docker::docker_login;

pub mod write;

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

#[instrument(
  "ValidateStackFiles",
  skip(stack, res),
  fields(stack = stack.name)
)]
pub async fn validate_files(
  stack: &Stack,
  run_directory: &Path,
  res: &mut DeployStackResponse,
) {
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
    let file_contents =
      match tokio::fs::read_to_string(&full_path).await.with_context(
        || format!("Failed to read file contents at {full_path:?}"),
      ) {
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
    res.file_contents.push(StackRemoteFileContents {
      path: file.path,
      contents: file_contents,
      services: file.services,
      requires: file.requires,
    });
  }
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
