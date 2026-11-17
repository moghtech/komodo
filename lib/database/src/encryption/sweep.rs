//! Brings the stored values of the encrypted fields to their
//! desired state under the configured keys: plaintext secrets
//! sealed, values under a previous key rewrapped, values under the
//! current key verified. A sealed value which should be plaintext
//! (a non secret Variable) is reported and kept sealed, never opened
//! back to plaintext ([ValueAction::ReportSealed]). Works on raw
//! documents, so it runs before (and regardless of) the typed
//! entities.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, anyhow};
use futures_util::TryStreamExt as _;
use mungos::mongodb::Collection;
use tracing::{error, info, warn};

use crate::{
  Client,
  bson::{self, Bson, Document, doc},
};

use super::{
  fields::{self, FieldId},
  format::{Classified, EncryptionKeys, KeyId, classify},
  pin::pin_into,
};

/// How a field's value is stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
  /// A string.
  Str,
  /// An array of strings, each sealed on its own.
  StrArray,
  /// A string, or (written before encryption) a JSON value
  /// stored as embedded BSON, which is sealed as its JSON text.
  JsonOrStr,
  /// An array of documents, with the string at each of `fields` in
  /// each element sealed on its own: a field (eg. the `contents` of a
  /// file), or a dotted path within the element (eg. the
  /// `data.data.proposed` of a Sync's pending resource diff). An
  /// element without one of them is left as it is there.
  DocArray { fields: &'static [&'static str] },
}

/// Where the document key in a field's associated data
/// ([FieldId::aad]) comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKey {
  /// `_id`, as hex.
  ObjectId,
  /// A string field of the document, eg. a unique name.
  Field(&'static str),
}

/// Whether a value should be stored sealed or as plaintext.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Desired {
  Sealed,
  Plain,
}

/// An encrypted field, and how to find and read its values.
#[derive(Clone, Copy, Debug)]
pub struct SealedField {
  pub field: FieldId,
  pub collection: fn(&Client) -> Collection<Document>,
  pub filter: fn() -> Document,
  pub shape: Shape,
  pub doc_key: DocKey,
  /// Whether a document's value should be sealed, from the
  /// document projected with `extra_projection`.
  pub desired: fn(&Document) -> Desired,
  /// Fields besides `_id`, the value and the doc key which
  /// `desired` reads.
  pub extra_projection: &'static [&'static str],
}

/// The fields Core encrypts (users, variables, accounts, login
/// providers, trusted issuers, the supporter key). The collection
/// handles keep their physical names (eg. the legacy registry
/// account collection).
pub fn registry() -> Vec<SealedField> {
  vec![
    SealedField {
      field: fields::VARIABLE_VALUE,
      collection: |client| client.variables.clone_with_type(),
      filter: Document::new,
      shape: Shape::Str,
      doc_key: DocKey::Field("name"),
      desired: |doc| {
        if doc.get_bool("is_secret").unwrap_or_default() {
          Desired::Sealed
        } else {
          Desired::Plain
        }
      },
      extra_projection: &["name", "is_secret"],
    },
    sealed(fields::GIT_ACCOUNT_TOKEN, |client| {
      client.git_accounts.clone_with_type()
    }),
    sealed(fields::REGISTRY_ACCOUNT_TOKEN, |client| {
      client.registry_accounts.clone_with_type()
    }),
    sealed(fields::USER_TOTP_SECRET, users),
    SealedField {
      shape: Shape::StrArray,
      ..sealed(fields::USER_TOTP_RECOVERY_CODES, users)
    },
    SealedField {
      shape: Shape::JsonOrStr,
      ..sealed(fields::USER_PASSKEY, users)
    },
    SealedField {
      doc_key: DocKey::Field("provider_id"),
      ..sealed(fields::LOGIN_PROVIDER_CLIENT_SECRET, |client| {
        client.db.collection("LoginProvider")
      })
    },
    // Only TokenReview issuers have the field (with `url`: the
    // other TokenReview modes store an empty one).
    SealedField {
      doc_key: DocKey::Field("issuer_id"),
      ..sealed(fields::TRUSTED_ISSUER_REVIEW_TOKEN, |client| {
        client.trusted_issuers.clone_with_type()
      })
    },
    sealed(fields::SUPPORTER_KEY, |client| {
      client.db.collection("SupporterKey")
    }),
  ]
}

/// The resource config secrets (webhook secrets, alerter
/// endpoint urls), kept apart from [registry] so Core can
/// enable them separately.
pub fn resource_registry() -> Vec<SealedField> {
  vec![
    sealed(fields::BUILD_WEBHOOK_SECRET, |client| {
      client.builds.clone_with_type()
    }),
    sealed(fields::REPO_WEBHOOK_SECRET, |client| {
      client.repos.clone_with_type()
    }),
    sealed(fields::STACK_WEBHOOK_SECRET, |client| {
      client.stacks.clone_with_type()
    }),
    sealed(fields::RESOURCE_SYNC_WEBHOOK_SECRET, |client| {
      client.resource_syncs.clone_with_type()
    }),
    sealed(fields::ACTION_WEBHOOK_SECRET, |client| {
      client.actions.clone_with_type()
    }),
    sealed(fields::PROCEDURE_WEBHOOK_SECRET, |client| {
      client.procedures.clone_with_type()
    }),
    sealed(fields::ALERTER_ENDPOINT_URL, |client| {
      client.alerters.clone_with_type()
    }),
  ]
}

/// The file contents Core caches on resource infos (a Stack's
/// remote / deployed files, remote errors and resolved compose
/// config, a Resource Sync's files and read errors, a Build's
/// dockerfile and remote error), which can hold any secret, a
/// Resource Sync's pending view, which quotes the configs it would
/// change (see [fields::RESOURCE_SYNC_RESOURCE_UPDATES]), and the
/// environments, secret args and file contents written in the UI on
/// resource configs (see [fields::DEPLOYMENT_ENVIRONMENT]). Kept
/// apart from [registry] like [resource_registry].
pub fn contents_registry() -> Vec<SealedField> {
  let files = Shape::DocArray {
    fields: &["contents"],
  };
  vec![
    SealedField {
      shape: files,
      ..sealed(fields::STACK_DEPLOYED_CONTENTS, stacks)
    },
    sealed(fields::STACK_DEPLOYED_CONFIG, stacks),
    SealedField {
      shape: files,
      ..sealed(fields::STACK_REMOTE_CONTENTS, stacks)
    },
    SealedField {
      shape: files,
      ..sealed(fields::STACK_REMOTE_ERRORS, stacks)
    },
    SealedField {
      shape: files,
      ..sealed(fields::RESOURCE_SYNC_REMOTE_CONTENTS, resource_syncs)
    },
    SealedField {
      shape: files,
      ..sealed(fields::RESOURCE_SYNC_REMOTE_ERRORS, resource_syncs)
    },
    SealedField {
      shape: Shape::DocArray {
        fields: RESOURCE_DIFF_TEXTS,
      },
      ..sealed(fields::RESOURCE_SYNC_RESOURCE_UPDATES, resource_syncs)
    },
    SealedField {
      shape: Shape::DocArray { fields: DIFF_TEXTS },
      ..sealed(fields::RESOURCE_SYNC_VARIABLE_UPDATES, resource_syncs)
    },
    sealed(fields::RESOURCE_SYNC_PENDING_ERROR, resource_syncs),
    sealed(fields::BUILD_BUILT_CONTENTS, builds),
    sealed(fields::BUILD_REMOTE_CONTENTS, builds),
    sealed(fields::BUILD_REMOTE_ERROR, builds),
    sealed(fields::DEPLOYMENT_ENVIRONMENT, deployments),
    sealed(fields::STACK_ENVIRONMENT, stacks),
    sealed(fields::STACK_FILE_CONTENTS, stacks),
    sealed(fields::REPO_ENVIRONMENT, repos),
    sealed(fields::BUILD_SECRET_ARGS, builds),
    sealed(fields::BUILD_DOCKERFILE, builds),
    sealed(fields::RESOURCE_SYNC_FILE_CONTENTS, resource_syncs),
    sealed(fields::ACTION_FILE_CONTENTS, actions),
  ]
}

