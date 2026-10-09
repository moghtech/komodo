//! # Input Validation Module
//!
//! This module provides validation functions for user inputs to prevent
//! invalid data from entering the system and improve security.

use anyhow::{Context, anyhow};
use mogh_validations::{StringValidator, StringValidatorMatches};

use crate::config::core_config;

/// Validate passwords: mogh_auth_server's rules (at most 72 bytes,
/// bcrypt ignores the rest) with Core's own minimum,
/// [CoreConfig::min_password_length][komodo_client::entities::config::core::CoreConfig::min_password_length].
/// Usernames and api key names are validated with mogh_auth_server's
/// `validations` as they are.
pub fn validate_password(password: &str) -> anyhow::Result<()> {
  mogh_auth_server::validations::validate_password_with_min_length(
    password,
    core_config().min_password_length as usize,
  )
}

/// Minimum length for variable names
pub const MIN_VARIABLE_NAME_LENGTH: usize = 1;
/// Maximum length for variable names
pub const MAX_VARIABLE_NAME_LENGTH: usize = 500;

/// Validate variable names
///
/// - Between [MIN_VARIABLE_NAME_LENGTH] and [MAX_VARIABLE_NAME_LENGTH] characters
/// - Matches `^[a-zA-Z_][a-zA-Z0-9_]*$`
pub fn validate_variable_name(name: &str) -> anyhow::Result<()> {
  StringValidator::default()
    .min_length(MIN_VARIABLE_NAME_LENGTH)
    .max_length(MAX_VARIABLE_NAME_LENGTH)
    .matches(StringValidatorMatches::VariableName)
    .validate(name)
    .context("Failed to validate variable name")
}

/// Maximum length for variable values
pub const MAX_VARIABLE_VALUE_LENGTH: usize = 10000;

/// Validate variable values
///
/// - Less than [MAX_VARIABLE_VALUE_LENGTH] characters
pub fn validate_variable_value(value: &str) -> anyhow::Result<()> {
  StringValidator::default()
    .max_length(MAX_VARIABLE_VALUE_LENGTH)
    .validate(value)
    .context("Failed to validate variable value")
}

/// Build secret names are used as file names on the builder
/// (`--secret id={name},src=...`), restrict to docker's own charset.
pub fn validate_build_secret_name(name: &str) -> anyhow::Result<()> {
  if name.is_empty() {
    return Err(anyhow!("Build secret name cannot be empty"));
  }
  if !name.chars().all(|c| {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
  }) || name == "."
    || name == ".."
  {
    return Err(anyhow!(
      "Invalid build secret name '{name}'. Only [A-Za-z0-9_.-] are allowed."
    ));
  }
  Ok(())
}

/// Containment of the user given Stack, Build and Sync file paths
/// in the directory Core reads / writes them in (a repo clone, or a
/// Sync's directory on the Core host). These are checked when the
/// file is accessed, not when the resource config is saved.
///
/// Implemented in the `git` crate, which also checks the files it
/// writes and commits.
pub use git::{contained_path, contained_write_path};

/// Dockerfiles, compose files and Sync resource files are read up to
/// [MAX_READ_FILE_BYTES][git::MAX_READ_FILE_BYTES] (1 MiB): their
/// contents are kept on the resource, and the files come from repos
/// the resource's writers choose. Implemented in the `git` crate,
/// which Periphery reads the Stack and Build files on its host with
/// too.
pub use git::{
  is_not_found, read_capped_file, read_capped_file_blocking,
};
