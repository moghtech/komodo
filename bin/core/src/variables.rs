//! Variables: stored with a secret value sealed under Core's
//! encryption key, opened for the API and the TOML exports, and
//! gathered (with the Core config secrets) for interpolation.

use std::collections::HashMap;

use anyhow::Context;
use database::mungos::{
  find::find_collect,
  mongodb::{bson::doc, options::FindOptions},
};
use komodo_client::entities::variable::Variable;

use crate::{
  config::core_config,
  encryption::{self, VARIABLE_VALUE},
  helpers::status::NotFoundContext as _,
  state::db_client,
};

/// The variable as stored, with a secret value encrypted.
pub async fn get_stored_variable(
  name: &str,
) -> anyhow::Result<Variable> {
  db_client()
    .variables
    .find_one(doc! { "name": &name })
    .await
    .context("failed at call to db")?
    .with_not_found_context(|| {
      format!("no variable found with given name: {name}")
    })
}

/// The variable with its value decrypted. A secret value which
/// can't be decrypted is shown as the redacted placeholder
/// (see [open_variable_or_redact]).
pub async fn get_variable(name: &str) -> anyhow::Result<Variable> {
  let mut variable = get_stored_variable(name).await?;
  open_variable_or_redact(&mut variable);
  Ok(variable)
}

/// All variables with their values decrypted. Secret values which
/// can't be decrypted are shown as the redacted placeholder
/// (see [open_variable_or_redact]).
pub async fn list_variables(
  options: impl Into<Option<FindOptions>>,
) -> anyhow::Result<Vec<Variable>> {
  let mut variables =
    find_collect(&db_client().variables, None, options)
      .await
      .context("Failed to query database for variables")?;
  for variable in &mut variables {
    open_variable_or_redact(variable);
  }
  Ok(variables)
}

/// Decrypts the value of a variable read from the database.
/// A secret value which can't be decrypted (corrupt, or edited
/// directly on the database) is logged and replaced by the
/// redacted placeholder, rather than failing every read of the
/// variables with it. It can then be fixed by setting a new value.
/// Returns whether the value was decrypted.
pub fn open_variable_or_redact(variable: &mut Variable) -> bool {
  match open_variable(variable) {
    Ok(()) => true,
    Err(e) => {
      error!(
        "Secret Variable '{}' can't be decrypted, set a new value for it | {e:#}",
        variable.name
      );
      variable.value = database::encryption::REDACTED.to_string();
      false
    }
  }
}

/// Decrypts the value of a variable read from the database.
///
/// A variable whose stored value is encrypted is read as secret
/// ([stored_is_secret]), whatever its flag says: the flag is outside
/// the value's associated data, so one flipped on the database
/// (without the key) would otherwise show the value to every user
/// and in the logs. Only UpdateVariableIsSecret stores it in
/// plaintext again. Such a value which fails to decrypt is an error,
/// like a secret one.
pub fn open_variable(variable: &mut Variable) -> anyhow::Result<()> {
  variable.is_secret = stored_is_secret(variable);
  let value = encryption::open(
    &variable.value,
    VARIABLE_VALUE,
    &variable.name,
  )?;
  variable.value = value.to_string();
  Ok(())
}

/// Whether a variable read from the database (as stored) is secret:
/// flagged secret, or holding an encrypted value (see
/// [open_variable]).
pub fn stored_is_secret(stored: &Variable) -> bool {
  stored.is_secret || database::encryption::is_sealed(&stored.value)
}

/// The value of the variable as stored:
/// encrypted if the variable is secret.
pub fn stored_variable_value(
  name: &str,
  value: &str,
  is_secret: bool,
) -> anyhow::Result<String> {
  if is_secret {
    encryption::seal(value, VARIABLE_VALUE, name)
  } else {
    Ok(value.to_string())
  }
}

pub struct VariablesAndSecrets {
  pub variables: HashMap<String, String>,
  pub secrets: HashMap<String, String>,
}