/// The texts of a pending diff (`DiffData`, stored as
/// `{ type, data: { proposed, current } }`, a Create without
/// `current`, a Delete without `proposed`), as a Resource Sync's
/// pending Variable diffs are stored.
const DIFF_TEXTS: &[&str] = &["data.proposed", "data.current"];

/// [DIFF_TEXTS] within a pending resource diff
/// (`{ target, data: <DiffData> }`).
const RESOURCE_DIFF_TEXTS: &[&str] =
  &["data.data.proposed", "data.data.current"];

/// [registry], [resource_registry] and [contents_registry].
pub fn full_registry() -> Vec<SealedField> {
  let mut fields = registry();
  fields.extend(resource_registry());
  fields.extend(contents_registry());
  fields
}

/// An always sealed string field, keyed by `_id`,
/// over the whole collection.
fn sealed(
  field: FieldId,
  collection: fn(&Client) -> Collection<Document>,
) -> SealedField {
  SealedField {
    field,
    collection,
    filter: Document::new,
    shape: Shape::Str,
    doc_key: DocKey::ObjectId,
    desired: |_| Desired::Sealed,
    extra_projection: &[],
  }
}

fn users(client: &Client) -> Collection<Document> {
  client.users.clone_with_type()
}

fn stacks(client: &Client) -> Collection<Document> {
  client.stacks.clone_with_type()
}

fn resource_syncs(client: &Client) -> Collection<Document> {
  client.resource_syncs.clone_with_type()
}

fn builds(client: &Client) -> Collection<Document> {
  client.builds.clone_with_type()
}

fn deployments(client: &Client) -> Collection<Document> {
  client.deployments.clone_with_type()
}

fn repos(client: &Client) -> Collection<Document> {
  client.repos.clone_with_type()
}

fn actions(client: &Client) -> Collection<Document> {
  client.actions.clone_with_type()
}

impl SealedField {
  /// The projected documents matching the filter. Collected up
  /// front (they are small) rather than streamed, so the writes
  /// don't move documents under an open cursor.
  async fn load(
    &self,
    client: &Client,
  ) -> anyhow::Result<Vec<Document>> {
    let mut projection = doc! { "_id": 1, self.field.path: 1 };
    if let DocKey::Field(key) = self.doc_key {
      projection.insert(key, 1);
    }
    for extra in self.extra_projection {
      projection.insert(*extra, 1);
    }
    (self.collection)(client)
      .find((self.filter)())
      .projection(projection)
      .await
      .with_context(|| format!("Failed to query {}", self.field))?
      .try_collect()
      .await
      .with_context(|| format!("Failed to read {}", self.field))
  }

  /// The document key for the associated data. `_id` is taken as
  /// Core's entities read it: an ObjectId as hex, a string as is.
  fn doc_key(&self, doc: &Document) -> anyhow::Result<String> {
    match self.doc_key {
      DocKey::ObjectId => match doc.get("_id") {
        Some(Bson::ObjectId(id)) => Ok(id.to_hex()),
        Some(Bson::String(id)) => Ok(id.clone()),
        _ => Err(anyhow!("Document has no usable _id")),
      },
      DocKey::Field(key) => doc
        .get_str(key)
        .map(str::to_string)
        .with_context(|| format!("Document has no string '{key}'")),
    }
  }

  /// The document key, or `_id` when there is none, for reports.
  fn label(&self, doc: &Document) -> String {
    self.doc_key(doc).unwrap_or_else(|_| match doc.get("_id") {
      Some(id) => format!("_id {id}"),
      None => String::from("unknown document"),
    })
  }

  /// Compare-and-swap filter: the document as read. Besides the
  /// value, the doc key and the fields `desired` reads, so a
  /// concurrent rename or secret toggle is a conflict too.
  ///
  /// A text, and an array of documents (the cached files, a
  /// Resource Sync's pending view), is pinned by its parts
  /// ([pin_into]): a long text by its head. These can be megabytes
  /// (a Sync's files, a Stack's compose file), and the whole value in
  /// the filter next to its sealed form in the `$set` made a command
  /// over the 16 MiB + 16 KiB MongoDB 4.4 and 7.0 accept, which
  /// failed the sweep (and with it Core's start, or the rotation).
  /// The rest (the TOTP recovery codes, a passkey stored before
  /// encryption) is short, and compared whole.
  fn cas_filter(
    &self,
    id: &Bson,
    doc: &Document,
    old: &Bson,
  ) -> Document {
    let mut filter = doc! { "_id": id.clone() };
    let keys = match self.doc_key {
      DocKey::Field(key) => Some(key),
      DocKey::ObjectId => None,
    };
    for key in keys
      .into_iter()
      .chain(self.extra_projection.iter().copied())
    {
      // `null` matches missing too.
      let value = get_path(doc, key).cloned().unwrap_or(Bson::Null);
      filter.insert(key, value);
    }
    match (self.shape, old) {
      (Shape::Str | Shape::JsonOrStr, Bson::String(_))
      | (Shape::DocArray { .. }, Bson::Array(_)) => {
        pin_into(&mut filter, self.field.path, old)
      }
      _ => {
        filter.insert(self.field.path, old.clone());
      }
    }
    filter
  }
}

/// A (possibly dotted) path in a document, eg. `totp.secret`.
pub fn get_path<'a>(
  doc: &'a Document,
  path: &str,
) -> Option<&'a Bson> {
  let mut parts = path.split('.');
  let mut value = doc.get(parts.next()?)?;
  for part in parts {
    value = value.as_document()?.get(part)?;
  }
  Some(value)
}

/// Sets the value at a (possibly dotted) path whose parent documents
/// exist, eg. one [get_path] found.
fn set_path(doc: &mut Document, path: &str, value: Bson) {
  match path.split_once('.') {
    None => {
      doc.insert(path, value);
    }
    Some((first, rest)) => {
      if let Some(Bson::Document(inner)) = doc.get_mut(first) {
        set_path(inner, rest, value);
      }
    }
  }
}

/// The JSON text of a value stored as embedded BSON, as the typed
/// entities would read it (through a `serde_json::Value`).
pub fn bson_to_json_string(value: &Bson) -> anyhow::Result<String> {
  let value = bson::from_bson::<serde_json::Value>(value.clone())
    .context("Failed to read value as JSON")?;
  serde_json::to_string(&value).context("Failed to serialize JSON")
}

/// The stored values of one field, by state.
#[derive(Debug, Clone)]
pub struct FieldCensus {
  pub field: FieldId,
  /// Values without the sealed prefix (including non secret
  /// values of fields which are only sealed when secret).
  pub plaintext: u64,
  pub by_kid: BTreeMap<KeyId, u64>,
  /// Doc keys of documents with a malformed sealed value.
  pub malformed: Vec<String>,
}

