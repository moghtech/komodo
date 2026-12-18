use std::time::Duration;

use anyhow::{Context, anyhow};
use database::{
  encryption::updates::{
    CURRENT_TOML, MAX_UPDATE_BYTES, PREV_TOML, SEALED, UpdateTexts,
    open_stored_async, seal_texts, sealed_document, sealed_overhead,
    shorten_middle, shortened_len, work_on_texts,
  },
  mungos::{
    by_id::{find_one_by_id, update_one_by_id},
    mongodb::{
      Collection,
      bson::{
        Bson, Document, doc, from_document, oid::ObjectId,
        to_document,
      },
    },
  },
};
use formatting::format_serror;
use komodo_client::entities::{
  Operation, ResourceTarget, Version, komodo_timestamp,
  update::{
    Log, Update, UpdateListItem, UpdateStatus, file_contents_stage,
  },
  user::User,
};
use serde::Deserialize;

use crate::{
  encryption,
  helpers::{
    contents::FileContentsAccess,
    mask::{SecretMasker, mask_logs},
  },
  state::db_client,
};

use super::channel::update_channel;

pub fn make_update(
  target: impl Into<ResourceTarget>,
  operation: Operation,
  user: &User,
) -> Update {
  Update {
    start_ts: komodo_timestamp(),
    target: target.into(),
    operation,
    operator: user.id.clone(),
    success: true,
    ..Default::default()
  }
}

pub async fn add_update(update: Update) -> anyhow::Result<String> {
  let update = insert_update(&db_client().updates, update).await?;
  let id = update.id.clone();
  // The broadcast never fails the write it follows.
  let _ = send_update(update_list_item(update).await).await;
  Ok(id)
}

pub async fn add_update_without_send(
  update: &Update,
) -> anyhow::Result<String> {
  let update =
    insert_update(&db_client().updates, update.clone()).await?;
  Ok(update.id)
}

/// Inserts the Update as it is stored ([stored_update]), under an id
/// generated here (unless it has one): its texts are sealed bound to
/// it, before MongoDB would assign one. Gives what its list item
/// shows (with the id).
async fn insert_update(
  updates: &Collection<Update>,
  mut update: Update,
) -> anyhow::Result<UpdateListFields> {
  if update.id.is_empty() {
    update.id = ObjectId::new().to_hex();
  }
  let (document, fields) = store_update(update).await?;
  updates
    .clone_with_type::<Document>()
    .insert_one(&document)
    .await
    .context("failed to insert update into db")?;
  Ok(fields)
}

pub async fn update_update(update: Update) -> anyhow::Result<()> {
  let fields = write_update(update).await?;
  // The broadcast never fails the write it follows.
  let _ = send_update(update_list_item(fields).await).await;
  Ok(())
}

/// [update_update], without broadcasting it to clients.
pub async fn update_update_without_send(
  update: Update,
) -> anyhow::Result<()> {
  write_update(update).await?;
  Ok(())
}

async fn write_update(
  update: Update,
) -> anyhow::Result<UpdateListFields> {
  let (document, fields) = store_update(update).await?;
  update_one_by_id(&db_client().updates, &fields.id, rewrite(document), None)
    .await
    .context("failed to update the update on db. the update build process was deleted")?;
  Ok(fields)
}

/// The keys of an Update's document which hold texts, besides its
/// logs: the tomls in their own places, and the texts sealed
/// together.
const TEXT_KEYS: [&str; 3] = [PREV_TOML, CURRENT_TOML, SEALED];

/// The statement which writes a stored Update ([stored_update]) over
/// the one on the database: every field it has is set (the logs as a
/// whole), and the [TEXT_KEYS] it doesn't have are removed. So no
/// text of the Update as it was stored before stays next to the ones
/// sealed now: a toml in its own place (the stored form never has
/// one), or texts sealed together when it has none any more.
fn rewrite(document: Document) -> Document {
  let unset = TEXT_KEYS
    .into_iter()
    .filter(|key| !document.contains_key(*key))
    .map(|key| (key.to_string(), Bson::from("")))
    .collect::<Document>();
  let mut statement = doc! { "$set": document };
  if !unset.is_empty() {
    statement.insert("$unset", unset);
  }
  statement
}

/// The Update as it is written to the database, and what its list
/// item shows: its logs shortened to fit ([fit_update_size]), and its
/// texts taken from their places and sealed together at
/// [SEALED] ([take_texts]). They quote what the operation worked on
/// (eg. a config's environment, the `docker run` command line with
/// it, a deploy's resolved compose config), which is stored encrypted
/// on the resources, and an Update is no reason to store it in
/// plaintext. An Update without any text stores nothing there.
pub(crate) fn stored_update(
  mut update: Update,
) -> anyhow::Result<(Document, UpdateListFields)> {
  if update.id.is_empty() {
    return Err(anyhow!("Update has no id to bind its texts to"));
  }
  fit_update_size(&mut update);
  let texts = take_texts(&mut update);
  let mut document =
    to_document(&update).context("Failed to serialize the Update")?;
  if !texts.is_empty() {
    let sealed = seal_texts(&encryption::keys(), &texts, &update.id)?;
    document.insert(SEALED, sealed_document(sealed));
  }
  Ok((document, UpdateListFields::from(update)))
}

/// [stored_update], on the blocking pool when the Update holds much
/// text ([work_on_texts]): the output of a build or a script can be
/// megabytes, which take a tenth of a second and more to compress,
/// and every execution writes its Update again after each stage.
async fn store_update(
  update: Update,
) -> anyhow::Result<(Document, UpdateListFields)> {
  let bytes = texts(&update).map(String::len).sum::<usize>();
  work_on_texts(Some(bytes), move || stored_update(update)).await?
}

