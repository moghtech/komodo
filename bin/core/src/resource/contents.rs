//! The file contents Core caches on resource infos, and the
//! environments, secret args and file contents written in the UI on
//! resource configs, which are stored encrypted. Each resource type
//! lists them with [KomodoResource::info_contents] and
//! [KomodoResource::config_contents].
//!
//! The cached contents (a Stack's remote / deployed files, remote
//! errors and resolved compose config, a Resource Sync's files and
//! read errors, a Build's dockerfile (remote and built) and remote
//! error) can hold any secret: a deployed Stack's files and
//! resolved compose config hold its secret Variables interpolated,
//! a sync file holds what Commit Sync exported, and anything can be
//! written in a repo or on the host. A Resource Sync's pending view
//! (the TOML of each resource and Variable a run would change, and
//! the pending error) quotes the configs it changes and the sync
//! files, and is kept with them. So, like the config secrets
//! ([super::secrets]), they are sealed where they are written
//! ([seal_info]) and stay sealed in every resource read from the
//! database (and in the resource caches), until the code which
//! needs them opens them ([open_info]): the api responses, after
//! which they are masked or removed by permission
//! ([crate::helpers::contents]), the deploy if changed comparisons,
//! and the cache refreshes, which compare the fresh contents with
//! the stored ones before writing.
//!
//! The config contents (a Deployment's, Stack's or Repo's
//! `environment`, a Build's `secret_args` and UI defined
//! `dockerfile`, a Stack's, Resource Sync's or Action's
//! `file_contents`) are meant to hold secrets, or can. Most of Core
//! needs them in plaintext (deploys, builds and runs, the cache
//! refreshes, the sync diffs, exports), so unlike the config secrets
//! they are opened in every resource the [super] module hands out
//! ([super::get] and the lists, which also fill the resource caches;
//! not the list item converters, which only test them for emptiness,
//! see [KomodoResource::to_list_item]), and sealed where a config is
//! written ([super::create],
//! [super::update], Commit Sync). Admins and users with Write on the
//! resource are returned them as they are, everyone else masked with
//! the secrets Core knows, a Build's secret args withheld
//! ([mask_config], [WITHHELD_CONTENTS]): in Get<Resource>,
//! ListFull<Resource>, copies and a Sync's pending view. A TOML
//! export is a sync file, so there a field holding a known secret is
//! replaced by [REDACTED] as a whole ([redact_masked_config]), which
//! a Sync reads as "unchanged" ([super::secrets]). Code reading a
//! collection directly (`T::coll()`) gets them as stored, so it must
//! leave them unused, or open them ([open_config]).
//!
//! A value is bound to its field and resource id, so it can't be
//! moved between fields (eg. remote to deployed contents) or
//! resources: writers seal the plaintext under the field they write.

use anyhow::{Context as _, anyhow};
use database::encryption::{FieldId, REDACTED, is_sealed};
use komodo_client::entities::{
  permission::PermissionLevel, resource::Resource, user::User,
};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::{
  encryption, helpers::mask::SecretMasker,
  permission::load_list_permits,
};

use super::{KomodoResource, secrets::user_can_open_secrets};

/// The config contents withheld from users without Write rather than
/// masked: a Build's secret args, which only the build itself uses
/// (they are kept out of the image), and whose every line is a secret
/// whether Core knows it or not. Wherever a config is quoted for
/// others (the Update tomls and logs, a Resource Sync's pending view)
/// they are redacted like the config secrets ([super::secrets]).
pub const WITHHELD_CONTENTS: &[FieldId] =
  &[encryption::BUILD_SECRET_ARGS];

/// The [WITHHELD_CONTENTS] of a config.
pub fn withheld_contents<T: KomodoResource>(
  config: &mut T::Config,
) -> Vec<(FieldId, &mut String)> {
  T::config_contents(config)
    .into_iter()
    .filter(|(field, _)| WITHHELD_CONTENTS.contains(field))
    .collect()
}

/// The [WITHHELD_CONTENTS] present in a partial config.
pub fn partial_withheld_contents<T: KomodoResource>(
  config: &mut T::PartialConfig,
) -> Vec<(FieldId, &mut String)> {
  T::partial_config_contents(config)
    .into_iter()
    .filter(|(field, _)| WITHHELD_CONTENTS.contains(field))
    .collect()
}

/// The (opened) config contents as a user without Write on the
/// resource (and not an admin) is returned them: each masked with
/// the secrets Core knows ([SecretMasker], as a Stack's files are,
/// see [crate::stack::mask]), but the [WITHHELD_CONTENTS], replaced
/// by [REDACTED]. Masking only covers the secrets Core knows, so a
/// secret written as a literal in an environment still shows: that
/// is the difference between Read and Write.
///
/// Every field of [KomodoResource::config_contents] is covered,
/// which a test keeps equal to the encryption registry: a field
/// added there is masked here without another edit.
pub fn mask_config<T: KomodoResource>(
  config: &mut T::Config,
  masker: &SecretMasker,
) {
  for (field, value) in T::config_contents(config) {
    if value.is_empty() {
      continue;
    }
    if WITHHELD_CONTENTS.contains(&field) {
      *value = REDACTED.to_string();
    } else {
      *value = masker.mask(value);
    }
  }
}

/// The (opened) config contents as a TOML export gives them to a
/// user without Write on the resource (and not an admin): a field
/// holding a secret Core knows is replaced by [REDACTED] as a whole,
/// like the [WITHHELD_CONTENTS], where [mask_config] would write the
/// `<NAME>` of each secret into it. A field holding none is exported
/// as it is, as [mask_config] leaves it.
///
/// An export is a sync file. A Sync (and every create and update)
/// reads a field set to [REDACTED] as "unchanged"
/// ([super::secrets::restore_redacted_config]), which only the whole
/// field can say: a placeholder inside the text does not tell which
/// value stood there once another line changes, and a `<NAME>` is
/// text like any other, which the Sync would write into the resource
/// (K-B-5). So an export never carries a placeholder a Sync writes
/// back.
pub fn redact_masked_config<T: KomodoResource>(
  config: &mut T::Config,
  masker: &SecretMasker,
) {
  for (field, value) in T::config_contents(config) {
    if value.is_empty() {
      continue;
    }
    if WITHHELD_CONTENTS.contains(&field)
      || masker.mask(value) != *value
    {
      *value = REDACTED.to_string();
    }
  }
}

