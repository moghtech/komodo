use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::doc;
use formatting::{Color, colored, muted};
use komodo_client::{
  api::write::*,
  entities::{Operation, ResourceTarget, variable::Variable},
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
    open_variable_or_redact, stored_variable_value,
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

    let variable = get_variable(&name).await?;

    if value == variable.value {
      return Ok(variable);
    }

    let stored_value =
      stored_variable_value(&name, &value, variable.is_secret)?;
    // Guarded on 'is_secret', so a concurrent change of it
    // can't leave the value stored in the wrong form.
    let res = db_client()
      .variables
      .update_one(
        doc! { "name": &name, "is_secret": variable.is_secret },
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
    if stored.is_secret == self.is_secret {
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

    Ok(get_variable(&self.name).await?)
  }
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
