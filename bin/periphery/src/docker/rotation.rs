//! The rotation of a Swarm secret or config: one algorithm for both.

use std::{borrow::Cow, fmt::Write, future::Future, time::Duration};

use anyhow::Context as _;
use command::{CommandOptions, run_komodo_standard_command};
use futures_util::{StreamExt as _, stream::FuturesUnordered};
use komodo_client::entities::{
  all_logs_success, docker::task::TaskSpecContainerSpecFile,
  random_string, update::Log,
};
use shell_escape::unix::escape;

/// What a rotation needs of a Swarm secret / config, given as its
/// create request (name, data, labels, ...).
pub trait SwarmObject: Sized + Send + Sync {
  /// `secret` / `config`, as in `docker service update --secret-rm`.
  const KIND: &'static str;
  /// The stage of the logs switching services over.
  const SWITCH_STAGE: &'static str;
  fn name(&self) -> &str;
  /// The same object under another name.
  fn renamed(&self, name: String) -> Self;
  fn create(
    &self,
  ) -> impl Future<Output = anyhow::Result<Log>> + Send;
  fn remove(name: &str) -> impl Future<Output = Log> + Send;
}

/// The files a service mounts a secret / config as.
pub struct ServiceFiles {
  /// Service name
  pub service: String,
  /// Every file the service mounts the object as (more than one
  /// when mounted at several targets).
  pub files: Vec<TaskSpecContainerSpecFile>,
}

/// The files the service `service` mounts the secret / config `id` as,
/// given its references (id, file). None when it doesn't use it. A
/// reference without a file target (a config used as a credential
/// spec, on Windows) can't be added back with `docker service update`
/// (`--{kind}-rm` removes every reference with the name), so it fails
/// the rotation before anything is changed. The secret rotation
/// dropped such a reference silently, which its switch would then have
/// removed for good.
pub fn service_files<K: SwarmObject>(
  service: Option<String>,
  references: impl IntoIterator<
    Item = (Option<String>, Option<TaskSpecContainerSpecFile>),
  >,
  id: &str,
) -> Option<anyhow::Result<ServiceFiles>> {
  let files = references
    .into_iter()
    .filter(|(reference, _)| reference.as_deref() == Some(id))
    .map(|(_, file)| file)
    .collect::<Vec<_>>();
  if files.is_empty() {
    return None;
  }
  let service = service?;
  let files = files
    .into_iter()
    .map(|file| {
      file.with_context(|| {
        format!(
          "Service {service} uses the {} without a file target (eg. a credential spec), which a rotation can't switch over",
          K::KIND
        )
      })
    })
    .collect::<anyhow::Result<Vec<_>>>();
  Some(files.map(|files| ServiceFiles { service, files }))
}

/// Replaces the secret / config `object` (holding its new data) used by
/// `services` without taking them down: creates `<name>-tmp-*` with the
/// new data, switches the services over to it, recreates the object,
/// switches them back, and removes the temporary one. Stops at the first
/// failed step, its log says which. Without services, just recreates it.
pub async fn rotate_swarm_object<T: SwarmObject>(
  object: T,
  services: Vec<ServiceFiles>,
  logs: &mut Vec<Log>,
) -> anyhow::Result<()> {
  if services.is_empty() {
    return recreate(&object, logs).await;
  }

  let tmp = object.renamed(rotation_tmp_name(object.name()));
  logs.push(tmp.create().await?);
  if !all_logs_success(logs) {
    return Ok(());
  }

  switch_services::<T>(&services, object.name(), tmp.name(), logs)
    .await;
  if !all_logs_success(logs) {
    return Ok(());
  }

  recreate(&object, logs).await?;
  if !all_logs_success(logs) {
    return Ok(());
  }

  switch_services::<T>(&services, tmp.name(), object.name(), logs)
    .await;
  if !all_logs_success(logs) {
    return Ok(());
  }

  logs.push(T::remove(tmp.name()).await);
  Ok(())
}

/// Removes the object, and creates it again (with its new data).
pub async fn recreate<T: SwarmObject>(
  object: &T,
  logs: &mut Vec<Log>,
) -> anyhow::Result<()> {
  let remove = T::remove(object.name()).await;
  let success = remove.success;
  logs.push(remove);
  if !success {
    return Ok(());
  }
  logs.push(object.create().await?);
  Ok(())
}