/// [mask_config] unless `plain` (admins and users with Write on the
/// resource, see [user_can_open_secrets]). The masker is loaded on
/// first use into `masker`, so a list loads it once, and only when a
/// resource has contents to mask.
pub async fn config_contents_for_access<T: KomodoResource>(
  config: &mut T::Config,
  plain: bool,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<()> {
  config_contents_masked_with::<T>(
    config,
    plain,
    masker,
    mask_config::<T>,
  )
  .await
}

/// [config_contents_for_access] for a TOML export:
/// [redact_masked_config] unless `plain`.
pub async fn config_contents_for_export<T: KomodoResource>(
  config: &mut T::Config,
  plain: bool,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<()> {
  config_contents_masked_with::<T>(
    config,
    plain,
    masker,
    redact_masked_config::<T>,
  )
  .await
}

async fn config_contents_masked_with<T: KomodoResource>(
  config: &mut T::Config,
  plain: bool,
  masker: &mut Option<SecretMasker>,
  mask: fn(&mut T::Config, &SecretMasker),
) -> anyhow::Result<()> {
  if plain
    || T::config_contents(config)
      .iter()
      .all(|(_, value)| value.is_empty())
  {
    return Ok(());
  }
  let masker = match masker {
    Some(masker) => masker,
    None => masker.insert(SecretMasker::load().await?),
  };
  mask(config, masker);
  Ok(())
}

/// The config contents of a resource read for an api response
/// (Get<Resource>, a copy, an export): as they are for admins and
/// users with Write on it, otherwise masked ([mask_config]).
pub async fn config_contents_for_user<T: KomodoResource>(
  resource: &mut Resource<T::Config, T::Info>,
  user: &User,
) -> anyhow::Result<()> {
  if T::config_contents(&mut resource.config)
    .iter()
    .all(|(_, value)| value.is_empty())
  {
    return Ok(());
  }
  let plain = user_can_open_secrets::<T>(user, &resource.id).await?;
  config_contents_for_access::<T>(
    &mut resource.config,
    plain,
    &mut None,
  )
  .await
}

/// [config_contents_for_user] for the resources of a full list
/// (ListFull<Resource>), with the permissions loaded once.
pub async fn config_contents_list_for_user<T: KomodoResource>(
  resources: &mut [Resource<T::Config, T::Info>],
  user: &User,
) -> anyhow::Result<()> {
  if resources.is_empty() || user.admin {
    return Ok(());
  }
  let mut write =
    load_list_permits::<T>(user, PermissionLevel::Write.into())
      .await?;
  let mut masker = None;
  for resource in resources {
    let plain = write.permitted::<T>(resource).await?;
    config_contents_for_access::<T>(
      &mut resource.config,
      plain,
      &mut masker,
    )
    .await?;
  }
  Ok(())
}

/// The answer of an inspect made through the resource `id` of type
/// `T`, as `user` is returned it (K-B-7): as it is for admins and
/// users with Write on the resource, otherwise masked like its config
/// contents ([inspect_for_access]).
///
/// Every inspect follows this rule, by the resource the user's
/// Inspect permission is on: the container or Swarm service of a
/// Stack / Deployment (InspectDeploymentContainer,
/// InspectStackContainer, their Swarm service forms,
/// InspectStackSwarmInfo), the inspects of a Server (container, image
/// and its history, network, volume) and of a Swarm (the swarm, node,
/// service, task, secret, config, stack). A container holds the
/// environment as deployed, every secret interpolated, which the
/// config shows such a user as `<NAME>`, and a Server or Swarm shows
/// the containers and services of every Stack and Deployment on it.
/// A Deployment created from a container (CreateDeploymentFromContainer)
/// copies the container as the user can inspect it.
pub async fn inspect_for_user<T, A>(
  answer: A,
  user: &User,
  id: &str,
) -> anyhow::Result<A>
where
  T: KomodoResource,
  A: Serialize + DeserializeOwned,
{
  let plain = user_can_open_secrets::<T>(user, id).await?;
  inspect_for_access(answer, plain, &mut None).await
}

/// [inspect_for_user] for a user who may (`plain`) or may not see the
/// secrets: every string of the answer, wherever it is (environment,
/// command, args, entrypoint, labels, healthcheck, mounts), masked
/// with the secrets Core knows, each as its `<NAME>` ([SecretMasker],
/// loaded on first use into `masker`). Object keys are left as they
/// are: they name the fields the answer is read back with.
pub async fn inspect_for_access<A>(
  answer: A,
  plain: bool,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<A>
where
  A: Serialize + DeserializeOwned,
{
  if plain {
    return Ok(answer);
  }
  let masker = match masker {
    Some(masker) => masker,
    None => masker.insert(SecretMasker::load().await?),
  };
  if masker.is_empty() {
    return Ok(answer);
  }
  let plain = serde_json::to_value(answer)
    .context("Failed to read the inspect answer to mask it")?;
  masked_answer(plain, masker)
}

/// The answer as JSON (`plain`), every string of it masked, read
/// back into its type. When the fully masked answer reads back (the
/// usual case), that is it. Otherwise a replaced string is one the
/// type refuses there: a free text field takes any string, so it
/// always takes the masked text, while a string the type refuses is
/// one of a fixed set of keywords (eg. a container state `running`),
/// which is no secret even when a secret Variable holds the same
/// word. Those keep their original, found one replaced string at a
/// time: starting from the plain answer, each replacement is kept
/// when the answer still reads back with it, and undone only when it
/// doesn't (the others still plain then, so it is this one the type
/// refuses). So no free text string is left unmasked, and the plain
/// answer is never returned as a whole: an answer which still
/// doesn't read back is an error.
fn masked_answer<A: DeserializeOwned>(
  plain: serde_json::Value,
  masker: &SecretMasker,
) -> anyhow::Result<A> {
  let mut masked = plain.clone();
  let mut replaced = Vec::new();
  mask_strings(&mut masked, masker, &mut Vec::new(), &mut replaced);
  if let Ok(answer) = serde_json::from_value(masked) {
    return Ok(answer);
  }
  let mut answer = plain;
  for (path, masked_text) in replaced {
    let slot = value_at(&mut answer, &path);
    let original =
      std::mem::replace(slot, serde_json::Value::String(masked_text));
    if serde_json::from_value::<A>(answer.clone()).is_err() {
      *value_at(&mut answer, &path) = original;
    }
  }
  serde_json::from_value(answer)
    .context("Failed to read back the masked inspect answer")
}

/// A step into a JSON value: an object's field or an array's entry.
#[derive(Clone)]
enum JsonStep {
  Field(String),
  Entry(usize),
}

/// Masks every string in `value` (at `path` in the answer), listing
/// each string the masker changed in `replaced`, with its path and
/// its masked text: see [masked_answer].
fn mask_strings(
  value: &mut serde_json::Value,
  masker: &SecretMasker,
  path: &mut Vec<JsonStep>,
  replaced: &mut Vec<(Vec<JsonStep>, String)>,
) {
  match value {
    serde_json::Value::String(text) => {
      let masked = masker.mask(text);
      if masked != *text {
        replaced.push((path.clone(), masked.clone()));
        *text = masked;
      }
    }
    serde_json::Value::Array(items) => {
      for (index, item) in items.iter_mut().enumerate() {
        path.push(JsonStep::Entry(index));
        mask_strings(item, masker, path, replaced);
        path.pop();
      }
    }
    serde_json::Value::Object(fields) => {
      for (field, value) in fields.iter_mut() {
        path.push(JsonStep::Field(field.clone()));
        mask_strings(value, masker, path, replaced);
        path.pop();
      }
    }
    serde_json::Value::Null
    | serde_json::Value::Bool(_)
    | serde_json::Value::Number(_) => {}
  }
}

/// The value at `path` in `value`, a path [mask_strings] listed
/// there.
fn value_at<'a>(
  mut value: &'a mut serde_json::Value,
  path: &[JsonStep],
) -> &'a mut serde_json::Value {
  for step in path {
    value = match step {
      JsonStep::Field(field) => &mut value[field.as_str()],
      JsonStep::Entry(index) => &mut value[*index],
    };
  }
  value
}

/// Encrypts the cached contents of an info before it is written.
/// Empty values stay empty, and a value Core sealed for this field
/// and resource (carried over from the stored info, eg. the
/// `deployed_*` contents a failed deploy keeps) is left as it is
/// rather than double encrypted.
///
/// Anything else is sealed, also a value which only looks sealed:
/// the fresh contents are files read verbatim from a repo or a host,
/// which can hold any text, eg. `enc:v1:<key id>:...`. Stored as it
/// is, such a file would read as a value sealed under the key id it
/// names: one which is not configured stops Core from starting, and
/// the current one a value which never opens, holding every rotation
/// back. A carried over value which fails to open is sealed the same
/// way (it opens back to its stored text).
pub fn seal_info<T: KomodoResource>(
  id: &str,
  info: &mut T::Info,
) -> anyhow::Result<()> {
  for (field, value) in T::info_contents(info) {
    if value.is_empty() || encryption::sealed_for(value, field, id) {
      continue;
    }
    let plaintext: Zeroizing<String> =
      Zeroizing::new(std::mem::take(value));
    *value = encryption::seal_any(&plaintext, field, id)?;
  }
  Ok(())
}

/// Decrypts the cached contents of an info read from the database.
/// Values stored before encryption pass through as they are. A
/// value which fails to decrypt is logged and left as stored, until
/// the next cache refresh or deploy replaces it.
pub fn open_info<T: KomodoResource>(id: &str, info: &mut T::Info) {
  open_all(id, T::info_contents(info))
}

/// Encrypts the config contents before the config is written.
/// Empty values stay empty. A value which looks already sealed is
/// refused as a bad request (like a config secret, see
/// [encryption::seal]), rather than stored bound to another resource
/// or field, where it would never open.
pub fn seal_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) -> anyhow::Result<()> {
  seal_all(id, T::config_contents(config))
}