/// Takes the texts of an Update from their places, which are left
/// empty: the tomls of a config change, and each log's command and
/// output. Command output can be any text, also one which looks
/// encrypted: sealed with the others, it reads back as it is.
fn take_texts(update: &mut Update) -> UpdateTexts {
  use std::mem::take;
  let mut texts = UpdateTexts::default();
  texts.prev_toml = take(&mut update.prev_toml);
  texts.current_toml = take(&mut update.current_toml);
  texts.logs = update
    .logs
    .iter_mut()
    .map(|log| {
      [
        take(&mut log.command),
        take(&mut log.stdout),
        take(&mut log.stderr),
      ]
    })
    .collect();
  texts
}

/// Puts the texts which were sealed together back into their places:
/// each into a place which is empty. A text stored in its own place
/// (plaintext, see [put_opened]) stays.
fn put_texts(update: &mut Update, mut texts: UpdateTexts) {
  fn put(place: &mut String, text: &mut String) {
    if place.is_empty() {
      *place = std::mem::take(text);
    }
  }
  put(&mut update.prev_toml, &mut texts.prev_toml);
  put(&mut update.current_toml, &mut texts.current_toml);
  for (log, [command, stdout, stderr]) in
    update.logs.iter_mut().zip(&mut texts.logs)
  {
    put(&mut log.command, command);
    put(&mut log.stdout, stdout);
    put(&mut log.stderr, stderr);
  }
}

/// The texts of an Update: the tomls of a config change, and each
/// log's command and output.
fn texts(update: &Update) -> impl Iterator<Item = &String> {
  [&update.prev_toml, &update.current_toml].into_iter().chain(
    update
      .logs
      .iter()
      .flat_map(|log| [&log.command, &log.stdout, &log.stderr]),
  )
}

/// Shown in place of each log's output when the texts of an Update
/// don't decrypt ([put_opened]): empty logs would read as a run
/// without output.
const UNREADABLE_TEXTS: &str = "The texts of this Update can't be decrypted: they are encrypted with a key which is not configured, or were changed on the database.";

/// An Update as read from the database, the texts sealed together not
/// opened yet ([SealedUpdate::open]). What tells who may read it (its
/// target, operation and operator) is stored in plaintext, so a read
/// for a user (GetUpdate) checks that first: opening the texts is the
/// work of decrypting and inflating up to 15 MiB, which a user without
/// access to the target must not get done.
pub struct SealedUpdate {
  /// Its texts are the ones stored in their own places only.
  update: Update,
  /// What the document held at [SEALED].
  sealed: Option<Bson>,
}

impl SealedUpdate {
  /// Reads the stored document, without opening anything.
  pub fn from_document(
    mut document: Document,
  ) -> anyhow::Result<SealedUpdate> {
    let sealed = document.remove(SEALED);
    let update = from_document::<Update>(document)
      .context("Failed to read the Update")?;
    Ok(SealedUpdate { update, sealed })
  }

  pub fn target(&self) -> &ResourceTarget {
    &self.update.target
  }

  pub fn operation(&self) -> Operation {
    self.update.operation
  }

  pub fn operator(&self) -> &str {
    &self.update.operator
  }

  /// The Update with its texts opened into their places
  /// ([put_opened]), on the blocking pool when they are large
  /// ([open_stored_async]).
  pub async fn open(self) -> Update {
    let SealedUpdate { mut update, sealed } = self;
    let opened = open_stored_async(
      encryption::keys(),
      sealed,
      update.id.clone(),
    )
    .await;
    put_opened(&mut update, opened);
    update
  }
}

/// The Update a stored document holds, its texts opened
/// ([SealedUpdate::open]): how the tests read what was stored.
#[cfg(test)]
pub(crate) async fn read_update(
  document: Document,
) -> anyhow::Result<Update> {
  Ok(SealedUpdate::from_document(document)?.open().await)
}

/// Puts the texts opened from an Update's document (`opened`, from
/// what it held at [SEALED]) into their places:
///
/// - The texts sealed together (as 2.4 stores them) go into their
///   places.
/// - A text stored in its own place is plaintext, and stays there as
///   it is: an Update written before 2.4, or a log pushed onto the
///   stored Update (the startup cleanup's). The background pass of
///   each start seals those with the others
///   ([encryption::spawn_update_pass]), and they read the same before
///   and after.
///
/// Texts which fail to decrypt (tampered, or sealed under a key which
/// is no longer configured) are logged, and leave [UNREADABLE_TEXTS]
/// as the output of each log without one. Reading one broken Update
/// never fails.
fn put_opened(
  update: &mut Update,
  opened: anyhow::Result<Option<UpdateTexts>>,
) {
  match opened {
    Ok(Some(texts)) => put_texts(update, texts),
    Ok(None) => {}
    Err(e) => {
      for log in &mut update.logs {
        if log.stdout.is_empty() && log.stderr.is_empty() {
          log.stdout = String::from(UNREADABLE_TEXTS);
        }
      }
      warn!("Update {} | texts failed to decrypt | {e:#}", update.id);
    }
  }
}

/// The (opened) Update as a user with `access` on its target is
/// returned it (GetUpdate). With Write (or as an admin) as it is.
/// Otherwise its tomls and every log's command and output are masked
/// with the secrets Core knows, as the config contents are
/// ([crate::resource::contents::mask_config]): they quote the config
/// (a create's "Config", a delete's toml, the `docker run` command
/// line with the environment, ...). And without the Inspect
/// permission either, the output of the logs which quote file
/// contents ([file_contents_stage]) is replaced by a short note, as
/// the files cached on the resource are removed for such a user
/// ([crate::helpers::contents]).
pub fn mask_update_for_access(
  update: &mut Update,
  access: FileContentsAccess,
  masker: &SecretMasker,
) {
  if access == FileContentsAccess::Write {
    return;
  }
  let hidden = format!(
    "Hidden: needs Inspect on the {}.",
    update.target.extract_variant()
  );
  for toml in [&mut update.prev_toml, &mut update.current_toml] {
    *toml = masker.mask(toml);
  }
  for log in &mut update.logs {
    log.command = masker.mask(&log.command);
    let hide = access == FileContentsAccess::None
      && file_contents_stage::ALL.contains(&log.stage.as_str());
    for output in [&mut log.stdout, &mut log.stderr] {
      if hide {
        if !output.is_empty() {
          output.clone_from(&hidden);
        }
      } else {
        *output = masker.mask(output);
      }
    }
  }
}