async fn switch_services<T: SwarmObject>(
  services: &[ServiceFiles],
  from: &str,
  to: &str,
  logs: &mut Vec<Log>,
) {
  let res = services
    .iter()
    .map(|service| {
      switch_service_references(
        T::KIND,
        T::SWITCH_STAGE,
        &service.service,
        from,
        to,
        &service.files,
      )
    })
    .collect::<FuturesUnordered<_>>()
    .collect::<Vec<_>>()
    .await;
  logs.extend(res);
}

/// Docker's limit on the length of secret and config names.
const MAX_SWARM_NAME_LEN: usize = 64;

/// The name of the temporary secret / config a rotation switches the
/// services over to. The original name is shortened as needed to fit
/// the suffix within Docker's limit on the length of names.
pub fn rotation_tmp_name(name: &str) -> String {
  let suffix = format!("-tmp-{}", random_string(10));
  let name = name
    .chars()
    .take(MAX_SWARM_NAME_LEN - suffix.len())
    .collect::<String>();
  name + &suffix
}

/// How long switching a service over to another secret / config may
/// take. With `--detach` it's done once Docker accepts the service
/// update, normally within a second. The limit is for a manager
/// which stops answering, so the rotation can't hang on it.
const SWITCH_SERVICE_TIMEOUT: Duration = Duration::from_secs(120);

/// Switches the service's references of the secret / config (`kind`)
/// named `from` over to `to`.
pub async fn switch_service_references(
  kind: &str,
  stage: &str,
  service: &str,
  from: &str,
  to: &str,
  files: &[TaskSpecContainerSpecFile],
) -> Log {
  run_komodo_standard_command(
    stage,
    switch_references_command(kind, service, from, to, files),
    CommandOptions::default().timeout(SWITCH_SERVICE_TIMEOUT),
  )
  .await
}

/// The `docker service update` switching the service's references of
/// the secret / config (`kind`) named `from` over to `to`. With
/// `--{kind}-rm`, Docker removes every reference with the name, so each
/// of the `files` is added back, with the same target and mode.
///
/// `--detach`, as Docker only checks the service specs (not their
/// tasks) when a secret / config is removed. Waiting for the tasks to
/// converge would hold up the rotation, forever on a service whose
/// tasks can't be scheduled.
fn switch_references_command(
  kind: &str,
  service: &str,
  from: &str,
  to: &str,
  files: &[TaskSpecContainerSpecFile],
) -> String {
  let mut command = format!(
    "docker service update --detach --{kind}-rm {}",
    escape(from.into())
  );
  for file in files {
    let _ = write!(
      &mut command,
      " --{kind}-add {}",
      escape(file_reference(to, file).into())
    );
  }
  // `--` so a name beginning with `-` is not parsed as a flag.
  let _ = write!(&mut command, " -- {}", escape(service.into()));
  command
}

/// The `--secret-add` / `--config-add` value for a reference to
/// `source` mounted as `file`. Docker reads it as CSV.
fn file_reference(
  source: &str,
  TaskSpecContainerSpecFile {
    name: target,
    uid,
    gid,
    mode,
  }: &TaskSpecContainerSpecFile,
) -> String {
  let mut fields = vec![format!("source={source}")];
  if let Some(target) = target {
    fields.push(format!("target={target}"));
  }
  if let Some(uid) = uid {
    fields.push(format!("uid={uid}"));
  }
  if let Some(gid) = gid {
    fields.push(format!("gid={gid}"));
  }
  if let Some(mode) = mode {
    fields.push(format!("mode={mode}"));
  }
  fields
    .iter()
    .map(|field| csv_field(field))
    .collect::<Vec<_>>()
    .join(",")
}