/// [seal_config] for the config contents present in a partial
/// config (an update).
pub fn seal_partial_config<T: KomodoResource>(
  id: &str,
  config: &mut T::PartialConfig,
) -> anyhow::Result<()> {
  seal_all(id, T::partial_config_contents(config))
}

/// Decrypts the config contents of a config read from the database.
/// Values stored before encryption pass through as they are. A
/// value which fails to decrypt is logged and left as stored, so it
/// still compares equal to itself: an update which doesn't change
/// it leaves it alone, while a new value replaces it.
pub fn open_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) {
  open_all(id, T::config_contents(config))
}

/// [open_config] on each resource of a list.
pub fn open_config_list<T: KomodoResource>(
  resources: &mut [Resource<T::Config, T::Info>],
) {
  for resource in resources {
    open_config::<T>(&resource.id, &mut resource.config);
  }
}

/// Refuses a config (opened by [open_config]) with a value which
/// failed to decrypt, naming the field. For the executions which
/// use the contents (deploys, builds, repo clones, Action runs,
/// syncs): [open_config] leaves such a value as stored, which they
/// would otherwise take as the environment, compose file, secret
/// args, dockerfile, script or sync file, failing far from the cause
/// (eg. a compose or script syntax error), or silently without the
/// variables. The value can't take the encrypted form any other
/// way: a new value in that form is refused ([seal_config]).
pub fn ensure_opened<T: KomodoResource>(
  config: &mut T::Config,
) -> anyhow::Result<()> {
  for (field, value) in T::config_contents(config) {
    if is_sealed(value) {
      return Err(anyhow!(
        "{field} failed to decrypt (see the Core log), so it can't be used. Set it again."
      ));
    }
  }
  Ok(())
}

fn seal_all(
  id: &str,
  values: Vec<(FieldId, &mut String)>,
) -> anyhow::Result<()> {
  for (field, value) in values {
    if value.is_empty() {
      continue;
    }
    let plaintext: Zeroizing<String> =
      Zeroizing::new(std::mem::take(value));
    *value = encryption::seal(&plaintext, field, id)?;
  }
  Ok(())
}