/// The Update with the id as stored, its texts not opened yet
/// ([SealedUpdate]).
pub async fn find_sealed_update(
  id: &str,
) -> anyhow::Result<Option<SealedUpdate>> {
  let updates = db_client().updates.clone_with_type::<Document>();
  find_one_by_id(&updates, id)
    .await?
    .map(SealedUpdate::from_document)
    .transpose()
}

/// The Update with the id, its texts opened ([SealedUpdate::open]).
pub async fn find_update(id: &str) -> anyhow::Result<Option<Update>> {
  match find_sealed_update(id).await? {
    Some(update) => Ok(Some(update.open().await)),
    None => Ok(None),
  }
}

/// Command output is not limited in size. An Update which would be
/// too large to store (eg. a build logging tens of MB) has its largest
/// log outputs shortened, keeping the start and end of each, rather
/// than failing the write (and with it, the execution). The size is
/// the one of the Update with its texts in their places, about 15 MiB
/// of them: sealed together they are compressed and never longer (but
/// for [sealed_overhead]), so the Update is stored within the limit
/// however little they compress, and reads back within it as well.
fn fit_update_size(update: &mut Update) {
  let overhead = sealed_overhead(2 + 3 * update.logs.len());
  // Cheap upper bound first: most Updates are far below the limit.
  let approx = texts(update).map(String::len).sum::<usize>()
    + update
      .logs
      .iter()
      .map(|log| log.stage.len() + 128)
      .sum::<usize>()
    + overhead
    + 4096;
  if approx <= MAX_UPDATE_BYTES {
    return;
  }
  loop {
    let Ok(bytes) = database::bson::to_vec(&*update) else {
      return;
    };
    let size = bytes.len() + overhead;
    if size <= MAX_UPDATE_BYTES {
      return;
    }
    let excess = size - MAX_UPDATE_BYTES;
    let Some(largest) = update
      .logs
      .iter_mut()
      .flat_map(|log| [&mut log.stdout, &mut log.stderr])
      .max_by_key(|output| output.len())
    else {
      return;
    };
    // Nothing worth cutting left, the write fails as it would have.
    let Some(keep) = shortened_len(largest.len(), excess) else {
      return;
    };
    shorten_middle(largest, keep);
  }
}

/// The list item an Update is broadcast as. Its operator is looked up
/// for the username: one which is gone (eg. a workload user removed
/// with its rule while its execution ran) is listed as "unknown", as
/// ListUpdates does, rather than failing the write it follows.
async fn update_list_item(
  update: UpdateListFields,
) -> UpdateListItem {
  let username = if User::is_service_user(&update.operator) {
    None
  } else {
    find_one_by_id(&db_client().users, &update.operator)
      .await
      .inspect_err(|e| {
        warn!(
          "Failed to query the operator of Update {} | {e:#}",
          update.id
        )
      })
      .ok()
      .flatten()
      .map(|user| user.username)
  };
  update.into_list_item(username)
}

/// The fields of an [Update] its list item shows. Updates are
/// listed without their logs and tomls, which can be megabytes.
#[derive(Deserialize)]
pub struct UpdateListFields {
  #[serde(
    rename = "_id",
    with = "database::mungos::mongodb::bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: String,
  pub operation: Operation,
  pub start_ts: i64,
  pub success: bool,
  pub operator: String,
  pub target: ResourceTarget,
  pub status: UpdateStatus,
  #[serde(default)]
  pub no_op: bool,
  #[serde(default)]
  pub version: Version,
  #[serde(default)]
  pub other_data: String,
}

impl From<Update> for UpdateListFields {
  fn from(update: Update) -> Self {
    UpdateListFields {
      id: update.id,
      operation: update.operation,
      start_ts: update.start_ts,
      success: update.success,
      operator: update.operator,
      target: update.target,
      status: update.status,
      no_op: update.no_op,
      version: update.version,
      other_data: update.other_data,
    }
  }
}

impl UpdateListFields {
  /// The list item, its operator listed as `username`: a service
  /// user by its own name (the operator), a user which doesn't exist
  /// anymore (`None`) as "unknown".
  pub fn into_list_item(
    self,
    username: Option<String>,
  ) -> UpdateListItem {
    let username = if User::is_service_user(&self.operator) {
      self.operator.clone()
    } else {
      username.unwrap_or_else(|| String::from("unknown"))
    };
    UpdateListItem {
      id: self.id,
      operation: self.operation,
      start_ts: self.start_ts,
      success: self.success,
      operator: self.operator,
      target: self.target,
      status: self.status,
      no_op: self.no_op,
      version: self.version,
      other_data: self.other_data,
      username,
    }
  }
}

/// What the lookups of a resource's latest runs read of an Update
/// (the resource states, last run times, cancels): how and when the
/// run went. Not its logs, which hold the run's output (a build's or
/// an Action script's, up to [MAX_UPDATE_BYTES]), nor its tomls.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateRun {
  #[serde(
    rename = "_id",
    with = "database::mungos::mongodb::bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: String,
  pub operation: Operation,
  pub start_ts: i64,
  #[serde(default)]
  pub end_ts: Option<i64>,
  pub success: bool,
  pub status: UpdateStatus,
}

impl UpdateRun {
  /// The projection reading Updates as [UpdateRun]s.
  pub fn projection() -> Document {
    doc! {
      "_id": 1,
      "operation": 1,
      "start_ts": 1,
      "end_ts": 1,
      "success": 1,
      "status": 1,
    }
  }
}

impl From<&Update> for UpdateRun {
  fn from(update: &Update) -> Self {
    UpdateRun {
      id: update.id.clone(),
      operation: update.operation,
      start_ts: update.start_ts,
      end_ts: update.end_ts,
      success: update.success,
      status: update.status,
    }
  }
}