/// Quotes a CSV field which needs it, eg. a target path with a comma.
fn csv_field(field: &str) -> Cow<'_, str> {
  if field.contains([',', '"', '\n', '\r']) {
    format!("\"{}\"", field.replace('"', "\"\"")).into()
  } else {
    field.into()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  struct Fake(String);

  impl SwarmObject for Fake {
    const KIND: &'static str = "secret";
    const SWITCH_STAGE: &'static str = "Switch Service Secret";
    fn name(&self) -> &str {
      &self.0
    }
    fn renamed(&self, name: String) -> Self {
      Fake(name)
    }
    async fn create(&self) -> anyhow::Result<Log> {
      Ok(Log::simple("Create", String::new()))
    }
    async fn remove(_: &str) -> Log {
      Log::simple("Remove", String::new())
    }
  }

  #[tokio::test]
  async fn a_rotation_without_services_recreates() {
    let mut logs = Vec::new();
    rotate_swarm_object(
      Fake(String::from("db_pass")),
      Vec::new(),
      &mut logs,
    )
    .await
    .unwrap();
    let stages = logs
      .iter()
      .map(|log| log.stage.as_str())
      .collect::<Vec<_>>();
    assert_eq!(stages, ["Remove", "Create"]);
  }

  /// A switch which fails (docker refuses the update of a service
  /// which isn't there) stops the rotation before the original is
  /// removed.
  #[tokio::test]
  async fn a_failed_switch_leaves_the_original() {
    let mut logs = Vec::new();
    rotate_swarm_object(
      Fake(String::from("db_pass")),
      vec![ServiceFiles {
        service: String::from("komodo-test-service-which-isnt-there"),
        files: vec![TaskSpecContainerSpecFile::default()],
      }],
      &mut logs,
    )
    .await
    .unwrap();
    let stages = logs
      .iter()
      .map(|log| log.stage.as_str())
      .collect::<Vec<_>>();
    assert_eq!(stages, ["Create", "Switch Service Secret"]);
    assert!(!logs[1].success);
  }

  /// A reference without a file fails the rotation up front, for
  /// secrets as for configs.
  #[test]
  fn references_without_a_file_stop_the_rotation() {
    let file = TaskSpecContainerSpecFile::default;
    let id = || Some(String::from("id"));
    let other = || Some(String::from("other"));
    assert!(
      service_files::<Fake>(
        Some(String::from("app_web")),
        [(other(), Some(file()))],
        "id"
      )
      .is_none()
    );
    let files = service_files::<Fake>(
      Some(String::from("app_web")),
      [(id(), Some(file())), (other(), None), (id(), Some(file()))],
      "id",
    )
    .unwrap()
    .unwrap();
    assert_eq!(files.service, "app_web");
    assert_eq!(files.files.len(), 2);
    let e = service_files::<Fake>(
      Some(String::from("app_web")),
      [(id(), Some(file())), (id(), None)],
      "id",
    )
    .unwrap()
    .err()
    .unwrap();
    assert!(e.to_string().contains("without a file target"), "{e}");
  }

  #[test]
  fn rotation_tmp_names_fit_dockers_limit() {
    let name = rotation_tmp_name("db_pass");
    assert!(name.starts_with("db_pass-tmp-"), "{name}");
    assert_eq!(name.len(), "db_pass".len() + 15);
    let long = "production-monitoring-eu_grafana_admin_password_hash";
    assert!(long.len() > MAX_SWARM_NAME_LEN - 15);
    let name = rotation_tmp_name(long);
    assert_eq!(name.len(), MAX_SWARM_NAME_LEN);
    assert!(name.starts_with(&long[..MAX_SWARM_NAME_LEN - 15]));
    assert!(name[MAX_SWARM_NAME_LEN - 15..].starts_with("-tmp-"));
  }

  #[test]
  fn switch_keeps_every_reference() {
    let file = |target: &str, mode| TaskSpecContainerSpecFile {
      name: Some(target.to_string()),
      uid: Some(String::from("0")),
      gid: Some(String::from("0")),
      mode,
    };
    let command = switch_references_command(
      "secret",
      "app_web",
      "db_pass",
      "db_pass-tmp-1234567890",
      &[
        file("db_pass", Some(292)),
        file("/app/conf/db pass,old", Some(256)),
      ],
    );
    assert_eq!(
      shlex::split(&command).unwrap(),
      [
        "docker",
        "service",
        "update",
        "--detach",
        "--secret-rm",
        "db_pass",
        "--secret-add",
        "source=db_pass-tmp-1234567890,target=db_pass,uid=0,gid=0,mode=292",
        "--secret-add",
        "source=db_pass-tmp-1234567890,\"target=/app/conf/db pass,old\",uid=0,gid=0,mode=256",
        "--",
        "app_web",
      ]
    );
    let command = switch_references_command(
      "config",
      "app_web",
      "nginx.conf",
      "nginx.conf-tmp",
      &[TaskSpecContainerSpecFile::default()],
    );
    assert_eq!(
      command,
      "docker service update --detach --config-rm nginx.conf --config-add source=nginx.conf-tmp -- app_web"
    );
  }
}
