//! What the status refresh of a Server / Swarm reads of the Stacks,
//! Deployments and Repos on it: a handful of fields of each, read
//! with a projection. The whole documents carry the compose files,
//! the `docker compose config` output and the remote contents (tens
//! of KB a Stack), and were read on every tick for every Server.
//!
//! Read from the database rather than the all resources cache: a
//! deploy writes the deployed services / project name / container
//! name to the database, then forces a refresh which must see them,
//! while the cache is only reloaded on resource writes and every 15 s.

use std::collections::HashMap;

use database::mungos::mongodb::bson::{Document, doc};
use komodo_client::{
  deserializers::string_list_deserializer,
  entities::{
    deployment::{Deployment, DeploymentConfig, DeploymentInfo},
    permission::PermissionLevelAndSpecifics,
    repo::{Repo, RepoConfig, RepoInfo},
    server::Server,
    stack::{Stack, StackConfig, StackInfo, StackServiceNames},
    swarm::Swarm,
  },
};
use serde::{Deserialize, de::DeserializeOwned};

use crate::resource::{self, KomodoResource};

use super::helpers::{
  insert_deployments_status_unknown, insert_repos_status_unknown,
  insert_stacks_status_unknown,
};

/// The Stacks, Deployments and Repos a status refresh of a Server (or
/// a Swarm) updates. Each holds only the fields the refresh reads,
/// the rest is left default.
#[derive(Default)]
pub struct HostedResources {
  pub stacks: Vec<Stack>,
  pub deployments: Vec<Deployment>,
  pub repos: Vec<Repo>,
}

impl HostedResources {
  /// Those on the Server: its Stacks and Deployments not in Swarm
  /// mode (a Swarm's monitoring handles them), and its Repos. For a
  /// refresh of the one Server (eg. forced after a deploy).
  pub async fn of_server(server: &Server) -> HostedResources {
    let not_swarm = || {
      doc! {
        "config.server_id": &server.id,
        "$or": [
          { "config.swarm_id": "" },
          { "config.swarm_id": { "$exists": false } },
        ],
      }
    };
    let (stacks, deployments, repos) = tokio::join!(
      read::<Stack, HostedStack>(not_swarm()),
      read::<Deployment, HostedDeployment>(not_swarm()),
      read::<Repo, HostedRepo>(
        doc! { "config.server_id": &server.id }
      ),
    );
    HostedResources {
      stacks,
      deployments,
      repos,
    }
  }

  /// Those on the Swarm: its Stacks and Deployments.
  pub async fn of_swarm(swarm: &Swarm) -> HostedResources {
    let (stacks, deployments) = tokio::join!(
      read::<Stack, HostedStack>(
        doc! { "config.swarm_id": &swarm.id }
      ),
      read::<Deployment, HostedDeployment>(
        doc! { "config.swarm_id": &swarm.id }
      ),
    );
    HostedResources {
      stacks,
      deployments,
      repos: Vec::new(),
    }
  }

  /// [HostedResources::of_server] for every Server at once, by
  /// Server id: one read of each collection for the monitoring tick,
  /// rather than three per Server.
  pub async fn of_every_server() -> HashMap<String, HostedResources> {
    let on_a_server = || {
      doc! { "config.server_id": { "$exists": true, "$ne": "" } }
    };
    let (stacks, deployments, repos) = tokio::join!(
      read::<Stack, HostedStack>(on_a_server()),
      read::<Deployment, HostedDeployment>(on_a_server()),
      read::<Repo, HostedRepo>(on_a_server()),
    );
    by_host(stacks, deployments, repos).servers
  }

  /// [HostedResources::of_swarm] for every Swarm at once, by Swarm
  /// id.
  pub async fn of_every_swarm() -> HashMap<String, HostedResources> {
    let in_swarm_mode = || {
      doc! { "config.swarm_id": { "$exists": true, "$ne": "" } }
    };
    let (stacks, deployments) = tokio::join!(
      read::<Stack, HostedStack>(in_swarm_mode()),
      read::<Deployment, HostedDeployment>(in_swarm_mode()),
    );
    by_host(stacks, deployments, Vec::new()).swarms
  }

