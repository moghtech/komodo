use std::{
  collections::HashSet,
  path::{Path, PathBuf},
  sync::OnceLock,
};

use anyhow::{Context as _, anyhow};
use command::{CommandOptions, run_komodo_standard_command};
use database::{
  bson::doc,
  mungos::{
    by_id::{find_one_by_id, update_one_by_id},
    mongodb::bson::to_document,
  },
};
use interpolate::Interpolator;
use komodo_client::{
  api::execute::{
    BatchExecutionResponse, BatchRunAction, CancelAction, RunAction,
  },
  entities::{
    FileFormat, JsonObject, Operation, ResourceTarget,
    action::Action,
    alert::{Alert, AlertData, SeverityLevel},
    config::core::CoreConfig,
    komodo_timestamp,
    permission::PermissionLevel,
    random_string,
    update::{Update, UpdateStatus},
  },
  parsers::{QUOTE_PATTERN, parse_key_value_list},
};
use mogh_config::merge_objects;
use mogh_resolver::Resolve;
use tokio::fs;
use tokio_util::sync::CancellationToken;

use crate::{
  alert::send_alerts,
  api::execute::ExecuteRequest,
  auth::action_key::ActionCredential,
  config::core_config,
  helpers::{
    query::{VariablesAndSecrets, get_variables_and_secrets},
    status::{NotFoundContext as _, request_object_id},
    update::update_update,
  },
  permission::get_check_permissions,
  resource::refresh_action_state_cache,
  state::{action_cancel_cache, action_states, db_client},
};

use super::ExecuteArgs;

impl super::BatchExecute for BatchRunAction {
  type Resource = Action;
  fn single_request(&self, action: String) -> ExecuteRequest {
    ExecuteRequest::RunAction(RunAction {
      action,
      args: Default::default(),
    })
  }
}

impl Resolve<ExecuteArgs> for BatchRunAction {
  #[instrument(
    "BatchRunAction",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      pattern = self.pattern,
      tags = self.tags.join(","),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs { user, task_id, .. }: &ExecuteArgs,
  ) -> mogh_error::Result<BatchExecutionResponse> {
    Ok(
      super::batch_execute(&self, &self.pattern, &self.tags, user)
        .await?,
    )
  }
}