async fn send_update(update: UpdateListItem) -> anyhow::Result<()> {
  update_channel().sender.lock().await.send(update)?;
  Ok(())
}

/// Waits for the Update to complete, then reads it. Each second's
/// check reads its status alone: the run's log grows meanwhile (eg. a
/// deploy's), and is read once, at the end.
pub async fn poll_update_until_complete(
  update_id: &str,
) -> anyhow::Result<Update> {
  #[derive(Deserialize)]
  struct UpdateProgress {
    status: UpdateStatus,
  }
  let id = super::status::request_object_id(update_id)?;
  let updates =
    db_client().updates.clone_with_type::<UpdateProgress>();
  loop {
    tokio::time::sleep(Duration::from_secs(1)).await;
    let progress = updates
      .find_one(doc! { "_id": id })
      .projection(doc! { "_id": 0, "status": 1 })
      .await?
      .context("No update found at given ID")?;
    if progress.status == UpdateStatus::Complete {
      return find_update(update_id)
        .await?
        .context("No update found at given ID");
    }
  }
}

/// If the call to .resolve returns Err, the update may not be closed.
/// This will ensure it is closed with error log attached.
pub(crate) async fn handle_resolve_result(
  res: anyhow::Result<Update>,
  update_id: &str,
) -> anyhow::Result<Update> {
  match res {
    Ok(res) => Ok(res),
    Err(e) => finalize_update_with_error(update_id, &e).await,
  }
}

/// Finalizes the stored Update of an execution whose `.resolve`
/// returned Err, with the error attached, so it isn't left
/// In Progress (see [handle_resolve_result]).
pub(crate) async fn finalize_update_with_error(
  update_id: &str,
  e: &anyhow::Error,
) -> anyhow::Result<Update> {
  let mut update = find_update(update_id)
    .await
    .context("Failed to query to db")?
    .context("no update exists with given id")?;
  push_masked_error_log(
    &mut update,
    &SecretMasker::load().await,
    "Execution error",
    format_serror(&e.into()),
  );
  update.finalize();
  update_update(update.clone()).await?;
  Ok(update)
}

/// Pushes the error log of a failed execution to its Update.
///
/// The error can quote what the execution worked on, which may hold
/// secret values in plaintext (eg. an error from Periphery about a
/// config Core interpolated), and the Update is readable by every
/// user with Read on its target. So the secrets Core knows are
/// masked, as in the Stack logs (see [mask_logs]), which also
/// adds a warning when they failed to load (`masker`).
pub fn push_masked_error_log(
  update: &mut Update,
  masker: &anyhow::Result<SecretMasker>,
  stage: &str,
  error: String,
) {
  let mut logs = vec![Log::error(stage, error)];
  mask_logs(masker, &mut logs);
  update.logs.extend(logs);
}

/// The text with the secrets Core knows masked (see
/// [push_masked_error_log]), as it is when they failed to load.
pub fn mask_secrets(
  masker: &anyhow::Result<SecretMasker>,
  text: &str,
) -> String {
  match masker {
    Ok(masker) => masker.mask(text),
    Err(_) => text.to_string(),
  }
}

#[cfg(test)]
mod tests {
  use std::{
    collections::HashMap,
    sync::{
      Arc,
      atomic::{AtomicBool, Ordering},
    },
  };

  use anyhow::anyhow;

  use super::*;

  /// The broadcast list item and ListUpdates show an Update's
  /// operator alike, a gone user as "unknown" rather than an error.
  #[test]
  fn list_items_name_the_operator() {
    let item = |operator: &str, username: Option<&str>| {
      UpdateListFields::from(Update {
        operator: operator.to_string(),
        ..Default::default()
      })
      .into_list_item(username.map(str::to_string))
      .username
    };
    assert_eq!(item("65f0c0ffee65f0c0ffee65f0", Some("max")), "max");
    assert_eq!(item("65f0c0ffee65f0c0ffee65f0", None), "unknown");
    // A service user is listed by its own name.
    assert_eq!(item("Procedure", None), "Procedure");
  }

  /// An error quoting a config Core interpolated
  /// is stored with the secret values masked.
  #[test]
  fn execution_error_logs_are_masked() {
    let secrets = HashMap::from([
      (String::from("DB_PASS"), String::from("Tq8[[vR2!")),
      (String::from("API_KEY"), String::from("sk_live_123")),
    ]);
    let error = format_serror(
      &(&anyhow!("DB_PASS=Tq8[[vR2!\nAPI_KEY=sk_live_123")
        .context("Failed to deploy"))
        .into(),
    );
    let mut update = Update::default();
    let masker = Ok(SecretMasker::new(&secrets));
    push_masked_error_log(&mut update, &masker, "Task Error", error);
    assert_eq!(update.logs.len(), 1);
    let log = &update.logs[0];
    assert!(!log.success);
    assert!(
      log.stderr.contains("DB_PASS=<DB_PASS>"),
      "{}",
      log.stderr
    );
    assert!(
      log.stderr.contains("API_KEY=<API_KEY>"),
      "{}",
      log.stderr
    );
    assert!(!log.stderr.contains("sk_live_123"), "{}", log.stderr);
    assert_eq!(
      mask_secrets(&masker, "key sk_live_123"),
      "key <API_KEY>"
    );

    // Without the secrets, the error is kept with a warning after it.
    let mut update = Update::default();
    let failed =
      Err(anyhow!("Failed to query database for variables"));
    push_masked_error_log(
      &mut update,
      &failed,
      "Task Error",
      String::from("error"),
    );
    assert_eq!(update.logs.len(), 2);
    assert_eq!(update.logs[0].stderr, "error");
    assert!(update.logs[1].stderr.contains("may show secret values"));
    assert_eq!(mask_secrets(&failed, "text"), "text");
  }