/// The stored values of the encrypted fields, by state. Taken
/// without keys, so Core can check every key id in use is
/// configured before opening anything.
#[derive(Debug, Clone, Default)]
pub struct Census {
  pub by_field: Vec<FieldCensus>,
}

impl Census {
  /// Every key id with values sealed under it.
  pub fn sealed_kids(&self) -> BTreeSet<KeyId> {
    self
      .by_field
      .iter()
      .flat_map(|field| field.by_kid.keys().copied())
      .collect()
  }

  /// The number of values sealed under `kid`.
  pub fn count_for(&self, kid: KeyId) -> u64 {
    self
      .by_field
      .iter()
      .filter_map(|field| field.by_kid.get(&kid))
      .sum()
  }

  /// The values sealed under `kid` by field, eg.
  /// `Variable.value: 3, User.totp.secret: 7`.
  pub fn describe(&self, kid: KeyId) -> String {
    self
      .by_field
      .iter()
      .filter_map(|field| {
        let count = field.by_kid.get(&kid)?;
        Some(format!("{}: {count}", field.field))
      })
      .collect::<Vec<_>>()
      .join(", ")
  }

  /// The number of sealed values, under any key.
  pub fn total_sealed(&self) -> u64 {
    self
      .by_field
      .iter()
      .flat_map(|field| field.by_kid.values())
      .sum()
  }
}

/// Count the stored values of `fields` by state. Needs no keys.
pub async fn census(
  client: &Client,
  fields: &[SealedField],
) -> anyhow::Result<Census> {
  let mut census = Census::default();
  for field in fields {
    let mut counts = FieldCensus {
      field: field.field,
      plaintext: 0,
      by_kid: BTreeMap::new(),
      malformed: Vec::new(),
    };
    for doc in field.load(client).await? {
      let Some(value) = get_path(&doc, field.field.path) else {
        continue;
      };
      let mut malformed = false;
      for class in classify_bson(value, field.shape) {
        match class {
          Classified::Empty => {}
          Classified::Plain => counts.plaintext += 1,
          Classified::Sealed(kid) => {
            *counts.by_kid.entry(kid).or_default() += 1
          }
          Classified::Malformed => malformed = true,
        }
      }
      if malformed {
        counts.malformed.push(field.label(&doc));
      }
    }
    census.by_field.push(counts);
  }
  Ok(census)
}

/// Each value in a stored field, classified. An unexpected type
/// is malformed; a JSON value stored as BSON is plaintext.
fn classify_bson(value: &Bson, shape: Shape) -> Vec<Classified> {
  match (shape, value) {
    (_, Bson::Null) => Vec::new(),
    (Shape::Str | Shape::JsonOrStr, Bson::String(value)) => {
      vec![classify(value)]
    }
    (Shape::JsonOrStr, _) => vec![Classified::Plain],
    (Shape::StrArray, Bson::Array(values)) => values
      .iter()
      .map(|value| match value {
        Bson::String(value) => classify(value),
        _ => Classified::Malformed,
      })
      .collect(),
    (Shape::DocArray { fields }, Bson::Array(items)) => items
      .iter()
      .flat_map(|item| match item {
        Bson::Document(item) => fields
          .iter()
          .filter_map(|field| match get_path(item, field) {
            Some(Bson::String(value)) => Some(classify(value)),
            None | Some(Bson::Null) => None,
            Some(_) => Some(Classified::Malformed),
          })
          .collect(),
        _ => vec![Classified::Malformed],
      })
      .collect(),
    _ => vec![Classified::Malformed],
  }
}

/// What [sweep] does with a stored value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueAction {
  /// Empty, or plaintext which should stay plaintext.
  Skip,
  /// Plaintext which should be sealed.
  Seal,
  /// Sealed under a previous key: rewrap under the current key.
  Rewrap,
  /// Sealed under a configured key, but should be plaintext (a
  /// Variable which isn't secret): reported, and kept sealed, rewrapped
  /// under the current key (`rewrap`) or verified like any sealed
  /// value. Never opened to plaintext on the database: the flag lives
  /// outside the value's associated data, so a database writer without
  /// the key could flip it and have Core decrypt the value for them.
  /// Only Core's own conversion (UpdateVariableIsSecret) makes a
  /// sealed value plaintext, and Core reads such a value as secret.
  ReportSealed { rewrap: bool },
  /// Sealed under the current key: check it opens.
  Verify,
  /// Sealed under a key which is not configured.
  Unknown(KeyId),
  /// Carries the sealed prefix but doesn't parse: left untouched.
  Malformed,
}

/// Decide what to do with a stored value, given its desired
/// state and the configured keys.
pub fn plan_value(
  stored: &str,
  desired: Desired,
  keys: &EncryptionKeys,
) -> ValueAction {
  match classify(stored) {
    Classified::Empty => ValueAction::Skip,
    Classified::Plain => match desired {
      Desired::Sealed => ValueAction::Seal,
      Desired::Plain => ValueAction::Skip,
    },
    Classified::Sealed(kid) => {
      if !keys.knows(kid) {
        return ValueAction::Unknown(kid);
      }
      let rewrap = kid != keys.current_id();
      match desired {
        Desired::Plain => ValueAction::ReportSealed { rewrap },
        Desired::Sealed if rewrap => ValueAction::Rewrap,
        Desired::Sealed => ValueAction::Verify,
      }
    }
    Classified::Malformed => ValueAction::Malformed,
  }
}

/// What [sweep] did to one field. Counts are of values (array
/// elements count on their own); failures list doc keys.
#[derive(Debug, Clone)]
pub struct FieldSweep {
  pub field: FieldId,
  /// Plaintext values sealed.
  pub encrypted: u64,
  /// Values rewrapped from a previous key to the current one.
  pub rotated: u64,
  /// Values under the current key which opened.
  pub verified: u64,
  /// Documents changed between read and write, left for the
  /// next sweep.
  pub conflicts: u64,
  /// Documents with a value which failed to open under the key its
  /// id names (wrong associated data, or tampered). Left as is.
  pub auth_failures: Vec<String>,
  /// Documents with a malformed value. Left as is.
  pub malformed: Vec<String>,
  /// Documents with a sealed value which should be plaintext (eg. a
  /// Variable made non secret on the database), by doc key. Left
  /// sealed ([ValueAction::ReportSealed]).
  pub sealed_not_desired: Vec<String>,
}

impl FieldSweep {
  fn new(field: FieldId) -> FieldSweep {
    FieldSweep {
      field,
      encrypted: 0,
      rotated: 0,
      verified: 0,
      conflicts: 0,
      auth_failures: Vec::new(),
      malformed: Vec::new(),
      sealed_not_desired: Vec::new(),
    }
  }
}

/// What [sweep] did, by field.
#[derive(Debug, Clone, Default)]
pub struct SweepReport {
  pub by_field: Vec<FieldSweep>,
}

impl SweepReport {
  pub fn encrypted_total(&self) -> u64 {
    self.by_field.iter().map(|f| f.encrypted).sum()
  }

  pub fn rotated_total(&self) -> u64 {
    self.by_field.iter().map(|f| f.rotated).sum()
  }

  pub fn verified_total(&self) -> u64 {
    self.by_field.iter().map(|f| f.verified).sum()
  }

  pub fn conflicts_total(&self) -> u64 {
    self.by_field.iter().map(|f| f.conflicts).sum()
  }

  pub fn auth_failures_total(&self) -> usize {
    self.by_field.iter().map(|f| f.auth_failures.len()).sum()
  }

  pub fn malformed_total(&self) -> usize {
    self.by_field.iter().map(|f| f.malformed.len()).sum()
  }

