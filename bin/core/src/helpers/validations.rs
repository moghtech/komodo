//! # Input Validation Module
//!
//! This module provides validation functions for user inputs to prevent
//! invalid data from entering the system and improve security.

use std::str::FromStr as _;

use anyhow::{Context, anyhow};
use database::bson::oid::ObjectId;
use mogh_validations::{StringValidator, StringValidatorMatches};

use crate::{config::core_config, helpers::status::bad_request};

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
/// - Not starting with `enc:v1:`, the prefix of the encrypted values
///   Core stores, secret or not: a non secret value is stored as it
///   is, and one in that form would read as encrypted under the key
///   id it names (the startup scan refuses unknown key ids). A
///   secret value in that form could only be one copied from the
///   database.
pub fn validate_variable_value(value: &str) -> anyhow::Result<()> {
  if komodo_client::entities::is_encrypted_value(value) {
    return Err(
      anyhow!(
        "The value looks like an already encrypted value (it starts with '{}'), which can't be stored. Enter the plaintext value.",
        komodo_client::entities::ENCRYPTED_VALUE_PREFIX
      )
      .context("Failed to validate variable value"),
    );
  }
  StringValidator::default()
    .max_length(MAX_VARIABLE_VALUE_LENGTH)
    .validate(value)
    .context("Failed to validate variable value")
}

/// A user group's name, as created or renamed: trimmed, and like a
/// resource name ([check_new_name][crate::resource::check_new_name])
/// neither empty nor an ObjectId, which the group requests' id or
/// name lookups ([id_or_name_filter][crate::helpers::query::id_or_name_filter])
/// would take for an id, so the group could only be named by its
/// real id (`400` otherwise). A group which already has such a name
/// keeps working by its id.
pub fn validated_user_group_name(
  name: &str,
) -> anyhow::Result<String> {
  let name = name.trim();
  if name.is_empty() {
    return Err(bad_request("User group name cannot be empty"));
  }
  if ObjectId::from_str(name).is_ok() {
    return Err(bad_request(
      "User group name cannot be an ObjectId: the user group requests would take it for an id",
    ));
  }
  Ok(name.to_string())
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

#[cfg(test)]
mod tests {
  use super::*;

  /// K2-8: group names are trimmed, and an empty one or one shaped
  /// like an ObjectId is a `400`.
  #[test]
  fn user_group_names_are_trimmed_and_no_ids() {
    assert_eq!(validated_user_group_name(" ops ").unwrap(), "ops");
    assert_eq!(
      validated_user_group_name("Team 5f1d").unwrap(),
      "Team 5f1d"
    );
    for name in [
      "",
      "  ",
      "5f1d7e9a0c3b2a1f4e6d8c7b",
      " 5f1d7e9a0c3b2a1f4e6d8c7b ",
    ] {
      let e = validated_user_group_name(name).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::BAD_REQUEST,
        "{name:?}"
      );
    }
  }

  /// Secret or not, a Variable value in the encrypted form is
  /// refused: stored as it is, it would read as encrypted under
  /// the key id it names.
  #[test]
  fn variable_values_which_look_encrypted_are_refused() {
    validate_variable_value("").unwrap();
    validate_variable_value("hunter2").unwrap();
    validate_variable_value("not enc:v1: at the start").unwrap();
    for value in [
      "enc:v1:0123456789abcdef:AA:AA:AA:AA",
      "enc:v1:",
      "enc:v1:anything",
    ] {
      let err =
        format!("{:#}", validate_variable_value(value).unwrap_err());
      assert!(err.contains("already encrypted value"), "{err}");
      // The value itself is not echoed.
      assert!(!err.contains("0123456789abcdef"), "{err}");
    }
  }
}
