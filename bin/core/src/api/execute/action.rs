use std::{
  collections::{HashMap, HashSet},
  net::IpAddr,
  path::{Path, PathBuf},
  sync::OnceLock,
  time::Duration,
};

use anyhow::{Context as _, anyhow};
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization,
};
use database::bson::doc;
use interpolate::Interpolator;
use komodo_client::{
  api::execute::{
    BatchExecutionResponse, BatchRunAction, CancelAction, Execution,
    RunAction,
  },
  entities::{
    FileFormat, JsonObject, Operation, ResourceTarget,
    ResourceTargetVariant,
    action::Action,
    alert::{Alert, AlertData, SeverityLevel},
    komodo_timestamp,
    permission::PermissionLevel,
    random_string,
    update::{Log, Update, UpdateStatus},
  },
  parsers::{QUOTE_PATTERN, parse_key_value_list},
};
use mogh_config::merge_objects;
use mogh_resolver::Resolve;
use serde::Deserialize;
use tokio::{fs, sync::mpsc};
use tokio_util::sync::CancellationToken;

use crate::{
  alert::send_alerts,
  api::{action_listener, execute::ExecuteRequest},
  auth::action_key::ActionCredential,
  config::core_config,
  helpers::mask::SecretMasker,
  helpers::{
    query::latest_run,
    status::{NotFoundContext as _, request_object_id},
    update::update_update,
  },
  permission::get_check_permissions,
  resource::{contents::ensure_opened, set_action_state},
  state::{action_cancel_cache, action_states, db_client},
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

use super::ExecuteArgs;

impl super::BatchExecute for BatchRunAction {
  type Resource = Action;
  type Single = RunAction;
  const REQUEST: fn(RunAction) -> ExecuteRequest =
    ExecuteRequest::RunAction;
  const EXECUTION: fn(RunAction) -> Execution = Execution::RunAction;
  fn single(&self, action: String) -> RunAction {
    RunAction {
      action,
      args: Default::default(),
    }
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

    // A script which failed to decrypt is refused rather than run as
    // its ciphertext.
    ensure_opened::<Action>(&mut action.config)?;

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
      // The script reaches Core on the Action listener, the only one
      // which accepts its credential.
      let api = action_listener::listening()?;
      let contents = &mut action.config.file_contents;

      // Interpolate the args values and the user script separately,
      // before the args are serialized. Interpolating the serialized
      // JSON as text would let a value containing quotes, backslashes
      // or newlines break the generated script.
      //
      // Only the Action's own arguments are interpolated, which its
      // Write holders configure along with the script (see [run_args]).
      let Interpolated { replacers, secrets } = interpolate(
        &mut default_args,
        contents,
        &mut update,
        &api.url,
        key.to_string(),
        secret.to_string(),
      )
      .await?;
      let replacers = replacers.into_iter().collect::<Vec<_>>();

      let args = run_args(default_args, self.args)?;
      let args = serde_json::to_string(&args)
        .context("Failed to serialize action run arguments")?;

      // Wrap the file contents in the execution context.
      *contents =
        full_contents(contents, &args, &api.url, key, secret);

      let file = format!("{}.ts", random_string(10));
      let path = core_config().action_directory.join(&file);

      mogh_secret_file::write_async(&path, contents)
        .await
        .with_context(|| {
          format!("Failed to write action file to {path:?}")
        })?;

      let env = deno_env(api.address.ip());

      let cancel = CancellationToken::new();

      action_cancel_cache()
        .insert(update.id.clone(), cancel.clone())
        .await;

      // The script runs as the admin Action user: whatever it reads
      // through the client (eg. GetVariable of a secret) comes back in
      // plaintext, and what it prints is stored on the Update, which
      // every user with Read on the Action can see. So every secret
      // Core knows is masked, as in the Stack logs, along with the
      // run's own api key and secret.
      let masker = SecretMasker::new(&secrets);

      // Keep this stage name as is, the UI will find the latest update log by matching the stage name
      let stage = "Execute Action";
      let (live_log, mut live_logs) = mpsc::channel(10);
      let run = run_komodo_command_with_sanitization(
        stage,
        deno_run_command(&path, action.config.reload_deno_deps),
        // A cancelled Action is still killed at once: the grace to
        // stop on SIGTERM ([CommandOptions::cancel_grace]) is for the
        // steps of a deploy, which may have to clean up after them.
        CommandOptions::default()
          .cancel(cancel)
          .cancel_grace(Duration::ZERO)
          .env(&env)
          .live_log(live_log),
        KomodoCommandMode::Standard,
        &replacers,
      );
      tokio::pin!(run);
      // The output so far is written to the Update while the Action
      // runs, masked like the final log below.
      let res = loop {
        tokio::select! {
          res = &mut run => break res,
          Some(mut log) = live_logs.recv() => {
            masker.mask_logs(std::slice::from_mut(&mut log));
            let mut live_update = update.clone();
            live_update.logs.push(log);
            let _ = update_update(live_update).await;
          }
        }
      };
      // Only None for an empty command, which this never is.
      let mut res = res.unwrap_or_else(|| {
        Log::error(stage, String::from("The command is empty"))
      });
      res.stdout = mask_run_output(&res.stdout, &replacers, &masker);
      res.stderr = mask_run_output(&res.stderr, &replacers, &masker);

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

    // Before the final broadcast, which clients requery the state on.
    set_action_state(&action.id, &update).await;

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

/// The output of an Action run as stored: the interpolated secrets
/// sanitized like a command's, then every secret Core knows (with
/// the run's api key / secret) masked.
fn mask_run_output(
  output: &str,
  replacers: &[(String, String)],
  masker: &SecretMasker,
) -> String {
  masker.mask(&command::replace_secrets(output, replacers))
}

/// What interpolating an Action run gives to mask its output with.
struct Interpolated {
  /// The interpolated secret values with their names, to sanitize
  /// the output like a command's.
  replacers: HashSet<(String, String)>,
  /// Every secret Core knows, with the run's api key / secret.
  secrets: HashMap<String, String>,
}

/// Interpolates the Action's own arguments (not the request args,
/// see [run_args]) and its script.
#[instrument("Interpolate", skip_all)]
async fn interpolate(
  default_args: &mut JsonObject,
  contents: &mut String,
  update: &mut Update,
  api_url: &str,
  key: String,
  secret: String,
) -> mogh_error::Result<Interpolated> {
  let VariablesAndSecrets {
    mut variables,
    mut secrets,
  } = get_variables_and_secrets().await?;

  add_run_values(&mut variables, &mut secrets, api_url, key, secret);

  let mut interpolator =
    Interpolator::new(Some(&variables), &secrets);

  interpolate_json_object(&mut interpolator, default_args)?;

  interpolator
    .interpolate_string(contents)?
    .push_logs(&mut update.logs);

  let replacers = interpolator.secret_replacers;
  Ok(Interpolated { replacers, secrets })
}

/// The values of the run Core adds to the interpolation, for code
/// calling the Komodo api itself rather than through the `komodo`
/// client: `[[ACTION_API_URL]]`, the Action listener (the only one
/// which accepts the run's credential), and the credential as the
/// secrets `[[ACTION_API_KEY]]` / `[[ACTION_API_SECRET]]`, masked in
/// the run's output.
fn add_run_values(
  variables: &mut HashMap<String, String>,
  secrets: &mut HashMap<String, String>,
  api_url: &str,
  key: String,
  secret: String,
) {
  variables
    .insert(String::from("ACTION_API_URL"), api_url.to_string());
  secrets.insert(String::from("ACTION_API_KEY"), key);
  secrets.insert(String::from("ACTION_API_SECRET"), secret);
}

/// The command running an Action's script. Its client reaches Core
/// over plain http on the Action listener, so no certificate check
/// is relaxed for it (it used to reach Core's https port on
/// `localhost`, ignoring certificate errors).
fn deno_run_command(path: &Path, reload_deps: bool) -> String {
  let reload = if reload_deps { " --reload" } else { "" };
  format!("deno run --allow-all{reload} {}", path.display())
}

/// The environment added for the script's `deno` process: the Action
/// listener's ip in `NO_PROXY` / `no_proxy`. A proxy set for Core's
/// own outbound requests (`HTTP_PROXY`) would otherwise get the
/// script's requests to Core, the run's credential with them.
fn deno_env(api_ip: IpAddr) -> Vec<(String, String)> {
  let current = ["NO_PROXY", "no_proxy"]
    .map(|name| std::env::var(name).unwrap_or_default());
  let no_proxy = no_proxy_with(&current, &api_ip.to_string());
  vec![
    (String::from("NO_PROXY"), no_proxy.clone()),
    (String::from("no_proxy"), no_proxy),
  ]
}

/// A `NO_PROXY` list holding the entries of `current` (both
/// spellings of the variable) and `host`, each once.
fn no_proxy_with(current: &[String], host: &str) -> String {
  let mut entries = Vec::<&str>::new();
  for entry in current
    .iter()
    .flat_map(|list| list.split(','))
    .map(str::trim)
    .chain([host])
  {
    if !entry.is_empty() && !entries.contains(&entry) {
      entries.push(entry);
    }
  }
  entries.join(",")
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

/// The script of a run: the Action's own, wrapped in its context. The
/// client is imported from, and reaches Core at, `base_url`: the
/// Action listener.
fn full_contents(
  contents: &str,
  // Pre-serialized to JSON string.
  args: &str,
  base_url: &str,
  key: &str,
  secret: &str,
) -> String {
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
    run_target(update_id)
      .await?
      .not_found_context("No update found with given id")?;
  }
  Ok(())
}

/// What CancelAction reads of the run it names: the target it ran on.
/// Not its logs (the script output).
#[derive(Deserialize)]
struct RunTarget {
  #[serde(
    rename = "_id",
    with = "database::bson::serde_helpers::hex_string_as_object_id"
  )]
  id: String,
  target: ResourceTarget,
}

/// The run (Update) with the id, which must be an ObjectId (`400`).
async fn run_target(
  update_id: &str,
) -> anyhow::Result<Option<RunTarget>> {
  let id = request_object_id(update_id)?;
  db_client()
    .updates
    .clone_with_type::<RunTarget>()
    .find_one(doc! { "_id": id })
    .projection(doc! { "_id": 1, "target": 1 })
    .await
    .context("Failed to query to db")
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
      let run = run_target(&update_id)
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
      latest_run(
        ResourceTargetVariant::Action,
        &action.id,
        Operation::RunAction,
        doc! { "status": UpdateStatus::InProgress.as_ref() },
      )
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

  /// A secret the script read through the client (not interpolated)
  /// is masked in its output, along with the run's credential.
  #[test]
  fn run_output_masks_every_secret() {
    let secrets = HashMap::from([
      (String::from("DB_PASSWORD"), String::from("hunter2-db")),
      (String::from("TOKEN"), String::from("tok-123456")),
      (String::from("ACTION_API_KEY"), String::from("K-abcdef")),
      (String::from("ACTION_API_SECRET"), String::from("S-abcdef")),
    ]);
    // Only TOKEN was interpolated into the script.
    let replacers =
      [(String::from("tok-123456"), String::from("TOKEN"))];
    let masker = SecretMasker::new(&secrets);
    let output =
      "token tok-123456 | db hunter2-db | K-abcdef S-abcdef";
    assert_eq!(
      mask_run_output(output, &replacers, &masker),
      "token <TOKEN> | db <DB_PASSWORD> | <ACTION_API_KEY> <ACTION_API_SECRET>"
    );
  }

  /// The script imports its client from, and calls Core at, the
  /// Action listener, which deno reaches over plain http: no
  /// certificate check is relaxed (it was for `localhost`, to reach
  /// Core's https port).
  #[test]
  fn the_script_reaches_core_on_the_action_listener() {
    let url = "http://127.0.0.1:41234";
    let script =
      full_contents("console.log(1);", "{}", url, "K_k_K", "S_s_S");
    assert!(
      script.contains(&format!("from '{url}/client/lib.js';")),
      "{script}"
    );
    assert!(
      script.contains(&format!("KomodoClient('{url}', {{")),
      "{script}"
    );
    assert!(!script.contains("localhost"), "{script}");
    let path = Path::new("/action-cache/abc.ts");
    assert_eq!(
      deno_run_command(path, false),
      "deno run --allow-all /action-cache/abc.ts"
    );
    assert_eq!(
      deno_run_command(path, true),
      "deno run --allow-all --reload /action-cache/abc.ts"
    );
  }

  /// Code calling the api itself gets the Action listener as
  /// `[[ACTION_API_URL]]`, a plain value, and the run's credential as
  /// secrets, masked in the output.
  #[test]
  fn run_values_are_interpolated() {
    let (mut variables, mut secrets) =
      (HashMap::new(), HashMap::new());
    add_run_values(
      &mut variables,
      &mut secrets,
      "http://127.0.0.1:41234",
      String::from("K_k_K"),
      String::from("S_s_S"),
    );
    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);
    let mut script = String::from(
      "fetch('[[ACTION_API_URL]]/read', \
      {headers: {'x-api-key': '[[ACTION_API_KEY]]', \
      'x-api-secret': '[[ACTION_API_SECRET]]'}})",
    );
    interpolator.interpolate_string(&mut script).unwrap();
    assert_eq!(
      script,
      "fetch('http://127.0.0.1:41234/read', \
      {headers: {'x-api-key': 'K_k_K', 'x-api-secret': 'S_s_S'}})"
    );
    let masked = interpolator
      .secret_replacers
      .iter()
      .map(|(_, name)| name.as_str())
      .collect::<HashSet<_>>();
    assert_eq!(
      masked,
      HashSet::from(["ACTION_API_KEY", "ACTION_API_SECRET"])
    );
  }

  /// The script's requests to the Action listener never go through a
  /// proxy set for Core's own requests: its ip joins `NO_PROXY`,
  /// keeping the entries already there (both spellings), once.
  #[test]
  fn the_action_listener_is_never_proxied() {
    let none = [String::new(), String::new()];
    assert_eq!(no_proxy_with(&none, "127.0.0.1"), "127.0.0.1");
    let set = [
      String::from("localhost, .corp.example"),
      String::from("localhost,10.0.0.0/8"),
    ];
    assert_eq!(
      no_proxy_with(&set, "127.0.0.1"),
      "localhost,.corp.example,10.0.0.0/8,127.0.0.1"
    );
    let listed = [String::from("127.0.0.1"), String::new()];
    assert_eq!(no_proxy_with(&listed, "127.0.0.1"), "127.0.0.1");
    let env = deno_env("::1".parse().unwrap());
    let names = env.iter().map(|(name, _)| name.as_str());
    assert_eq!(names.collect::<Vec<_>>(), ["NO_PROXY", "no_proxy"]);
    for (_, value) in &env {
      assert!(value.split(',').any(|host| host == "::1"), "{value}");
    }
  }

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