fn open_all(id: &str, values: Vec<(FieldId, &mut String)>) {
  for (field, value) in values {
    if value.is_empty() {
      continue;
    }
    match encryption::open(value, field, id) {
      Ok(plaintext) => *value = plaintext.to_string(),
      Err(e) => {
        warn!(
          "{} {id} | {} failed to decrypt, left encrypted | {e:#}",
          field.entity, field.path
        )
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use database::encryption::{Classified, classify};
  use komodo_client::entities::{
    FileContents, ResourceTarget,
    action::{Action, ActionConfig, PartialActionConfig},
    alerter::Alerter,
    build::{Build, BuildConfig, BuildInfo, PartialBuildConfig},
    builder::Builder,
    deployment::{Deployment, DeploymentConfig},
    procedure::Procedure,
    repo::{PartialRepoConfig, Repo, RepoConfig},
    server::Server,
    stack::{
      PartialStackConfig, Stack, StackConfig, StackInfo,
      StackRemoteFileContents,
    },
    swarm::Swarm,
    sync::{
      DiffData, PartialResourceSyncConfig, ResourceDiff,
      ResourceSync, ResourceSyncConfig, ResourceSyncInfo,
      SyncFileContents,
    },
  };

  use super::*;

  const ID: &str = "65f0c0ffee65f0c0ffee65f0";
  const OTHER_ID: &str = "65f0c0ffee65f0c0ffee65f1";

  fn values<T: KomodoResource>(info: &T::Info) -> Vec<String> {
    let mut info = info.clone();
    T::info_contents(&mut info)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn fields_of<T: KomodoResource>(info: &T::Info) -> Vec<FieldId> {
    let mut info = info.clone();
    T::info_contents(&mut info)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn config_values<T: KomodoResource>(
    config: &T::Config,
  ) -> Vec<String> {
    let mut config = config.clone();
    T::config_contents(&mut config)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn config_fields_of<T: KomodoResource>(
    config: &T::Config,
  ) -> Vec<FieldId> {
    let mut config = config.clone();
    T::config_contents(&mut config)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn partial_fields_of<T: KomodoResource>(
    config: &T::PartialConfig,
  ) -> Vec<FieldId> {
    let mut config = config.clone();
    T::partial_config_contents(&mut config)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn file(path: &str, contents: &str) -> FileContents {
    FileContents {
      path: path.to_string(),
      contents: contents.to_string(),
    }
  }

  fn stack_info() -> StackInfo {
    StackInfo {
      deployed_contents: Some(vec![
        file("compose.yaml", "services: {}"),
        file(".env", "DB_PASSWORD=hunter2"),
      ]),
      deployed_config: Some(String::from("services:\n  db: {}")),
      remote_contents: Some(vec![StackRemoteFileContents {
        path: String::from("compose.yaml"),
        contents: String::from("services: {}"),
        ..Default::default()
      }]),
      remote_errors: Some(vec![file("bad.yaml", "line 3: bad")]),
      deployed_hash: Some(String::from("abc1234")),
      ..Default::default()
    }
  }

  fn sync_info() -> ResourceSyncInfo {
    let sync_file = |path: &str, contents: &str| SyncFileContents {
      resource_path: String::from("/"),
      path: path.to_string(),
      contents: contents.to_string(),
    };
    ResourceSyncInfo {
      remote_contents: vec![
        sync_file("resources.toml", "[[variable]]"),
        sync_file("more.toml", "[[stack]]"),
      ],
      remote_errors: vec![sync_file("bad.toml", "parse error")],
      resource_updates: vec![
        ResourceDiff {
          target: ResourceTarget::Deployment(String::new()),
          data: DiffData::Create {
            name: String::from("api"),
            proposed: String::from("environment = \"DB=hunter2\""),
          },
        },
        ResourceDiff {
          target: ResourceTarget::Stack(String::from(OTHER_ID)),
          data: DiffData::Update {
            proposed: String::from("file_contents = \"new\""),
            current: String::from("file_contents = \"old\""),
          },
        },
      ],
      variable_updates: vec![DiffData::Delete {
        current: String::from("value = \"plain\""),
      }],
      pending_error: Some(String::from("pending")),
      pending_hash: Some(String::from("abc1234")),
      ..Default::default()
    }
  }

  fn build_info() -> BuildInfo {
    BuildInfo {
      built_contents: Some(String::from("FROM a")),
      remote_contents: Some(String::from("FROM b")),
      remote_error: Some(String::from("missing")),
      remote_path: Some(String::from("Dockerfile")),
      ..Default::default()
    }
  }

  fn environment() -> String {
    String::from("  DB_PASSWORD = hunter2\n  OTHER = [[SECRET]]\n")
  }

  fn deployment_config() -> DeploymentConfig {
    DeploymentConfig {
      environment: environment(),
      server_id: String::from("server"),
      ..Default::default()
    }
  }

  fn stack_config() -> StackConfig {
    StackConfig {
      environment: environment(),
      file_contents: String::from(
        "services:\n  db:\n    image: postgres\n",
      ),
      webhook_secret: String::from("hook"),
      server_id: String::from("server"),
      ..Default::default()
    }
  }

  #[test]
  fn inline_compose_files_are_sealed_and_opened() {
    encryption::init_test_keys();
    let mut config = stack_config();
    config.inline_files.push(FileContents {
      path: "child.yaml".into(),
      contents: "synthetic-secret".into(),
    });
    seal_config::<Stack>(ID, &mut config).unwrap();
    assert!(is_sealed(&config.inline_files[0].contents));
    open_config::<Stack>(ID, &mut config);
    assert_eq!(config.inline_files[0].contents, "synthetic-secret");
    let mut partial: PartialStackConfig = config.into();
    seal_partial_config::<Stack>(ID, &mut partial).unwrap();
    assert!(is_sealed(
      &partial.inline_files.as_ref().unwrap()[0].contents
    ));
  }

  fn repo_config() -> RepoConfig {
    RepoConfig {
      environment: environment(),
      repo: String::from("org/repo"),
      ..Default::default()
    }
  }

  fn build_config() -> BuildConfig {
    BuildConfig {
      secret_args: String::from("  TOKEN = hunter2\n"),
      dockerfile: String::from("FROM scratch\n"),
      build_args: String::from("  VERSION = 1\n"),
      ..Default::default()
    }
  }

  fn sync_config() -> ResourceSyncConfig {
    ResourceSyncConfig {
      file_contents: String::from(
        "[[variable]]\nname = \"VAR\"\nvalue = \"hunter2\"\n",
      ),
      ..Default::default()
    }
  }

  fn action_config() -> ActionConfig {
    ActionConfig {
      file_contents: String::from("const token = \"[[TOKEN]]\";\n"),
      ..Default::default()
    }
  }

  #[test]
  fn seal_open_round_trip_per_info() {
    encryption::init_test_keys();

    fn round_trip<T: KomodoResource>(info: T::Info) {
      let plain = values::<T>(&info);
      assert!(!plain.is_empty());
      assert!(plain.iter().all(|value| !value.is_empty()));

      let mut sealed = info.clone();
      seal_info::<T>(ID, &mut sealed).unwrap();
      for value in values::<T>(&sealed) {
        assert!(is_sealed(&value), "{value}");
      }
      // Sealing again leaves the sealed values as they are.
      let mut again = sealed.clone();
      seal_info::<T>(ID, &mut again).unwrap();
      assert_eq!(values::<T>(&again), values::<T>(&sealed));

      let mut opened = sealed.clone();
      open_info::<T>(ID, &mut opened);
      assert_eq!(values::<T>(&opened), plain);

      // Bound to the resource id: fails to open, left as stored.
      let mut kept = sealed.clone();
      open_info::<T>(OTHER_ID, &mut kept);
      assert_eq!(values::<T>(&kept), values::<T>(&sealed));

      // Stored before encryption: passes through.
      let mut plain_info = info.clone();
      open_info::<T>(ID, &mut plain_info);
      assert_eq!(values::<T>(&plain_info), plain);
    }

    round_trip::<Stack>(stack_info());
    round_trip::<ResourceSync>(sync_info());
    round_trip::<Build>(build_info());
  }

  /// The info with each of its contents set to `text`.
  fn with_all<T: KomodoResource>(
    info: &T::Info,
    text: &str,
  ) -> T::Info {
    let mut info = info.clone();
    for (_, value) in T::info_contents(&mut info) {
      *value = text.to_string();
    }
    info
  }

  /// A fetched file holding a well formed envelope, under a key id
  /// which is not configured or under the current one, is stored
  /// sealed under the current key and opens back to exactly its
  /// text: the startup census (which classifies each stored value)
  /// only finds the current key id. So is a value sealed for another
  /// resource, and a malformed one.
  #[test]
  fn fetched_values_which_look_sealed_are_sealed() {
    encryption::init_test_keys();
    let current = encryption::keys().current_id();
    let fetched = [
      String::from("enc:v1:0123456789abcdef:AA:AA:AA:AA"),
      format!("enc:v1:{current}:AA:AA:AA:AA"),
      String::from("enc:v1:malformed"),
      encryption::seal(
        "services: {}",
        encryption::STACK_REMOTE_CONTENTS,
        OTHER_ID,
      )
      .unwrap(),
    ];

    fn check<T: KomodoResource>(
      info: &T::Info,
      text: &str,
      current: database::encryption::KeyId,
    ) {
      let mut info = with_all::<T>(info, text);
      seal_info::<T>(ID, &mut info).unwrap();
      for value in values::<T>(&info) {
        assert_ne!(value, text);
        assert_eq!(classify(&value), Classified::Sealed(current));
      }
      open_info::<T>(ID, &mut info);
      for value in values::<T>(&info) {
        assert_eq!(value, text);
      }
    }

    for text in &fetched {
      check::<Stack>(&stack_info(), text, current);
      check::<ResourceSync>(&sync_info(), text, current);
      check::<Build>(&build_info(), text, current);
    }

    // A value Core sealed for the field and resource, carried over
    // next to a fresh file, is kept as it is: not double sealed.
    let carried = encryption::seal(
      "services: {}",
      encryption::STACK_DEPLOYED_CONFIG,
      ID,
    )
    .unwrap();
    let mut info = StackInfo {
      deployed_config: Some(carried.clone()),
      remote_contents: Some(vec![StackRemoteFileContents {
        path: String::from("compose.yaml"),
        contents: fetched[0].clone(),
        ..Default::default()
      }]),
      ..Default::default()
    };
    seal_info::<Stack>(ID, &mut info).unwrap();
    assert_eq!(
      info.deployed_config.as_deref(),
      Some(carried.as_str())
    );
    let remote = &info.remote_contents.as_ref().unwrap()[0].contents;
    assert_eq!(classify(remote), Classified::Sealed(current));
    open_info::<Stack>(ID, &mut info);
    assert_eq!(info.deployed_config.as_deref(), Some("services: {}"));
    assert_eq!(info.remote_contents.unwrap()[0].contents, fetched[0]);
  }

  #[test]
  fn seal_open_round_trip_per_config() {
    encryption::init_test_keys();

    fn round_trip<T: KomodoResource>(config: T::Config) {
      let plain = config_values::<T>(&config);
      assert!(!plain.is_empty());
      assert!(plain.iter().all(|value| !value.is_empty()));

      let mut sealed = config.clone();
      seal_config::<T>(ID, &mut sealed).unwrap();
      for value in config_values::<T>(&sealed) {
        assert!(is_sealed(&value), "{value}");
      }
      // Sealing again is refused rather than double encrypting, as
      // a bad request (400): the value came in a create / update
      // (eg. copied from a value which failed to decrypt).
      let e = seal_config::<T>(ID, &mut sealed.clone()).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::BAD_REQUEST
      );
      let mut resent: T::PartialConfig = sealed.clone().into();
      let e = seal_partial_config::<T>(ID, &mut resent).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::BAD_REQUEST
      );

      let mut opened = sealed.clone();
      open_config::<T>(ID, &mut opened);
      assert_eq!(config_values::<T>(&opened), plain);

      // Bound to the resource id: fails to open, left as stored.
      let mut kept = sealed.clone();
      open_config::<T>(OTHER_ID, &mut kept);
      assert_eq!(
        config_values::<T>(&kept),
        config_values::<T>(&sealed)
      );

      // Stored before encryption: passes through.
      let mut plain_config = config.clone();
      open_config::<T>(ID, &mut plain_config);
      assert_eq!(config_values::<T>(&plain_config), plain);

      // Partial configs (updates) seal the same way.
      let mut partial: T::PartialConfig = config.clone().into();
      seal_partial_config::<T>(ID, &mut partial).unwrap();
      let mut from_partial: T::Config = partial.into();
      for value in config_values::<T>(&from_partial) {
        assert!(is_sealed(&value), "{value}");
      }
      open_config::<T>(ID, &mut from_partial);
      assert_eq!(config_values::<T>(&from_partial), plain);
    }

    round_trip::<Deployment>(deployment_config());
    round_trip::<Stack>(stack_config());
    round_trip::<Repo>(repo_config());
    round_trip::<Build>(build_config());
    round_trip::<ResourceSync>(sync_config());
    round_trip::<Action>(action_config());

    // Lists open each resource.
    let mut stacks = vec![
      Resource::<StackConfig, StackInfo> {
        id: ID.to_string(),
        config: stack_config(),
        ..Default::default()
      },
      Resource {
        id: OTHER_ID.to_string(),
        config: stack_config(),
        ..Default::default()
      },
    ];
    for stack in &mut stacks {
      seal_config::<Stack>(&stack.id, &mut stack.config).unwrap();
    }
    open_config_list::<Stack>(&mut stacks);
    for stack in &stacks {
      assert_eq!(
        config_values::<Stack>(&stack.config),
        config_values::<Stack>(&stack_config())
      );
    }
  }

  /// The list items only test the config contents for emptiness, so
  /// one made from a resource with them sealed (as
  /// [super::list_items_for_user] hands it over) is the same as one
  /// made from the resource with them opened.
  #[tokio::test]
  async fn list_items_need_no_opened_config_contents() {
    encryption::init_test_keys();

    async fn check<T: KomodoResource>(config: T::Config) {
      for config in [config, T::Config::default()] {
        let opened = Resource::<T::Config, T::Info> {
          id: ID.to_string(),
          name: String::from("name"),
          config,
          ..Default::default()
        };
        let mut sealed = opened.clone();
        seal_config::<T>(ID, &mut sealed.config).unwrap();
        let json =
          |item: T::ListItem| serde_json::to_value(item).unwrap();
        assert_eq!(
          json(T::to_list_item(sealed).await),
          json(T::to_list_item(opened).await)
        );
      }
    }

    check::<Deployment>(deployment_config()).await;
    check::<Stack>(stack_config()).await;
    check::<Repo>(repo_config()).await;
    check::<Build>(build_config()).await;
    check::<ResourceSync>(sync_config()).await;
    // The Action list item reads nothing of the config (and its last
    // run time from the database, which this test has none of).
  }

  /// An execution refuses a config whose contents failed to open,
  /// naming the field (not the value); one opened, stored before
  /// encryption, or empty is used.
  #[test]
  fn executions_refuse_contents_which_failed_to_open() {
    encryption::init_test_keys();

    fn check<T: KomodoResource>(config: T::Config) {
      let fields = config_fields_of::<T>(&config);
      let mut sealed = config.clone();
      seal_config::<T>(ID, &mut sealed).unwrap();
      let mut opened = sealed.clone();
      open_config::<T>(ID, &mut opened);
      ensure_opened::<T>(&mut opened).unwrap();
      ensure_opened::<T>(&mut config.clone()).unwrap();
      ensure_opened::<T>(&mut T::Config::default()).unwrap();

      // Bound to another resource: left encrypted, refused.
      let mut failed = sealed.clone();
      open_config::<T>(OTHER_ID, &mut failed);
      let err =
        ensure_opened::<T>(&mut failed).unwrap_err().to_string();
      assert!(err.contains(&fields[0].to_string()), "{err}");
      assert!(err.contains("failed to decrypt"), "{err}");
      assert!(!err.contains("enc:v1"), "{err}");
    }

    check::<Deployment>(deployment_config());
    check::<Stack>(stack_config());
    check::<Repo>(repo_config());
    check::<Build>(build_config());
    check::<ResourceSync>(sync_config());
    check::<Action>(action_config());

    // Only the compose file failed: it is the one named.
    let mut stack = stack_config();
    stack.file_contents = encryption::seal(
      &stack.file_contents,
      encryption::STACK_FILE_CONTENTS,
      OTHER_ID,
    )
    .unwrap();
    open_config::<Stack>(ID, &mut stack);
    let err =
      ensure_opened::<Stack>(&mut stack).unwrap_err().to_string();
    assert!(err.contains("Stack.config.file_contents"), "{err}");
    assert!(!err.contains("Stack.config.environment"), "{err}");
  }

  /// The masker of the tests: the secret value of [environment] and
  /// the other configs, loaded already (no database needed).
  fn known_masker() -> SecretMasker {
    SecretMasker::new(
      &[(String::from("DB_PASSWORD"), String::from("hunter2"))]
        .into(),
    )
  }

  /// K-B-7: the inspect of a container or Swarm service, by the
  /// user's permission on the resource it is made through (a Stack /
  /// Deployment, or the Server / Swarm): Write as it is; Inspect with
  /// Read (and Read alone) with every known secret masked as
  /// `<NAME>`, in every string of the answer, while a value which is
  /// no known secret stays and the answer reads back whole.
  #[tokio::test]
  async fn inspects_are_masked_below_write() {
    use komodo_client::entities::docker::{
      container::Container, service::SwarmService,
    };

    let container: Container = serde_json::from_value(serde_json::json!({
      "Id": "c0ffee",
      "Path": "/entrypoint.sh",
      "Args": ["--password", "hunter2"],
      "State": { "Status": "running", "Running": true },
      "Mounts": [{ "Type": "bind", "Source": "/srv/hunter2", "Destination": "/data" }],
      "Config": {
        "Env": ["DB_PASSWORD=hunter2", "MODE=literal"],
        "Cmd": ["serve", "--token=hunter2"],
        "Entrypoint": ["/entrypoint.sh"],
        "Labels": { "komodo.secret": "hunter2", "komodo.other": "literal" },
        "Healthcheck": { "Test": ["CMD", "check", "hunter2"] },
      },
    }))
    .unwrap();
    let service: SwarmService =
      serde_json::from_value(serde_json::json!({
        "ID": "s3rvice",
        "State": "Healthy",
        "Spec": {
          "Name": "web",
          "Labels": { "token": "hunter2" },
          "TaskTemplate": {
            "ContainerSpec": {
              "Env": ["DB_PASSWORD=hunter2", "MODE=literal"],
              "Args": ["--password", "hunter2"],
            },
          },
        },
      }))
      .unwrap();

    check_inspect_by_access(&container, "MODE=literal").await;
    check_inspect_by_access(&service, "MODE=literal").await;
  }

  /// An inspect `answer` holding the known secret (`hunter2`) and the
  /// text `kept`, as each permission on the resource is returned it:
  /// Write as it is; Inspect with Read (and Read alone) with the
  /// secret masked as `<DB_PASSWORD>`, nothing else changed, and the
  /// answer read back into its type.
  async fn check_inspect_by_access<A>(answer: &A, kept: &str)
  where
    A: Serialize
      + DeserializeOwned
      + Clone
      + PartialEq
      + std::fmt::Debug,
  {
    use crate::helpers::contents::FileContentsAccess;

    let plain = serde_json::to_string(answer).unwrap();
    assert!(plain.contains("hunter2"), "{plain}");
    assert!(plain.contains(kept), "{plain}");
    for (permission, masked) in [
      (PermissionLevel::Write.into(), false),
      (PermissionLevel::Read.inspect(), true),
      (PermissionLevel::Read.into(), true),
    ] {
      // As inspect_for_user decides it (user_can_open_secrets):
      // Write sees the secrets, as for the config contents.
      let write = FileContentsAccess::from_permission(&permission)
        == FileContentsAccess::Write;
      assert_eq!(write, !masked);
      let returned = inspect_for_access(
        answer.clone(),
        write,
        &mut Some(known_masker()),
      )
      .await
      .unwrap();
      let json = serde_json::to_string(&returned).unwrap();
      if !masked {
        assert_eq!(&returned, answer);
        continue;
      }
      assert!(!json.contains("hunter2"), "{json}");
      assert!(json.contains("<DB_PASSWORD>"), "{json}");
      assert!(json.contains(kept), "{json}");
      // As values: the order of a map's entries (the labels) isn't
      // kept between two serializations.
      assert_eq!(
        serde_json::to_value(&returned).unwrap(),
        serde_json::from_str::<serde_json::Value>(
          &plain.replace("hunter2", "<DB_PASSWORD>")
        )
        .unwrap(),
        "only the secret changed"
      );
    }
  }

  /// The inspects of a Server (container, image and its history,
  /// network, volume) and of a Swarm (the swarm, node, service, task,
  /// secret, config, stack) follow the same rule, by Write on the
  /// Server / Swarm: each answer type takes the mask in the texts
  /// which can hold a secret (an image's environment, a build arg in
  /// its history, a volume's or network's driver options, a config's
  /// data, labels), and reads back.
  #[tokio::test]
  async fn server_and_swarm_inspects_are_masked_below_write() {
    use std::collections::HashMap;

    use komodo_client::entities::docker::{
      config::{ConfigSpec, SwarmConfigDetails},
      image::{Image, ImageConfig, ImageHistoryResponseItem},
      network::Network,
      node::{NodeSpec, SwarmNode},
      secret::{SecretSpec, SwarmSecret},
      service::SwarmServiceListItem,
      stack::SwarmStack,
      swarm::{SwarmInspectInfo, SwarmSpec},
      task::{
        SwarmTask, SwarmTaskListItem, TaskSpec, TaskSpecContainerSpec,
      },
      volume::Volume,
    };

    fn texts(entries: &[(&str, &str)]) -> HashMap<String, String> {
      entries
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
    }
    let env = || {
      vec![
        String::from("DB_PASSWORD=hunter2"),
        String::from("MODE=literal"),
      ]
    };
    let labels =
      || texts(&[("token", "hunter2"), ("mode", "literal")]);

    // A Server's.
    let image = Image {
      id: Some(String::from("sha256:c0ffee")),
      config: Some(ImageConfig {
        env: Some(env()),
        cmd: Some(vec![String::from("serve")]),
        labels: Some(labels()),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&image, "MODE=literal").await;
    let history = vec![
      ImageHistoryResponseItem {
        id: String::from("sha256:c0ffee"),
        created_by: String::from(
          "RUN |1 TOKEN=hunter2 /bin/sh -c make install # literal",
        ),
        ..Default::default()
      },
      ImageHistoryResponseItem {
        created_by: String::from("CMD [\"serve\"]"),
        ..Default::default()
      },
    ];
    check_inspect_by_access(&history, "make install # literal").await;
    let network = Network {
      name: Some(String::from("backend")),
      driver: Some(String::from("bridge")),
      options: texts(&[("encryption.key", "hunter2")]),
      labels: labels(),
      ..Default::default()
    };
    check_inspect_by_access(&network, "literal").await;
    let volume = Volume {
      name: String::from("media"),
      driver: String::from("local"),
      mountpoint: String::from("/var/lib/docker/volumes/media/_data"),
      options: texts(&[
        ("type", "cifs"),
        ("o", "addr=nas,username=media,password=hunter2"),
      ]),
      labels: labels(),
      ..Default::default()
    };
    check_inspect_by_access(&volume, "addr=nas,username=media").await;

    // A Swarm's.
    let swarm = SwarmInspectInfo {
      id: Some(String::from("sw4rm")),
      spec: Some(SwarmSpec {
        name: Some(String::from("default")),
        labels: Some(labels()),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&swarm, "literal").await;
    let node = SwarmNode {
      id: Some(String::from("n0de")),
      spec: Some(NodeSpec {
        labels: Some(labels()),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&node, "literal").await;
    let task = SwarmTask {
      id: Some(String::from("t4sk")),
      spec: Some(TaskSpec {
        container_spec: Some(TaskSpecContainerSpec {
          image: Some(String::from("nginx:1.27")),
          env: Some(env()),
          args: Some(vec![
            String::from("--password"),
            String::from("hunter2"),
          ]),
          ..Default::default()
        }),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&task, "MODE=literal").await;
    let secret = SwarmSecret {
      id: Some(String::from("s3cret")),
      spec: Some(SecretSpec {
        name: Some(String::from("db_password")),
        labels: Some(labels()),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&secret, "literal").await;
    // Periphery returns a config's data decoded, as written.
    let config = SwarmConfigDetails {
      id: Some(String::from("c0nfig")),
      spec: Some(ConfigSpec {
        name: Some(String::from("app.conf")),
        data: Some(String::from(
          "password = hunter2\nmode = literal\n",
        )),
        ..Default::default()
      }),
      ..Default::default()
    };
    check_inspect_by_access(&config, "mode = literal").await;
    // InspectSwarmStack, and a Stack's InspectStackSwarmInfo.
    let stack = SwarmStack {
      name: String::from("web"),
      services: vec![SwarmServiceListItem {
        name: Some(String::from("web_app")),
        image: Some(String::from(
          "registry.example.com/hunter2/app:literal",
        )),
        ..Default::default()
      }],
      tasks: vec![SwarmTaskListItem {
        name: Some(String::from("web_app.1")),
        ..Default::default()
      }],
      ..Default::default()
    };
    check_inspect_by_access(&stack, "app:literal").await;
  }

  /// A secret Variable whose whole value is a keyword of the answer
  /// (a container state, `running`): the answer masked everywhere
  /// doesn't read back, as the state field takes only its keywords.
  /// The keyword stays there (it is no secret), every free text
  /// holding the same word is masked, the real secret beside it too,
  /// and the answer reads back.
  #[tokio::test]
  async fn keywords_a_secret_holds_stay_in_the_inspect() {
    use komodo_client::entities::docker::container::{
      Container, ContainerStateStatusEnum,
    };

    let masker = SecretMasker::new(
      &[
        (String::from("DB_PASSWORD"), String::from("hunter2")),
        (String::from("STATE_WORD"), String::from("running")),
      ]
      .into(),
    );
    let container: Container = serde_json::from_value(serde_json::json!({
      "Id": "c0ffee",
      "State": { "Status": "running", "Running": true },
      "Config": {
        "Env": ["DB_PASSWORD=hunter2", "WHEN=running", "MODE=literal"],
        "Cmd": ["serve", "--if", "running"],
      },
    }))
    .unwrap();
    // Masked everywhere, the state doesn't read back.
    let mut everywhere = serde_json::to_value(&container).unwrap();
    mask_strings(
      &mut everywhere,
      &masker,
      &mut Vec::new(),
      &mut Vec::new(),
    );
    assert!(serde_json::from_value::<Container>(everywhere).is_err());

    let returned =
      inspect_for_access(container, false, &mut Some(masker))
        .await
        .unwrap();
    assert_eq!(
      returned.state.as_ref().unwrap().status,
      ContainerStateStatusEnum::Running
    );
    let config = returned.config.as_ref().unwrap();
    assert_eq!(
      config.env,
      [
        "DB_PASSWORD=<DB_PASSWORD>",
        "WHEN=<STATE_WORD>",
        "MODE=literal"
      ]
    );
    assert_eq!(config.cmd, ["serve", "--if", "<STATE_WORD>"]);
    assert_eq!(returned.id.as_deref(), Some("c0ffee"));
  }

  /// K10-5 / D-K3: what each user is returned of the config contents
  /// of each resource type which has them, by their permission on the
  /// resource: Write (or admin) as they are; Inspect and Read alike,
  /// each masked with the secrets Core knows, a Build's secret args
  /// withheld.
  #[tokio::test]
  async fn config_contents_by_access() {
    use crate::helpers::contents::FileContentsAccess;
    use komodo_client::entities::permission::PermissionLevel;

    async fn check<T: KomodoResource>(mut config: T::Config) {
      for (_, value) in T::config_contents(&mut config) {
        *value = format!("TOKEN=hunter2\nLINE=[[VAR]]\n{value}");
      }
      let plain = config_values::<T>(&config);
      let fields = config_fields_of::<T>(&config);
      for (permission, access) in [
        (PermissionLevel::Write.into(), FileContentsAccess::Write),
        (
          PermissionLevel::Read.inspect(),
          FileContentsAccess::Inspect,
        ),
        (PermissionLevel::Read.into(), FileContentsAccess::None),
      ] {
        assert_eq!(
          FileContentsAccess::from_permission(&permission),
          access
        );
        let mut returned = config.clone();
        config_contents_for_access::<T>(
          &mut returned,
          access == FileContentsAccess::Write,
          &mut Some(known_masker()),
        )
        .await
        .unwrap();
        let values = config_values::<T>(&returned);
        if access == FileContentsAccess::Write {
          assert_eq!(values, plain);
          continue;
        }
        for ((field, value), plain) in
          fields.iter().zip(&values).zip(&plain)
        {
          if WITHHELD_CONTENTS.contains(field) {
            assert_eq!(value, REDACTED, "{field}");
          } else {
            assert_eq!(
              *value,
              plain.replace("hunter2", "<DB_PASSWORD>"),
              "{field}"
            );
            // References stay.
            assert!(value.contains("[[VAR]]"), "{field}");
          }
          assert!(!value.contains("hunter2"), "{field}");
        }
      }
      // Empty contents stay empty, and need no masker.
      let mut empty = T::Config::default();
      config_contents_for_access::<T>(&mut empty, false, &mut None)
        .await
        .unwrap();
      assert!(
        config_values::<T>(&empty).iter().all(String::is_empty)
      );
    }

    check::<Deployment>(deployment_config()).await;
    check::<Stack>(stack_config()).await;
    check::<Repo>(repo_config()).await;
    check::<Build>(build_config()).await;
    check::<ResourceSync>(sync_config()).await;
    check::<Action>(action_config()).await;
  }

  /// K-B-5: what a TOML export gives of the config contents of each
  /// resource type which has them. With Write (or as admin): as they
  /// are. Without: a field holding a known secret is [REDACTED] as a
  /// whole, exactly where [mask_config] writes a `<NAME>` into it; a
  /// field holding none (a reference, the placeholder of a secret) is
  /// as it is; a Build's secret args are withheld either way. So no
  /// `<NAME>` reaches a sync file, where a Sync would write it into
  /// the resource.
  #[tokio::test]
  async fn export_redacts_a_content_holding_a_known_secret() {
    async fn check<T: KomodoResource>(config: T::Config) {
      let fields = config_fields_of::<T>(&config);
      assert!(!fields.is_empty());
      // The fixture, every field holding the secret, and none.
      let mut holding = config.clone();
      for (_, value) in T::config_contents(&mut holding) {
        *value = format!("{value}TOKEN=hunter2\n");
      }
      let mut holding_none = config.clone();
      for (_, value) in T::config_contents(&mut holding_none) {
        *value =
          String::from("REF=[[DB_PASSWORD]]\nSHOWN=<DB_PASSWORD>\n");
      }
      let mut redacted_fields = 0;
      let mut plain_fields = 0;
      for config in [config, holding, holding_none] {
        let plain = config_values::<T>(&config);

        let mut returned = config.clone();
        config_contents_for_export::<T>(
          &mut returned,
          true,
          &mut Some(known_masker()),
        )
        .await
        .unwrap();
        assert_eq!(config_values::<T>(&returned), plain);

        let mut returned = config.clone();
        config_contents_for_export::<T>(
          &mut returned,
          false,
          &mut Some(known_masker()),
        )
        .await
        .unwrap();
        let mut viewed = config.clone();
        mask_config::<T>(&mut viewed, &known_masker());
        for (((field, value), plain), viewed) in fields
          .iter()
          .zip(config_values::<T>(&returned))
          .zip(&plain)
          .zip(config_values::<T>(&viewed))
        {
          let hidden = WITHHELD_CONTENTS.contains(field)
            || plain.contains("hunter2");
          // Redacted exactly where the view is masked or withheld.
          assert_eq!(hidden, viewed != *plain, "{field}");
          if hidden {
            assert_eq!(value, REDACTED, "{field}");
            redacted_fields += 1;
          } else {
            assert_eq!(value, *plain, "{field}");
            plain_fields += 1;
          }
        }
      }
      // Both outcomes were seen for the type, but for a type whose
      // every content is withheld.
      assert!(redacted_fields > 0);
      assert!(
        plain_fields > 0
          || fields.iter().all(|f| WITHHELD_CONTENTS.contains(f))
      );
      // Empty contents stay empty, and need no masker.
      let mut empty = T::Config::default();
      config_contents_for_export::<T>(&mut empty, false, &mut None)
        .await
        .unwrap();
      assert!(
        config_values::<T>(&empty).iter().all(String::is_empty)
      );
    }

    check::<Deployment>(deployment_config()).await;
    check::<Stack>(stack_config()).await;
    check::<Repo>(repo_config()).await;
    check::<Build>(build_config()).await;
    check::<ResourceSync>(sync_config()).await;
    check::<Action>(action_config()).await;

    // A Stack: the environment holds the secret, the compose file
    // none. No secret known: all as they are.
    let mut stack = stack_config();
    redact_masked_config::<Stack>(&mut stack, &known_masker());
    assert_eq!(stack.environment, REDACTED);
    assert_eq!(stack.file_contents, stack_config().file_contents);
    let mut stack = stack_config();
    redact_masked_config::<Stack>(
      &mut stack,
      &SecretMasker::new(&Default::default()),
    );
    assert_eq!(stack.environment, stack_config().environment);
  }

  /// Only a Build's secret args are withheld, and they are config
  /// contents of the registry.
  #[test]
  fn only_the_secret_args_are_withheld() {
    assert_eq!(WITHHELD_CONTENTS, [encryption::BUILD_SECRET_ARGS]);
    let mut config = build_config();
    let withheld = withheld_contents::<Build>(&mut config)
      .into_iter()
      .map(|(field, value)| (field, value.clone()))
      .collect::<Vec<_>>();
    assert_eq!(
      withheld,
      [(encryption::BUILD_SECRET_ARGS, build_config().secret_args)]
    );
    assert!(
      withheld_contents::<Stack>(&mut stack_config()).is_empty()
    );
    let mut partial: PartialBuildConfig = build_config().into();
    assert_eq!(
      partial_withheld_contents::<Build>(&mut partial).len(),
      1
    );
    assert!(
      partial_withheld_contents::<Build>(
        &mut PartialBuildConfig::default()
      )
      .is_empty()
    );
  }

  #[test]
  fn partial_accessors_only_yield_present_contents() {
    assert!(
      partial_fields_of::<Stack>(&PartialStackConfig::default())
        .is_empty()
    );
    assert_eq!(
      partial_fields_of::<Stack>(&PartialStackConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::STACK_FILE_CONTENTS]
    );
    assert_eq!(
      partial_fields_of::<Stack>(&PartialStackConfig {
        environment: Some(String::new()),
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![
        encryption::STACK_ENVIRONMENT,
        encryption::STACK_FILE_CONTENTS
      ]
    );
    assert_eq!(
      partial_fields_of::<Build>(&PartialBuildConfig {
        dockerfile: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::BUILD_DOCKERFILE]
    );
    assert_eq!(
      partial_fields_of::<Build>(&PartialBuildConfig {
        secret_args: Some(String::new()),
        build_args: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::BUILD_SECRET_ARGS]
    );
    assert_eq!(
      partial_fields_of::<Repo>(&PartialRepoConfig {
        environment: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::REPO_ENVIRONMENT]
    );
    assert_eq!(
      partial_fields_of::<ResourceSync>(&PartialResourceSyncConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::RESOURCE_SYNC_FILE_CONTENTS]
    );
    assert_eq!(
      partial_fields_of::<Action>(&PartialActionConfig {
        file_contents: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::ACTION_FILE_CONTENTS]
    );
  }

  #[test]
  fn empty_and_missing_values_stay_as_they_are() {
    encryption::init_test_keys();
    let mut info = StackInfo {
      deployed_contents: Some(vec![file("empty", "")]),
      deployed_config: Some(String::new()),
      ..Default::default()
    };
    seal_info::<Stack>(ID, &mut info).unwrap();
    assert_eq!(info.deployed_contents.unwrap()[0].contents, "");
    assert_eq!(info.deployed_config.unwrap(), "");
    let mut none = StackInfo::default();
    seal_info::<Stack>(ID, &mut none).unwrap();
    assert!(none.deployed_contents.is_none());
    assert!(none.deployed_config.is_none());
    assert!(none.remote_contents.is_none());
    assert!(none.remote_errors.is_none());

    let mut config = StackConfig::default();
    seal_config::<Stack>(ID, &mut config).unwrap();
    assert_eq!(config.environment, "");
    assert_eq!(config.file_contents, "");
    let mut partial = PartialStackConfig {
      environment: Some(String::new()),
      ..Default::default()
    };
    seal_partial_config::<Stack>(ID, &mut partial).unwrap();
    assert_eq!(partial.environment.as_deref(), Some(""));
    assert!(partial.file_contents.is_none());
  }

  /// The rest of the info / config is left alone.
  #[test]
  fn only_the_contents_are_sealed() {
    encryption::init_test_keys();
    let mut info = stack_info();
    seal_info::<Stack>(ID, &mut info).unwrap();
    assert_eq!(info.deployed_hash.as_deref(), Some("abc1234"));
    let files = info.deployed_contents.unwrap();
    assert_eq!(files[0].path, "compose.yaml");
    assert_eq!(files[1].path, ".env");
    let remote = info.remote_contents.unwrap();
    assert_eq!(remote[0].path, "compose.yaml");
    let mut sync = sync_info();
    seal_info::<ResourceSync>(ID, &mut sync).unwrap();
    assert_eq!(sync.pending_hash.as_deref(), Some("abc1234"));
    assert_eq!(sync.remote_contents[0].path, "resources.toml");
    assert_eq!(sync.remote_contents[0].resource_path, "/");
    // Of the pending view, only the texts.
    assert_eq!(
      sync.resource_updates[1].target,
      ResourceTarget::Stack(String::from(OTHER_ID))
    );
    let DiffData::Create { name, .. } =
      &sync.resource_updates[0].data
    else {
      panic!("not a create")
    };
    assert_eq!(name, "api");
    let mut build = build_info();
    seal_info::<Build>(ID, &mut build).unwrap();
    assert_eq!(build.remote_path.as_deref(), Some("Dockerfile"));

    // The config secrets are sealed on their own ([super::secrets]),
    // and the build args are part of the image.
    let mut config = stack_config();
    seal_config::<Stack>(ID, &mut config).unwrap();
    assert_eq!(config.webhook_secret, "hook");
    assert_eq!(config.server_id, "server");
    let mut config = build_config();
    seal_config::<Build>(ID, &mut config).unwrap();
    assert_eq!(config.build_args, "  VERSION = 1\n");
  }

  /// Every accessor names exactly the fields the startup sweep
  /// encrypts, so values written and swept agree.
  #[test]
  fn accessor_fields_match_the_sweep_registry() {
    let mut accessed = Vec::new();
    let stack_config = StackConfig {
      inline_files: vec![FileContents {
        path: "child.yaml".into(),
        contents: String::new(),
      }],
      ..Default::default()
    };
    for (fields, entity) in [
      (fields_of::<Stack>(&stack_info()), "Stack"),
      (fields_of::<ResourceSync>(&sync_info()), "ResourceSync"),
      (fields_of::<Build>(&build_info()), "Build"),
      (
        config_fields_of::<Deployment>(&Default::default()),
        "Deployment",
      ),
      (config_fields_of::<Stack>(&stack_config), "Stack"),
      (config_fields_of::<Repo>(&Default::default()), "Repo"),
      (config_fields_of::<Build>(&Default::default()), "Build"),
      (
        config_fields_of::<ResourceSync>(&Default::default()),
        "ResourceSync",
      ),
      (config_fields_of::<Action>(&Default::default()), "Action"),
    ] {
      assert!(fields.iter().all(|field| field.entity == entity));
      // An info accessor yields a field once per file.
      let mut fields = fields;
      fields.sort_by_key(|f| (f.entity, f.path));
      fields.dedup();
      for field in fields {
        // The info and config accessors name distinct fields.
        assert!(!accessed.contains(&field), "{field}");
        accessed.push(field);
      }
    }
    accessed.sort_by_key(|f| (f.entity, f.path));
    let mut registry = database::encryption::contents_registry()
      .into_iter()
      .map(|field| field.field)
      .collect::<Vec<_>>();
    registry.sort_by_key(|f| (f.entity, f.path));
    assert_eq!(accessed, registry);

    // The other resource types cache no contents.
    assert!(fields_of::<Deployment>(&Default::default()).is_empty());
    assert!(fields_of::<Repo>(&Default::default()).is_empty());
    assert!(fields_of::<Action>(&Default::default()).is_empty());
    assert!(fields_of::<Server>(&Default::default()).is_empty());
    // And these have no config contents.
    assert!(
      config_fields_of::<Server>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Swarm>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Builder>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Alerter>(&Default::default()).is_empty()
    );
    assert!(
      config_fields_of::<Procedure>(&Default::default()).is_empty()
    );
  }
}
