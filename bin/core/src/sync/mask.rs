//! Masks the secret values in the Resource Sync file contents
//! for users without Write on the Sync.
//!
//! After CommitSync, the file contents of a Sync hold the full admin
//! export: the secret Variable values and the resource secrets
//! (webhook secrets, alerter endpoint urls) in plaintext.
//! For users without Write on the Sync,
//! every secret value in the contents (`config.file_contents`,
//! `info.remote_contents`), and in what is computed from them (the
//! remote errors, the pending diffs and error), is replaced with the
//! [REDACTED] placeholder. The masked secrets are:
//!
//! - The secrets declared in the contents: the value of each Variable
//!   with `is_secret = true`, and each resource secret field
//!   ([KomodoResource::partial_config_secrets]), parsed with the
//!   parser the sync uses.
//! - The secrets Core knows ([known_secrets]): the secret Variable
//!   values, the Core config secrets, and the current config secrets
//!   of every resource. Contents which don't parse (eg. an exported
//!   value with a backslash, which the export doesn't escape) still
//!   have these masked.
//!
//! Only the contents returned to the user are masked, the stored
//! contents are unchanged. Masked contents copied into a sync are
//! harmless: a [REDACTED] resource secret keeps the current value
//! ([crate::resource::secrets]), and so does a [REDACTED] Variable
//! value ([crate::sync::variables]). The update logs which quote the
//! contents (anyone who can read the Sync sees them) are masked the
//! same way ([sync_contents_mask]).
//!
//! Every non empty value is masked, however short. A very short value
//! can be guessed from where the masks fall, and masking it can mangle
//! the rest of the (read only) view, but left in plaintext it would
//! show outright wherever it is used.

use std::{
  any::Any,
  collections::{HashMap, hash_map::Entry},
};

use database::encryption::REDACTED;
use komodo_client::entities::{
  ResourceTarget, ResourceTargetVariant,
  action::Action,
  alerter::Alerter,
  build::Build,
  builder::Builder,
  deployment::Deployment,
  permission::PermissionLevel,
  procedure::Procedure,
  repo::Repo,
  server::Server,
  stack::{Stack, StackConfig},
  swarm::Swarm,
  sync::{DiffData, ResourceSync, ResourceSyncConfig},
  user::User,
};