  /// Log the non zero counts per field, and each failure
  /// with its field and doc key.
  pub fn log_summary(&self) {
    for field in &self.by_field {
      let counts = [
        ("encrypted", field.encrypted),
        ("rotated", field.rotated),
        ("verified", field.verified),
      ]
      .into_iter()
      .filter(|(_, count)| *count > 0)
      .map(|(name, count)| format!("{name} {count}"))
      .collect::<Vec<_>>();
      if !counts.is_empty() {
        info!(
          "Encryption sweep | {} | {}",
          field.field,
          counts.join(", ")
        );
      }
      if field.conflicts > 0 {
        warn!(
          "Encryption sweep | {} | {} documents changed during the sweep, skipped until the next one",
          field.field, field.conflicts
        );
      }
      for key in &field.auth_failures {
        error!(
          "Encryption sweep | {} | {key} | value failed to decrypt under the configured keys (wrong associated data or tampered), left as is",
          field.field
        );
      }
      for key in &field.malformed {
        error!(
          "Encryption sweep | {} | {key} | value is malformed, left as is",
          field.field
        );
      }
      for key in &field.sealed_not_desired {
        warn!(
          "Encryption sweep | {} | {key} | value is encrypted although it should be plaintext (a Variable which isn't secret, eg. changed on the database): left encrypted, and read as secret. Make it non secret through Komodo to store it in plaintext.",
          field.field
        );
      }
    }
  }
}

/// Bring the stored values of `fields` to their desired state
/// under `keys` (see [plan_value]). Each changed document is
/// written with a compare-and-swap on the values read (pinned small,
/// see `SealedField::cas_filter`), so a concurrent write wins and is
/// counted as a conflict. Values
/// which fail to open, or are malformed, are reported and left
/// as they are.
///
/// Errors on a value sealed under a key which is not configured:
/// check [census] against the keys first.
pub async fn sweep(
  client: &Client,
  fields: &[SealedField],
  keys: &EncryptionKeys,
) -> anyhow::Result<SweepReport> {
  let mut report = SweepReport::default();
  for field in fields {
    report
      .by_field
      .push(sweep_field(client, field, keys).await?);
  }
  Ok(report)
}

async fn sweep_field(
  client: &Client,
  field: &SealedField,
  keys: &EncryptionKeys,
) -> anyhow::Result<FieldSweep> {
  let collection = (field.collection)(client);
  let mut report = FieldSweep::new(field.field);
  for doc in field.load(client).await? {
    let (Some(id), Some(old)) =
      (doc.get("_id"), get_path(&doc, field.field.path))
    else {
      continue;
    };
    if matches!(old, Bson::Null) {
      continue;
    }
    let label = field.label(&doc);
    let Ok(doc_key) = field.doc_key(&doc) else {
      report.malformed.push(label);
      continue;
    };
    let mut value = Value {
      aad: field.field.aad(&doc_key),
      desired: (field.desired)(&doc),
      keys,
      field: field.field,
      label: &label,
      report: &mut report,
      tally: Tally::default(),
    };
    let Some(new) = value.process_bson(old, field.shape)? else {
      continue;
    };
    let tally = value.tally;
    let result = collection
      .update_one(
        field.cas_filter(id, &doc, old),
        doc! { "$set": { field.field.path: new } },
      )
      .await
      .with_context(|| {
        format!("Failed to update {} of {label}", field.field)
      })?;
    if result.matched_count == 0 {
      report.conflicts += 1;
    } else {
      report.encrypted += tally.encrypted;
      report.rotated += tally.rotated;
    }
  }
  Ok(report)
}

/// Changes to one document's values, counted once written.
#[derive(Default, Clone, Copy)]
struct Tally {
  encrypted: u64,
  rotated: u64,
}

/// One document's value being swept.
struct Value<'a> {
  aad: String,
  desired: Desired,
  keys: &'a EncryptionKeys,
  field: FieldId,
  label: &'a str,
  report: &'a mut FieldSweep,
  tally: Tally,
}

impl Value<'_> {
  /// The new stored value, if it changes.
  fn process_bson(
    &mut self,
    old: &Bson,
    shape: Shape,
  ) -> anyhow::Result<Option<Bson>> {
    match (shape, old) {
      (Shape::Str | Shape::JsonOrStr, Bson::String(stored)) => {
        Ok(self.process(stored)?.map(Bson::String))
      }
      // Written before encryption: a JSON value as BSON.
      (Shape::JsonOrStr, _) => {
        if self.desired == Desired::Plain {
          return Ok(None);
        }
        let Ok(json) = bson_to_json_string(old) else {
          self.malformed();
          return Ok(None);
        };
        let sealed = self.keys.seal(&json, &self.aad)?;
        self.tally.encrypted += 1;
        Ok(Some(Bson::String(sealed)))
      }
      (Shape::StrArray, Bson::Array(items)) => {
        let mut changed = false;
        let mut new = Vec::with_capacity(items.len());
        for item in items {
          let Bson::String(stored) = item else {
            self.malformed();
            new.push(item.clone());
            continue;
          };
          match self.process(stored)? {
            Some(value) => {
              changed = true;
              new.push(Bson::String(value));
            }
            None => new.push(item.clone()),
          }
        }
        Ok(changed.then_some(Bson::Array(new)))
      }
      (Shape::DocArray { fields }, Bson::Array(items)) => {
        let mut changed = false;
        let mut new = Vec::with_capacity(items.len());
        for item in items {
          let Bson::Document(doc) = item else {
            self.malformed();
            new.push(item.clone());
            continue;
          };
          let mut doc = doc.clone();
          let mut item_changed = false;
          for field in fields.iter() {
            let value = match get_path(&doc, field) {
              Some(Bson::String(stored)) => self.process(stored)?,
              None | Some(Bson::Null) => None,
              Some(_) => {
                self.malformed();
                None
              }
            };
            if let Some(value) = value {
              set_path(&mut doc, field, Bson::String(value));
              item_changed = true;
            }
          }
          if item_changed {
            new.push(Bson::Document(doc));
            changed = true;
          } else {
            new.push(item.clone());
          }
        }
        Ok(changed.then_some(Bson::Array(new)))
      }
      _ => {
        self.malformed();
        Ok(None)
      }
    }
  }

  /// The new stored string, if it changes.
  fn process(
    &mut self,
    stored: &str,
  ) -> anyhow::Result<Option<String>> {
    let keys = self.keys;
    match plan_value(stored, self.desired, keys) {
      ValueAction::Skip => Ok(None),
      ValueAction::Seal => {
        let sealed = keys.seal(stored, &self.aad)?;
        self.tally.encrypted += 1;
        Ok(Some(sealed))
      }
      ValueAction::Rewrap => self.rewrap(stored),
      ValueAction::ReportSealed { rewrap } => {
        push_once(&mut self.report.sealed_not_desired, self.label);
        if rewrap {
          self.rewrap(stored)
        } else {
          self.verify(stored);
          Ok(None)
        }
      }
      ValueAction::Verify => {
        self.verify(stored);
        Ok(None)
      }
      ValueAction::Unknown(kid) => Err(anyhow!(
        "{} of {} is encrypted with unknown key id {kid}; configure it as encryption_key or last_encryption_key",
        self.field,
        self.label
      )),
      ValueAction::Malformed => {
        self.malformed();
        Ok(None)
      }
    }
  }

  /// The value rewrapped under the current key, or a failure.
  fn rewrap(
    &mut self,
    stored: &str,
  ) -> anyhow::Result<Option<String>> {
    match self.keys.rewrap(stored, &self.aad) {
      Ok(rewrapped) => {
        self.tally.rotated += 1;
        Ok(Some(rewrapped))
      }
      Err(_) => {
        self.auth_failure();
        Ok(None)
      }
    }
  }

  fn verify(&mut self, stored: &str) {
    match self.keys.verify(stored, &self.aad) {
      Ok(()) => self.report.verified += 1,
      Err(_) => self.auth_failure(),
    }
  }

  /// Recorded once per document, however many values fail.
  fn auth_failure(&mut self) {
    push_once(&mut self.report.auth_failures, self.label);
  }

  fn malformed(&mut self) {
    push_once(&mut self.report.malformed, self.label);
  }
}

