use std::collections::HashMap;

use anyhow::Context;
use database::encryption::{
  Classified, REDACTED, classify, is_sealed,
};
use formatting::{Color, bold, colored, muted};
use komodo_client::{
  api::write::*,
  entities::{
    sync::DiffData, update::Log, user::sync_user, variable::Variable,
  },
};
use mogh_resolver::Resolve;

use crate::{
  api::write::WriteArgs,
  encryption::{self, VARIABLE_VALUE},
  helpers::mask::mask_variable_value,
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

/// A sync file holds the value of a secret Variable encrypted as a
/// Commit with `encrypt_secret_variables` writes it: sealed under
/// Core's key for the Variable of its name, as Core stores it. Opened
/// here, so it is compared and written like a plaintext value. Err:
/// it can't be decrypted (eg. sealed with a key Core no longer has).
fn open_declared(mut variable: Variable) -> anyhow::Result<Variable> {
  if is_sealed(&variable.value) {
    variable.value =
      encryption::open(&variable.value, VARIABLE_VALUE, &variable.name)
        .with_context(|| {
          format!(
            "The value of Variable '{}' in the sync file can't be decrypted: it may be encrypted with a key Core doesn't have, or for another Variable. Commit the Sync again, or set the value in plaintext.",
            variable.name
          )
        })?
        .to_string();
    variable.is_secret = true;
  }
  Ok(variable)
}

/// `commit_encrypted`: for a managed Sync, whether a Commit writes the
/// secret values encrypted. A value which matches, but isn't written
/// as a Commit would write it ([written_as_committed]), is then a
/// change too, which the Commit makes.
pub async fn get_updates_for_view(
  variables: &[Variable],
  delete: bool,
  commit_encrypted: Option<bool>,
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

  for declared in variables {
    let variable = open_declared(declared.clone())?;
    let current = map.get(&variable.name);
    if let Some(diff) = diff_for_view(current, &variable)? {
      diffs.push(diff);
    } else if let Some(encrypt) = commit_encrypted
      && let Some(current) = current
      && !is_redacted(declared)
      && !written_as_committed(
        &declared.value,
        encrypt && current.is_secret,
      )
    {
      let masked = variable_to_masked_toml(&variable, true)?;
      diffs.push(DiffData::Update {
        proposed: format!(
          "# The (secret) value is committed {}.\n{masked}",
          if encrypt { "encrypted" } else { "in plaintext" },
        ),
        current: masked,
      });
    }
  }

  Ok(diffs)
}

/// Whether a value in a sync file is written as a Commit writes it:
/// `encrypted` under Core's current key (eg. not the previous one,
/// after a rotation), or in plaintext. Not the exact text: Core seals a
/// value again whenever it is written, also by a run of the Sync.
fn written_as_committed(value: &str, encrypted: bool) -> bool {
  if encrypted {
    classify(value)
      == Classified::Sealed(encryption::keys().current_id())
  } else {
    !is_sealed(value)
  }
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
    let variable = open_declared(variable)?;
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
  use crate::resource::toml_export::export_variable;

  fn variable(value: &str, is_secret: bool) -> Variable {
    Variable {
      name: String::from("VAR"),
      description: String::from("description"),
      value: value.to_string(),
      is_secret,
    }
  }

  /// A value exported encrypted reads back in a Sync as the
  /// plaintext of a secret Variable, and only for the Variable of the
  /// name it was sealed for.
  #[test]
  fn encrypted_export_round_trips() {
    encryption::init_test_keys();
    let stored = Variable {
      value: encryption::seal("hunter2", VARIABLE_VALUE, "VAR")
        .unwrap(),
      ..variable("", true)
    };

    // Exported as stored to admins, masked otherwise, or opened.
    let exported = export_variable(stored.clone(), false, true);
    assert_eq!(exported.value, stored.value);
    let masked = export_variable(stored.clone(), true, true);
    assert_eq!(masked.value, mask_variable_value("hunter2"));
    let plain = export_variable(stored.clone(), false, false);
    assert_eq!(plain.value, "hunter2");
    // A non secret Variable is exported as it is.
    let public =
      export_variable(variable("value", false), false, true);
    assert_eq!(public.value, "value");

    // The Sync opens it, also when the file drops the secret flag.
    let declared = open_declared(Variable {
      is_secret: false,
      ..exported.clone()
    })
    .unwrap();
    assert_eq!(declared.value, "hunter2");
    assert!(declared.is_secret);
    // A plaintext value is read as it is.
    assert_eq!(open_declared(plain).unwrap().value, "hunter2");
    // Sealed for another Variable: refused, never written.
    let moved = Variable {
      name: String::from("OTHER"),
      ..exported
    };
    let e = open_declared(moved).unwrap_err().to_string();
    assert!(e.contains("Variable 'OTHER'"), "{e}");
  }

  /// A managed Sync compares how a value is written by the key it is
  /// sealed under, not the text, which changes whenever Core writes it.
  #[test]
  fn written_as_committed_by_key() {
    encryption::init_test_keys();
    let sealed =
      || encryption::seal("hunter2", VARIABLE_VALUE, "VAR").unwrap();
    assert_ne!(sealed(), sealed());
    assert!(written_as_committed(&sealed(), true));
    assert!(!written_as_committed("hunter2", true));
    assert!(written_as_committed("hunter2", false));
    assert!(!written_as_committed(&sealed(), false));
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
