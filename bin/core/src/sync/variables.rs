use std::collections::HashMap;

use anyhow::Context;
use database::encryption::REDACTED;
use formatting::{Color, bold, colored, muted};
use komodo_client::{
  api::write::*,
  entities::{
    sync::DiffData, update::Log, user::sync_user, variable::Variable,
  },
};
use mogh_resolver::Resolve;

use crate::{
  api::write::WriteArgs, helpers::mask::mask_variable_value,
  variables::list_variables,
};

use super::{execute::UpdatesLog, toml::TOML_PRETTY_OPTIONS};

pub fn variable_to_toml(
  variable: &Variable,
) -> anyhow::Result<String> {
  let inner = toml_pretty::to_string(variable, TOML_PRETTY_OPTIONS)
    .context("failed to serialize variable to toml")?;
  Ok(format!("[[variable]]\n{inner}"))
}

/// The pending view is stored on the sync and shown to anyone
/// who can read the sync. Never expose secret values there.
fn variable_to_masked_toml(
  variable: &Variable,
  mask: bool,
) -> anyhow::Result<String> {
  if !mask {
    return variable_to_toml(variable);
  }
  let mut variable = variable.clone();
  variable.value = mask_variable_value(&variable.value);
  variable_to_toml(&variable)
}

pub struct ToUpdateItem {
  pub variable: Variable,
  pub update_value: bool,
  pub update_description: bool,
  pub update_is_secret: bool,
}

pub async fn get_updates_for_view(
  variables: &[Variable],
  delete: bool,
) -> anyhow::Result<Vec<DiffData>> {
  let map = list_variables(None)
    .await?
    .into_iter()
    .map(|v| (v.name.clone(), v))
    .collect::<HashMap<_, _>>();

  let mut diffs = Vec::<DiffData>::new();

  if delete {
    for variable in map.values() {
      if !variables.iter().any(|v| v.name == variable.name) {
        diffs.push(DiffData::Delete {
          current: variable_to_masked_toml(
            variable,
            variable.is_secret,
          )?,
        });
      }
    }
  }

  for variable in variables {
    if let Some(diff) =
      diff_for_view(map.get(&variable.name), variable)?
    {
      diffs.push(diff);
    }
  }

  Ok(diffs)
}

/// A Variable value of [REDACTED] in a sync file, eg. from contents
/// masked for a user without Write on a Sync, carries no value:
/// an existing Variable keeps its current value,
/// and a new Variable is not created.
fn is_redacted(variable: &Variable) -> bool {
  variable.value == REDACTED
}

/// The declared variable, with a [REDACTED] value
/// replaced by the current value.
fn with_redacted_value_kept(
  mut variable: Variable,
  current: &Variable,
) -> Variable {
  if is_redacted(&variable) {
    variable.value.clone_from(&current.value);
  }
  variable
}

fn diff_for_view(
  current: Option<&Variable>,
  variable: &Variable,
) -> anyhow::Result<Option<DiffData>> {
  let Some(original) = current else {
    let proposed =
      variable_to_masked_toml(variable, variable.is_secret)?;
    let proposed = if is_redacted(variable) {
      format!(
        "# Not created: the value is the redacted placeholder.\n# Set the value to create the Variable.\n{proposed}"
      )
    } else {
      proposed
    };
    return Ok(Some(DiffData::Create {
      name: variable.name.clone(),
      proposed,
    }));
  };
  let variable = with_redacted_value_kept(variable.clone(), original);
  if original.value == variable.value
    && original.description == variable.description
    && original.is_secret == variable.is_secret
  {
    return Ok(None);
  }
  let mask = original.is_secret || variable.is_secret;
  let proposed = variable_to_masked_toml(&variable, mask)?;
  // Both masked values are the same placeholder.
  let proposed = if mask && original.value != variable.value {
    format!("# The (secret) value is updated.\n{proposed}")
  } else {
    proposed
  };
  Ok(Some(DiffData::Update {
    proposed,
    current: variable_to_masked_toml(original, mask)?,
  }))
}

pub async fn get_updates_for_execution(
  variables: Vec<Variable>,
  delete: bool,
) -> anyhow::Result<(Vec<Variable>, Vec<ToUpdateItem>, Vec<String>)> {
  let map = list_variables(None)
    .await?
    .into_iter()
    .map(|v| (v.name.clone(), v))
    .collect::<HashMap<_, _>>();

  let mut to_create = Vec::<Variable>::new();
  let mut to_update = Vec::<ToUpdateItem>::new();
  let mut to_delete = Vec::<String>::new();

  if delete {
    for variable in map.values() {
      if !variables.iter().any(|v| v.name == variable.name) {
        to_delete.push(variable.name.clone());
      }
    }
  }

  for variable in variables {
    match map.get(&variable.name) {
      Some(original) => {
        to_update.extend(update_for_execution(original, variable))
      }
      // One with a redacted value is skipped (and logged)
      // by run_updates.
      None => to_create.push(variable),
    }
  }

  Ok((to_create, to_update, to_delete))
}