impl Resolve<ExecuteArgs> for RunAction {
  #[instrument(
    "RunAction",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      action = self.action,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> mogh_error::Result<Update> {
    let mut action = get_check_permissions::<Action>(
      &self.action,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    // get the action state for the action (or insert default).
    let action_state = action_states()
      .action
      .get_or_insert_default(&action.id)
      .await;

    // This will set action state back to default when dropped.
    // Will also check to ensure action not already busy before updating.
    let action_guard = action_state.update_custom(
      |state| state.running += 1,
      |state| state.running -= 1,
      false,
    )?;

    let mut update = update.clone();

    update_update(update.clone()).await?;

    let mut default_args = parse_action_arguments(
      &action.config.arguments,
      action.config.arguments_format,
    )
    .context("Failed to parse default Action arguments")?;

    // Authenticates the script as the Action user, only held in
    // memory until dropped after the run (see [ActionCredential]).
    let credential = ActionCredential::issue();
    let (key, secret) = (credential.key(), credential.secret());

    let res = async {
      let contents = &mut action.config.file_contents;

      // Interpolate the args values and the user script separately,
      // before the args are serialized. Interpolating the serialized
      // JSON as text would let a value containing quotes, backslashes
      // or newlines break the generated script.
      //
      // Only the Action's own arguments are interpolated, which its
      // Write holders configure along with the script (see [run_args]).
      let replacers = interpolate(
        &mut default_args,
        contents,
        &mut update,
        key.to_string(),
        secret.to_string(),
      )
      .await?
      .into_iter()
      .collect::<Vec<_>>();

      let args = run_args(default_args, self.args)?;
      let args = serde_json::to_string(&args)
        .context("Failed to serialize action run arguments")?;

      // Wrap the file contents in the execution context.
      *contents = full_contents(contents, &args, key, secret);

      let file = format!("{}.ts", random_string(10));
      let path = core_config().action_directory.join(&file);

      mogh_secret_file::write_async(&path, contents)
        .await
        .with_context(|| {
          format!("Failed to write action file to {path:?}")
        })?;

      let CoreConfig { ssl_enabled, .. } = core_config();

      let https_cert_flag = if *ssl_enabled {
        " --unsafely-ignore-certificate-errors=localhost"
      } else {
        ""
      };

      let reload = if action.config.reload_deno_deps {
        " --reload"
      } else {
        ""
      };

      let cancel = CancellationToken::new();

      action_cancel_cache()
        .insert(update.id.clone(), cancel.clone())
        .await;

      let mut res = run_komodo_standard_command(
        // Keep this stage name as is, the UI will find the latest update log by matching the stage name
        "Execute Action",
        format!(
          "deno run --allow-all{https_cert_flag}{reload} {}",
          path.display()
        ),
        CommandOptions::default().cancel(cancel),
      )
      .await;

      // The script can print its api key and secret to either stream.
      let mask = |output: &str| {
        command::replace_secrets(output, &replacers)
          .replace(secret, "<ACTION_API_SECRET>")
          .replace(key, "<ACTION_API_KEY>")
      };
      res.stdout = mask(&res.stdout);
      res.stderr = mask(&res.stderr);

      cleanup_run(file + ".js", &path).await;

      update.logs.push(res);
      update.finalize();

      mogh_error::Ok(())
    }
    .await;

    // The run is over: its credential no longer authenticates.
    drop(credential);

    action_cancel_cache().remove(&update.id).await;

    // Drop action guard before updating
    // clients to requery action state
    drop(action_guard);

    res?;

    // Need to manually update the update before cache refresh,
    // and before broadcast with update_update.
    // The Err case of to_document should be unreachable,
    // but will fail to update cache in that case.
    if let Ok(update_doc) = to_document(&update) {
      let _ = update_one_by_id(
        &db_client().updates,
        &update.id,
        database::mungos::update::Update::Set(update_doc),
        None,
      )
      .await;
      refresh_action_state_cache().await;
    }

    update_update(update.clone()).await?;

    if !update.success && action.config.failure_alert {
      let target = update.target.clone();
      tokio::spawn(async move {
        let alert = Alert {
          id: Default::default(),
          target,
          ts: komodo_timestamp(),
          resolved_ts: Some(komodo_timestamp()),
          resolved: true,
          level: SeverityLevel::Warning,
          data: AlertData::ActionFailed {
            id: action.id,
            name: action.name,
          },
        };
        send_alerts(&[alert]).await
      });
    }

    Ok(update)
  }
}

/// The `ARGS` of a run: the Action's arguments, already interpolated,
/// with the request args merged over them as they were sent.
///
/// The request args come from whoever can run the Action (Execute
/// on it), and for a webhook from the git provider's payload, where
/// anyone with a pushed commit message or file path controls them.
/// They are never interpolated: a `[[SECRET]]` in them would reach
/// the script as the secret's value, which the script may pass on
/// to places the logs' masking doesn't cover.
fn run_args(
  interpolated_default_args: JsonObject,
  request_args: Option<JsonObject>,
) -> anyhow::Result<JsonObject> {
  merge_objects(
    interpolated_default_args,
    request_args.unwrap_or_default(),
    true,
    true,
  )
  .context("Failed to merge request args with default args")
}

/// Interpolates the Action's own arguments (not the request args,
/// see [run_args]) and its script.
#[instrument(
  "Interpolate",
  skip(default_args, contents, update, secret)
)]
async fn interpolate(
  default_args: &mut JsonObject,
  contents: &mut String,
  update: &mut Update,
  key: String,
  secret: String,
) -> mogh_error::Result<HashSet<(String, String)>> {
  let VariablesAndSecrets {
    variables,
    mut secrets,
  } = get_variables_and_secrets().await?;

  secrets.insert(String::from("ACTION_API_KEY"), key);
  secrets.insert(String::from("ACTION_API_SECRET"), secret);

  let mut interpolator =
    Interpolator::new(Some(&variables), &secrets);

  interpolate_json_object(&mut interpolator, default_args)?;

  interpolator
    .interpolate_string(contents)?
    .push_logs(&mut update.logs);

  Ok(interpolator.secret_replacers)
}

