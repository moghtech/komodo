//! Masks the secret values in the Resource Sync file contents
//! for users without Write on the Sync.
//!
//! After CommitSync, the file contents of a Sync hold the full admin
//! export: the secret Variable values and the resource secrets
//! (webhook secrets, alerter endpoint urls, Server / Url Builder
//! passkeys) in plaintext. For users without Write on the Sync,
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

use std::any::Any;
use std::cmp::Reverse;
use std::fmt::Write as _;

use database::encryption::REDACTED;
use komodo_client::entities::{
  action::Action,
  alerter::Alerter,
  build::Build,
  builder::Builder,
  deployment::Deployment,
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
    query::{VariablesAndSecrets, get_variables_and_secrets},
    validations::MAX_VARIABLE_NAME_LENGTH,
  },
  resource::{
    KomodoResource,
    secrets::{open_or_redact_config, user_can_open_secrets},
  },
  stack::mask::SecretMasker,
  state::all_resources_cache,
  sync::deserialize_resources_toml,
};

/// Opens the config secrets and leaves the file contents as they are
/// for admins and users with Write on the Sync. Redacts the config
/// secrets and masks the file contents ([mask_sync]) for everyone else.
pub async fn open_or_mask_sync_for_user(
  sync: &mut ResourceSync,
  user: &User,
) -> anyhow::Result<()> {
  let open =
    user_can_open_secrets::<ResourceSync>(user, &sync.id).await?;
  open_or_redact_config::<ResourceSync>(
    &sync.id,
    &mut sync.config,
    open,
  );
  if !open {
    mask_sync(sync, &known_secrets().await?);
  }
  Ok(())
}

/// For full Sync lists: the file contents are masked ([mask_sync])
/// for non admins without Write on the Sync. The permissions are only
/// looked up for the Syncs whose contents hold a secret.
pub async fn mask_sync_list_for_user(
  syncs: &mut [ResourceSync],
  user: &User,
) -> anyhow::Result<()> {
  if user.admin || syncs.is_empty() {
    return Ok(());
  }
  let known = known_secrets().await?;
  for sync in syncs {
    let mut masked = sync.clone();
    if mask_sync(&mut masked, &known)
      && !user_can_open_secrets::<ResourceSync>(user, &sync.id)
        .await?
    {
      *sync = masked;
    }
  }
  Ok(())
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
) -> anyhow::Result<SecretsMask> {
  let mut secrets = known_secrets().await?;
  if let Ok(declared) = secrets_in_resources_toml(contents) {
    secrets.extend(declared);
  }
  Ok(SecretsMask::new(&secrets))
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

  let mask = SecretsMask::new(&secrets);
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

/// Lines of a multi-line secret value shorter than this aren't
/// masked on their own (see [value_forms]), so the short lines
/// common to many values (`{`, `-----`) don't mask everywhere.
const MIN_LINE_LEN: usize = 8;

/// Masks secrets in text: `SecretsMask::new(secrets).mask(text)`,
/// compiled once to mask the many texts of a Sync.
///
/// Each non empty secret (in each of its [value_forms]) is replaced
/// with [REDACTED]. At each position, the longest secret wins, and a
/// match is extended over the secrets overlapping it, so none is left
/// partly in plaintext. The placeholder itself and `[[VARIABLE]]`
/// references are never masked, so masking is idempotent and the
/// contents keep interpolating the same variables.
pub struct SecretsMask {
  /// (pattern, is the placeholder) by the first byte of the
  /// pattern (empty if there are none), each longest first.
  by_start: Vec<Vec<(String, bool)>>,
}

impl SecretsMask {
  pub fn new(secrets: &[String]) -> SecretsMask {
    let mut values = secrets
      .iter()
      .filter(|value| !value.is_empty())
      .flat_map(|value| value_forms(value))
      .filter(|form| !form.is_empty() && form != REDACTED)
      .collect::<Vec<_>>();
    if values.is_empty() {
      return SecretsMask {
        by_start: Vec::new(),
      };
    }
    values.sort();
    values.dedup();
    let mut patterns = vec![(REDACTED.to_string(), true)];
    patterns.extend(values.into_iter().map(|value| (value, false)));
    // Stable, so the placeholder stays ahead
    // of the values of the same length.
    patterns.sort_by_key(|(pattern, _)| Reverse(pattern.len()));
    let mut by_start = vec![Vec::new(); 256];
    for (pattern, placeholder) in patterns {
      by_start[pattern.as_bytes()[0] as usize]
        .push((pattern, placeholder));
    }
    SecretsMask { by_start }
  }

  pub fn is_empty(&self) -> bool {
    self.by_start.is_empty()
  }

  /// Replaces the secrets in `text` with [REDACTED].
  pub fn mask(&self, text: &str) -> String {
    if self.by_start.is_empty() {
      return text.to_string();
    }
    let mut res = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
      let rest = &text[i..];
      if let Some(len) = reference_len(rest) {
        res.push_str(&rest[..len]);
        i += len;
        continue;
      }
      match self.longest_match(text, i) {
        // The placeholder is kept as it is.
        Some((len, true)) => {
          res.push_str(&rest[..len]);
          i += len;
        }
        Some((len, false)) => {
          let mut end = i + len;
          let mut j = i + 1;
          while j < end {
            if let Some((len, false)) = self.longest_match(text, j) {
              end = end.max(j + len);
            }
            j += 1;
          }
          res.push_str(REDACTED);
          i = end;
        }
        None => {
          // Only ever steps over whole chars, so every
          // match starts (and ends) on a char boundary.
          let len =
            rest.chars().next().map(char::len_utf8).unwrap_or(1);
          res.push_str(&rest[..len]);
          i += len;
        }
      }
    }
    res
  }

  /// The length of the longest pattern at `i`,
  /// and whether it is the placeholder.
  fn longest_match(
    &self,
    text: &str,
    i: usize,
  ) -> Option<(usize, bool)> {
    if !text.is_char_boundary(i) {
      return None;
    }
    let rest = &text[i..];
    self.by_start[text.as_bytes()[i] as usize]
      .iter()
      .find(|(pattern, _)| rest.starts_with(pattern.as_str()))
      .map(|(pattern, placeholder)| (pattern.len(), *placeholder))
  }
}