/// Documents are swept one at a time, so a repeat is the last.
fn push_once(labels: &mut Vec<String>, label: &str) {
  if labels.last().map(String::as_str) != Some(label) {
    labels.push(label.to_string());
  }
}

#[cfg(test)]
mod tests {
  use mogh_encryption::Key;

  use super::{super::format::is_sealed, *};

  fn keys(current: u8, previous: &[u8]) -> EncryptionKeys {
    let key = |byte| Key::from_bytes(&mut [byte; 32]);
    EncryptionKeys::new(
      key(current),
      previous.iter().copied().map(key).collect(),
    )
  }

  #[test]
  fn plan_value_covers_every_branch() {
    let old = keys(1, &[]).seal("secret", "aad").unwrap();
    let unknown = keys(3, &[]).seal("secret", "aad").unwrap();
    let keys = keys(2, &[1]);
    let current = keys.seal("secret", "aad").unwrap();
    let malformed = "enc:v1:nope";
    use Desired::{Plain, Sealed};
    use ValueAction::*;
    let unknown_kid = match classify(&unknown) {
      Classified::Sealed(kid) => kid,
      other => panic!("{other:?}"),
    };
    let table = [
      ("", Sealed, Skip),
      ("", Plain, Skip),
      ("plaintext", Sealed, Seal),
      ("plaintext", Plain, Skip),
      (current.as_str(), Sealed, Verify),
      (current.as_str(), Plain, ReportSealed { rewrap: false }),
      (old.as_str(), Sealed, Rewrap),
      (old.as_str(), Plain, ReportSealed { rewrap: true }),
      (unknown.as_str(), Sealed, Unknown(unknown_kid)),
      (unknown.as_str(), Plain, Unknown(unknown_kid)),
      (malformed, Sealed, Malformed),
      (malformed, Plain, Malformed),
    ];
    for (stored, desired, expected) in table {
      assert_eq!(
        plan_value(stored, desired, &keys),
        expected,
        "{stored:?} {desired:?}"
      );
    }
  }

  #[test]
  fn plan_value_with_several_previous_keys() {
    let under = |byte| keys(byte, &[]).seal("secret", "aad").unwrap();
    let keys = keys(4, &[1, 2, 3]);
    use Desired::{Plain, Sealed};
    use ValueAction::*;
    for byte in [1, 2, 3] {
      assert_eq!(plan_value(&under(byte), Sealed, &keys), Rewrap);
      assert_eq!(
        plan_value(&under(byte), Plain, &keys),
        ReportSealed { rewrap: true }
      );
    }
    assert_eq!(plan_value(&under(4), Sealed, &keys), Verify);
    assert_eq!(
      plan_value(&under(4), Plain, &keys),
      ReportSealed { rewrap: false }
    );
    let unknown = under(5);
    let Classified::Sealed(unknown_kid) = classify(&unknown) else {
      panic!("not sealed")
    };
    assert_eq!(
      plan_value(&unknown, Sealed, &keys),
      Unknown(unknown_kid)
    );
    assert_eq!(
      plan_value(&unknown, Plain, &keys),
      Unknown(unknown_kid)
    );
  }

  #[test]
  fn json_or_str_legacy_value_to_json_string() {
    let value = Bson::Document(doc! {
      "cred": {
        "cred_id": "abc-123",
        "counter": 5_i64,
        "flags": [true, false],
      },
      "user_verified": true,
      "nothing": Bson::Null,
    });
    let json = bson_to_json_string(&value).unwrap();
    assert!(json.starts_with('{'));
    assert_eq!(
      serde_json::from_str::<serde_json::Value>(&json).unwrap(),
      serde_json::json!({
        "cred": {
          "cred_id": "abc-123",
          "counter": 5,
          "flags": [true, false],
        },
        "user_verified": true,
        "nothing": null,
      })
    );
  }

  #[test]
  fn get_path_walks_nested_documents() {
    let doc = doc! {
      "totp": { "secret": "s", "recovery_codes": ["a"] },
      "config": { "params": { "client_secret": "p" } },
      "flat": "f",
    };
    assert_eq!(get_path(&doc, "flat"), Some(&Bson::from("f")));
    assert_eq!(get_path(&doc, "totp.secret"), Some(&Bson::from("s")));
    assert_eq!(
      get_path(&doc, "config.params.client_secret"),
      Some(&Bson::from("p"))
    );
    assert_eq!(get_path(&doc, "totp.missing"), None);
    assert_eq!(get_path(&doc, "flat.deeper"), None);
    assert_eq!(get_path(&doc, "missing"), None);
  }

  #[test]
  fn classify_bson_by_shape() {
    let sealed = keys(1, &[]).seal("secret", "aad").unwrap();
    let kid = keys(1, &[]).current_id();
    assert_eq!(
      classify_bson(&Bson::Null, Shape::Str),
      Vec::<Classified>::new()
    );
    assert_eq!(
      classify_bson(&Bson::from(sealed.as_str()), Shape::Str),
      vec![Classified::Sealed(kid)]
    );
    assert_eq!(
      classify_bson(&Bson::Int32(1), Shape::Str),
      vec![Classified::Malformed]
    );
    assert_eq!(
      classify_bson(
        &Bson::Array(vec![
          Bson::from("plain"),
          Bson::from(sealed.as_str()),
          Bson::Int32(1),
        ]),
        Shape::StrArray
      ),
      vec![
        Classified::Plain,
        Classified::Sealed(kid),
        Classified::Malformed
      ]
    );
    assert_eq!(
      classify_bson(
        &Bson::Document(doc! { "a": 1 }),
        Shape::JsonOrStr
      ),
      vec![Classified::Plain]
    );
    let files = Shape::DocArray {
      fields: &["contents"],
    };
    assert_eq!(
      classify_bson(
        &Bson::Array(vec![
          Bson::Document(doc! { "path": "a", "contents": "plain" }),
          Bson::Document(
            doc! { "path": "b", "contents": sealed.as_str() }
          ),
          // Without the field, or empty: nothing to count.
          Bson::Document(doc! { "path": "c" }),
          Bson::Document(doc! { "path": "d", "contents": "" }),
          Bson::Document(doc! { "path": "e", "contents": 1 }),
          Bson::from("not a document"),
        ]),
        files
      ),
      vec![
        Classified::Plain,
        Classified::Sealed(kid),
        Classified::Empty,
        Classified::Malformed,
        Classified::Malformed,
      ]
    );
    assert_eq!(classify_bson(&Bson::Null, files), Vec::new());
    assert_eq!(
      classify_bson(&Bson::from("x"), files),
      vec![Classified::Malformed]
    );
  }