  /// Marks them all unknown, for a Server / Swarm which can't be
  /// reached (or is disabled).
  pub async fn insert_status_unknown(self) {
    insert_stacks_status_unknown(self.stacks).await;
    insert_deployments_status_unknown(self.deployments).await;
    insert_repos_status_unknown(self.repos).await;
  }
}

/// The resources grouped by the Swarm or the Server they're on.
#[derive(Default)]
struct ByHost {
  servers: HashMap<String, HostedResources>,
  swarms: HashMap<String, HostedResources>,
}

impl ByHost {
  /// Whose refresh updates a resource: its Swarm when it has one
  /// (Swarm mode, also with a Server set), or else its Server. None
  /// with neither.
  fn host(
    &mut self,
    swarm_id: &str,
    server_id: &str,
  ) -> Option<&mut HostedResources> {
    if !swarm_id.is_empty() {
      Some(self.swarms.entry(swarm_id.to_string()).or_default())
    } else if !server_id.is_empty() {
      Some(self.servers.entry(server_id.to_string()).or_default())
    } else {
      None
    }
  }
}

/// Groups the resources by the host whose refresh updates them
/// ([ByHost::host]).
fn by_host(
  stacks: Vec<Stack>,
  deployments: Vec<Deployment>,
  repos: Vec<Repo>,
) -> ByHost {
  let mut by_host = ByHost::default();
  for stack in stacks {
    if let Some(host) =
      by_host.host(&stack.config.swarm_id, &stack.config.server_id)
    {
      host.stacks.push(stack);
    }
  }
  for deployment in deployments {
    let config = &deployment.config;
    if let Some(host) =
      by_host.host(&config.swarm_id, &config.server_id)
    {
      host.deployments.push(deployment);
    }
  }
  for repo in repos {
    // Repos are cloned on a Server, never in Swarm mode.
    if let Some(host) = by_host.host("", &repo.config.server_id) {
      host.repos.push(repo);
    }
  }
  by_host
}

/// The Stacks matching `filter`, as the status refresh reads them
/// (with their base permission, for a permission check on them):
/// eg. GetResourceMatchingContainer matches a container to the
/// services of the Stacks on its Server.
pub async fn read_hosted_stacks(
  filter: Document,
) -> anyhow::Result<Vec<Stack>> {
  let stacks = resource::find_skipping_invalid::<Stack, HostedStack>(
    filter,
    HostedStack::projection(),
  )
  .await?;
  Ok(stacks.into_iter().map(Projected::into_resource).collect())
}

/// What a status refresh reads of a resource, deserialized from the
/// [Projected::projection] of its document, and made into the
/// resource with only these fields set.
trait Projected: DeserializeOwned {
  type Resource;
  fn projection() -> Document;
  fn into_resource(self) -> Self::Resource;
}

/// The resources of type `T` matching `filter`, read as `P`. A
/// failure to read the collection is logged and reads none.
async fn read<T: KomodoResource, P: Projected>(
  filter: impl Into<Option<Document>>,
) -> Vec<P::Resource> {
  match resource::find_skipping_invalid::<T, P>(
    filter,
    P::projection(),
  )
  .await
  {
    Ok(projected) => projected
      .into_iter()
      .map(Projected::into_resource)
      .collect(),
    Err(e) => {
      error!(
        "Failed to read the {}s to refresh their status | {e:#}",
        T::resource_type()
      );
      Vec::new()
    }
  }
}

/// What the refresh reads of a Stack: its host, its project name, its
/// services (as deployed, or else the latest) and the ones to ignore.
/// And its base permission, see [read_hosted_stacks].
#[derive(Deserialize)]
struct HostedStack {
  #[serde(
    rename = "_id",
    with = "database::mungos::mongodb::bson::serde_helpers::hex_string_as_object_id"
  )]
  id: String,
  name: String,
  #[serde(default)]
  base_permission: PermissionLevelAndSpecifics,
  #[serde(default)]
  config: HostedStackConfig,
  #[serde(default)]
  info: HostedStackInfo,
}

#[derive(Default, Deserialize)]
struct HostedStackConfig {
  #[serde(default)]
  swarm_id: String,
  #[serde(default)]
  server_id: String,
  #[serde(default)]
  project_name: String,
  #[serde(default, deserialize_with = "string_list_deserializer")]
  ignore_services: Vec<String>,
}

