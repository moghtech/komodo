use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::doc;
use formatting::{Color, colored, muted};
use komodo_client::{
  api::write::*,
  entities::{
    Operation, ResourceTarget, update::Update, user::User,
    variable::Variable,
  },
};
use mogh_error::{AddStatusCode as _, AddStatusCodeError};
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  helpers::{
    status::conflict_on_duplicate,
    update::{add_update, make_update},
    validations::{validate_variable_name, validate_variable_value},
  },
  state::db_client,
  variables::{
    get_stored_variable, get_variable, open_variable,
    open_variable_or_redact, stored_is_secret, stored_variable_value,
  },
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateVariable {
  #[instrument(
    "CreateVariable",
    skip_all,
    fields(
      operator = user.id,
      variable = self.name,
      description = self.description,
      is_secret = self.is_secret,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateVariableResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can create Variables")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let CreateVariable {
      name,
      value,
      description,
      is_secret,
    } = self;

    validate_variable_name(&name)
      .status_code(StatusCode::BAD_REQUEST)?;
    validate_variable_value(&value)
      .status_code(StatusCode::BAD_REQUEST)?;

    let mut variable = Variable {
      value: stored_variable_value(&name, &value, is_secret)?,
      name,
      description,
      is_secret,
    };

    db_client()
      .variables
      .insert_one(&variable)
      .await
      .map_err(|e| {
        conflict_on_duplicate(e, || {
          format!("Variable '{}' already exists", variable.name)
        })
      })
      .context("Failed to create Variable on db")?;

    let mut update = make_update(
      ResourceTarget::system(),
      Operation::CreateVariable,
      user,
    );

    variable.value = log_value(&value, is_secret);
    update
      .push_simple_log("Create Variable", format!("{variable:#?}"));

    update.finalize();

    add_update(update).await?;

    Ok(get_variable(&variable.name).await?)
  }
}

impl Resolve<WriteArgs> for UpdateVariableValue {
  #[instrument(
    "UpdateVariableValue",
    skip_all,
    fields(
      operator = user.id,
      variable = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateVariableValueResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can update Variables")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let UpdateVariableValue { name, value } = self;

    validate_variable_name(&name)
      .status_code(StatusCode::BAD_REQUEST)?;
    validate_variable_value(&value)
      .status_code(StatusCode::BAD_REQUEST)?;

    let stored = get_stored_variable(&name).await?;
    // Secret also when only its stored value is encrypted
    // (open_variable).
    let mut variable = stored.clone();
    open_variable_or_redact(&mut variable);

    if value == variable.value {
      return Ok(variable);
    }

    let stored_value =
      stored_variable_value(&name, &value, variable.is_secret)?;
    // Guarded on 'is_secret' as stored, so a concurrent change of it
    // can't leave the value stored in the wrong form.
    let res = db_client()
      .variables
      .update_one(
        doc! { "name": &name, "is_secret": stored.is_secret },
        doc! { "$set": { "value": stored_value } },
      )
      .await
      .context("Failed to update variable value on db")?;
    if res.matched_count == 0 {
      return Err(
        anyhow!("Variable changed concurrently, try again")
          .status_code(StatusCode::CONFLICT),
      );
    }

    let mut update = make_update(
      ResourceTarget::system(),
      Operation::UpdateVariableValue,
      user,
    );

    // Mask secret values in the update log
    let (from, to) = (
      log_value(&variable.value, variable.is_secret),
      log_value(&value, variable.is_secret),
    );
    let log = format!(
      "{}: '{name}'\n{}: {}\n{}:   {}",
      muted("variable"),
      muted("from"),
      colored(from, Color::Red),
      muted("to"),
      colored(to, Color::Green),
    );

    update.push_simple_log("Update Variable Value", log);
    update.finalize();

    add_update(update).await?;

    Ok(get_variable(&name).await?)
  }
}

impl Resolve<WriteArgs> for UpdateVariableDescription {
  #[instrument(
    "UpdateVariableDescription",
    skip_all,
    fields(
      operator = user.id,
      variable = self.name,
      description = self.description,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateVariableDescriptionResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can update Variables")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    db_client()
      .variables
      .update_one(
        doc! { "name": &self.name },
        doc! { "$set": { "description": &self.description } },
      )
      .await
      .context("Failed to update variable description on db")?;

    Ok(get_variable(&self.name).await?)
  }
}