  /// The latest run lookups read Updates projected to the fields of
  /// [UpdateRun], which reads them without the rest.
  #[test]
  fn runs_are_read_from_their_projection() {
    let mut update = Update {
      id: database::bson::oid::ObjectId::new().to_hex(),
      operation: Operation::RunBuild,
      start_ts: 5,
      end_ts: Some(9),
      success: false,
      status: UpdateStatus::Complete,
      logs: vec![Log::simple("Build", "x".repeat(4096))],
      ..Default::default()
    };
    update.version.major = 1;
    let projection = UpdateRun::projection();
    let document: Document = to_document(&update)
      .unwrap()
      .into_iter()
      .filter(|(field, _)| projection.contains_key(field))
      .collect();
    assert!(!document.contains_key("logs"));
    let run: UpdateRun =
      database::bson::from_document(document).unwrap();
    let from_update = UpdateRun::from(&update);
    assert_eq!(
      (run.id, run.operation, run.start_ts, run.end_ts),
      (from_update.id, Operation::RunBuild, 5, Some(9))
    );
    assert_eq!(
      (run.success, run.status),
      (false, UpdateStatus::Complete)
    );
  }

  /// The Update as it is stored.
  fn stored(update: &Update) -> Document {
    let mut update = update.clone();
    if update.id.is_empty() {
      update.id = ObjectId::new().to_hex();
    }
    stored_update(update).unwrap().0
  }

  fn size(document: &Document) -> usize {
    database::bson::to_vec(document).unwrap().len()
  }

