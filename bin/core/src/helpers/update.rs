use std::time::Duration;

use anyhow::{Context, anyhow};
use database::{
  encryption::{
    FieldId,
    fields::{
      UPDATE_CURRENT_TOML, UPDATE_LOG_COMMAND, UPDATE_LOG_STDERR,
      UPDATE_LOG_STDOUT, UPDATE_PREV_TOML,
    },
    is_sealed,
    updates::{
      MAX_UPDATE_BYTES, sealed_len, shorten_middle, shortened_len,
    },
  },
  mungos::{
    by_id::{find_one_by_id, update_one_by_id},
    mongodb::{
      Collection,
      bson::{Document, doc, oid::ObjectId, to_document},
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
use zeroize::Zeroizing;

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
/// it, before MongoDB would assign one.
async fn insert_update(
  updates: &Collection<Update>,
  mut update: Update,
) -> anyhow::Result<Update> {
  if update.id.is_empty() {
    update.id = ObjectId::new().to_hex();
  }
  let update = stored_update(update)?;
  updates
    .insert_one(&update)
    .await
    .context("failed to insert update into db")?;
  Ok(update)
}

pub async fn update_update(update: Update) -> anyhow::Result<()> {
  let update = stored_update(update)?;
  update_one_by_id(&db_client().updates, &update.id, database::mungos::update::Update::Set(to_document(&update)?), None)
    .await
    .context("failed to update the update on db. the update build process was deleted")?;
  // The broadcast never fails the write it follows.
  let _ = send_update(update_list_item(update).await).await;
  Ok(())
}

/// The Update as it is written to the database: its logs shortened to
/// fit ([fit_update_size]), and its texts sealed ([seal_update]).
fn stored_update(mut update: Update) -> anyhow::Result<Update> {
  if update.id.is_empty() {
    return Err(anyhow!("Update has no id to bind its texts to"));
  }
  fit_update_size(&mut update);
  seal_update(&mut update)?;
  Ok(update)
}

/// The texts of an Update which are stored encrypted, each with its
/// field: the tomls of a config change, and each log's command and
/// output ([UPDATE_PREV_TOML]). They quote what the operation worked
/// on (eg. a config's environment, the `docker run` command line with
/// it, a deploy's resolved compose config), which is stored encrypted
/// on the resources, and an Update is no reason to store it in
/// plaintext.
fn update_texts(update: &mut Update) -> Vec<(FieldId, &mut String)> {
  let mut texts = Vec::with_capacity(2 + 3 * update.logs.len());
  texts.push((UPDATE_PREV_TOML, &mut update.prev_toml));
  texts.push((UPDATE_CURRENT_TOML, &mut update.current_toml));
  for log in &mut update.logs {
    texts.push((UPDATE_LOG_COMMAND, &mut log.command));
    texts.push((UPDATE_LOG_STDOUT, &mut log.stdout));
    texts.push((UPDATE_LOG_STDERR, &mut log.stderr));
  }
  texts
}

/// [update_texts], to read.
fn texts(update: &Update) -> impl Iterator<Item = &String> {
  [&update.prev_toml, &update.current_toml].into_iter().chain(
    update
      .logs
      .iter()
      .flat_map(|log| [&log.command, &log.stdout, &log.stderr]),
  )
}

/// Encrypts the texts of an Update ([update_texts]) before it is
/// written, bound to its id. Empty texts stay empty, and a text Core
/// sealed for this field of this Update is left as it is. Anything
/// else is sealed, also a text which only looks sealed (command
/// output can be any text), like the cached files
/// ([crate::resource::contents::seal_info]).
pub fn seal_update(update: &mut Update) -> anyhow::Result<()> {
  let id = update.id.clone();
  for (field, value) in update_texts(update) {
    if value.is_empty() || encryption::sealed_for(value, field, &id) {
      continue;
    }
    let plaintext = Zeroizing::new(std::mem::take(value));
    *value = encryption::seal_any(&plaintext, field, &id)?;
  }
  Ok(())
}

/// Decrypts the texts of an Update read from the database. Texts
/// stored in plaintext (Updates written before 2.4, or a log pushed
/// onto the stored Update, like the shutdown cleanup's) pass through
/// as they are: the background pass of each start encrypts them
/// ([encryption::spawn_update_pass]), and they read the same before
/// and after. A text which fails to decrypt (tampered, or
/// sealed under a key which is no longer configured) is logged and
/// left as stored, like the cached files: reading one broken Update
/// never fails.
pub fn open_update(update: &mut Update) {
  let id = update.id.clone();
  let mut failed = None;
  for (field, value) in update_texts(update) {
    if !is_sealed(value) {
      continue;
    }
    match encryption::open(value, field, &id) {
      Ok(plaintext) => *value = plaintext.to_string(),
      Err(e) => {
        failed.get_or_insert(e);
      }
    }
  }
  if let Some(e) = failed {
    warn!(
      "Update {id} | texts failed to decrypt, left encrypted | {e:#}"
    );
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

/// The Update with the id, its texts opened ([open_update]).
pub async fn find_update(id: &str) -> anyhow::Result<Option<Update>> {
  let mut update = find_one_by_id(&db_client().updates, id).await?;
  if let Some(update) = &mut update {
    open_update(update);
  }
  Ok(update)
}

/// How much longer the Update is stored than serialized as it is:
/// its texts are sealed ([seal_update]).
fn sealing_overhead(update: &Update) -> usize {
  texts(update)
    .map(|text| sealed_len(text.len()) - text.len())
    .sum()
}

/// Command output is not limited in size. An Update which would be
/// too large to store (eg. a build logging tens of MB) has its largest
/// log outputs shortened, keeping the start and end of each, rather
/// than failing the write (and with it, the execution). The size is
/// the one stored, its texts sealed: about 4 / 3 of the plaintext, so
/// an Update's texts hold at most about 11 MiB of output. The pass
/// which encrypts the Updates stored before 2.4 fits them by the same
/// rule ([database::encryption::updates]).
fn fit_update_size(update: &mut Update) {
  // Cheap upper bound first: most Updates are far below the limit.
  let approx = texts(update)
    .map(|text| sealed_len(text.len()))
    .sum::<usize>()
    + update
      .logs
      .iter()
      .map(|log| log.stage.len() + 128)
      .sum::<usize>()
    + 4096;
  if approx <= MAX_UPDATE_BYTES {
    return;
  }
  loop {
    let Ok(bytes) = database::bson::to_vec(&*update) else {
      return;
    };
    let size = bytes.len() + sealing_overhead(update);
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
async fn update_list_item(update: Update) -> UpdateListItem {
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
  UpdateListFields::from(update).into_list_item(username)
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
  use std::collections::HashMap;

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

  /// The size of the Update as stored: its texts sealed.
  fn stored_size(update: &Update) -> usize {
    let mut update = update.clone();
    if update.id.is_empty() {
      update.id = ObjectId::new().to_hex();
    }
    seal_update(&mut update).unwrap();
    database::bson::to_vec(&update).unwrap().len()
  }

  #[test]
  fn oversized_update_logs_are_shortened_to_fit() {
    crate::encryption::init_test_keys();
    let mut update = Update {
      logs: vec![
        Log::simple("Small", String::from("ok")),
        Log::simple("Build", "é".repeat(10 * 1024 * 1024)),
        Log::error("Push", "x".repeat(2 * 1024 * 1024)),
      ],
      ..Default::default()
    };
    fit_update_size(&mut update);
    // Stored sealed (4 / 3 of the plaintext), it fits.
    let size = stored_size(&update);
    assert!(size <= MAX_UPDATE_BYTES, "{size}");
    // The start and end of the big output are kept, with a note.
    let build = &update.logs[1].stdout;
    assert!(build.starts_with('é') && build.ends_with('é'));
    assert!(build.contains("bytes of output removed"));
    // Small outputs are untouched.
    assert_eq!(update.logs[0].stdout, "ok");

    // Under the limit in plaintext, over it sealed: shortened too.
    let mut sealed_over = Update {
      logs: vec![Log::simple("Build", "x".repeat(13 * 1024 * 1024))],
      ..Default::default()
    };
    assert!(
      database::bson::to_vec(&sealed_over).unwrap().len()
        <= MAX_UPDATE_BYTES
    );
    fit_update_size(&mut sealed_over);
    let size = stored_size(&sealed_over);
    assert!(size <= MAX_UPDATE_BYTES, "{size}");
    assert!(
      sealed_over.logs[0]
        .stdout
        .contains("bytes of output removed")
    );

    // An Update under the limit is left as it is.
    let mut small = Update {
      logs: vec![Log::simple("Build", "x".repeat(1024 * 1024))],
      ..Default::default()
    };
    fit_update_size(&mut small);
    assert_eq!(small.logs[0].stdout.len(), 1024 * 1024);
  }

  /// [sealed_len] bounds the length of a sealed text.
  #[test]
  fn sealed_lengths_are_bounded() {
    crate::encryption::init_test_keys();
    for len in [1, 2, 3, 15, 16, 17, 100, 4096, 100_000] {
      let sealed = crate::encryption::seal_any(
        &"x".repeat(len),
        UPDATE_LOG_STDOUT,
        "65f0c0ffee65f0c0ffee65f0",
      )
      .unwrap();
      assert!(sealed.len() <= sealed_len(len), "{len}");
      // And not by much.
      assert!(sealed_len(len) - sealed.len() < 48, "{len}");
    }
    assert_eq!(sealed_len(0), 0);
  }

  const ENVIRONMENT: &str = "DB_PASSWORD=hunter2";

  /// An Update with each sealed text set, as a Deployment's config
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

  /// K10-1: the stored Update (as the writers store it) holds none of
  /// the texts in plaintext: not the environment in its tomls and
  /// logs, nor the `--env` value of the `docker run` command line,
  /// nor the dockerfile. The rest is stored as it is, and the Update
  /// reads back as it was.
  #[test]
  fn stored_updates_hold_no_plaintext_texts() {
    crate::encryption::init_test_keys();
    let update = update_with_every_text();
    let stored = stored_update(update.clone()).unwrap();
    let document = to_document(&stored).unwrap();
    let raw = format!("{document}");
    for secret in ["hunter2", "ghp_dockerfile_secret", "environment"]
    {
      assert!(!raw.contains(secret), "{secret}: {raw}");
    }
    let mut copy = stored.clone();
    for (field, value) in update_texts(&mut copy) {
      assert!(
        value.is_empty() || is_sealed(value),
        "{field}: {value}"
      );
    }
    // Stage names, the target and the run are stored as they are.
    let stages = stored
      .logs
      .iter()
      .map(|l| l.stage.as_str())
      .collect::<Vec<_>>();
    assert_eq!(
      stages,
      ["Config", "Docker Run", "Dockerfile to write"]
    );
    assert_eq!(stored.target, update.target);
    assert_eq!(stored.operation, update.operation);
    assert!(stored.logs[1].success);

    // Read back: opened to the texts written.
    let mut read: Update =
      database::bson::from_document(document).unwrap();
    open_update(&mut read);
    assert_eq!(
      serde_json::to_value(&read).unwrap(),
      serde_json::to_value(&update).unwrap()
    );

    // Sealing a stored Update again keeps its texts as they are.
    let again = stored_update(stored.clone()).unwrap();
    assert_eq!(
      serde_json::to_value(&again).unwrap(),
      serde_json::to_value(&stored).unwrap()
    );
  }

  /// An Update stored before 2.4 (plaintext) reads as it is; a text
  /// which fails to decrypt (eg. sealed for another Update) is left
  /// as stored, without failing the read or the other texts.
  #[test]
  fn unsealed_and_broken_updates_still_read() {
    crate::encryption::init_test_keys();
    let update = update_with_every_text();
    let mut plain = update.clone();
    open_update(&mut plain);
    assert_eq!(
      serde_json::to_value(&plain).unwrap(),
      serde_json::to_value(&update).unwrap()
    );

    let mut stored = stored_update(update.clone()).unwrap();
    let other = crate::encryption::seal(
      "moved here",
      UPDATE_LOG_STDOUT,
      &ObjectId::new().to_hex(),
    )
    .unwrap();
    stored.logs[1].stdout = other.clone();
    // A log pushed in plaintext onto the stored Update (the startup
    // cleanup of in progress Updates).
    stored
      .logs
      .push(Log::error("Komodo shutdown", String::from("shutdown")));
    open_update(&mut stored);
    assert_eq!(stored.logs[1].stdout, other);
    assert_eq!(stored.logs[1].command, update.logs[1].command);
    assert_eq!(stored.current_toml, update.current_toml);
    assert_eq!(stored.logs[3].stderr, "shutdown");
  }

  /// K10-1 on a real MongoDB: the document an Update is inserted as
  /// holds none of its texts in plaintext, and reads back opened.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn inserted_updates_are_sealed_on_mongodb() {
    crate::encryption::init_test_keys();
    let db =
      crate::helpers::index_use::live_database("sealed_updates")
        .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let mut update = update_with_every_text();
    update.id = String::new();
    let inserted = insert_update(&client.updates, update.clone())
      .await
      .unwrap();
    assert!(!inserted.id.is_empty());
    let id = ObjectId::parse_str(&inserted.id).unwrap();
    let raw = client
      .updates
      .clone_with_type::<Document>()
      .find_one(doc! { "_id": id })
      .await
      .unwrap()
      .unwrap();
    let raw = format!("{raw}");
    for secret in ["hunter2", "ghp_dockerfile_secret", "environment"]
    {
      assert!(!raw.contains(secret), "{secret}: {raw}");
    }
    let mut read = find_one_by_id(&client.updates, &inserted.id)
      .await
      .unwrap()
      .unwrap();
    open_update(&mut read);
    update.id = inserted.id;
    assert_eq!(
      serde_json::to_value(&read).unwrap(),
      serde_json::to_value(&update).unwrap()
    );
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