  /// A sweep over one document, without the database.
  fn process(
    old: &Bson,
    shape: Shape,
    desired: Desired,
    keys: &EncryptionKeys,
  ) -> (Option<Bson>, Tally, FieldSweep) {
    let mut report = FieldSweep::new(fields::USER_TOTP_SECRET);
    let mut value = Value {
      aad: fields::USER_TOTP_SECRET.aad("id"),
      desired,
      keys,
      field: fields::USER_TOTP_SECRET,
      label: "id",
      report: &mut report,
      tally: Tally::default(),
    };
    let new = value.process_bson(old, shape).unwrap();
    let tally = value.tally;
    (new, tally, report)
  }

  #[test]
  fn process_values() {
    let aad = fields::USER_TOTP_SECRET.aad("id");
    let old_keys = keys(1, &[]);
    let keys = keys(2, &[1]);
    let old = old_keys.seal("code-1", &aad).unwrap();
    let current = keys.seal("code-2", &aad).unwrap();

    // Array: plaintext sealed, previous rewrapped, current kept.
    let array = Bson::Array(vec![
      Bson::from("code-0"),
      Bson::from(old.as_str()),
      Bson::from(current.as_str()),
      Bson::from(""),
    ]);
    let (new, tally, report) =
      process(&array, Shape::StrArray, Desired::Sealed, &keys);
    let Some(Bson::Array(new)) = new else {
      panic!("{new:?}")
    };
    let opened = new
      .iter()
      .map(|v| {
        keys.open(v.as_str().unwrap(), &aad).unwrap().to_string()
      })
      .collect::<Vec<_>>();
    assert_eq!(opened, ["code-0", "code-1", "code-2", ""]);
    assert_eq!(new[2], Bson::from(current.as_str()));
    assert_eq!((tally.encrypted, tally.rotated), (1, 1));
    assert_eq!(report.verified, 1);

    // Nothing to change: no new value.
    let (new, _, report) = process(
      &Bson::from(current.as_str()),
      Shape::Str,
      Desired::Sealed,
      &keys,
    );
    assert_eq!((new, report.verified), (None, 1));

    // Array of file documents: the contents of each sealed on its
    // own, the other fields and the elements without contents kept.
    let files = Shape::DocArray {
      fields: &["contents"],
    };
    let array = Bson::Array(vec![
      Bson::Document(
        doc! { "path": "compose.yaml", "contents": "services: {}" },
      ),
      Bson::Document(
        doc! { "path": ".env", "contents": old.as_str(), "requires": "Redeploy" },
      ),
      Bson::Document(
        doc! { "path": "cur", "contents": current.as_str() },
      ),
      Bson::Document(doc! { "path": "none" }),
      Bson::Document(doc! { "path": "empty", "contents": "" }),
    ]);
    let (new, tally, report) =
      process(&array, files, Desired::Sealed, &keys);
    let Some(Bson::Array(new)) = new else {
      panic!("{new:?}")
    };
    let doc = |i: usize| new[i].as_document().unwrap();
    let opened = |i: usize| {
      keys
        .open(doc(i).get_str("contents").unwrap(), &aad)
        .unwrap()
        .to_string()
    };
    assert!(is_sealed(doc(0).get_str("contents").unwrap()));
    assert_eq!(opened(0), "services: {}");
    assert_eq!(doc(0).get_str("path").unwrap(), "compose.yaml");
    assert_eq!(opened(1), "code-1");
    assert_eq!(doc(1).get_str("requires").unwrap(), "Redeploy");
    assert_eq!(doc(2).get_str("contents").unwrap(), current);
    assert_eq!(new[3], Bson::Document(doc! { "path": "none" }));
    assert_eq!(doc(4).get_str("contents").unwrap(), "");
    assert_eq!((tally.encrypted, tally.rotated), (1, 1));
    assert_eq!(report.verified, 1);
    assert!(report.malformed.is_empty());

    // All sealed under the current key: nothing to write.
    let (new, _, report) = process(
      &Bson::Array(vec![Bson::Document(
        doc! { "path": "cur", "contents": current.as_str() },
      )]),
      files,
      Desired::Sealed,
      &keys,
    );
    assert_eq!((new, report.verified), (None, 1));

    // An element which isn't a document, or whose contents aren't
    // a string, is malformed and kept as it is.
    let (new, _, report) = process(
      &Bson::Array(vec![
        Bson::from("plain"),
        Bson::Document(doc! { "path": "n", "contents": 1 }),
        Bson::Document(doc! { "path": "p", "contents": "plain" }),
      ]),
      files,
      Desired::Sealed,
      &keys,
    );
    let Some(Bson::Array(new)) = new else {
      panic!("{new:?}")
    };
    assert_eq!(new[0], Bson::from("plain"));
    assert_eq!(
      new[1],
      Bson::Document(doc! { "path": "n", "contents": 1 })
    );
    assert!(is_sealed(
      new[2].as_document().unwrap().get_str("contents").unwrap()
    ));
    assert_eq!(report.malformed, ["id"]);

    // Wrong aad: auth failure, recorded once, untouched.
    let other = keys.seal("x", "komodo:elsewhere").unwrap();
    let both = Bson::Array(vec![
      Bson::from(other.as_str()),
      Bson::from(other.as_str()),
    ]);
    let (new, _, report) =
      process(&both, Shape::StrArray, Desired::Sealed, &keys);
    assert_eq!(new, None);
    assert_eq!(report.auth_failures, ["id"]);

    // Legacy JSON document: sealed as its JSON text.
    let legacy = Bson::Document(doc! { "cred": { "id": "abc" } });
    let (new, tally, _) =
      process(&legacy, Shape::JsonOrStr, Desired::Sealed, &keys);
    let Some(Bson::String(sealed)) = new else {
      panic!("{new:?}")
    };
    assert_eq!(
      keys.open(&sealed, &aad).unwrap().as_str(),
      r#"{"cred":{"id":"abc"}}"#
    );
    assert_eq!(tally.encrypted, 1);

    // K10-10 / D-K4: sealed but desired plaintext (a Variable made non
    // secret on the database): reported and kept sealed, rewrapped
    // from a previous key, verified under the current one, never
    // opened to plaintext.
    let (new, tally, report) = process(
      &Bson::from(old.as_str()),
      Shape::Str,
      Desired::Plain,
      &keys,
    );
    let Some(Bson::String(rewrapped)) = new else {
      panic!("{new:?}")
    };
    assert_ne!(rewrapped, old);
    assert_eq!(
      classify(&rewrapped),
      Classified::Sealed(keys.current_id())
    );
    assert_eq!(
      keys.open(&rewrapped, &aad).unwrap().as_str(),
      "code-1"
    );
    assert_eq!((tally.encrypted, tally.rotated), (0, 1));
    assert_eq!(report.sealed_not_desired, ["id"]);
    let (new, _, report) = process(
      &Bson::from(current.as_str()),
      Shape::Str,
      Desired::Plain,
      &keys,
    );
    assert_eq!(new, None);
    assert_eq!(report.verified, 1);
    assert_eq!(report.sealed_not_desired, ["id"]);
    // Plaintext which should stay plaintext: nothing to report.
    let (new, _, report) = process(
      &Bson::from("plain"),
      Shape::Str,
      Desired::Plain,
      &keys,
    );
    assert_eq!(new, None);
    assert!(report.sealed_not_desired.is_empty());

    // Wrong type: malformed.
    let (new, _, report) =
      process(&Bson::Int32(1), Shape::Str, Desired::Sealed, &keys);
    assert_eq!(new, None);
    assert_eq!(report.malformed, ["id"]);

    // Unknown key: error.
    let mut report = FieldSweep::new(fields::USER_TOTP_SECRET);
    let unknown = keys_of(3).seal("x", &aad).unwrap();
    let mut value = Value {
      aad: aad.clone(),
      desired: Desired::Sealed,
      keys: &keys,
      field: fields::USER_TOTP_SECRET,
      label: "id",
      report: &mut report,
      tally: Tally::default(),
    };
    let err = value
      .process_bson(&Bson::from(unknown.as_str()), Shape::Str)
      .unwrap_err()
      .to_string();
    assert!(err.contains(&keys_of(3).current_id().to_string()));
  }