#[derive(Default, Deserialize)]
struct HostedStackInfo {
  #[serde(default)]
  deployed_project_name: Option<String>,
  #[serde(default)]
  deployed_services: Option<Vec<StackServiceNames>>,
  #[serde(default)]
  latest_services: Vec<StackServiceNames>,
}

impl Projected for HostedStack {
  type Resource = Stack;

  fn projection() -> Document {
    doc! {
      "_id": 1,
      "name": 1,
      "base_permission": 1,
      "config.swarm_id": 1,
      "config.server_id": 1,
      "config.project_name": 1,
      "config.ignore_services": 1,
      "info.deployed_project_name": 1,
      "info.deployed_services": 1,
      "info.latest_services": 1,
    }
  }

  fn into_resource(self) -> Stack {
    Stack {
      id: self.id,
      name: self.name,
      base_permission: self.base_permission,
      config: StackConfig {
        swarm_id: self.config.swarm_id,
        server_id: self.config.server_id,
        project_name: self.config.project_name,
        ignore_services: self.config.ignore_services,
        ..Default::default()
      },
      info: StackInfo {
        deployed_project_name: self.info.deployed_project_name,
        deployed_services: self.info.deployed_services,
        latest_services: self.info.latest_services,
        ..Default::default()
      },
      ..Default::default()
    }
  }
}

/// What the refresh reads of a Deployment: its host, and the names of
/// its container / service.
#[derive(Deserialize)]
struct HostedDeployment {
  #[serde(
    rename = "_id",
    with = "database::mungos::mongodb::bson::serde_helpers::hex_string_as_object_id"
  )]
  id: String,
  name: String,
  #[serde(default)]
  config: HostedDeploymentConfig,
  #[serde(default)]
  info: HostedDeploymentInfo,
}

#[derive(Default, Deserialize)]
struct HostedDeploymentConfig {
  #[serde(default)]
  swarm_id: String,
  #[serde(default)]
  server_id: String,
  #[serde(default)]
  custom_name: String,
}

#[derive(Default, Deserialize)]
struct HostedDeploymentInfo {
  #[serde(default)]
  deployed_name: String,
}

impl Projected for HostedDeployment {
  type Resource = Deployment;

  fn projection() -> Document {
    doc! {
      "_id": 1,
      "name": 1,
      "config.swarm_id": 1,
      "config.server_id": 1,
      "config.custom_name": 1,
      "info.deployed_name": 1,
    }
  }

  fn into_resource(self) -> Deployment {
    Deployment {
      id: self.id,
      name: self.name,
      config: DeploymentConfig {
        swarm_id: self.config.swarm_id,
        server_id: self.config.server_id,
        custom_name: self.config.custom_name,
        ..Default::default()
      },
      info: DeploymentInfo {
        deployed_name: self.info.deployed_name,
        ..Default::default()
      },
      ..Default::default()
    }
  }
}

/// What the refresh reads of a Repo: its Server, where its clone is
/// and when Komodo last pulled it.
#[derive(Deserialize)]
struct HostedRepo {
  #[serde(
    rename = "_id",
    with = "database::mungos::mongodb::bson::serde_helpers::hex_string_as_object_id"
  )]
  id: String,
  name: String,
  #[serde(default)]
  config: HostedRepoConfig,
  #[serde(default)]
  info: HostedRepoInfo,
}

#[derive(Default, Deserialize)]
struct HostedRepoConfig {
  #[serde(default)]
  server_id: String,
  #[serde(default)]
  path: String,
}

#[derive(Default, Deserialize)]
struct HostedRepoInfo {
  #[serde(default)]
  last_pulled_at: i64,
}

impl Projected for HostedRepo {
  type Resource = Repo;

  fn projection() -> Document {
    doc! {
      "_id": 1,
      "name": 1,
      "config.server_id": 1,
      "config.path": 1,
      "info.last_pulled_at": 1,
    }
  }

  fn into_resource(self) -> Repo {
    Repo {
      id: self.id,
      name: self.name,
      config: RepoConfig {
        server_id: self.config.server_id,
        path: self.config.path,
        ..Default::default()
      },
      info: RepoInfo {
        last_pulled_at: self.info.last_pulled_at,
        ..Default::default()
      },
      ..Default::default()
    }
  }
}