/// The length of the `[[VARIABLE]]` reference `text` starts with.
/// Also matches the TOML array of tables headers (`[[stack]]`).
fn reference_len(text: &str) -> Option<usize> {
  let name = text.strip_prefix("[[")?;
  let len = name
    .bytes()
    .take(MAX_VARIABLE_NAME_LENGTH + 1)
    .take_while(|b| {
      b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
    })
    .count();
  if len == 0 || len > MAX_VARIABLE_NAME_LENGTH {
    return None;
  }
  name[len..].starts_with("]]").then_some(len + 4)
}

/// The forms a secret value takes in TOML: as it is (a literal string,
/// or a multi-line string as Komodo writes and reads them, backslashes
/// as they are), with only `"` escaped (a single line string as the
/// sync export writes it), escaped as a TOML basic string, and for a
/// multi-line value, each line on its own (indented, or with other
/// line endings).
fn value_forms(value: &str) -> Vec<String> {
  let mut forms = vec![value.to_string()];
  if value.contains('"') {
    forms.push(value.replace('"', "\\\""));
  }
  let escaped = escape_basic_string(value);
  if escaped != value {
    forms.push(escaped);
  }
  if value.contains('\n') {
    forms.extend(
      value
        .lines()
        .map(str::trim)
        .filter(|line| line.len() >= MIN_LINE_LEN)
        .map(str::to_string),
    );
  }
  forms
}

/// Escapes a value as a TOML basic string (`"..."`).
fn escape_basic_string(value: &str) -> String {
  let mut res = String::with_capacity(value.len());
  for c in value.chars() {
    match c {
      '\\' => res.push_str("\\\\"),
      '"' => res.push_str("\\\""),
      '\u{8}' => res.push_str("\\b"),
      '\t' => res.push_str("\\t"),
      '\n' => res.push_str("\\n"),
      '\u{c}' => res.push_str("\\f"),
      '\r' => res.push_str("\\r"),
      c if c <= '\u{1f}' || c == '\u{7f}' => {
        let _ = write!(res, "\\u{:04X}", c as u32);
      }
      c => res.push(c),
    }
  }
  res
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::sync::{
    ResourceDiff, SyncFileContents,
  };

  use crate::resource::secrets::seal_config;

  use super::*;

  fn mask_secrets_in_text(text: &str, secrets: &[String]) -> String {
    SecretsMask::new(secrets).mask(text)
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
    assert!(SecretsMask::new(&strings(&["", REDACTED])).is_empty());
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
    // Indented, or with other line endings, line by line
    // (the short lines are left as they are).
    let indented = pem
      .lines()
      .map(|line| format!("  {line}\r\n"))
      .collect::<String>();
    assert_eq!(
      mask_secrets_in_text(&indented, &secrets),
      format!(
        "  {REDACTED}\r\n  {REDACTED}\r\n  ab\r\n  {REDACTED}\r\n"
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

[[stack]]
name = "stack"
config.webhook_secret = "stack-webhook"
config.file_contents = """
services:
  app:
    image: nginx
"""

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
    assert_eq!(
      found,
      strings(&[
        "builder-passkey",
        "https://hooks.slack.com/services/xyz",
        "server-passkey",
        "stack-webhook",
        "variable-secret",
      ])
    );
    assert!(secrets_in_resources_toml("[[stack]\nname = ").is_err());
  }

  #[test]
  fn collects_resource_config_secrets() {
    crate::encryption::init_test_keys();
    let mut server = Server {
      id: String::from("65f0c0ffee65f0c0ffee65f0"),
      ..Default::default()
    };
    server.config.passkey = String::from("server-passkey");
    seal_config::<Server>(&server.id, &mut server.config).unwrap();
    assert_ne!(server.config.passkey, "server-passkey");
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
    seal_config::<ResourceSync>(&server.id, &mut sync.config)
      .unwrap();
    let all = AllResourcesById {
      servers: [(server.id.clone(), server)].into(),
      stacks: [(stack.id.clone(), stack)].into(),
      syncs: [(sync.id.clone(), sync)].into(),
      ..Default::default()
    };
    let mut found = resource_config_secrets(&all);
    found.sort();
    assert_eq!(found, strings(&["server-passkey", "stack-webhook"]));

    // Masked in contents which don't parse (the export doesn't
    // escape the backslash in the variable value).
    let contents = "[[server]]\nname = \"server\"\nconfig.passkey = \"server-passkey\"\n\n[[variable]]\nname = \"PATH\"\nvalue = \"C:\\secret\"\n";
    let error = secrets_in_resources_toml(contents).unwrap_err();
    assert!(format!("{error:#}").contains("escape"), "{error:#}");
    let mut sync = ResourceSync::default();
    sync.config.file_contents = contents.to_string();
    assert!(mask_sync(&mut sync, &found));
    assert_eq!(
      sync.config.file_contents,
      format!(
        "[[server]]\nname = \"server\"\nconfig.passkey = \"{REDACTED}\"\n\n[[variable]]\nname = \"PATH\"\nvalue = \"C:\\secret\"\n"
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
}