fn update_for_execution(
  original: &Variable,
  variable: Variable,
) -> Option<ToUpdateItem> {
  let variable = with_redacted_value_kept(variable, original);
  let item = ToUpdateItem {
    update_value: original.value != variable.value,
    update_description: original.description != variable.description,
    update_is_secret: original.is_secret != variable.is_secret,
    variable,
  };
  (item.update_value
    || item.update_description
    || item.update_is_secret)
    .then_some(item)
}

/// Creates / updates the Variables. The deletes are a pass of their
/// own ([run_deletes]), held back with the others after a failure.
pub async fn run_updates(
  to_create: Vec<Variable>,
  to_update: Vec<ToUpdateItem>,
) -> UpdatesLog {
  if to_create.is_empty() && to_update.is_empty() {
    return UpdatesLog::default();
  }

  let mut failures = 0;
  let mut log = String::from("running updates on Variables");

  for variable in to_create {
    if is_redacted(&variable) {
      failures += 1;
      log.push_str(&format!(
        "\n{}: skipped creating variable '{}', its value is the redacted placeholder. Set the value to create it.",
        colored("ERROR", Color::Red),
        bold(&variable.name),
      ));
      continue;
    }
    if let Err(e) = (CreateVariable {
      name: variable.name.clone(),
      value: variable.value,
      description: variable.description,
      is_secret: variable.is_secret,
    })
    .resolve(&WriteArgs {
      user: sync_user().to_owned(),
      authenticated_at: None,
    })
    .await
    {
      failures += 1;
      log.push_str(&format!(
        "\n{}: failed to create variable '{}' | {:#}",
        colored("ERROR", Color::Red),
        bold(&variable.name),
        e.error
      ));
    } else {
      log.push_str(&format!(
        "\n{}: {} variable '{}'",
        muted("INFO"),
        colored("created", Color::Green),
        bold(&variable.name)
      ))
    };
  }

  for ToUpdateItem {
    variable,
    update_value,
    update_description,
    update_is_secret,
  } in to_update
  {
    // A variable turning secret gets the flag first, so its new value
    // is stored encrypted and masked in the value's Update log.
    // One turning non secret keeps the flag until after the value update.
    let secret_first = update_is_secret && variable.is_secret;
    let secret_failed = secret_first
      && !update_variable_is_secret(
        &variable.name,
        variable.is_secret,
        &mut log,
      )
      .await;
    if secret_failed {
      failures += 1;
    }
    if update_value && secret_failed {
      // Updating the value now would store and log it unmasked.
      log.push_str(&format!(
        "\n{}: skipped updating variable value for '{}', it could not be made secret",
        colored("ERROR", Color::Red),
        bold(&variable.name),
      ));
    } else if update_value {
      if let Err(e) = (UpdateVariableValue {
        name: variable.name.clone(),
        value: variable.value,
      })
      .resolve(&WriteArgs {
        user: sync_user().to_owned(),
        authenticated_at: None,
      })
      .await
      {
        failures += 1;
        log.push_str(&format!(
          "\n{}: failed to update variable value for '{}' | {:#}",
          colored("ERROR", Color::Red),
          bold(&variable.name),
          e.error
        ))
      } else {
        log.push_str(&format!(
          "\n{}: {} variable '{}' value",
          muted("INFO"),
          colored("updated", Color::Blue),
          bold(&variable.name)
        ))
      };
    }
    if update_description {
      if let Err(e) = (UpdateVariableDescription {
        name: variable.name.clone(),
        description: variable.description,
      })
      .resolve(&WriteArgs {
        user: sync_user().to_owned(),
        authenticated_at: None,
      })
      .await
      {
        failures += 1;
        log.push_str(&format!(
          "\n{}: failed to update variable description for '{}' | {:#}",
          colored("ERROR", Color::Red),
          bold(&variable.name),
          e.error
        ))
      } else {
        log.push_str(&format!(
          "\n{}: {} variable '{}' description",
          muted("INFO"),
          colored("updated", Color::Blue),
          bold(&variable.name)
        ))
      };
    }
    if update_is_secret
      && !secret_first
      && !update_variable_is_secret(
        &variable.name,
        variable.is_secret,
        &mut log,
      )
      .await
    {
      failures += 1;
    }
  }

  UpdatesLog::new("Update Variables", log, failures)
}

/// Deletes the Variables the files no longer declare: in the delete
/// pass of RunSync, after every create / update (none failed).
pub async fn run_deletes(to_delete: Vec<String>) -> Option<Log> {
  if to_delete.is_empty() {
    return None;
  }

  let mut has_error = false;
  let mut log = String::from("running deletes on Variables");

  for variable in to_delete {
    if let Err(e) = (DeleteVariable {
      name: variable.clone(),
    })
    .resolve(&WriteArgs {
      user: sync_user().to_owned(),
      authenticated_at: None,
    })
    .await
    {
      has_error = true;
      log.push_str(&format!(
        "\n{}: failed to delete variable '{}' | {:#}",
        colored("ERROR", Color::Red),
        bold(&variable),
        e.error
      ))
    } else {
      log.push_str(&format!(
        "\n{}: {} variable '{}'",
        muted("INFO"),
        colored("deleted", Color::Red),
        bold(&variable)
      ))
    }
  }

  let stage = "Delete Variables";
  Some(if has_error {
    Log::error(stage, log)
  } else {
    Log::simple(stage, log)
  })
}