#[cfg(test)]
mod tests {
  use database::bson::{Bson, from_document, to_document};
  use komodo_client::entities::{
    FileContents, ImageDigest, permission::PermissionLevel,
    stack::StackRemoteFileContents,
  };

  use crate::stack::services::extract_services_from_stack;

  use super::*;

  /// The `projection` of `document`, as the database returns it: the
  /// projected (dotted) paths only.
  fn project(document: &Document, projection: &Document) -> Document {
    let mut projected = Document::new();
    for path in projection.keys() {
      let mut source = document;
      let mut target = &mut projected;
      let mut parts = path.split('.').peekable();
      while let Some(part) = parts.next() {
        let Some(value) = source.get(part) else {
          break;
        };
        if parts.peek().is_none() {
          target.insert(part, value.clone());
          break;
        }
        let Bson::Document(inner) = value else {
          break;
        };
        source = inner;
        if !target.contains_key(part) {
          target.insert(part, Document::new());
        }
        target = target.get_document_mut(part).unwrap();
      }
    }
    projected
  }

  fn service(name: &str, image: &str) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("project-{name}"),
      image: image.to_string(),
      image_digest: Some(ImageDigest::default()),
    }
  }

  /// On a real MongoDB: the projection of the dotted paths reads the
  /// Stack as the in-memory projection of the unit test does.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn stacks_are_read_projected_on_mongodb() {
    use futures_util::TryStreamExt as _;
    let db = crate::helpers::index_use::live_database("hosted").await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let mut stack = full_stack();
    stack.id = String::new();
    client.stacks.insert_one(&stack).await.unwrap();
    let hosted = client
      .stacks
      .clone_with_type::<HostedStack>()
      .find(doc! { "config.server_id": "server" })
      .projection(HostedStack::projection())
      .await
      .unwrap()
      .try_collect::<Vec<_>>()
      .await
      .unwrap()
      .into_iter()
      .map(Projected::into_resource)
      .collect::<Vec<_>>();
    assert_eq!(hosted.len(), 1);
    let hosted = &hosted[0];
    assert_eq!(hosted.project_name(false), stack.project_name(false));
    assert_eq!(
      extract_services_from_stack(hosted).len(),
      extract_services_from_stack(&stack).len()
    );
    assert_eq!(hosted.config.ignore_services, ["init"]);
    assert_eq!(hosted.base_permission.level, PermissionLevel::Read);
    db.drop().await.unwrap();
  }

  /// On a real MongoDB, as `ensure_own_project` and
  /// `ensure_deploy_project` read them: a Stack Komodo never deployed
  /// is refused (`409`) on the project Komodo deployed another Stack
  /// on its host to: on its Server among the Stacks not in Swarm mode
  /// (also a document without `swarm_id`), on its Swarm among the
  /// Swarm's. Not for a project deployed on another host. A deploy is
  /// refused on the project it goes to, also for a Stack Komodo
  /// deployed elsewhere before, never to its own deployed project.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn own_project_is_checked_among_the_stacks_of_the_host_on_mongodb()
   {
    use futures_util::TryStreamExt as _;
    use reqwest::StatusCode;

    use crate::{
      helpers::status::marked_status,
      stack::{host_stacks_filter, own_project_or_conflict},
    };

    let db =
      crate::helpers::index_use::live_database("own_project").await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    let stack = |name: &str,
                 server_id: &str,
                 swarm_id: &str,
                 project_name: &str,
                 deployed: Option<&str>| Stack {
      name: name.to_string(),
      config: StackConfig {
        server_id: server_id.to_string(),
        swarm_id: swarm_id.to_string(),
        project_name: project_name.to_string(),
        ..Default::default()
      },
      info: StackInfo {
        deployed_project_name: deployed.map(str::to_string),
        ..Default::default()
      },
      ..Default::default()
    };
    for deployed in [
      // Compose on Server `s`, Swarm `w` (whose manager is `s`), and
      // another Server.
      stack("owner", "s", "", "", Some("app")),
      stack("swarm-owner", "s", "w", "", Some("swarmed")),
      stack("elsewhere", "t", "", "", Some("other")),
    ] {
      client.stacks.insert_one(&deployed).await.unwrap();
    }
    // A Stack written before `swarm_id` existed.
    client
      .stacks
      .clone_with_type::<Document>()
      .insert_one(doc! {
        "name": "legacy",
        "config": { "server_id": "s" },
        "info": { "deployed_project_name": "legacy" },
      })
      .await
      .unwrap();
    let check = async |stack: &Stack, fresh: bool| {
      let host_stacks = client
        .stacks
        .clone_with_type::<HostedStack>()
        .find(host_stacks_filter(stack))
        .projection(HostedStack::projection())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap()
        .into_iter()
        .map(Projected::into_resource)
        .collect::<Vec<_>>();
      // `ensure_own_project` checks the project of the Stack,
      // `ensure_deploy_project` the one a deploy goes to.
      own_project_or_conflict(
        stack,
        &stack.project_name(fresh),
        &host_stacks,
      )
      .map_err(|e| marked_status(e.into()).status)
    };
    let conflict = Err(StatusCode::CONFLICT);
    for (stack, expected) in [
      (stack("claimer", "s", "", "app", None), conflict),
      (stack("legacy-claimer", "s", "", "legacy", None), conflict),
      (stack("swarm-claimer", "", "w", "swarmed", None), conflict),
      // The Swarm's project isn't one of the Server's, nor the
      // reverse, nor one of another Server.
      (stack("not-swarm", "s", "", "swarmed", None), Ok(())),
      (stack("in-swarm", "s", "w", "app", None), Ok(())),
      (stack("other-server", "s", "", "other", None), Ok(())),
      // A project nothing was deployed to.
      (stack("fresh", "s", "", "fresh", None), Ok(())),
    ] {
      // Never deployed: the same for its executions and its deploy.
      for fresh in [false, true] {
        assert_eq!(
          check(&stack, fresh).await,
          expected,
          "{} {fresh}",
          stack.name
        );
      }
    }
    // Deployed, its project name edited since: its executions still
    // reach its own project, a deploy may not move it to another's.
    for (stack, deploy) in [
      (stack("moved", "s", "", "app", Some("moved")), conflict),
      (
        stack("moved-legacy", "s", "", "legacy", Some("ml")),
        conflict,
      ),
      (
        stack("swarm-moved", "", "w", "swarmed", Some("sm")),
        conflict,
      ),
      (stack("moved-fresh", "s", "", "fresh", Some("mf")), Ok(())),
      // Deployed to `app` too (eg. by a Core before v2.4): its own.
      (stack("twin", "s", "", "app", Some("app")), Ok(())),
    ] {
      assert_eq!(
        check(&stack, false).await,
        Ok(()),
        "{}",
        stack.name
      );
      assert_eq!(check(&stack, true).await, deploy, "{}", stack.name);
    }
    db.drop().await.unwrap();
  }

  /// A Stack with everything the refresh reads, and contents it
  /// doesn't.
  fn full_stack() -> Stack {
    Stack {
      id: database::bson::oid::ObjectId::new().to_hex(),
      name: String::from("stack"),
      base_permission: PermissionLevel::Read.into(),
      config: StackConfig {
        server_id: String::from("server"),
        project_name: String::from("configured"),
        ignore_services: vec![String::from("init")],
        file_contents: "services: {}".repeat(1000),
        ..Default::default()
      },
      info: StackInfo {
        deployed_project_name: Some(String::from("deployed")),
        deployed_services: Some(vec![
          service("api", "api:1"),
          service("db", ""),
        ]),
        latest_services: vec![service("db", "db:2")],
        deployed_config: Some("x".repeat(10_000)),
        remote_contents: Some(vec![StackRemoteFileContents {
          path: String::from("compose.yaml"),
          contents: "y".repeat(10_000),
          ..Default::default()
        }]),
        deployed_contents: Some(vec![FileContents {
          path: String::from("compose.yaml"),
          contents: "z".repeat(10_000),
        }]),
        ..Default::default()
      },
      ..Default::default()
    }
  }

  /// A Stack read through the projection gives the refresh what the
  /// whole document does, without its contents.
  #[test]
  fn stacks_are_read_with_what_the_refresh_needs() {
    let stack = full_stack();
    let document = to_document(&stack).unwrap();
    let projected = project(&document, &HostedStack::projection());
    let size = |document: &Document| {
      database::bson::to_vec(document).unwrap().len()
    };
    assert!(size(&projected) < size(&document) / 10);
    let hosted = from_document::<HostedStack>(projected)
      .unwrap()
      .into_resource();
    assert_eq!(hosted.id, stack.id);
    assert_eq!(hosted.name, stack.name);
    // For the permission check of GetResourceMatchingContainer.
    assert_eq!(hosted.base_permission.level, PermissionLevel::Read);
    assert_eq!(hosted.project_name(false), stack.project_name(false));
    assert_eq!(hosted.project_name(true), stack.project_name(true));
    assert_eq!(
      hosted.config.ignore_services,
      stack.config.ignore_services
    );
    let names = |stack: &Stack| {
      extract_services_from_stack(stack)
        .into_iter()
        .map(|s| (s.service_name, s.container_name, s.image))
        .collect::<Vec<_>>()
    };
    assert_eq!(names(&hosted), names(&stack));
    assert_eq!(
      (hosted.config.server_id, hosted.config.swarm_id),
      (stack.config.server_id, stack.config.swarm_id)
    );
  }

  #[test]
  fn deployments_and_repos_are_read_with_what_the_refresh_needs() {
    let deployment = Deployment {
      id: database::bson::oid::ObjectId::new().to_hex(),
      name: String::from("deployment"),
      config: DeploymentConfig {
        swarm_id: String::from("swarm"),
        custom_name: String::from("custom"),
        environment: "KEY=value\n".repeat(1000),
        ..Default::default()
      },
      info: DeploymentInfo {
        deployed_name: String::from("deployed"),
        ..Default::default()
      },
      ..Default::default()
    };
    let projected = project(
      &to_document(&deployment).unwrap(),
      &HostedDeployment::projection(),
    );
    let hosted = from_document::<HostedDeployment>(projected)
      .unwrap()
      .into_resource();
    assert_eq!(hosted.id, deployment.id);
    assert_eq!(hosted.deployed_name(), deployment.deployed_name());
    assert_eq!(hosted.custom_name(), deployment.custom_name());
    assert_eq!(hosted.config.swarm_id, deployment.config.swarm_id);
    assert!(hosted.config.environment.is_empty());

    let repo = Repo {
      id: database::bson::oid::ObjectId::new().to_hex(),
      name: String::from("repo"),
      config: RepoConfig {
        server_id: String::from("server"),
        path: String::from("/repos/repo"),
        ..Default::default()
      },
      info: RepoInfo {
        last_pulled_at: 7,
        ..Default::default()
      },
      ..Default::default()
    };
    let projected = project(
      &to_document(&repo).unwrap(),
      &HostedRepo::projection(),
    );
    let hosted = from_document::<HostedRepo>(projected)
      .unwrap()
      .into_resource();
    assert_eq!(
      (hosted.id, hosted.name, hosted.config.server_id),
      (repo.id, repo.name, repo.config.server_id)
    );
    assert_eq!(hosted.config.path, repo.config.path);
    assert_eq!(hosted.info.last_pulled_at, 7);
  }

  /// Each resource goes to the refresh of its Swarm, or else its
  /// Server: a Stack in Swarm mode isn't one of its Server's.
  #[test]
  fn resources_are_grouped_by_the_host_refreshing_them() {
    let stack = |id: &str, swarm_id: &str, server_id: &str| Stack {
      id: id.to_string(),
      config: StackConfig {
        swarm_id: swarm_id.to_string(),
        server_id: server_id.to_string(),
        ..Default::default()
      },
      ..Default::default()
    };
    let repo = Repo {
      id: String::from("repo"),
      config: RepoConfig {
        server_id: String::from("server"),
        ..Default::default()
      },
      ..Default::default()
    };
    let ByHost { servers, swarms } = by_host(
      vec![
        stack("on-server", "", "server"),
        stack("in-swarm", "swarm", "server"),
        stack("nowhere", "", ""),
      ],
      Vec::new(),
      vec![repo],
    );
    let ids = |stacks: &[Stack]| {
      stacks.iter().map(|s| s.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(servers.len(), 1);
    assert_eq!(ids(&servers["server"].stacks), ["on-server"]);
    assert_eq!(servers["server"].repos.len(), 1);
    assert_eq!(swarms.len(), 1);
    assert_eq!(ids(&swarms["swarm"].stacks), ["in-swarm"]);
  }
}