  /// Text of `len` bytes which repeats nothing: it takes most of its
  /// length compressed.
  fn noise(len: usize) -> String {
    let mut state = 0x9e3779b97f4a7c15u64;
    (0..len)
      .map(|_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        char::from(b'!' + (state % 90) as u8)
      })
      .collect()
  }

  #[test]
  fn oversized_update_logs_are_shortened_to_fit() {
    crate::encryption::init_test_keys();
    let mut update = Update {
      logs: vec![
        Log::simple("Small", String::from("ok")),
        Log::simple("Build", "é".repeat(7 * 1024 * 1024)),
        Log::error("Push", "x".repeat(2 * 1024 * 1024)),
      ],
      ..Default::default()
    };
    fit_update_size(&mut update);
    // With its texts in place it fits, so it reads back within the
    // limit; stored (they compress) it is far below.
    let plain = database::bson::to_vec(&update).unwrap().len();
    assert!(plain <= MAX_UPDATE_BYTES, "{plain}");
    assert!(plain > 14 * 1024 * 1024, "{plain}");
    assert!(size(&stored(&update)) < 1024 * 1024);
    // The start and end of the big output are kept, with a note.
    let build = &update.logs[1].stdout;
    assert!(build.starts_with('é') && build.ends_with('é'));
    assert!(build.contains("bytes of output removed"));
    // Small outputs are untouched.
    assert_eq!(update.logs[0].stdout, "ok");
    assert_eq!(update.logs[2].stderr.len(), 2 * 1024 * 1024);

    // Output which hardly compresses is stored within the limit too.
    let mut noisy = Update {
      logs: vec![Log::simple("Build", noise(16 * 1024 * 1024))],
      ..Default::default()
    };
    fit_update_size(&mut noisy);
    assert!(noisy.logs[0].stdout.contains("bytes of output removed"));
    let stored_size = size(&stored(&noisy));
    assert!(stored_size <= MAX_UPDATE_BYTES, "{stored_size}");
    assert!(stored_size > 10 * 1024 * 1024, "{stored_size}");

    // An Update under the limit is left as it is: 13 MiB of output.
    let mut whole = Update {
      logs: vec![Log::simple("Build", "x".repeat(13 * 1024 * 1024))],
      ..Default::default()
    };
    fit_update_size(&mut whole);
    assert_eq!(whole.logs[0].stdout.len(), 13 * 1024 * 1024);
    assert!(size(&stored(&whole)) < 1024 * 1024);
  }

  const ENVIRONMENT: &str = "DB_PASSWORD=hunter2";

  /// An Update with each kind of text set, as a Deployment's config
  /// change and deploy, and a Build's dockerfile write log them.
  fn update_with_every_text() -> Update {
    let mut update = Update {
      id: ObjectId::new().to_hex(),
      operation: Operation::UpdateDeployment,
      target: ResourceTarget::Deployment(String::from("deployment")),
      prev_toml: String::from(
        "[[deployment]]\nname = \"api\"\n[deployment.config]\nenvironment = \"\"\n",
      ),
      current_toml: format!(
        "[[deployment]]\nname = \"api\"\n[deployment.config]\nenvironment = \"{ENVIRONMENT}\"\n"
      ),
      ..Default::default()
    };
    update.push_simple_log(
      "Config",
      format!("{{ \"environment\": \"{ENVIRONMENT}\" }}"),
    );
    update.logs.push(Log {
      stage: String::from("Docker Run"),
      command: String::from(
        "docker run -d --name api --env DB_PASSWORD=\"hunter2\" api:1",
      ),
      stdout: String::from("container-id"),
      stderr: String::from("warning: DB_PASSWORD=hunter2"),
      success: true,
      ..Default::default()
    });
    update.push_simple_log(
      "Dockerfile to write",
      String::from("FROM alpine\nARG TOKEN=ghp_dockerfile_secret\n"),
    );
    update
  }

  /// The bytes of `document` hold none of the `texts`.
  fn holds_none(document: &Document, texts: &[&str]) {
    let raw = database::bson::to_vec(document).unwrap();
    for text in texts {
      assert!(
        !raw.windows(text.len()).any(|w| w == text.as_bytes()),
        "{text}: {document}"
      );
    }
  }

  const SECRETS: [&str; 5] = [
    "hunter2",
    "ghp_dockerfile_secret",
    "environment",
    "docker run",
    "container-id",
  ];

  /// K10-1: the stored Update (as the writers store it) holds none of
  /// its texts in plaintext: not the environment in its tomls and
  /// logs, nor the `--env` value of the `docker run` command line,
  /// nor the dockerfile. They are sealed together at `sealed`, their
  /// places empty; the rest is stored as it is, and the Update reads
  /// back as it was.
  #[tokio::test]
  async fn stored_updates_hold_no_plaintext_texts() {
    crate::encryption::init_test_keys();
    let update = update_with_every_text();
    let (document, fields) = stored_update(update.clone()).unwrap();
    assert_eq!(fields.id, update.id);
    holds_none(&document, &SECRETS);
    // The tomls take no place, the logs keep theirs, empty.
    assert!(!document.contains_key("prev_toml"));
    assert!(!document.contains_key("current_toml"));
    let logs = document.get_array("logs").unwrap();
    assert_eq!(logs.len(), 3);
    for log in logs {
      let log = log.as_document().unwrap();
      for text in ["command", "stdout", "stderr"] {
        assert_eq!(log.get_str(text).unwrap(), "", "{text}");
      }
    }
    // Stage names, the target and the run are stored as they are.
    let stages = logs
      .iter()
      .map(|log| log.as_document().unwrap().get_str("stage").unwrap())
      .collect::<Vec<_>>();
    assert_eq!(
      stages,
      ["Config", "Docker Run", "Dockerfile to write"]
    );
    assert!(
      logs[1].as_document().unwrap().get_bool("success").unwrap()
    );
    assert_eq!(
      document.get_str("operation").unwrap(),
      "UpdateDeployment"
    );
    assert_eq!(
      document
        .get_document("target")
        .unwrap()
        .get_str("id")
        .unwrap(),
      "deployment"
    );
    // One value for all the texts, under the key's id.
    let sealed = document.get_document(SEALED).unwrap();
    assert_eq!(
      sealed.keys().collect::<Vec<_>>(),
      ["v", "kid", "key", "data"]
    );
    assert_eq!(
      sealed.get_str("kid").unwrap(),
      crate::encryption::keys().current_id().to_string()
    );

    // Read back: opened to the texts written.
    let read = read_update(document.clone()).await.unwrap();
    assert_eq!(
      serde_json::to_value(&read).unwrap(),
      serde_json::to_value(&update).unwrap()
    );

    // Bound to its Update: under another id nothing opens.
    let mut moved = document;
    moved.insert("_id", ObjectId::new());
    let read = read_update(moved).await.unwrap();
    assert_eq!(read.current_toml, "");
    assert_eq!(read.logs[1].command, "");
    for log in &read.logs {
      assert_eq!(log.stdout, UNREADABLE_TEXTS);
    }

    // Output which looks encrypted is text like any other.
    let mut looks_sealed = Update {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    looks_sealed.push_simple_log(
      "Dump",
      String::from("enc:v1:0123456789abcdef:AA:AA:AA:AA"),
    );
    let read = read_update(stored(&looks_sealed)).await.unwrap();
    assert_eq!(read.logs[0].stdout, looks_sealed.logs[0].stdout);

    // Without any text nothing is sealed.
    let mut empty = Update {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    empty.logs.push(Log::default());
    let document = stored(&empty);
    assert!(!document.contains_key(SEALED));
    let read = read_update(document).await.unwrap();
    assert_eq!(read.logs.len(), 1);
    assert_eq!(read.logs[0].stdout, "");
  }

  /// A stored Update is written over the one on the database with
  /// every text key it doesn't have removed, so that no text of
  /// before stays next to the ones sealed now.
  #[test]
  fn rewrites_remove_the_text_keys_an_update_no_longer_has() {
    crate::encryption::init_test_keys();
    let update = update_with_every_text();
    let statement = rewrite(stored(&update));
    let set = statement.get_document("$set").unwrap();
    assert!(set.contains_key(SEALED));
    assert_eq!(set.get_array("logs").unwrap().len(), 3);
    assert_eq!(
      statement.get_document("$unset").unwrap(),
      &doc! { "prev_toml": "", "current_toml": "" }
    );
    // Without texts: the sealed ones of before go too.
    let empty = Update {
      id: ObjectId::new().to_hex(),
      ..Default::default()
    };
    let statement = rewrite(stored(&empty));
    assert_eq!(
      statement.get_document("$unset").unwrap(),
      &doc! { "prev_toml": "", "current_toml": "", "sealed": "" }
    );
    assert!(
      !statement.get_document("$set").unwrap().contains_key(SEALED)
    );
  }

  /// An Update stored before 2.4 (plaintext) reads as it is, also a
  /// text which reads like an encrypted value: nothing is opened in
  /// its own place. A log pushed in plaintext onto an Update of 2.4
  /// reads with the sealed ones.
  #[tokio::test]
  async fn updates_stored_in_other_forms_still_read() {
    crate::encryption::init_test_keys();
    let update = update_with_every_text();
    let as_written = serde_json::to_value(&update).unwrap();

    // Before 2.4: the document is the Update.
    let mut plain = to_document(&update).unwrap();
    let read = read_update(plain.clone()).await.unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), as_written);
    // Output which looks encrypted is output: read as it is stored.
    let looks_sealed = "enc:v1:0123456789abcdef:AA:AA:AA:AA";
    let logs = plain.get_array_mut("logs").unwrap();
    logs[1]
      .as_document_mut()
      .unwrap()
      .insert("stdout", looks_sealed);
    let read = read_update(plain).await.unwrap();
    assert_eq!(read.logs[1].stdout, looks_sealed);
    assert_eq!(read.logs[1].command, update.logs[1].command);
    assert_eq!(read.current_toml, update.current_toml);

    // As 2.4 stores it, with a log pushed in plaintext (the startup
    // cleanup of in progress Updates).
    let mut document = stored(&update);
    let pushed =
      Log::error("Komodo shutdown", String::from("shutdown"));
    document
      .get_array_mut("logs")
      .unwrap()
      .push(Bson::Document(to_document(&pushed).unwrap()));
    let read = read_update(document.clone()).await.unwrap();
    assert_eq!(read.logs.len(), 4);
    assert_eq!(read.logs[3].stderr, "shutdown");
    assert_eq!(read.logs[1].command, update.logs[1].command);
    assert_eq!(read.current_toml, update.current_toml);

    // Sealed texts in a form this version doesn't know (a later
    // one's): the read goes through, the logs say why they are empty,
    // and the pushed log shows as it is stored.
    document.get_document_mut(SEALED).unwrap().insert("v", 2);
    let read = read_update(document).await.unwrap();
    assert_eq!(read.logs.len(), 4);
    for log in &read.logs[..3] {
      assert_eq!(log.stdout, UNREADABLE_TEXTS);
    }
    assert_eq!(read.logs[3].stdout, "");
    assert_eq!(read.logs[3].stderr, "shutdown");
    assert_eq!(read.current_toml, "");
  }

  /// Runs `work`, and tells whether it let the other tasks of this
  /// runtime (one thread, in a test) run before it was done: whether
  /// it handed what it does to the blocking pool and waited for it,
  /// rather than doing it on this thread.
  async fn yields<T>(work: impl Future<Output = T>) -> (T, bool) {
    let ran = Arc::new(AtomicBool::new(false));
    tokio::spawn({
      let ran = ran.clone();
      async move { ran.store(true, Ordering::SeqCst) }
    });
    let out = work.await;
    (out, ran.load(Ordering::SeqCst))
  }

  /// K-A-2: the texts of a large Update are sealed and opened on the
  /// blocking pool, so the thread of the async runtime goes on with
  /// its other tasks meanwhile: output which repeats nothing (long
  /// sealed), and output which repeats one line (short sealed, long
  /// unpacked). A small Update stays on this thread. Each reads back
  /// as it was written.
  #[tokio::test]
  async fn large_updates_are_sealed_and_opened_off_the_runtime() {
    crate::encryption::init_test_keys();
    let small = update_with_every_text();
    let mut noisy = update_with_every_text();
    noisy.push_simple_log("Build", noise(200_000));
    let mut repeated = update_with_every_text();
    repeated.push_simple_log(
      "Build",
      "#7 [builder 3/9] RUN cargo build --release\n".repeat(50_000),
    );
    for (update, large) in
      [(small, false), (noisy, true), (repeated, true)]
    {
      let (stored, yielded) =
        yields(store_update(update.clone())).await;
      let (document, _) = stored.unwrap();
      assert_eq!(yielded, large, "{}", update.logs.len());
      let sealed = SealedUpdate::from_document(document).unwrap();
      assert_eq!(sealed.target(), &update.target);
      assert_eq!(sealed.operation(), update.operation);
      assert_eq!(sealed.operator(), update.operator);
      let (read, yielded) = yields(sealed.open()).await;
      assert_eq!(yielded, large);
      assert_eq!(
        serde_json::to_value(&read).unwrap(),
        serde_json::to_value(&update).unwrap()
      );
    }
  }

  /// K10-1 on a real MongoDB: the document an Update is inserted as
  /// holds none of its texts in plaintext, and reads back opened.
  /// Written again (an execution's next stage) it is replaced as a
  /// whole, also over a document which still held texts in their own
  /// places.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn inserted_updates_are_sealed_on_mongodb() {
    crate::encryption::init_test_keys();
    let db =
      crate::helpers::index_use::live_database("sealed_updates")
        .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let raw_updates = client.updates.clone_with_type::<Document>();
    let mut update = update_with_every_text();
    update.id = String::new();
    let inserted = insert_update(&client.updates, update.clone())
      .await
      .unwrap();
    assert!(!inserted.id.is_empty());
    let id = ObjectId::parse_str(&inserted.id).unwrap();
    let raw = raw_updates
      .find_one(doc! { "_id": id })
      .await
      .unwrap()
      .unwrap();
    holds_none(&raw, &SECRETS);
    assert!(raw.contains_key(SEALED));
    update.id = inserted.id.clone();
    let read = read_update(raw).await.unwrap();
    assert_eq!(
      serde_json::to_value(&read).unwrap(),
      serde_json::to_value(&update).unwrap()
    );
    // The typed readers (the lists, the run lookups) still read it.
    let listed = client
      .updates
      .clone_with_type::<UpdateListFields>()
      .find_one(doc! { "_id": id })
      .await
      .unwrap()
      .unwrap();
    assert_eq!(listed.operation, Operation::UpdateDeployment);

    // A document of before (its tomls and a log in their places),
    // rewritten by the next stage of its run.
    raw_updates
      .update_one(
        doc! { "_id": id },
        doc! {
          "$set": {
            "prev_toml": "stale = \"hunter2\"",
            "logs.0.stdout": "stale hunter2",
          },
        },
      )
      .await
      .unwrap();
    let mut next = update.clone();
    next.prev_toml = String::new();
    next.push_simple_log("Next", String::from("done"));
    let (document, _) = stored_update(next.clone()).unwrap();
    update_one_by_id(
      &client.updates,
      &next.id,
      rewrite(document),
      None,
    )
    .await
    .unwrap();
    let raw = raw_updates
      .find_one(doc! { "_id": id })
      .await
      .unwrap()
      .unwrap();
    holds_none(&raw, &SECRETS);
    assert!(!raw.contains_key("prev_toml"));
    let read = read_update(raw).await.unwrap();
    assert_eq!(
      serde_json::to_value(&read).unwrap(),
      serde_json::to_value(&next).unwrap()
    );

    // And without any text left: nothing sealed stays either.
    let bare = Update {
      id: next.id.clone(),
      ..Default::default()
    };
    let (document, _) = stored_update(bare).unwrap();
    update_one_by_id(
      &client.updates,
      &next.id,
      rewrite(document),
      None,
    )
    .await
    .unwrap();
    let raw = raw_updates
      .find_one(doc! { "_id": id })
      .await
      .unwrap()
      .unwrap();
    assert!(!raw.contains_key(SEALED));
    assert!(raw.get_array("logs").unwrap().is_empty());
    db.drop().await.unwrap();
  }

  /// K10-3 / D-K2: what each user is returned of an Update by their
  /// access on its target. Write: as stored. Inspect: the tomls and
  /// every log masked with the secrets Core knows (the file logs too).
  /// Read only: the same, and the output of the logs quoting file
  /// contents replaced by a note.
  #[test]
  fn updates_by_access() {
    let masker = SecretMasker::new(
      &[(String::from("DB_PASSWORD"), String::from("hunter2"))]
        .into(),
    );
    let mut update = update_with_every_text();
    update.target = ResourceTarget::Stack(String::from("stack"));
    update.logs.push(Log {
      stage: String::from(file_contents_stage::COMPOSE_CONFIG),
      command: String::from("docker compose config"),
      stdout: String::from("DB_PASSWORD: hunter2\nOTHER: literal\n"),
      stderr: String::from("warn: hunter2"),
      success: true,
      ..Default::default()
    });
    update.push_simple_log(
      file_contents_stage::STACK_FILE_TO_WRITE,
      String::from("services: {}"),
    );
    // A file log with nothing on stderr keeps it empty.
    let stored = update;

    let mut write = stored.clone();
    mask_update_for_access(
      &mut write,
      FileContentsAccess::Write,
      &masker,
    );
    assert_eq!(
      serde_json::to_value(&write).unwrap(),
      serde_json::to_value(&stored).unwrap()
    );

    let mut inspect = stored.clone();
    mask_update_for_access(
      &mut inspect,
      FileContentsAccess::Inspect,
      &masker,
    );
    assert_eq!(
      inspect.current_toml,
      stored.current_toml.replace("hunter2", "<DB_PASSWORD>")
    );
    assert_eq!(
      inspect.logs[1].command,
      "docker run -d --name api --env DB_PASSWORD=\"<DB_PASSWORD>\" api:1"
    );
    assert_eq!(
      inspect.logs[3].stdout,
      "DB_PASSWORD: <DB_PASSWORD>\nOTHER: literal\n"
    );
    assert_eq!(inspect.logs[4].stdout, "services: {}");
    // Only the secrets Core knows: the literal dockerfile token shows.
    assert!(
      inspect.logs[2].stdout.contains("ghp_dockerfile_secret"),
      "{}",
      inspect.logs[2].stdout
    );
    assert!(
      !serde_json::to_string(&inspect).unwrap().contains("hunter2")
    );

    let mut read = stored.clone();
    mask_update_for_access(
      &mut read,
      FileContentsAccess::None,
      &masker,
    );
    let hidden = "Hidden: needs Inspect on the Stack.";
    // The file logs: "Dockerfile to write", "Compose Config",
    // "File contents to write".
    for i in [2, 3, 4] {
      assert!(
        file_contents_stage::ALL
          .contains(&read.logs[i].stage.as_str())
      );
      assert_eq!(
        read.logs[i].stdout, hidden,
        "{}",
        read.logs[i].stage
      );
    }
    assert_eq!(read.logs[3].stderr, hidden);
    assert_eq!(read.logs[4].stderr, "");
    assert_eq!(read.logs[3].command, "docker compose config");
    // The others masked as for Inspect.
    assert_eq!(read.logs[1].command, inspect.logs[1].command);
    assert_eq!(read.logs[0].stdout, inspect.logs[0].stdout);
    assert_eq!(read.current_toml, inspect.current_toml);
    let json = serde_json::to_string(&read).unwrap();
    assert!(!json.contains("hunter2"), "{json}");
    assert!(!json.contains("ghp_dockerfile_secret"), "{json}");
  }

  /// One list of the file content stages, with distinct names.
  #[test]
  fn file_contents_stages_are_listed_once() {
    let all = file_contents_stage::ALL;
    for (i, stage) in all.iter().enumerate() {
      assert!(!stage.is_empty());
      assert!(!all[i + 1..].contains(stage), "{stage}");
    }
    assert!(all.contains(&"Compose Config"));
    assert!(all.contains(&"Stack Config"));
    assert!(all.contains(&"Dockerfile to write"));
  }

  /// A Swarm Stack deploy which failed on `docker stack config` logs
  /// the resolved compose file under "Stack Config", as Periphery
  /// names it before 2.4 too: hidden without Inspect like the compose
  /// deploy's "Compose Config", masked with it (K-B-3).
  #[test]
  fn swarm_stack_config_logs_need_inspect() {
    let masker = SecretMasker::new(
      &[(String::from("DB_PASSWORD"), String::from("hunter2"))]
        .into(),
    );
    let mut stored = Update {
      target: ResourceTarget::Stack(String::from("stack")),
      ..Default::default()
    };
    stored.logs.push(Log {
      stage: String::from("Stack Config"),
      command: String::from("docker stack config -c compose.yaml"),
      stdout: String::from(
        "services:\n  db:\n    environment:\n      PASSWORD: hunter2\n      TOKEN: literal\n",
      ),
      stderr: String::from("services.db: invalid"),
      success: false,
      ..Default::default()
    });

    let mut read = stored.clone();
    mask_update_for_access(
      &mut read,
      FileContentsAccess::None,
      &masker,
    );
    let hidden = "Hidden: needs Inspect on the Stack.";
    assert_eq!(read.logs[0].stdout, hidden);
    assert_eq!(read.logs[0].stderr, hidden);
    assert_eq!(
      read.logs[0].command,
      "docker stack config -c compose.yaml"
    );

    let mut inspect = stored.clone();
    mask_update_for_access(
      &mut inspect,
      FileContentsAccess::Inspect,
      &masker,
    );
    assert_eq!(
      inspect.logs[0].stdout,
      "services:\n  db:\n    environment:\n      PASSWORD: <DB_PASSWORD>\n      TOKEN: literal\n"
    );
  }
}
