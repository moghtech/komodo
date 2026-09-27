//! # Input Validation Module
//!
//! This module provides validation functions for user inputs to prevent
//! invalid data from entering the system and improve security.

use anyhow::{Context, anyhow};
use mogh_validations::{StringValidator, StringValidatorMatches};

use crate::config::core_config;

/// Minimum length for usernames
pub const MIN_USERNAME_LENGTH: usize = 1;
/// Maximum length for usernames
pub const MAX_USERNAME_LENGTH: usize = 100;

/// Validate usernames
///
/// - Between [MIN_USERNAME_LENGTH] and [MAX_USERNAME_LENGTH] characters
/// - Matches `^[a-zA-Z0-9._@-]+$`
pub fn validate_username(username: &str) -> anyhow::Result<()> {
  StringValidator::default()
    .min_length(MIN_USERNAME_LENGTH)
    .max_length(MAX_USERNAME_LENGTH)
    .matches(StringValidatorMatches::Username)
    .validate(username)
    .context("Failed to validate username")
}

/// Maximum length for passwords, in bytes of their UTF-8 encoding.
///
/// Passwords are hashed with bcrypt, which only uses the first 72
/// bytes: a longer password would log in with anything sharing its
/// first 72 bytes, so it is refused instead. Passwords stored before
/// this limit still log in.
pub const MAX_PASSWORD_BYTES: usize =
  mogh_auth_server::validations::MAX_PASSWORD_BYTES;

/// Validate passwords
///
/// - At least [CoreConfig::min_password_length][komodo_client::entities::config::core::CoreConfig::min_password_length] characters
/// - At most [MAX_PASSWORD_BYTES] bytes (UTF-8), bcrypt ignores the rest
pub fn validate_password(password: &str) -> anyhow::Result<()> {
  validate_password_with_min_length(
    password,
    core_config().min_password_length as usize,
  )
}

fn validate_password_with_min_length(
  password: &str,
  min_length: usize,
) -> anyhow::Result<()> {
  StringValidator::default()
    .min_length(min_length)
    .max_length(MAX_PASSWORD_BYTES)
    .validate(password)
    .context("Failed to validate password")?;
  if password.len() > MAX_PASSWORD_BYTES {
    return Err(
      anyhow!(
        "Input too long. Must be at most {MAX_PASSWORD_BYTES} bytes, \
        characters outside of ASCII take 2 to 4 bytes each."
      )
      .context("Failed to validate password"),
    );
  }
  Ok(())
}

/// Maximum length for API key names
pub const MAX_API_KEY_NAME_LENGTH: usize = 200;

/// Validate api key names
///
/// - Greater than [MAX_API_KEY_NAME_LENGTH] characters
pub fn validate_api_key_name(name: &str) -> anyhow::Result<()> {
  StringValidator::default()
    .max_length(MAX_API_KEY_NAME_LENGTH)
    .validate(name)
    .context("Failed to validate api key name")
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

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn passwords_are_capped_at_bcrypts_72_bytes() {
    let longest = "a".repeat(MAX_PASSWORD_BYTES);
    validate_password_with_min_length(&longest, 1).unwrap();
    assert!(
      validate_password_with_min_length(&format!("{longest}b"), 1)
        .is_err()
    );
    // Counted in bytes: 24 CJK characters are 72 bytes, 25 too many.
    validate_password_with_min_length(&"密".repeat(24), 1).unwrap();
    let err = validate_password_with_min_length(&"密".repeat(25), 1)
      .unwrap_err();
    assert!(
      format!("{err:#}").contains("at most 72 bytes"),
      "{err:#}"
    );
    // A multibyte character straddling the limit.
    assert!(
      validate_password_with_min_length(
        &format!("{}é", "a".repeat(71)),
        1
      )
      .is_err()
    );
  }

  #[test]
  fn passwords_respect_the_min_length() {
    assert!(validate_password_with_min_length("short", 8).is_err());
    validate_password_with_min_length("long enough", 8).unwrap();
  }
}