/// Interpolates variables / secrets into every string
/// nested anywhere in the object, leaving the structure intact.
fn interpolate_json_object(
  interpolator: &mut Interpolator,
  object: &mut JsonObject,
) -> anyhow::Result<()> {
  for value in object.values_mut() {
    interpolate_json_value(interpolator, value)?;
  }
  Ok(())
}

fn interpolate_json_value(
  interpolator: &mut Interpolator,
  value: &mut serde_json::Value,
) -> anyhow::Result<()> {
  match value {
    serde_json::Value::String(string) => {
      interpolator.interpolate_string(string)?;
    }
    serde_json::Value::Array(array) => {
      for value in array {
        interpolate_json_value(interpolator, value)?;
      }
    }
    serde_json::Value::Object(object) => {
      interpolate_json_object(interpolator, object)?;
    }
    _ => {}
  }
  Ok(())
}

fn full_contents(
  contents: &str,
  // Pre-serialized to JSON string.
  args: &str,
  key: &str,
  secret: &str,
) -> String {
  let CoreConfig {
    port, ssl_enabled, ..
  } = core_config();
  let protocol = if *ssl_enabled { "https" } else { "http" };
  let base_url = format!("{protocol}://localhost:{port}");
  format!(
    "import {{ KomodoClient, Types }} from '{base_url}/client/lib.js';
import * as __YAML__ from 'jsr:@std/yaml';
import * as __TOML__ from 'jsr:@std/toml';

const YAML = {{
  stringify: __YAML__.stringify,
  parse: __YAML__.parse,
  parseAll: __YAML__.parseAll,
  parseDockerCompose: __YAML__.parse,
}}

const TOML = {{
  stringify: __TOML__.stringify,
  parse: __TOML__.parse,
  parseResourceToml: __TOML__.parse,
  parseCargoToml: __TOML__.parse,
}}

const ARGS = {args};

const komodo = KomodoClient('{base_url}', {{
  type: 'api-key',
  params: {{ key: '{key}', secret: '{secret}' }}
}});

async function main() {{
{contents}

console.log('🦎 Action completed successfully 🦎');
}}

main()
.catch(error => {{
  console.error('🚨 Action exited early with errors 🚨')
  if (error.status !== undefined && error.result !== undefined) {{
    console.error('Status:', error.status);
    console.error(JSON.stringify(error.result, null, 2));
  }} else {{
    console.error(error);
  }}
  Deno.exit(1)
}});"
  )
}

/// Cleans up file at given path.
/// ALSO if $DENO_DIR is set,
/// will clean up the generated file matching "file"
#[instrument("CleanupRun")]
async fn cleanup_run(file: String, path: &Path) {
  if let Err(e) = fs::remove_file(path).await {
    warn!(
      "Failed to delete action file after action execution | {e:#}"
    );
  }
  // If $DENO_DIR is set (will be in container),
  // will clean up the generated file matching "file" (NOT under path)
  let Some(deno_dir) = deno_dir() else {
    return;
  };
  delete_file(deno_dir.join("gen/file"), file).await;
}

fn deno_dir() -> Option<&'static Path> {
  static DENO_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
  DENO_DIR
    .get_or_init(|| {
      let deno_dir = std::env::var("DENO_DIR").ok()?;
      Some(PathBuf::from(&deno_dir))
    })
    .as_deref()
}