  fn keys_of(byte: u8) -> EncryptionKeys {
    keys(byte, &[])
  }

  /// A Sync's pending view as Core stores it (the client's
  /// `ResourceDiff` / `DiffData`): each proposed / current text sealed
  /// on its own, the rest (the target, the diff type, a created
  /// resource's name) left as it is, and counted by the census.
  #[test]
  fn pending_view_texts_are_sealed_per_text() {
    use komodo_client::entities::{
      ResourceTarget,
      sync::{DiffData, ResourceDiff},
    };
    let registry = contents_registry();
    let shape_of = |field: FieldId| {
      registry.iter().find(|f| f.field == field).unwrap().shape
    };
    let keys = keys_of(2);
    let aad = fields::USER_TOTP_SECRET.aad("id");
    let open = |value: &Bson| {
      keys
        .open(value.as_str().unwrap(), &aad)
        .unwrap()
        .to_string()
    };

    let resource_diffs = vec![
      ResourceDiff {
        target: ResourceTarget::Deployment(String::new()),
        data: DiffData::Create {
          name: String::from("api"),
          proposed: String::from("environment = \"DB=hunter2\""),
        },
      },
      ResourceDiff {
        target: ResourceTarget::Stack(String::from("stack-id")),
        data: DiffData::Update {
          proposed: String::from("file_contents = \"new\""),
          current: String::from("file_contents = \"old\""),
        },
      },
      ResourceDiff {
        target: ResourceTarget::Build(String::from("build-id")),
        data: DiffData::Delete {
          current: String::from("dockerfile = \"FROM x\""),
        },
      },
    ];
    let stored = bson::to_bson(&resource_diffs).unwrap();
    let shape = shape_of(fields::RESOURCE_SYNC_RESOURCE_UPDATES);
    let (new, tally, report) =
      process(&stored, shape, Desired::Sealed, &keys);
    let Some(Bson::Array(new)) = new else {
      panic!("{new:?}")
    };
    assert_eq!(tally.encrypted, 4);
    assert!(report.malformed.is_empty());
    let text = |i: usize, path: &str| {
      get_path(new[i].as_document().unwrap(), path)
        .unwrap()
        .clone()
    };
    for (i, path, plain) in [
      (0, "data.data.proposed", "environment = \"DB=hunter2\""),
      (1, "data.data.proposed", "file_contents = \"new\""),
      (1, "data.data.current", "file_contents = \"old\""),
      (2, "data.data.current", "dockerfile = \"FROM x\""),
    ] {
      assert!(is_sealed(text(i, path).as_str().unwrap()), "{path}");
      assert_eq!(open(&text(i, path)), plain);
    }
    assert_eq!(text(0, "data.data.name"), Bson::from("api"));
    assert_eq!(text(1, "data.type"), Bson::from("Update"));
    assert_eq!(text(1, "target.id"), Bson::from("stack-id"));
    // The census counts every sealed text, under the current key.
    assert_eq!(
      classify_bson(&Bson::Array(new.clone()), shape),
      vec![Classified::Sealed(keys.current_id()); 4]
    );
    // Sealed already: nothing to write.
    let (again, _, report) =
      process(&Bson::Array(new), shape, Desired::Sealed, &keys);
    assert_eq!((again, report.verified), (None, 4));

    let variable_diffs = vec![
      DiffData::Create {
        name: String::from("VAR"),
        proposed: String::from("value = \"plain\""),
      },
      DiffData::Update {
        proposed: String::from("value = \"b\""),
        current: String::from("value = \"a\""),
      },
    ];
    let stored = bson::to_bson(&variable_diffs).unwrap();
    let shape = shape_of(fields::RESOURCE_SYNC_VARIABLE_UPDATES);
    let (new, tally, _) =
      process(&stored, shape, Desired::Sealed, &keys);
    let Some(Bson::Array(new)) = new else {
      panic!("{new:?}")
    };
    assert_eq!(tally.encrypted, 3);
    let text = |i: usize, path: &str| {
      get_path(new[i].as_document().unwrap(), path)
        .unwrap()
        .clone()
    };
    assert_eq!(open(&text(0, "data.proposed")), "value = \"plain\"");
    assert_eq!(open(&text(1, "data.proposed")), "value = \"b\"");
    assert_eq!(open(&text(1, "data.current")), "value = \"a\"");
    assert_eq!(text(0, "data.name"), Bson::from("VAR"));

    assert_eq!(
      shape_of(fields::RESOURCE_SYNC_PENDING_ERROR),
      Shape::Str
    );
  }

  #[test]
  fn registries_are_distinct_and_complete() {
    let full = full_registry();
    assert_eq!(
      full.len(),
      registry().len()
        + resource_registry().len()
        + contents_registry().len()
    );
    // The cached file arrays are sealed per file, the rest (the
    // other caches, and the config contents) are strings.
    let file_arrays = [
      fields::STACK_DEPLOYED_CONTENTS,
      fields::STACK_REMOTE_CONTENTS,
      fields::STACK_REMOTE_ERRORS,
      fields::RESOURCE_SYNC_REMOTE_CONTENTS,
      fields::RESOURCE_SYNC_REMOTE_ERRORS,
    ];
    let mut config_contents = 0;
    for field in contents_registry() {
      let expected = if file_arrays.contains(&field.field) {
        Shape::DocArray {
          fields: &["contents"],
        }
      } else if field.field == fields::RESOURCE_SYNC_RESOURCE_UPDATES
      {
        Shape::DocArray {
          fields: &["data.data.proposed", "data.data.current"],
        }
      } else if field.field == fields::RESOURCE_SYNC_VARIABLE_UPDATES
      {
        Shape::DocArray {
          fields: &["data.proposed", "data.current"],
        }
      } else {
        Shape::Str
      };
      assert_eq!(field.shape, expected, "{}", field.field);
      assert_eq!((field.desired)(&doc! {}), Desired::Sealed);
      assert!(
        field.field.path.starts_with("info.")
          || field.field.path.starts_with("config."),
        "{}",
        field.field
      );
      if field.field.path.starts_with("config.") {
        config_contents += 1;
      }
    }
    assert_eq!(config_contents, 8);
    for (i, a) in full.iter().enumerate() {
      for b in &full[i + 1..] {
        assert_ne!(a.field, b.field);
      }
    }
    let variable = registry()
      .into_iter()
      .find(|f| f.field == fields::VARIABLE_VALUE)
      .unwrap();
    assert_eq!(
      (variable.desired)(&doc! { "is_secret": true }),
      Desired::Sealed
    );
    assert_eq!((variable.desired)(&doc! {}), Desired::Plain);

    // The TokenReview reviewer credential: always sealed, bound to
    // the issuer id. Only a TokenReview source has the field: the
    // others store `params` as a string or an empty document.
    let review_token = registry()
      .into_iter()
      .find(|f| f.field == fields::TRUSTED_ISSUER_REVIEW_TOKEN)
      .unwrap();
    assert_eq!(review_token.shape, Shape::Str);
    assert_eq!(review_token.doc_key, DocKey::Field("issuer_id"));
    assert_eq!((review_token.desired)(&doc! {}), Desired::Sealed);
    let issuer = |keys: Document| {
      doc! { "_id": "x", "issuer_id": "aB3dE5fG7h", "issuer": { "keys": keys } }
    };
    let token_review = issuer(doc! {
      "source": "TokenReview",
      "params": { "url": "https://10.0.0.1:6443", "token": "reviewer" },
    });
    assert_eq!(
      get_path(&token_review, review_token.field.path),
      Some(&Bson::from("reviewer"))
    );
    assert_eq!(
      review_token.doc_key(&token_review).unwrap(),
      "aB3dE5fG7h"
    );
    for other in [
      doc! { "source": "JwksUri", "params": "https://issuer/jwks" },
      doc! { "source": "Discovery", "params": {} },
    ] {
      assert_eq!(
        get_path(&issuer(other), review_token.field.path),
        None
      );
    }
  }

