use async_timing_util::unix_timestamp_ms;
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumString};
use typeshare::typeshare;

use crate::entities::{
  I64, MongoId, Operation, all_logs_success, komodo_timestamp,
};

use super::{ResourceTarget, Version};

/// Represents an action performed by Komodo.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
// Every index is paid on each write of an Update (several per run),
// and on FerretDB / DocumentDB on every rewrite of one: a query on
// `target.type` (or `target.type` and `target.id`) alone is served by
// these compounds' prefix, and none filters by `success` or
// `operator` first. `database::Client` drops the indexes declared on
// them before 2.4.
// The dominant query: latest update of an operation on a resource.
#[cfg_attr(feature = "mongo", doc_index({ "target.type": 1, "target.id": 1, "operation": 1, "start_ts": -1 }))]
// The updates of a resource, latest first (its page in the UI).
#[cfg_attr(feature = "mongo", doc_index({ "target.type": 1, "target.id": 1, "start_ts": -1 }))]
// The updates which did something, latest first (the topbar, and the
// Updates page with the no-ops hidden): `no_op` is matched by value
// (`$in`), so the index also orders them.
#[cfg_attr(feature = "mongo", doc_index({ "no_op": 1, "start_ts": -1 }))]
pub struct Update {
  /// The Mongo ID of the update.
  /// This field is de/serialized from/to JSON as
  /// `{ "_id": { "$oid": "..." }, ...(rest of serialized Update) }`
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: MongoId,

  /// The operation performed
  #[cfg_attr(feature = "mongo", index)]
  pub operation: Operation,

  /// The time the operation started
  #[cfg_attr(feature = "mongo", index)]
  pub start_ts: I64,

  /// Whether the operation was successful
  pub success: bool,

  /// The user id that triggered the update.
  ///
  /// Also can take these values for operations triggered automatically:
  /// - `Procedure`: The operation was triggered as part of a procedure run
  /// - `Github`: The operation was triggered by a github webhook
  /// - `Auto Redeploy`: The operation (always `Deploy`) was triggered by an attached build finishing.
  pub operator: String,

  /// The target resource to which this update refers
  pub target: ResourceTarget,
  /// Logs produced as the operation is performed. Their texts are
  /// masked for users without Write on the target, and some hidden
  /// without the Inspect permission (see
  /// [GetUpdate][crate::api::read::GetUpdate]).
  pub logs: Vec<Log>,
  /// The time the operation completed.
  pub end_ts: Option<I64>,
  /// The status of the update
  /// - `Queued`
  /// - `InProgress`
  /// - `Complete`
  #[cfg_attr(feature = "mongo", index)]
  pub status: UpdateStatus,
  /// Whether the run found nothing to do, eg. a `DeployStackIfChanged`
  /// which detected no changes. The Update records that the check ran,
  /// and the lists of what happened (the topbar) leave it out: query
  /// `{ "no_op": { "$in": [false, null] } }` (`null` matches the Updates
  /// from before this field existed).
  #[serde(default)]
  pub no_op: bool,
  /// An optional version on the update, ie build version or deployed version.
  #[serde(default, skip_serializing_if = "Version::is_none")]
  pub version: Version,
  /// An optional commit hash associated with the update, ie cloned hash or deployed hash.
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub commit_hash: String,
  /// Some unstructured, operation specific data. Not for general usage.
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub other_data: String,
  /// If the update is for resource config update, give the previous toml contents.
  /// Masked for users without Write on the target (see
  /// [GetUpdate][crate::api::read::GetUpdate]).
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub prev_toml: String,
  /// If the update is for resource config update, give the current (at time of Update) toml contents.
  /// Masked for users without Write on the target (see
  /// [GetUpdate][crate::api::read::GetUpdate]).
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub current_toml: String,
}

impl Update {
  pub fn push_simple_log(
    &mut self,
    stage: &str,
    msg: impl Into<String>,
  ) {
    self.logs.push(Log::simple(stage, msg.into()));
  }

  pub fn push_error_log(
    &mut self,
    stage: &str,
    msg: impl Into<String>,
  ) {
    self.logs.push(Log::error(stage, msg.into()));
  }

  pub fn in_progress(&mut self) {
    self.status = UpdateStatus::InProgress;
  }

  pub fn finalize(&mut self) {
    self.success = all_logs_success(&self.logs);
    self.end_ts = Some(komodo_timestamp());
    self.status = UpdateStatus::Complete;
  }
}

/// Minimal representation of an action performed by Komodo.
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UpdateListItem {
  /// The id of the update
  pub id: String,
  /// Which operation was run
  pub operation: Operation,
  /// The starting time of the operation
  pub start_ts: I64,
  /// Whether the operation was successful
  pub success: bool,
  /// The username of the user performing update
  pub username: String,
  /// The user id that triggered the update.
  ///
  /// Also can take these values for operations triggered automatically:
  /// - `Procedure`: The operation was triggered as part of a procedure run
  /// - `Github`: The operation was triggered by a github webhook
  /// - `Auto Redeploy`: The operation (always `Deploy`) was triggered by an attached build finishing.
  pub operator: String,
  /// The target resource to which this update refers
  pub target: ResourceTarget,
  /// The status of the update
  /// - `Queued`
  /// - `InProgress`
  /// - `Complete`
  pub status: UpdateStatus,
  /// Whether the run found nothing to do (see [Update::no_op]).
  #[serde(default)]
  pub no_op: bool,
  /// An optional version on the update, ie build version or deployed version.
  #[serde(default, skip_serializing_if = "Version::is_none")]
  pub version: Version,
  /// Some unstructured, operation specific data. Not for general usage.
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub other_data: String,
}