pub async fn get_variables_and_secrets()
-> anyhow::Result<VariablesAndSecrets> {
  let stored = find_collect(&db_client().variables, None, None)
    .await
    .context("Failed to query database for variables")?;
  Ok(variables_and_secrets(stored, core_config().secrets.clone()))
}

/// The stored variables opened and split into the variables and the
/// secrets (with the Core config `secrets`): a variable is secret when
/// [open_variable] reads it so, also when only its stored value is
/// encrypted, so its value is masked in logs like any secret.
fn variables_and_secrets(
  stored: Vec<Variable>,
  mut secrets: HashMap<String, String>,
) -> VariablesAndSecrets {
  // A secret which can't be decrypted is left out, so it is never
  // interpolated as the placeholder. Its '[[NAME]]' stays unresolved.
  let variables = stored
    .into_iter()
    .filter_map(|mut variable| {
      open_variable_or_redact(&mut variable).then_some(variable)
    })
    .collect::<Vec<_>>();

  // extend secrets with secret variables
  secrets.extend(
    variables.iter().filter(|variable| variable.is_secret).map(
      |variable| (variable.name.clone(), variable.value.clone()),
    ),
  );

  // collect non secret variables
  let variables = variables
    .into_iter()
    .filter(|variable| !variable.is_secret)
    .map(|variable| (variable.name, variable.value))
    .collect();

  VariablesAndSecrets { variables, secrets }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn variable(name: &str, value: &str, is_secret: bool) -> Variable {
    Variable {
      name: name.to_string(),
      value: value.to_string(),
      is_secret,
      ..Default::default()
    }
  }

  /// K10-10 / D-K4: a variable whose stored value is encrypted is read
  /// as secret, whatever its flag says (eg. flipped on the database):
  /// masked for those who can't see secrets, and masked in logs.
  #[test]
  fn sealed_values_are_read_as_secret() {
    encryption::init_test_keys();
    let sealed =
      encryption::seal("hunter2", VARIABLE_VALUE, "DB_PASSWORD")
        .unwrap();

    // Flagged non secret on the database, the value still sealed.
    let flipped = variable("DB_PASSWORD", &sealed, false);
    assert!(stored_is_secret(&flipped));
    let mut read = flipped.clone();
    open_variable(&mut read).unwrap();
    assert!(read.is_secret);
    assert_eq!(read.value, "hunter2");

    // As it was: secret.
    assert!(stored_is_secret(&variable(
      "DB_PASSWORD",
      &sealed,
      true
    )));
    // A plain value: as flagged.
    let plain = variable("HOST", "example.com", false);
    assert!(!stored_is_secret(&plain));
    let mut read = plain.clone();
    open_variable(&mut read).unwrap();
    assert!(!read.is_secret);
    assert_eq!(read.value, "example.com");
    // Stored before encryption, flagged secret: secret, as it is.
    let mut read = variable("TOKEN", "abc", true);
    open_variable(&mut read).unwrap();
    assert!(read.is_secret);
    assert_eq!(read.value, "abc");

    // A value sealed for another variable, flagged non secret: secret,
    // and failing to decrypt, never shown.
    let mut moved = variable("OTHER", &sealed, false);
    assert!(!open_variable_or_redact(&mut moved));
    assert!(moved.is_secret);
    assert_eq!(moved.value, database::encryption::REDACTED);

    // Interpolation and log masking: among the secrets.
    let VariablesAndSecrets { variables, secrets } =
      variables_and_secrets(
        vec![flipped, plain, variable("OTHER", &sealed, false)],
        HashMap::new(),
      );
    assert_eq!(
      secrets,
      HashMap::from([(
        String::from("DB_PASSWORD"),
        String::from("hunter2")
      )])
    );
    assert_eq!(
      variables,
      HashMap::from([(
        String::from("HOST"),
        String::from("example.com")
      )])
    );
  }
}
