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
pub fn open_variable(variable: &mut Variable) -> anyhow::Result<()> {
  match encryption::open(
    &variable.value,
    VARIABLE_VALUE,
    &variable.name,
  ) {
    Ok(value) => variable.value = value.to_string(),
    Err(e) if variable.is_secret => return Err(e),
    // A non secret value which only looks encrypted.
    Err(_) => {}
  }
  Ok(())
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
  // A secret which can't be decrypted is left out, so it is never
  // interpolated as the placeholder. Its '[[NAME]]' stays unresolved.
  let variables = find_collect(&db_client().variables, None, None)
    .await
    .context("Failed to query database for variables")?
    .into_iter()
    .filter_map(|mut variable| {
      open_variable_or_redact(&mut variable).then_some(variable)
    })
    .collect::<Vec<_>>();
  let mut secrets = core_config().secrets.clone();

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

  Ok(VariablesAndSecrets { variables, secrets })
}