impl Resolve<WriteArgs> for UpdateVariableIsSecret {
  #[instrument(
    "UpdateVariableIsSecret",
    skip_all,
    fields(
      operator = user.id,
      variable = self.name,
      is_secret = self.is_secret,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateVariableIsSecretResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can update Variables")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let stored = get_stored_variable(&self.name).await?;
    // A variable whose stored value is encrypted is secret, whatever
    // its flag says (open_variable): made non secret here, its value
    // is decrypted and stored in plaintext, as for one flagged secret.
    if stored_is_secret(&stored) == self.is_secret {
      let mut variable = stored;
      open_variable_or_redact(&mut variable);
      return Ok(variable);
    }

    // The value is encrypted if and only if the variable is secret.
    let mut variable = stored.clone();
    open_variable(&mut variable).context(
      "The current value can't be decrypted. Set a new value first.",
    )?;
    let value = stored_variable_value(
      &self.name,
      &variable.value,
      self.is_secret,
    )?;
    let res = db_client()
      .variables
      .update_one(
        doc! {
          "name": &self.name,
          "is_secret": stored.is_secret,
          "value": &stored.value,
        },
        doc! { "$set": { "is_secret": self.is_secret, "value": value } },
      )
      .await
      .context("Failed to update Variable 'is_secret' on db")?;
    if res.matched_count == 0 {
      return Err(
        anyhow!("Variable changed concurrently, try again")
          .status_code(StatusCode::CONFLICT),
      );
    }

    add_update(is_secret_update(user, &self.name, self.is_secret))
      .await?;

    Ok(get_variable(&self.name).await?)
  }
}

/// The System Update of an UpdateVariableIsSecret which changed the
/// flag: the variable and the flag from / to, never the value.
/// Turning a secret off discloses the value to every user from then
/// on (GetVariable, ListVariables, the toml export), so it is
/// recorded like the Variable's create, value change and delete.
fn is_secret_update(
  user: &User,
  name: &str,
  is_secret: bool,
) -> Update {
  let mut update = make_update(
    ResourceTarget::system(),
    Operation::UpdateVariableIsSecret,
    user,
  );
  let log = format!(
    "{}: '{name}'\n{}: {}\n{}:   {}",
    muted("variable"),
    muted("secret from"),
    colored(!is_secret, Color::Red),
    muted("secret to"),
    colored(is_secret, Color::Green),
  );
  update.push_simple_log("Update Variable Is Secret", log);
  update.finalize();
  update
}

impl Resolve<WriteArgs> for DeleteVariable {
  #[instrument(
    "DeleteVariable",
    skip_all,
    fields(
      operator = user.id,
      variable = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteVariableResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only Admins can delete Variables")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let variable = get_variable(&self.name).await?;

    db_client()
      .variables
      .delete_one(doc! { "name": &self.name })
      .await
      .context("Failed to delete Variable on db")?;

    let mut update = make_update(
      ResourceTarget::system(),
      Operation::DeleteVariable,
      user,
    );

    let mut logged = variable.clone();
    logged.value = log_value(&logged.value, logged.is_secret);
    update.push_simple_log("Delete Variable", format!("{logged:#?}"));
    update.finalize();

    add_update(update).await?;

    Ok(variable)
  }
}

/// Secret values are masked in update logs.
fn log_value(value: &str, is_secret: bool) -> String {
  if is_secret {
    "#".repeat(value.chars().count())
  } else {
    value.to_string()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// K2-7: flipping `is_secret` is a System Update naming the
  /// variable and the flag from / to, without the value.
  #[test]
  fn is_secret_changes_are_recorded() {
    let admin = User {
      id: String::from("admin-id"),
      admin: true,
      ..Default::default()
    };
    for is_secret in [false, true] {
      let update = is_secret_update(&admin, "DB_PASSWORD", is_secret);
      assert_eq!(update.operation, Operation::UpdateVariableIsSecret);
      assert_eq!(update.target, ResourceTarget::system());
      assert_eq!(update.operator, "admin-id");
      assert!(update.success);
      assert!(update.end_ts.is_some());
      assert_eq!(update.logs.len(), 1);
      let log = &update.logs[0];
      assert_eq!(log.stage, "Update Variable Is Secret");
      assert!(log.stdout.contains("'DB_PASSWORD'"), "{}", log.stdout);
      let flags = if is_secret {
        ["false", "true"]
      } else {
        ["true", "false"]
      };
      let from = log.stdout.find(flags[0]).unwrap();
      let to = log.stdout.rfind(flags[1]).unwrap();
      assert!(from < to, "{}", log.stdout);
    }
  }
}