  #[test]
  fn cas_filter_pins_what_was_read() {
    let variable = registry()
      .into_iter()
      .find(|f| f.field == fields::VARIABLE_VALUE)
      .unwrap();
    let doc = doc! { "_id": "abc", "name": "VAR", "value": "v" };
    let filter =
      variable.cas_filter(&Bson::from("abc"), &doc, &Bson::from("v"));
    assert_eq!(
      filter,
      doc! {
        "_id": "abc",
        "name": "VAR",
        "is_secret": Bson::Null,
        "value": "v",
      }
    );
  }

  /// A long text, and an array of files, are pinned by their parts:
  /// the filter stays small however large the value. Short values
  /// and other shapes are compared whole, as before.
  #[test]
  fn cas_filter_pins_large_values_small() {
    let field = |id| {
      full_registry().into_iter().find(|f| f.field == id).unwrap()
    };
    let size = |doc: &Document| bson::to_vec(doc).unwrap().len();
    let id = Bson::from("abc");
    let compose =
      "services:\n  app:\n    image: app\n".repeat(100_000);
    let stack = field(fields::STACK_FILE_CONTENTS);
    let doc =
      doc! { "_id": "abc", "config": { "file_contents": &compose } };
    let filter = stack.cas_filter(&id, &doc, &Bson::from(&compose));
    assert!(size(&filter) < 1024, "{}", size(&filter));
    assert!(
      filter
        .get_document("config.file_contents")
        .unwrap()
        .contains_key("$regex")
    );
    assert!(super::super::pin::filter_matches(&filter, &doc));

    let files = Bson::Array(vec![
      Bson::Document(doc! { "path": "a.toml", "contents": &compose }),
      Bson::Document(doc! { "path": "b.toml", "contents": &compose }),
    ]);
    let sync = field(fields::RESOURCE_SYNC_REMOTE_CONTENTS);
    let doc = doc! { "_id": "abc", "info": { "remote_contents": files.clone() } };
    let filter = sync.cas_filter(&id, &doc, &files);
    assert!(size(&filter) < 2048, "{}", size(&filter));
    assert_eq!(
      filter.get_document("info.remote_contents").unwrap(),
      &doc! { "$size": 2_i64 }
    );
    assert!(super::super::pin::filter_matches(&filter, &doc));

    // Short arrays of strings are compared whole.
    let codes = field(fields::USER_TOTP_RECOVERY_CODES);
    let value = Bson::Array(vec![Bson::from("a"), Bson::from("b")]);
    let doc = doc! { "_id": "abc", "totp": { "recovery_codes": value.clone() } };
    let filter = codes.cas_filter(&id, &doc, &value);
    assert_eq!(filter.get(codes.field.path), Some(&value));
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// the sweep seals, and a rotation's sweep rewraps, values of
  /// megabytes (a Stack's compose file of 9 MiB, a Sync's files of
  /// 8 MiB), which MongoDB 4.4 and 7.0 refused to write while the
  /// filter held the whole value next to its sealed form.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn large_values_are_swept_on_mongodb() {
    use crate::bson::oid::ObjectId;
    let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
      "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
    );
    let db = mungos::mongodb::Client::with_uri_str(&uri)
      .await
      .unwrap()
      .database("komodo_test_sweep_large");
    db.drop().await.unwrap();
    let client = Client::from_database(db.clone()).await.unwrap();
    let mib = 1024 * 1024;
    let line = "services:\n  app:\n    image: app\n";
    let compose = line.repeat(9 * mib / line.len());
    let file = line.repeat(4 * mib / line.len());
    let (stack, sync) = (ObjectId::new(), ObjectId::new());
    client
      .stacks
      .clone_with_type::<Document>()
      .insert_one(doc! {
        "_id": stack,
        "name": "stack",
        "config": { "file_contents": &compose },
      })
      .await
      .unwrap();
    client
      .resource_syncs
      .clone_with_type::<Document>()
      .insert_one(doc! {
        "_id": sync,
        "name": "sync",
        "info": { "remote_contents": [
          { "path": "a.toml", "contents": &file },
          { "path": "b.toml", "contents": &file },
        ] },
      })
      .await
      .unwrap();
    let fields = contents_registry();
    let read = async |keys: &EncryptionKeys| {
      let stack_doc = client
        .stacks
        .clone_with_type::<Document>()
        .find_one(doc! { "_id": stack })
        .await
        .unwrap()
        .unwrap();
      let sync_doc = client
        .resource_syncs
        .clone_with_type::<Document>()
        .find_one(doc! { "_id": sync })
        .await
        .unwrap()
        .unwrap();
      let stored = get_path(&stack_doc, "config.file_contents")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
      let opened = keys
        .open(
          &stored,
          &fields::STACK_FILE_CONTENTS.aad(&stack.to_hex()),
        )
        .unwrap()
        .to_string();
      let files = get_path(&sync_doc, "info.remote_contents")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
          let stored =
            file.as_document().unwrap().get_str("contents").unwrap();
          (
            classify(stored),
            keys
              .open(
                stored,
                &fields::RESOURCE_SYNC_REMOTE_CONTENTS
                  .aad(&sync.to_hex()),
              )
              .unwrap()
              .to_string(),
          )
        })
        .collect::<Vec<_>>();
      (classify(&stored), opened, files)
    };

    // Sealed at the start under A.
    let a = keys(1, &[]);
    let report = sweep(&client, &fields, &a).await.unwrap();
    assert_eq!(report.encrypted_total(), 3);
    assert_eq!(report.conflicts_total(), 0);
    let kid_a = a.current_id();
    let (class, opened, files) = read(&a).await;
    assert_eq!(class, Classified::Sealed(kid_a));
    assert_eq!(opened, compose);
    for (class, opened) in files {
      assert_eq!(class, Classified::Sealed(kid_a));
      assert_eq!(opened, file);
    }

    // A rotation to B rewraps them.
    let b = keys(2, &[1]);
    let report = sweep(&client, &fields, &b).await.unwrap();
    assert_eq!(report.rotated_total(), 3);
    assert_eq!(report.conflicts_total(), 0);
    let only_b = keys(2, &[]);
    let (class, opened, files) = read(&only_b).await;
    assert_eq!(class, Classified::Sealed(only_b.current_id()));
    assert_eq!(opened, compose);
    for (class, opened) in files {
      assert_eq!(class, Classified::Sealed(only_b.current_id()));
      assert_eq!(opened, file);
    }
    db.drop().await.unwrap();
  }
}