/// Returns whether the update succeeded.
async fn update_variable_is_secret(
  name: &str,
  is_secret: bool,
  log: &mut String,
) -> bool {
  if let Err(e) = (UpdateVariableIsSecret {
    name: name.to_string(),
    is_secret,
  })
  .resolve(&WriteArgs {
    user: sync_user().to_owned(),
    authenticated_at: None,
  })
  .await
  {
    log.push_str(&format!(
      "\n{}: failed to update variable is secret for '{}' | {:#}",
      colored("ERROR", Color::Red),
      bold(name),
      e.error,
    ));
    false
  } else {
    log.push_str(&format!(
      "\n{}: {} variable '{}' is secret",
      muted("INFO"),
      colored("updated", Color::Blue),
      bold(name)
    ));
    true
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn variable(value: &str, is_secret: bool) -> Variable {
    Variable {
      name: String::from("VAR"),
      description: String::from("description"),
      value: value.to_string(),
      is_secret,
    }
  }

  #[test]
  fn redacted_value_keeps_the_current_value() {
    let current = variable("current", true);

    // No change but the placeholder: nothing to update.
    let declared = variable(REDACTED, true);
    assert!(
      update_for_execution(&current, declared.clone()).is_none()
    );
    assert!(
      diff_for_view(Some(&current), &declared).unwrap().is_none()
    );

    // Other changes still apply, the value kept.
    let declared = Variable {
      description: String::from("new"),
      is_secret: false,
      ..variable(REDACTED, true)
    };
    let item =
      update_for_execution(&current, declared.clone()).unwrap();
    assert!(!item.update_value);
    assert!(item.update_description);
    assert!(item.update_is_secret);
    assert_eq!(item.variable.value, "current");
    let Some(DiffData::Update { proposed, .. }) =
      diff_for_view(Some(&current), &declared).unwrap()
    else {
      panic!("expected an update");
    };
    assert!(proposed.contains("description = \"new\""), "{proposed}");
    assert!(!proposed.contains("current"), "{proposed}");

    // A non secret variable keeps its value the same way.
    let current = variable("current", false);
    assert!(
      update_for_execution(&current, variable(REDACTED, false))
        .is_none()
    );

    // A new value is updated.
    let item =
      update_for_execution(&current, variable("new", false)).unwrap();
    assert!(item.update_value);
    assert_eq!(item.variable.value, "new");
  }

  #[test]
  fn redacted_value_is_not_created() {
    let Some(DiffData::Create { proposed, .. }) =
      diff_for_view(None, &variable(REDACTED, true)).unwrap()
    else {
      panic!("expected a create");
    };
    assert!(proposed.starts_with("# Not created"), "{proposed}");
    let Some(DiffData::Create { proposed, .. }) =
      diff_for_view(None, &variable("value", false)).unwrap()
    else {
      panic!("expected a create");
    };
    assert!(proposed.starts_with("[[variable]]"), "{proposed}");
  }

  #[test]
  fn view_masks_secret_values_without_length() {
    let masked = format!("value = \"{REDACTED}\"");
    let current =
      variable("a-forty-character-long-secret-value-0001", true);
    let Some(DiffData::Update { proposed, current }) =
      diff_for_view(Some(&current), &variable("short", true))
        .unwrap()
    else {
      panic!("expected an update");
    };
    for toml in [&proposed, &current] {
      assert!(toml.contains(&masked), "{toml}");
      assert!(!toml.contains("#####################"), "{toml}");
      assert!(!toml.contains("secret-value"), "{toml}");
      assert!(!toml.contains("short"), "{toml}");
    }
    // The change is shown, the values being the same placeholder.
    assert!(proposed.starts_with("# The (secret) value is updated."));
    assert!(current.starts_with("[[variable]]"), "{current}");

    // Only the description changes: no value update noted.
    let declared = Variable {
      description: String::from("new"),
      ..variable("same", true)
    };
    let Some(DiffData::Update { proposed, .. }) =
      diff_for_view(Some(&variable("same", true)), &declared)
        .unwrap()
    else {
      panic!("expected an update");
    };
    assert!(proposed.starts_with("[[variable]]"), "{proposed}");
    assert!(proposed.contains(&masked), "{proposed}");
  }

  #[tokio::test]
  async fn run_updates_skips_creating_a_redacted_value() {
    // Skipped before any request is made, a failure which holds
    // the run's deletes back.
    let UpdatesLog { log, failures } =
      run_updates(vec![variable(REDACTED, true)], Vec::new()).await;
    let log = log.unwrap();
    assert_eq!(failures, 1);
    assert!(!log.success);
    assert!(
      log.stdout.contains("skipped creating")
        || log.stderr.contains("skipped creating"),
      "{log:?}"
    );
  }
}