use crate::{
  helpers::{
    all_resources::AllResourcesById,
    contents::{
      FileContentsAccess, FileContentsPermits,
      strip_sync_info_contents, user_file_contents_access,
    },
    mask::SecretMasker,
  },
  permission::{ListPermits, load_list_permits},
  resource::{
    KomodoResource,
    contents::{
      config_contents_for_access, open_info,
      partial_withheld_contents,
    },
    diff_texts,
    secrets::open_or_redact_config,
  },
  state::all_resources_cache,
  sync::deserialize_resources_toml,
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

/// Opens the config secrets and the (encrypted) file contents for
/// admins and users with Write on the Sync. Redacts the config
/// secrets and masks the file contents for everyone else, and
/// removes the file contents for users without the Inspect
/// permission on the Sync ([sync_contents_for_access], see
/// [crate::helpers::contents]). The pending view is masked where it
/// quotes a resource the user can't write ([sync_for_user]).
pub async fn open_or_mask_sync_for_user(
  sync: &mut ResourceSync,
  user: &User,
) -> anyhow::Result<()> {
  let access = if user.admin {
    FileContentsAccess::Write
  } else {
    user_file_contents_access::<ResourceSync>(user, &sync.id).await?
  };
  open_or_redact_config::<ResourceSync>(
    &sync.id,
    &mut sync.config,
    access == FileContentsAccess::Write,
  );
  sync_for_user(sync, user, access, &mut SyncReads::default()).await
}

/// For full Sync lists: the same as [open_or_mask_sync_for_user] for
/// the file contents, with the permissions loaded once for the list.
pub async fn mask_sync_list_for_user(
  syncs: &mut [ResourceSync],
  user: &User,
) -> anyhow::Result<()> {
  if syncs.is_empty() {
    return Ok(());
  }
  let mut reads = SyncReads::default();
  if user.admin {
    for sync in syncs {
      sync_for_user(
        sync,
        user,
        FileContentsAccess::Write,
        &mut reads,
      )
      .await?;
    }
    return Ok(());
  }
  let mut permits =
    FileContentsPermits::load::<ResourceSync>(user).await?;
  for sync in syncs {
    let access = permits.access::<ResourceSync>(sync).await?;
    sync_for_user(sync, user, access, &mut reads).await?;
  }
  Ok(())
}

/// What the reads of one or more Syncs load once, on first use: the
/// secrets Core knows, the masker of the config contents, and the
/// user's Write permits on each resource type a pending view quotes.
#[derive(Default)]
pub struct SyncReads {
  known: Option<Vec<String>>,
  masker: Option<SecretMasker>,
  write: HashMap<ResourceTargetVariant, ListPermits>,
}

/// The (encrypted) Sync for a user with `access` on it: its files
/// ([sync_contents_for_access]), its config contents
/// ([config_contents_for_access], as every resource's) and its
/// pending view ([mask_pending_view_for_user]).
async fn sync_for_user(
  sync: &mut ResourceSync,
  user: &User,
  access: FileContentsAccess,
  reads: &mut SyncReads,
) -> anyhow::Result<()> {
  let write = access == FileContentsAccess::Write;
  sync_contents_for_access(sync, access, &mut reads.known).await?;
  config_contents_for_access::<ResourceSync>(
    &mut sync.config,
    write,
    &mut reads.masker,
  )
  .await?;
  mask_pending_view_for_user(sync, user, write, reads).await
}

/// The (encrypted) Sync file contents for a user with `access`, what
/// GetResourceSync and ListFullResourceSyncs return: opened for Write
/// and Inspect, removed for anyone else, and without Write masked
/// ([mask_sync]: the contents, the remote errors and the pending
/// view). The (encrypted) pending view is opened for everyone. The
/// secrets Core knows are loaded on first use into `known`, so a list
/// loads them once, and only when a Sync needs them.
pub async fn sync_contents_for_access(
  sync: &mut ResourceSync,
  access: FileContentsAccess,
  known: &mut Option<Vec<String>>,
) -> anyhow::Result<()> {
  if access == FileContentsAccess::None {
    strip_sync_info_contents(&mut sync.info)
  }
  // The files (if kept) and the pending view (stored encrypted too,
  // it quotes the configs a run would change).
  open_info::<ResourceSync>(&sync.id, &mut sync.info);
  if access != FileContentsAccess::Write {
    let known = match known {
      Some(known) => known,
      None => known.insert(known_secrets().await?),
    };
    mask_sync(sync, known);
  }
  Ok(())
}

/// Masks the (opened) pending resource diffs which quote the config
/// of a resource the user can't write, as the user is returned that
/// resource's config contents ([mask_config]): the diffs of an
/// existing resource the user lacks Write on, and without Write on
/// the Sync every diff (a new resource's config comes from the sync
/// files). Admins see them as they are. The Variable diffs are left as
/// they are: secret values are redacted there for everyone, and the
/// other values are readable by every user.
///
/// [mask_config]: crate::resource::contents::mask_config
pub async fn mask_pending_view_for_user(
  sync: &mut ResourceSync,
  user: &User,
  sync_write: bool,
  reads: &mut SyncReads,
) -> anyhow::Result<()> {
  if user.admin || sync.info.resource_updates.is_empty() {
    return Ok(());
  }
  let all = all_resources_cache().load();
  for diff in &mut sync.info.resource_updates {
    let plain = sync_write
      && match diff.target.extract_variant_id() {
        (_, id) if id.is_empty() => true,
        _ => {
          user_can_write_target(
            user,
            &diff.target,
            &all,
            &mut reads.write,
          )
          .await?
        }
      };
    if plain {
      continue;
    }
    let masker = match &mut reads.masker {
      Some(masker) => masker,
      None => reads.masker.insert(SecretMasker::load().await?),
    };
    for text in diff_texts(&mut diff.data) {
      *text = masker.mask(text);
    }
  }
  Ok(())
}

/// Whether the user can write the resource (found in the all
/// resources cache, `all`), with the permits loaded once per type.
async fn user_can_write_target(
  user: &User,
  target: &ResourceTarget,
  all: &AllResourcesById,
  permits: &mut HashMap<ResourceTargetVariant, ListPermits>,
) -> anyhow::Result<bool> {
  async fn can_write<T: KomodoResource>(
    user: &User,
    id: &str,
    all: &AllResourcesById,
    permits: &mut HashMap<ResourceTargetVariant, ListPermits>,
  ) -> anyhow::Result<bool> {
    // Gone since the view was computed: nothing to show it to.
    let Some(resource) = T::cached(all).get(id) else {
      return Ok(false);
    };
    let permits = match permits.entry(T::resource_type()) {
      Entry::Occupied(entry) => entry.into_mut(),
      Entry::Vacant(entry) => entry.insert(
        load_list_permits::<T>(user, PermissionLevel::Write.into())
          .await?,
      ),
    };
    permits.permitted::<T>(resource).await
  }
  match target {
    ResourceTarget::System(_) => Ok(false),
    ResourceTarget::Server(id) => {
      can_write::<Server>(user, id, all, permits).await
    }
    ResourceTarget::Swarm(id) => {
      can_write::<Swarm>(user, id, all, permits).await
    }
    ResourceTarget::Stack(id) => {
      can_write::<Stack>(user, id, all, permits).await
    }
    ResourceTarget::Deployment(id) => {
      can_write::<Deployment>(user, id, all, permits).await
    }
    ResourceTarget::Build(id) => {
      can_write::<Build>(user, id, all, permits).await
    }
    ResourceTarget::Repo(id) => {
      can_write::<Repo>(user, id, all, permits).await
    }
    ResourceTarget::Procedure(id) => {
      can_write::<Procedure>(user, id, all, permits).await
    }
    ResourceTarget::Action(id) => {
      can_write::<Action>(user, id, all, permits).await
    }
    ResourceTarget::Builder(id) => {
      can_write::<Builder>(user, id, all, permits).await
    }
    ResourceTarget::Alerter(id) => {
      can_write::<Alerter>(user, id, all, permits).await
    }
    ResourceTarget::ResourceSync(id) => {
      can_write::<ResourceSync>(user, id, all, permits).await
    }
  }
}

/// The secret values Core knows: the (decrypted) secret Variable
/// values, the Core config secrets, and the (decrypted) config
/// secrets of every resource, so the resource secrets exported into
/// the contents are masked whether or not the contents parse.
pub async fn known_secrets() -> anyhow::Result<Vec<String>> {
  let VariablesAndSecrets { secrets, .. } =
    get_variables_and_secrets().await?;
  let mut known = secrets.into_values().collect::<Vec<_>>();
  known
    .extend(resource_config_secrets(&all_resources_cache().load()));
  Ok(known)
}

/// The config secrets of the resources (eg. the all resources cache),
/// decrypted. One which fails to decrypt is left out (the resource
/// reads log that).
fn resource_config_secrets(all: &AllResourcesById) -> Vec<String> {
  let mut secrets = Vec::new();
  macro_rules! collect {
    ($(($Type:ident, $field:ident)),* $(,)?) => {
      $(
        for resource in all.$field.values() {
          let mut config = resource.config.clone();
          for (field, value) in
            <$Type as KomodoResource>::config_secrets(&mut config)
          {
            if value.is_empty() {
              continue;
            }
            if let Ok(plaintext) =
              crate::encryption::open(value, field, &resource.id)
            {
              secrets.push(plaintext.to_string());
            }
          }
        }
      )*
    };
  }
  collect!(
    (Server, servers),
    (Swarm, swarms),
    (Stack, stacks),
    (Deployment, deployments),
    (Build, builds),
    (Repo, repos),
    (Procedure, procedures),
    (Action, actions),
    (Alerter, alerters),
    (Builder, builders),
    (ResourceSync, syncs),
  );
  secrets
}

/// The mask for text from Sync file contents, eg. an update log
/// quoting them: the [known_secrets], and the secrets declared in
/// `contents` if they parse, as [mask_sync] masks.
pub async fn sync_contents_mask(
  contents: &str,
) -> anyhow::Result<SecretMasker> {
  let mut secrets = known_secrets().await?;
  if let Ok(declared) = secrets_in_resources_toml(contents) {
    secrets.extend(declared);
  }
  Ok(SecretMasker::redacting(&secrets))
}

/// Masks the file contents of a Stack or Sync config (other configs
/// are left as they are) for the Create update log, which anyone who
/// can read the new resource sees: a Stack's as [SecretMasker] masks
/// them for users without Write on the Stack, a Sync's with
/// [sync_contents_mask]. If the secrets fail to load, the contents
/// are left out.
///
/// Generic over the config (rather than a [KomodoResource] method),
/// so resource creation only calls it on the config it logs.
pub async fn mask_config_file_contents_for_log<C: Any>(
  config: &mut C,
) {
  let config = config as &mut dyn Any;
  if let Some(config) = config.downcast_mut::<StackConfig>() {
    if config.file_contents.is_empty() {
      return;
    }
    match SecretMasker::load().await {
      Ok(masker) => {
        config.file_contents = masker.mask(&config.file_contents)
      }
      Err(e) => {
        warn!(
          "Failed to load secrets to mask the Stack file contents, left out of the log | {e:#}"
        );
        config.file_contents.clear();
      }
    }
  } else if let Some(config) =
    config.downcast_mut::<ResourceSyncConfig>()
  {
    if config.file_contents.is_empty() {
      return;
    }
    match sync_contents_mask(&config.file_contents).await {
      Ok(mask) => {
        config.file_contents = mask.mask(&config.file_contents)
      }
      Err(e) => {
        warn!(
          "Failed to load secrets to mask the Sync file contents, left out of the log | {e:#}"
        );
        config.file_contents.clear();
      }
    }
  }
}

/// Replaces the `known` secrets, and the secrets declared in the
/// Sync file contents, with [REDACTED] in the file contents and in
/// the pending view computed from them.
/// Returns whether anything was masked.
pub fn mask_sync(sync: &mut ResourceSync, known: &[String]) -> bool {
  let mut secrets = known.to_vec();
  let mut parsed = Vec::<&str>::new();
  for contents in std::iter::once(&sync.config.file_contents).chain(
    sync.info.remote_contents.iter().map(|file| &file.contents),
  ) {
    // A UI defined Sync has its contents in both.
    if contents.is_empty() || parsed.contains(&contents.as_str()) {
      continue;
    }
    parsed.push(contents);
    // Contents which don't parse still have the known secrets masked.
    if let Ok(declared) = secrets_in_resources_toml(contents) {
      secrets.extend(declared);
    }
  }

  let mask = SecretMasker::redacting(&secrets);
  if mask.is_empty() {
    return false;
  }

  let mut masked = false;
  let mut apply = |text: &mut String| {
    let res = mask.mask(text);
    if res != *text {
      *text = res;
      masked = true;
    }
  };

  apply(&mut sync.config.file_contents);
  // A parse error can quote the file.
  for file in sync
    .info
    .remote_contents
    .iter_mut()
    .chain(sync.info.remote_errors.iter_mut())
  {
    apply(&mut file.contents);
  }
  // The resource diffs have the resource secrets redacted, but
  // (eg. a Stack's compose file) can hold any other secret.
  for diff in sync
    .info
    .resource_updates
    .iter_mut()
    .map(|diff| &mut diff.data)
    .chain(sync.info.variable_updates.iter_mut())
  {
    match diff {
      DiffData::Create { proposed, .. } => apply(proposed),
      DiffData::Update { proposed, current } => {
        apply(proposed);
        apply(current);
      }
      DiffData::Delete { current } => apply(current),
    }
  }
  if let Some(error) = &mut sync.info.pending_error {
    apply(error);
  }

  masked
}

/// The secret values declared in Sync file contents (TOML): the
/// value of each Variable with `is_secret = true`, and each resource
/// secret field. Fails if the contents don't parse.
pub fn secrets_in_resources_toml(
  contents: &str,
) -> anyhow::Result<Vec<String>> {
  let mut resources = deserialize_resources_toml(contents)?;
  let mut secrets = Vec::new();
  macro_rules! collect {
    ($(($Type:ident, $field:ident)),* $(,)?) => {
      $(
        for resource in &mut resources.$field {
          secrets.extend(
            <$Type as KomodoResource>::partial_config_secrets(
              &mut resource.config,
            )
            .into_iter()
            .map(|(_, value)| std::mem::take(value)),
          );
          // A Build's secret args, withheld like a secret.
          secrets.extend(
            partial_withheld_contents::<$Type>(&mut resource.config)
              .into_iter()
              .map(|(_, value)| std::mem::take(value)),
          );
        }
      )*
    };
  }
  collect!(
    (Server, servers),
    (Swarm, swarms),
    (Stack, stacks),
    (Deployment, deployments),
    (Build, builds),
    (Repo, repos),
    (Procedure, procedures),
    (Action, actions),
    (Alerter, alerters),
    (Builder, builders),
    (ResourceSync, resource_syncs),
  );
  secrets.extend(
    resources
      .variables
      .into_iter()
      .filter(|variable| variable.is_secret)
      .map(|variable| variable.value),
  );
  secrets.retain(|value| !value.is_empty() && value != REDACTED);
  Ok(secrets)
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    ResourceTarget,
    sync::{ResourceDiff, SyncFileContents},
  };

  use crate::resource::secrets::seal_config;

  use super::*;

  fn mask_secrets_in_text(text: &str, secrets: &[String]) -> String {
    SecretMasker::redacting(secrets).mask(text)
  }

  fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
  }

  #[test]
  fn masks_secret_values() {
    let secrets = strings(&["hunter2", "abc123", ""]);
    assert_eq!(
      mask_secrets_in_text(
        "[[variable]]\nname = \"PASSWORD\"\nvalue = \"hunter2\"\nis_secret = true\n\n##\n\n[[stack]]\nconfig.webhook_secret = 'abc123'\n",
        &secrets
      ),
      format!(
        "[[variable]]\nname = \"PASSWORD\"\nvalue = \"{REDACTED}\"\nis_secret = true\n\n##\n\n[[stack]]\nconfig.webhook_secret = '{REDACTED}'\n"
      )
    );
    let contents = "[[server]]\nname = \"ünïcödé\"\n";
    assert_eq!(mask_secrets_in_text(contents, &secrets), contents);
    assert_eq!(mask_secrets_in_text(contents, &[]), contents);
    assert!(
      SecretMasker::redacting(&strings(&["", REDACTED])).is_empty()
    );
  }

  #[test]
  fn masks_escaped_forms() {
    let quoted = "p@ss\"word";
    let backslash = "C:\\secret\\path";
    let control = "tab\there\u{1}bell";
    let secrets = strings(&[quoted, backslash, control]);
    // Fully escaped, as a TOML basic string.
    assert_eq!(
      mask_secrets_in_text(
        "a = \"p@ss\\\"word\"\nb = \"C:\\\\secret\\\\path\"\nc = \"tab\\there\\u0001bell\"\n",
        &secrets
      ),
      format!(
        "a = \"{REDACTED}\"\nb = \"{REDACTED}\"\nc = \"{REDACTED}\"\n"
      )
    );
    // As the sync export writes it: only the quote escaped.
    let exported = "value = \"C:\\secret\\p@ss\\\"word\"";
    let secrets_ = &["C:\\secret\\p@ss\"word".to_string()];
    assert_eq!(
      mask_secrets_in_text(exported, secrets_),
      format!("value = \"{REDACTED}\"")
    );
    // As they are, in literal strings.
    assert_eq!(
      mask_secrets_in_text(
        "a = 'p@ss\"word'\nb = 'C:\\secret\\path'\n",
        &secrets
      ),
      format!("a = '{REDACTED}'\nb = '{REDACTED}'\n")
    );
  }

  #[test]
  fn masks_multi_line_values() {
    let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nab\n-----END PRIVATE KEY-----";
    let secrets = strings(&[pem]);
    // A multi-line string, as Komodo writes it.
    assert_eq!(
      mask_secrets_in_text(
        &format!("value = \"\"\"\n{pem}\"\"\""),
        &secrets
      ),
      format!("value = \"\"\"\n{REDACTED}\"\"\"")
    );
    // A basic string, escaped.
    assert_eq!(
      mask_secrets_in_text(
        &format!("value = \"{}\"", pem.replace('\n', "\\n")),
        &secrets
      ),
      format!("value = \"{REDACTED}\"")
    );
    // Indented, or with other line endings, line by line (a short
    // line filling a whole line too, as in the Stack files: it was
    // left as it was before the maskers were one).
    let indented = pem
      .lines()
      .map(|line| format!("  {line}\r\n"))
      .collect::<String>();
    assert_eq!(
      mask_secrets_in_text(&indented, &secrets),
      format!(
        "  {REDACTED}\r\n  {REDACTED}\r\n  {REDACTED}\r\n  {REDACTED}\r\n"
      )
    );
  }

  #[test]
  fn masks_overlapping_secrets() {
    // The longer secret is masked whole, in either order.
    for secrets in
      [strings(&["abc", "abcdef"]), strings(&["abcdef", "abc"])]
    {
      assert_eq!(
        mask_secrets_in_text("a=abcdef b=abc c=abcde", &secrets),
        format!("a={REDACTED} b={REDACTED} c={REDACTED}de")
      );
    }
    // Overlapping secrets are masked together,
    // leaving neither partly in plaintext.
    let secrets = strings(&["abcdef", "defghi"]);
    assert_eq!(
      mask_secrets_in_text("x abcdefghi x defghi", &secrets),
      format!("x {REDACTED} x {REDACTED}")
    );
  }

  #[test]
  fn leaves_placeholder_and_references() {
    let secrets =
      strings(&["###", "DB_PASSWORD", "stack", "PASS", "s3cr3t"]);
    let contents = format!(
      "[[stack]]\nname = \"stack\"\nconfig.environment = \"\"\"\nDB_PASSWORD=[[DB_PASSWORD]]\nOTHER=s3cr3t[[PASS]]\n\"\"\"\nconfig.webhook_secret = \"{REDACTED}\"\n"
    );
    let masked = mask_secrets_in_text(&contents, &secrets);
    assert_eq!(
      masked,
      format!(
        "[[stack]]\nname = \"{REDACTED}\"\nconfig.environment = \"\"\"\n{REDACTED}=[[DB_PASSWORD]]\nOTHER={REDACTED}[[PASS]]\n\"\"\"\nconfig.webhook_secret = \"{REDACTED}\"\n"
      )
    );
    // Idempotent.
    assert_eq!(mask_secrets_in_text(&masked, &secrets), masked);
    // Escaped references ('[[[NAME]]]') are left as well.
    assert_eq!(
      mask_secrets_in_text("[[[DB_PASSWORD]]]", &secrets),
      "[[[DB_PASSWORD]]]"
    );
  }

  #[test]
  fn finds_declared_secrets() {
    let contents = r#"
[[server]]
name = "server"
config.address = "https://periphery:8120"
config.passkey = "server-passkey"

[[repo]]
name = "repo"
config.webhook_secret = "repo-webhook"

[[stack]]
name = "stack"
config.webhook_secret = "stack-webhook"
config.file_contents = """
services:
  app:
    image: nginx
"""

[[build]]
name = "build"
config.secret_args = "NPM_TOKEN=npm-secret-arg"

[[alerter]]
name = "alerter"
config.endpoint.type = "Slack"
config.endpoint.params.url = "https://hooks.slack.com/services/xyz"

[[builder]]
name = "builder"
config.type = "Url"
config.params.address = "https://builder:8120"
config.params.passkey = "builder-passkey"

[[resource_sync]]
name = "sync"
config.webhook_secret = "PLACEHOLDER"

[[variable]]
name = "SECRET"
value = "variable-secret"
is_secret = true

[[variable]]
name = "PLAIN"
value = "not-a-secret"
"#;
    let contents = contents.replace("PLACEHOLDER", REDACTED);
    let mut found = secrets_in_resources_toml(&contents).unwrap();
    found.sort();
    // The Server / Url Builder `passkey` was removed in v2.4: a file
    // which still sets it parses, and it is no longer a secret field.
    // A Build's secret args are masked like a secret (D-K3), each
    // line of them too (as parsed: one per line).
    assert_eq!(
      found,
      strings(&[
        "NPM_TOKEN=npm-secret-arg\n",
        "https://hooks.slack.com/services/xyz",
        "repo-webhook",
        "stack-webhook",
        "variable-secret",
      ])
    );
    assert!(secrets_in_resources_toml("[[stack]\nname = ").is_err());
  }

  #[test]
  fn collects_resource_config_secrets() {
    crate::encryption::init_test_keys();
    let mut repo = Repo {
      id: String::from("65f0c0ffee65f0c0ffee65f0"),
      ..Default::default()
    };
    repo.config.webhook_secret = String::from("repo-webhook");
    seal_config::<Repo>(&repo.id, &mut repo.config).unwrap();
    assert_ne!(repo.config.webhook_secret, "repo-webhook");
    // Stored before encryption.
    let mut stack = Stack {
      id: String::from("65f0c0ffee65f0c0ffee65f1"),
      ..Default::default()
    };
    stack.config.webhook_secret = String::from("stack-webhook");
    // Sealed for another resource, fails to decrypt.
    let mut sync = ResourceSync {
      id: String::from("65f0c0ffee65f0c0ffee65f2"),
      ..Default::default()
    };
    sync.config.webhook_secret = String::from("sync-webhook");
    seal_config::<ResourceSync>(&repo.id, &mut sync.config).unwrap();
    let all = AllResourcesById {
      repos: [(repo.id.clone(), repo)].into(),
      stacks: [(stack.id.clone(), stack)].into(),
      syncs: [(sync.id.clone(), sync)].into(),
      ..Default::default()
    };
    let mut found = resource_config_secrets(&all);
    found.sort();
    assert_eq!(found, strings(&["repo-webhook", "stack-webhook"]));

    // Masked in contents which don't parse (the export doesn't
    // escape the backslash in the variable value).
    let contents = "[[repo]]\nname = \"repo\"\nconfig.webhook_secret = \"repo-webhook\"\n\n[[variable]]\nname = \"PATH\"\nvalue = \"C:\\secret\"\n";
    let error = secrets_in_resources_toml(contents).unwrap_err();
    assert!(format!("{error:#}").contains("escape"), "{error:#}");
    let mut sync = ResourceSync::default();
    sync.config.file_contents = contents.to_string();
    assert!(mask_sync(&mut sync, &found));
    assert_eq!(
      sync.config.file_contents,
      format!(
        "[[repo]]\nname = \"repo\"\nconfig.webhook_secret = \"{REDACTED}\"\n\n[[variable]]\nname = \"PATH\"\nvalue = \"C:\\secret\"\n"
      )
    );
  }

  #[test]
  fn masks_sync_contents_and_pending_view() {
    let contents = "[[variable]]\nname = \"DECLARED\"\nvalue = \"declared-secret\"\nis_secret = true\n\n[[variable]]\nname = \"PLAIN\"\nvalue = \"known-secret\"\n".to_string();
    let mut sync = ResourceSync::default();
    sync.config.file_contents = contents.clone();
    sync.info.remote_contents = vec![SyncFileContents {
      resource_path: String::new(),
      path: String::from("database file"),
      contents: contents.clone(),
    }];
    sync.info.resource_updates = vec![ResourceDiff {
      target: Default::default(),
      data: DiffData::Update {
        proposed: String::from("KEY=declared-secret"),
        current: String::from("KEY=known-secret"),
      },
    }];
    sync.info.pending_error = Some(String::from("known-secret"));

    assert!(mask_sync(&mut sync, &strings(&["known-secret"])));
    let masked = format!(
      "[[variable]]\nname = \"DECLARED\"\nvalue = \"{REDACTED}\"\nis_secret = true\n\n[[variable]]\nname = \"PLAIN\"\nvalue = \"{REDACTED}\"\n"
    );
    assert_eq!(sync.config.file_contents, masked);
    assert_eq!(sync.info.remote_contents[0].contents, masked);
    let DiffData::Update { proposed, current } =
      &sync.info.resource_updates[0].data
    else {
      unreachable!()
    };
    assert_eq!(proposed, &format!("KEY={REDACTED}"));
    assert_eq!(current, &format!("KEY={REDACTED}"));
    assert_eq!(sync.info.pending_error.as_deref(), Some(REDACTED));

    // Nothing left to mask.
    assert!(!mask_sync(&mut sync, &strings(&["known-secret"])));

    // Unparsable contents still have the known secrets masked.
    let mut sync = ResourceSync::default();
    sync.config.file_contents = String::from(
      "[[variable]\nvalue = \"declared-secret\" known-secret",
    );
    assert!(mask_sync(&mut sync, &strings(&["known-secret"])));
    assert_eq!(
      sync.config.file_contents,
      format!("[[variable]\nvalue = \"declared-secret\" {REDACTED}")
    );
  }

  /// K2-10: what GetResourceSync / ListFullResourceSyncs return of
  /// the (sealed) cached sync files, by access: opened for Write,
  /// opened and masked for Inspect, removed for anyone else; the
  /// config contents and the pending view masked without Write.
  #[tokio::test]
  async fn sync_contents_by_access() {
    crate::encryption::init_test_keys();
    let id = "65f0c0ffee65f0c0ffee65f2";
    let contents = "[[variable]]\nname = \"DECLARED\"\nvalue = \"declared-secret\"\nis_secret = true\n".to_string();
    let mut sync = ResourceSync {
      id: id.to_string(),
      ..Default::default()
    };
    sync.config.file_contents = contents.clone();
    sync.info.remote_contents = vec![SyncFileContents {
      resource_path: String::new(),
      path: String::from("sync.toml"),
      contents: contents.clone(),
    }];
    sync.info.pending_error = Some(String::from("known-secret"));
    // The pending view, stored encrypted too (K10-1).
    sync.info.resource_updates = vec![ResourceDiff {
      target: ResourceTarget::Stack(String::from("stack-id")),
      data: DiffData::Update {
        proposed: String::from(
          "environment = \"TOKEN=known-secret\"",
        ),
        current: String::from("environment = \"TOKEN=old\""),
      },
    }];
    sync.info.variable_updates = vec![DiffData::Create {
      name: String::from("VAR"),
      proposed: String::from("value = \"plain\""),
    }];
    let plain = sync.clone();
    crate::resource::contents::seal_info::<ResourceSync>(
      id,
      &mut sync.info,
    )
    .unwrap();
    let sealed = sync;
    // Nothing of the pending view is stored in plaintext.
    let stored = serde_json::to_string(&sealed.info).unwrap();
    for text in ["TOKEN=", "known-secret", "value = "] {
      assert!(!stored.contains(text), "{text}: {stored}");
    }
    let leaks = |sync: &ResourceSync| {
      let json = serde_json::to_string(sync).unwrap();
      json.contains("declared-secret")
        || json.contains("known-secret")
    };
    // Loaded already: no database needed.
    let known = || Some(strings(&["known-secret"]));

    let mut sync = sealed.clone();
    sync_contents_for_access(
      &mut sync,
      FileContentsAccess::Write,
      &mut None,
    )
    .await
    .unwrap();
    assert_eq!(
      serde_json::to_value(&sync).unwrap(),
      serde_json::to_value(&plain).unwrap()
    );

    let mut sync = sealed.clone();
    sync_contents_for_access(
      &mut sync,
      FileContentsAccess::Inspect,
      &mut known(),
    )
    .await
    .unwrap();
    let masked = format!(
      "[[variable]]\nname = \"DECLARED\"\nvalue = \"{REDACTED}\"\nis_secret = true\n"
    );
    assert_eq!(sync.info.remote_contents[0].contents, masked);
    assert_eq!(sync.config.file_contents, masked);
    assert_eq!(sync.info.pending_error.as_deref(), Some(REDACTED));
    assert!(!leaks(&sync));

    let mut sync = sealed.clone();
    sync_contents_for_access(
      &mut sync,
      FileContentsAccess::None,
      &mut known(),
    )
    .await
    .unwrap();
    assert!(sync.info.remote_contents.is_empty());
    assert!(sync.info.remote_errors.is_empty());
    assert_eq!(sync.config.file_contents, masked);
    assert_eq!(sync.info.pending_error.as_deref(), Some(REDACTED));
    assert!(!leaks(&sync));
    // The pending view is opened (then masked) without the files too.
    assert_eq!(
      serde_json::to_value(&sync.info.resource_updates).unwrap(),
      serde_json::json!([{
        "target": { "type": "Stack", "id": "stack-id" },
        "data": { "type": "Update", "data": {
          "proposed": format!("environment = \"TOKEN={REDACTED}\""),
          "current": "environment = \"TOKEN=old\"",
        } },
      }])
    );
    assert_eq!(
      serde_json::to_value(&sync.info.variable_updates).unwrap(),
      serde_json::to_value(&plain.info.variable_updates).unwrap()
    );
  }

  /// D-K3: the pending resource diffs are masked where they quote a
  /// resource the user can't write: every diff without Write on the
  /// Sync, an existing resource's without Write on it (one gone from
  /// the resources is masked too); a new resource's (from the sync
  /// files) is as it is with Write on the Sync. Admins see them all.
  #[tokio::test]
  async fn pending_diffs_are_masked_without_write_on_their_target() {
    let diffs = || {
      vec![
        ResourceDiff {
          target: ResourceTarget::Deployment(String::new()),
          data: DiffData::Create {
            name: String::from("new"),
            proposed: String::from("environment = \"DB=hunter2\""),
          },
        },
        ResourceDiff {
          target: ResourceTarget::Stack(String::from(
            "65f0c0ffee65f0c0ffee65ff",
          )),
          data: DiffData::Update {
            proposed: String::from("environment = \"DB=hunter2\""),
            current: String::from("environment = \"DB=old\""),
          },
        },
      ]
    };
    let sync = || ResourceSync {
      info: komodo_client::entities::sync::ResourceSyncInfo {
        resource_updates: diffs(),
        ..Default::default()
      },
      ..Default::default()
    };
    // Loaded already: no database needed.
    let reads = || SyncReads {
      masker: Some(SecretMasker::new(
        &[(String::from("DB"), String::from("hunter2"))].into(),
      )),
      ..Default::default()
    };
    let texts = |sync: &mut ResourceSync| {
      sync
        .info
        .resource_updates
        .iter_mut()
        .flat_map(|diff| {
          diff_texts(&mut diff.data).map(|text| text.clone())
        })
        .collect::<Vec<_>>()
    };
    let plain = texts(&mut sync());
    let masked = plain
      .iter()
      .map(|text| text.replace("hunter2", "<DB>"))
      .collect::<Vec<_>>();
    let admin = User {
      admin: true,
      ..Default::default()
    };
    let user = User::default();

    let mut viewed = sync();
    mask_pending_view_for_user(
      &mut viewed,
      &admin,
      false,
      &mut reads(),
    )
    .await
    .unwrap();
    assert_eq!(texts(&mut viewed), plain);

    let mut viewed = sync();
    mask_pending_view_for_user(
      &mut viewed,
      &user,
      false,
      &mut reads(),
    )
    .await
    .unwrap();
    assert_eq!(texts(&mut viewed), masked);

    let mut viewed = sync();
    mask_pending_view_for_user(
      &mut viewed,
      &user,
      true,
      &mut reads(),
    )
    .await
    .unwrap();
    assert_eq!(
      texts(&mut viewed),
      [plain[0].clone(), masked[1].clone(), masked[2].clone()]
    );
  }
}
