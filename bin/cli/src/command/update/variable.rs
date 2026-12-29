use anyhow::{Context, anyhow};
use colored::Colorize;
use komodo_client::{
  api::{
    read::GetVariable,
    write::{
      CreateVariable, UpdateVariableIsSecret, UpdateVariableValue,
    },
  },
  entities::config::empty_or_redacted,
  error_status,
};

pub async fn update(
  name: &str,
  value: &str,
  secret: Option<bool>,
  yes: bool,
) -> anyhow::Result<()> {
  println!("\n{}: Update Variable\n", "Mode".dimmed());
  println!(" - {}:  {name}", "Name".dimmed());

  let client = crate::command::komodo_client().await?;

  // Only a variable which doesn't exist is created:
  // any other failure to get it fails the update.
  let existing_is_secret = match client
    .read(GetVariable {
      name: name.to_string(),
    })
    .await
  {
    Ok(existing) => Some(existing.is_secret),
    Err(e) if error_status(&e) == Some(404) => None,
    Err(e) => return Err(e.context("Failed to get the variable")),
  };
  let is_secret = secret.or(existing_is_secret).unwrap_or_default();

  // `-` (or leaving the value out) reads it from stdin. The value of
  // a secret variable given on the command line is refused: the
  // process list and shell history show it.
  let value = if value == "-" {
    crate::secret::read_stdin("value", is_secret)?
  } else if is_secret {
    return Err(anyhow!(
      "km doesn't take the value of a secret variable on the command line, \
      where the process list and the shell history show it. Leave the value out \
      (or pass `-`) to type it (hidden) or pipe it in"
    ));
  } else {
    value.to_string()
  };

  if is_secret {
    println!(
      " - {}: {}",
      "Value".dimmed(),
      empty_or_redacted(&value)
    );
  } else {
    println!(" - {}: {value}", "Value".dimmed());
  }
  match existing_is_secret {
    Some(was) if was != is_secret => {
      println!(" - {}: {is_secret} (was {was})", "Is Secret".dimmed())
    }
    _ => println!(" - {}: {is_secret}", "Is Secret".dimmed()),
  }
  if existing_is_secret.is_none() {
    println!(" - {}", "Creates the variable".dimmed());
  }

  crate::command::wait_for_enter("update variable", yes)?;

  for write in plan_writes(existing_is_secret, secret) {
    match write {
      VariableWrite::Create { is_secret } => {
        client
          .write(CreateVariable {
            name: name.to_string(),
            value: value.clone(),
            is_secret,
            description: Default::default(),
          })
          .await
          .context("Failed to create variable")?;
        info!("Variable created ✅");
      }
      VariableWrite::Value => {
        client
          .write(UpdateVariableValue {
            name: name.to_string(),
            value: value.clone(),
          })
          .await
          .context("Failed to update variable 'value'")?;
        info!("Variable 'value' updated ✅");
      }
      VariableWrite::IsSecret(is_secret) => {
        client
          .write(UpdateVariableIsSecret {
            name: name.to_string(),
            is_secret,
          })
          .await
          .context("Failed to update variable 'is_secret'")?;
        info!("Variable 'is_secret' updated to {is_secret} ✅");
      }
    }
  }

  Ok(())
}

/// A request setting a Variable.
#[derive(Debug, PartialEq)]
enum VariableWrite {
  Create { is_secret: bool },
  Value,
  IsSecret(bool),
}

/// The requests which set a variable, in the order to send them.
/// `existing_is_secret`: whether the variable is secret, `None` when
/// it doesn't exist. `secret`: the `--secret` given.
///
/// The value is always written while the variable is secret when it
/// is, or is to be, secret. Core stores and logs a value according to
/// the secrecy of the variable at the time: a variable made secret
/// with its new value written first would keep that value unencrypted
/// in the Update log (and every backup of it), and one made plain
/// first would log its old secret value.
fn plan_writes(
  existing_is_secret: Option<bool>,
  secret: Option<bool>,
) -> Vec<VariableWrite> {
  let Some(was_secret) = existing_is_secret else {
    // One request, which stores the value as it should be.
    return vec![VariableWrite::Create {
      is_secret: secret.unwrap_or_default(),
    }];
  };
  match secret {
    Some(true) if !was_secret => {
      vec![VariableWrite::IsSecret(true), VariableWrite::Value]
    }
    Some(false) if was_secret => {
      vec![VariableWrite::Value, VariableWrite::IsSecret(false)]
    }
    _ => vec![VariableWrite::Value],
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn values_are_written_while_secret() {
    use VariableWrite::*;
    // Made secret: the flag first.
    assert_eq!(
      plan_writes(Some(false), Some(true)),
      [IsSecret(true), Value]
    );
    // Made plain: the value while it is still secret.
    assert_eq!(
      plan_writes(Some(true), Some(false)),
      [Value, IsSecret(false)]
    );
    assert_eq!(plan_writes(Some(true), Some(true)), [Value]);
    assert_eq!(plan_writes(Some(true), None), [Value]);
    assert_eq!(plan_writes(Some(false), None), [Value]);
    // Created with its secrecy in one request.
    assert_eq!(
      plan_writes(None, Some(true)),
      [Create { is_secret: true }]
    );
    assert_eq!(
      plan_writes(None, None),
      [Create { is_secret: false }]
    );
  }
}