/// file is just the terminating file path,
/// it may be nested multiple folder under path,
/// this will find the nested file and delete it.
/// Assumes the file is only there once.
fn delete_file(
  dir: PathBuf,
  file: String,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
{
  Box::pin(async move {
    let Ok(mut dir) = fs::read_dir(dir).await else {
      return false;
    };
    // Collect the nested folders for recursing
    // only after checking all the files in directory.
    let mut folders = Vec::<PathBuf>::new();

    while let Ok(Some(entry)) = dir.next_entry().await {
      let Ok(meta) = entry.metadata().await else {
        continue;
      };
      if meta.is_file() {
        let Ok(name) = entry.file_name().into_string() else {
          continue;
        };
        if name == file {
          if let Err(e) = fs::remove_file(entry.path()).await {
            warn!(
              "Failed to clean up generated file after action execution | {e:#}"
            );
          };
          return true;
        }
      } else {
        folders.push(entry.path());
      }
    }

    if folders.len() == 1 {
      // unwrap ok, folders definitely is not empty
      let folder = folders.pop().unwrap();
      delete_file(folder, file).await
    } else {
      // Check folders with file.clone
      for folder in folders {
        if delete_file(folder, file.clone()).await {
          return true;
        }
      }
      false
    }
  })
}

fn parse_action_arguments(
  args: &str,
  format: FileFormat,
) -> anyhow::Result<JsonObject> {
  match format {
    FileFormat::KeyValue => {
      let args = parse_key_value_list(args)
        .context("Failed to parse args as key value list")?
        .into_iter()
        .map(|(k, v)| {
          (
            k,
            serde_json::Value::String(
              strip_wrapping_quotes(&v).to_string(),
            ),
          )
        })
        .collect();
      Ok(args)
    }
    FileFormat::Toml => toml::from_str(args)
      .context("Failed to parse Toml to Action args"),
    FileFormat::Yaml => serde_yaml_ng::from_str(args)
      .context("Failed to parse Yaml to action args"),
    FileFormat::Json => serde_json::from_str(args)
      .context("Failed to parse Json to action args"),
  }
}

/// [parse_key_value_list] keeps the quotes wrapping a value,
/// as env files are written back out verbatim. Action args become
/// JSON strings, so `KEY = "value"` should give `value`,
/// not a string with literal quotes in it.
fn strip_wrapping_quotes(value: &str) -> &str {
  let mut chars = value.chars();
  match (chars.next(), chars.next_back()) {
    (Some(first), Some(last))
      if first == last && QUOTE_PATTERN.contains(&first) =>
    {
      &value[1..value.len() - 1]
    }
    _ => value,
  }
}

/// Checks the Update a CancelAction names exists before any Update
/// is created: an `update_id` which is no ObjectId is `400`, one
/// matching no Update `404`. The rest is left to the execution,
/// which checks this again (it may run without `/execute`, eg. in
/// a Procedure).
pub async fn validate_cancel_action(
  request: &ExecuteRequest,
) -> anyhow::Result<()> {
  if let ExecuteRequest::CancelAction(req) = request
    && let Some(update_id) = &req.update_id
    && !update_id.is_empty()
  {
    request_object_id(update_id)?;
    find_one_by_id(&db_client().updates, update_id)
      .await
      .context("Failed to query to db")?
      .not_found_context("No update found with given id")?;
  }
  Ok(())
}

impl Resolve<ExecuteArgs> for CancelAction {
  #[instrument(
    "CancelAction",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      action = self.action,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let action = get_check_permissions::<Action>(
      &self.action,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    let update_id = if let Some(update_id) = self.update_id
      && !update_id.is_empty()
    {
      // Ensure the update belongs to the permission-checked Action
      // before cancelling it.
      let run = find_one_by_id(&db_client().updates, &update_id)
        .await?
        .context("No update found with given id")?;
      if run.target != ResourceTarget::Action(action.id.clone()) {
        return Err(
          anyhow!("Update does not belong to the given Action")
            .into(),
        );
      }
      // The cancel cache is keyed by the stored (lowercase hex) id.
      run.id
    } else {
      db_client()
        .updates
        .find_one(doc! {
          "target.type": "Action",
          "target.id": &action.id,
          "operation": Operation::RunAction.as_ref(),
          "status": UpdateStatus::InProgress.as_ref(),
        })
        .await?
        .context("No active run to cancel found")?
        .id
    };

    action_cancel_cache()
      .get(&update_id)
      .await
      .context("Action run cancel token not found")?
      .cancel();

    let mut update = update.clone();
    update.push_simple_log(
      "Cancel Triggered",
      "The action cancel has been triggered.",
    );
    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use super::*;

  #[test]
  fn strips_only_matching_wrapping_quotes() {
    assert_eq!(strip_wrapping_quotes("\"value\""), "value");
    assert_eq!(strip_wrapping_quotes("'value'"), "value");
    assert_eq!(strip_wrapping_quotes("value"), "value");
    assert_eq!(strip_wrapping_quotes("\"\""), "");
    // Inner quotes are kept
    assert_eq!(strip_wrapping_quotes("\"say \"hi\"\""), "say \"hi\"");
    // Mismatched / lone quotes are left alone
    assert_eq!(strip_wrapping_quotes("\"value'"), "\"value'");
    assert_eq!(strip_wrapping_quotes("\""), "\"");
    assert_eq!(strip_wrapping_quotes(""), "");
  }

  #[test]
  fn key_value_args_drop_wrapping_quotes() {
    let args = parse_action_arguments(
      "VERSION = \"[[KOMODO_VERSION]]\"\nNAME = 'single'\nPLAIN = plain",
      FileFormat::KeyValue,
    )
    .unwrap();
    assert_eq!(args["VERSION"], "[[KOMODO_VERSION]]");
    assert_eq!(args["NAME"], "single");
    assert_eq!(args["PLAIN"], "plain");
  }

  #[test]
  fn interpolated_args_stay_valid_json() {
    // Values with characters that would break the generated
    // script if interpolated into the serialized JSON as text.
    let variables = HashMap::from([(
      String::from("KOMODO_VERSION"),
      String::from("\"2.4.0-dev-13\"\\\n"),
    )]);
    let secrets = HashMap::from([(
      String::from("TOKEN"),
      String::from("s3cret"),
    )]);
    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);

    let mut args = parse_action_arguments(
      r#"{
        "VERSION": "[[KOMODO_VERSION]]",
        "count": 2,
        "nested": { "list": ["[[KOMODO_VERSION]]", "[[TOKEN]]"] }
      }"#,
      FileFormat::Json,
    )
    .unwrap();

    interpolate_json_object(&mut interpolator, &mut args).unwrap();

    let serialized = serde_json::to_string(&args).unwrap();
    assert!(serialized.contains("\\\"2.4.0-dev-13\\\""));

    let parsed: JsonObject =
      serde_json::from_str(&serialized).unwrap();
    assert_eq!(parsed["VERSION"], "\"2.4.0-dev-13\"\\\n");
    assert_eq!(parsed["count"], 2);
    assert_eq!(
      parsed["nested"]["list"],
      serde_json::json!(["\"2.4.0-dev-13\"\\\n", "s3cret"])
    );
    assert!(
      interpolator
        .secret_replacers
        .contains(&(String::from("s3cret"), String::from("TOKEN")))
    );
  }

  #[test]
  fn request_args_are_not_interpolated() {
    let variables = HashMap::new();
    let secrets = HashMap::from([(
      String::from("TOKEN"),
      String::from("s3cret"),
    )]);
    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);

    let mut default_args = parse_action_arguments(
      r#"{ "configured": "[[TOKEN]]", "overridden": "[[TOKEN]]" }"#,
      FileFormat::Json,
    )
    .unwrap();
    interpolate_json_object(&mut interpolator, &mut default_args)
      .unwrap();

    // Eg. a webhook payload with a commit message naming a secret.
    let request_args = serde_json::json!({
      "overridden": "[[TOKEN]]",
      "WEBHOOK_BODY": {
        "head_commit": { "message": "fix: [[TOKEN]]" }
      }
    });
    let serde_json::Value::Object(request_args) = request_args else {
      unreachable!()
    };

    let args = run_args(default_args, Some(request_args)).unwrap();
    // The Action's own argument is interpolated.
    assert_eq!(args["configured"], "s3cret");
    // The request args reach the script exactly as sent.
    assert_eq!(args["overridden"], "[[TOKEN]]");
    assert_eq!(
      args["WEBHOOK_BODY"]["head_commit"]["message"],
      "fix: [[TOKEN]]"
    );
  }
}