/// The stages of the logs which quote file contents: a Stack's
/// resolved compose config (each deploy), a file
/// written to a Stack's or a Sync's repo / host, a Build's dockerfile
/// written to its repo / host. Core returns their output only to
/// users with Write or the Inspect permission on the Update's target,
/// as it does the files cached on the resource (the writers name
/// their logs with these, so the list stays complete).
pub mod file_contents_stage {
  /// The `docker compose config` output of a Stack deploy.
  pub const COMPOSE_CONFIG: &str = "Compose Config";
  /// The `docker stack config` output of a Swarm Stack deploy which
  /// failed on it: the same resolved compose file. (Periphery before
  /// 2.4 names it so too, so its logs are hidden the same way.)
  pub const STACK_CONFIG: &str = "Stack Config";
  /// WriteStackFileContents.
  pub const STACK_FILE_TO_WRITE: &str = "File contents to write";
  /// WriteSyncFileContents.
  pub const SYNC_FILE: &str = "File contents";
  /// WriteBuildFileContents.
  pub const DOCKERFILE_TO_WRITE: &str = "Dockerfile to write";

  /// Every stage above.
  pub const ALL: [&str; 5] = [
    COMPOSE_CONFIG,
    STACK_CONFIG,
    STACK_FILE_TO_WRITE,
    SYNC_FILE,
    DOCKERFILE_TO_WRITE,
  ];
}

/// Represents the output of some command being run
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Log {
  /// A label for the log
  pub stage: String,
  /// The command which was executed
  pub command: String,
  /// The output of the command in the standard channel
  pub stdout: String,
  /// The output of the command in the error channel
  pub stderr: String,
  /// Whether the command run was successful
  pub success: bool,
  /// The start time of the command execution
  pub start_ts: I64,
  /// The end time of the command execution
  pub end_ts: I64,
}

impl Log {
  pub fn simple(stage: &str, msg: String) -> Log {
    let ts = unix_timestamp_ms() as i64;
    Log {
      stage: stage.to_string(),
      stdout: msg,
      success: true,
      start_ts: ts,
      end_ts: ts,
      ..Default::default()
    }
  }

  pub fn error(stage: &str, msg: String) -> Log {
    let ts = unix_timestamp_ms() as i64;
    Log {
      stage: stage.to_string(),
      stderr: msg,
      start_ts: ts,
      end_ts: ts,
      success: false,
      ..Default::default()
    }
  }

  /// Combines stdout / stderr into one log
  pub fn combined(&self) -> String {
    match (self.stdout.is_empty(), self.stderr.is_empty()) {
      (false, false) => {
        format!("stdout: {}\n\nstderr: {}", self.stdout, self.stderr)
      }
      (false, true) => self.stdout.to_string(),
      (true, false) => self.stderr.to_string(),
      (true, true) => String::from("No log"),
    }
  }

  /// Replaces each secret value with its `<NAME>` placeholder,
  /// longest value first: a secret replaced before a longer one
  /// containing it leaves the rest of the longer one in plaintext.
  #[cfg(feature = "svi")]
  pub fn sanitize(&mut self, replacers: &[(String, String)]) {
    // Empty values would put the placeholder between every char.
    let mut replacers = replacers
      .iter()
      .filter(|(value, _)| !value.is_empty())
      .collect::<Vec<_>>();
    replacers.sort_by(|a, b| {
      b.0.len().cmp(&a.0.len()).then_with(|| a.cmp(b))
    });
    let replace = |text: &str| {
      svi::replace_in_string(text, replacers.iter().copied())
    };
    self.command = replace(&self.command);
    self.stdout = replace(&self.stdout);
    self.stderr = replace(&self.stderr);
  }
}

/// An update's status
#[typeshare]
#[derive(
  Default,
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Hash,
  Serialize,
  Deserialize,
  Display,
  EnumString,
  AsRefStr,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum UpdateStatus {
  /// The run is in the system but hasn't started yet
  Queued,
  /// The run is currently running
  InProgress,
  /// The run is complete
  #[default]
  Complete,
}

#[cfg(all(test, feature = "svi"))]
mod tests {
  use super::*;

  #[test]
  fn sanitize_replaces_longest_secret_first() {
    let mut log = Log {
      command: String::from("login admin admin:hash"),
      stdout: String::from("admin:hash"),
      stderr: String::from("admin"),
      ..Default::default()
    };
    log.sanitize(&[
      (String::from("admin"), String::from("USER")),
      (String::from("admin:hash"), String::from("AUTH")),
      (String::new(), String::from("EMPTY")),
    ]);
    assert_eq!(log.command, "login <USER> <AUTH>");
    assert_eq!(log.stdout, "<AUTH>");
    assert_eq!(log.stderr, "<USER>");
  }
}
