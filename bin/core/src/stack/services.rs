use std::collections::HashMap;

use anyhow::Context;
use komodo_client::entities::{
  ImageDigest,
  stack::{
    ComposeFile, ComposeService, Stack, StackInfo,
    StackRemoteFileContents, StackService, StackServiceNames,
    StackState,
  },
};

use crate::{resource, state::stack_status_cache};

/// The services of the Stack as recorded by its last deploy (their
/// container names and images as that deploy resolved them), or else
/// the services its latest files declare. An empty record (every
/// service it held was destroyed, and forgotten) is none.
///
/// The record says what Komodo deployed, not what is on the host
/// now: see [current_stack_services] for that.
pub fn extract_services_from_stack(
  stack: &Stack,
) -> Vec<StackServiceNames> {
  if let Some(mut services) = stack
    .info
    .deployed_services
    .clone()
    .filter(|services| !services.is_empty())
  {
    for service in services.iter_mut().filter(|s| s.image.is_empty())
    {
      service.image = stack
        .info
        .latest_services
        .iter()
        .find(|s| s.service_name == service.service_name)
        .map(|s| s.image.clone())
        .unwrap_or_default();
    }
    services
  } else {
    stack.info.latest_services.clone()
  }
}

/// Whether an image update is available for `service`, as the
/// monitor lists it: the digest the last update check found for its
/// image (on the `latest_services` of the Stack) is none of the
/// digests of the image it runs.
///
/// Never for a service no deploy of the Stack brought up
/// ([StackService::not_deployed], eg. one of an inactive profile
/// which something else runs): Komodo's deploys don't touch it, so
/// the update would never clear, and auto update would redeploy the
/// Stack for it on every run, or start it by deploying it by name.
pub fn service_update_available(
  service: &StackService,
  latest_services: &[StackServiceNames],
) -> bool {
  if service.not_deployed {
    return false;
  }
  let Some(current_digests) = &service.image_digests else {
    return false;
  };
  latest_services
    .iter()
    .find(|latest| latest.service_name == service.service)
    .and_then(|latest| latest.image_digest.as_ref())
    .is_some_and(|latest_digest| {
      latest_digest.update_available(current_digests)
    })
}

/// A service of a Stack as the monitor lists it
/// ([current_stack_services]).
#[derive(Debug, Clone)]
pub struct CurrentService {
  /// The service, as it was deployed or as the latest files declare
  /// it.
  pub names: StackServiceNames,
  /// Whether it is taken as the latest files declare it, rather
  /// than as a deploy recorded it.
  ///
  /// A deploy records what it brought up. The files only say what
  /// someone wrote in them: declaring a service by the name of a
  /// container doesn't make that container one of the Stack. So the
  /// monitor only takes a container for a declared service when it
  /// is of the compose project of the Stack.
  pub declared: bool,
  /// Whether it counts for the state of the Stack. A service which
  /// was never deployed (declared by the latest files of a Stack
  /// Komodo deployed, and not recorded by its deploys) doesn't: only
  /// added to the files, it isn't missing, and neither is the state
  /// of the Stack that of a service it never brought up (eg. one of
  /// an inactive profile, run by something else from time to time).
  pub counts: bool,
}

/// The services of the Stack, held against its host: what the
/// monitor lists for it, and derives its state from.
/// `on_host(service, declared)` tells whether a service, taken as
/// recorded or as declared ([CurrentService::declared]), has a
/// container (or a Swarm service).
///
/// While any of the deployed services is on the host, they are the
/// deployed services, and every other service the latest files
/// declare:
///
/// - A deployed service is taken as it was deployed (its container
///   name, its image) while it is found on the host so, and
///   otherwise (taken down, or deployed under another name since) as
///   the latest files declare it. One they don't declare stays, on
///   the host or not. Core doesn't read every way the files can
///   declare a service (eg. in an `include`d file), so a service it
///   doesn't find in them isn't known to be removed from them, and
///   has to show as missing when it lost its container. Komodo
///   forgets the ones it destroys itself ([forget_removed_services]).
/// - A service only the latest files declare is listed right away,
///   to be deployed. It doesn't count for the state of the Stack
///   ([CurrentService::counts]), whether something outside Komodo
///   brought it up (eg. a cron job running a service of an inactive
///   profile) or not.
///
/// With none of the deployed services on the host, nothing of that
/// deploy is left (the Stack was destroyed, or taken down outside
/// Komodo), and the Stack is its latest services, as it is before
/// its first deploy, when each of them counts: with only some of
/// them up, the others are missing. After a deploy, the ones it
/// never brought up still don't. The deployed services stay stored,
/// as the rest of what the last deploy recorded: should their
/// containers come back (eg. a deploy which fails midway), they are
/// found by them again.
///
/// Listing the deployed services alone, the Stack kept showing what
/// it last ran until its next deploy, even after it was destroyed.
pub fn current_stack_services(
  stack: &Stack,
  on_host: impl Fn(&StackServiceNames, bool) -> bool,
) -> Vec<CurrentService> {
  let latest = &stack.info.latest_services;
  let declared =
    |names: &StackServiceNames, counts: bool| CurrentService {
      names: names.clone(),
      declared: true,
      counts,
    };
  let recorded = |names: &StackServiceNames| CurrentService {
    names: names.clone(),
    declared: false,
    counts: true,
  };
  // An empty record (every service it held was destroyed, and
  // forgotten) is none.
  if stack
    .info
    .deployed_services
    .as_ref()
    .is_none_or(|deployed| deployed.is_empty())
  {
    return latest
      .iter()
      .map(|latest| declared(latest, true))
      .collect();
  }
  let deployed = extract_services_from_stack(stack);
  if !deployed.iter().any(|deployed| on_host(deployed, false)) {
    return latest
      .iter()
      .map(|latest| {
        let deployed = deployed.iter().any(|deployed| {
          deployed.service_name == latest.service_name
        });
        declared(latest, deployed)
      })
      .collect();
  }
  let declares = |service_name: &str| {
    latest
      .iter()
      .any(|latest| latest.service_name == service_name)
  };
  let mut current = Vec::with_capacity(latest.len());
  for latest in latest {
    let record = deployed
      .iter()
      .find(|deployed| deployed.service_name == latest.service_name);
    match record {
      Some(deployed) if on_host(deployed, false) => {
        current.push(recorded(deployed))
      }
      // Deployed, but not found as it was.
      Some(_) => current.push(declared(latest, true)),
      // Deployed by a Periphery before v2.4, which recorded the
      // replicas of it as services ([records_replicas]). They stay
      // the services listed for it (below, as the files don't
      // declare them), as they were until now: listing the service
      // too would show it twice until its next deploy.
      None if records_replicas(&deployed, latest, declares) => {}
      // Never deployed.
      None => current.push(declared(latest, false)),
    }
  }
  current.extend(
    deployed
      .iter()
      .filter(|deployed| !declares(&deployed.service_name))
      .map(recorded),
  );
  current
}

/// Whether `recorded` holds the replicas of `service` as services,
/// as a Periphery before v2.4 recorded a service with
/// `deploy.replicas` above 1: one for each replica, `{service}-{i}`
/// with the container `{project}-{service}-{i}`, so the first two at
/// least. Since then the service is recorded once, by its own name.
///
/// They are told by their names alone, which a service of its own
/// can have too (`web-1` next to `web` in the files): `is_service`
/// tells whether one of that name is known as such.
fn records_replicas(
  recorded: &[StackServiceNames],
  service: &StackServiceNames,
  is_service: impl Fn(&str) -> bool,
) -> bool {
  [1, 2].into_iter().all(|i| {
    let replica = format!("{}-{i}", service.service_name);
    !is_service(&replica)
      && recorded.iter().any(|recorded| {
        recorded.service_name == replica
          && is_replica_record(recorded, service)
      })
  })
}

/// Whether `recorded` is named as a replica of `service`
/// ([records_replicas]).
fn is_replica_record(
  recorded: &StackServiceNames,
  service: &StackServiceNames,
) -> bool {
  recorded
    .service_name
    .strip_prefix(&service.service_name)
    .and_then(|index| index.strip_prefix('-'))
    .is_some_and(|index| {
      !index.is_empty()
        && index.bytes().all(|b| b.is_ascii_digit())
        && recorded
          .container_name
          .ends_with(&format!("-{}", recorded.service_name))
    })
}

/// The deployed services to record after a successful deploy of only
/// the `requested` services: theirs as that deploy `resolved` them
/// (added when they weren't deployed before), the others as recorded
/// before, since they still run what an earlier deploy started.
///
/// Without a record to go on (`recorded` is None: the Stack was
/// never deployed, or nothing of its last deploy is left on the
/// host), every service the deploy resolved is recorded, as after a
/// deploy of them all. The ones not deployed are missing, as they
/// are for such a Stack, which counts every service of its files
/// ([current_stack_services]). Left without a record, the Stack
/// would still be read from its files alone, where Core doesn't
/// resolve what compose does (a container name or an image set from
/// the environment): its containers wouldn't be found. And a record
/// of a deploy long gone would bring back, as missing, the services
/// removed from the files since. An empty record (every service it
/// held was destroyed, and forgotten) is none.
pub fn record_deployed_services(
  recorded: Option<Vec<StackServiceNames>>,
  resolved: &[StackServiceNames],
  requested: &[String],
) -> Vec<StackServiceNames> {
  let Some(mut recorded) =
    recorded.filter(|recorded| !recorded.is_empty())
  else {
    return resolved.to_vec();
  };
  for service in resolved
    .iter()
    .filter(|service| requested.contains(&service.service_name))
  {
    match recorded
      .iter_mut()
      .find(|recorded| recorded.service_name == service.service_name)
    {
      Some(recorded) => *recorded = service.clone(),
      None => {
        // It replaces its replicas, where a Periphery before v2.4
        // recorded those as services ([records_replicas]).
        let resolves = |service_name: &str| {
          resolved
            .iter()
            .any(|resolved| resolved.service_name == service_name)
        };
        if records_replicas(&recorded, service, resolves) {
          recorded.retain(|recorded| {
            !is_replica_record(recorded, service)
              || resolves(&recorded.service_name)
          });
        }
        recorded.push(service.clone())
      }
    }
  }
  recorded
}

/// The services a deploy of only the `requested` ones brings up:
/// those, and the services they depend on, which `compose up`
/// creates along with them (or recreates, when their definition
/// changed). `config` is what compose resolved the files to (`docker
/// compose config`).
///
/// For [record_deployed_services]: a dependency left out of the
/// record would run without counting as a service of the Stack (eg.
/// a new one, added to the files along with the `depends_on`).
///
/// A service depends on the ones its `depends_on` names, and on the
/// ones it shares something with (`network_mode: service:..`, `ipc`,
/// `pid`, `volumes_from`, `links`). Current versions of compose list
/// those under `depends_on` in the config too: they are read from
/// their own fields as well, for the ones which don't.
pub fn with_dependencies(
  requested: &[String],
  config: &str,
) -> Vec<String> {
  #[derive(serde::Deserialize)]
  struct Config {
    #[serde(default)]
    services: HashMap<String, Service>,
  }
  #[derive(Default, serde::Deserialize)]
  #[serde(default)]
  struct Service {
    depends_on: DependsOn,
    network_mode: Option<String>,
    ipc: Option<String>,
    pid: Option<String>,
    volumes_from: Option<Vec<String>>,
    links: Option<Vec<String>>,
  }
  #[derive(Default, serde::Deserialize)]
  #[serde(untagged)]
  enum DependsOn {
    /// `depends_on: [db]`
    List(Vec<String>),
    /// `depends_on: { db: { condition: service_started } }`, which
    /// is how compose resolves either form.
    Map(HashMap<String, serde_yaml_ng::Value>),
    #[default]
    None,
  }
  impl Service {
    fn dependencies(&self) -> Vec<&str> {
      let mut dependencies = match &self.depends_on {
        DependsOn::List(services) => {
          services.iter().map(String::as_str).collect()
        }
        DependsOn::Map(services) => {
          services.keys().map(String::as_str).collect()
        }
        DependsOn::None => Vec::new(),
      };
      // `service:db`, as opposed to `container:..`, `host`, ..
      let shared = [&self.network_mode, &self.ipc, &self.pid]
        .into_iter()
        .flatten()
        .filter_map(|mode| mode.strip_prefix("service:"));
      // `db`, `db:ro` or `db:alias`. `container:..` is no service.
      let named = [&self.volumes_from, &self.links]
        .into_iter()
        .flatten()
        .flatten()
        .filter(|from| !from.starts_with("container:"))
        .filter_map(|from| from.split(':').next());
      dependencies.extend(shared.chain(named));
      dependencies
    }
  }
  let mut services = requested.to_vec();
  let Ok(config) = serde_yaml_ng::from_str::<Config>(config) else {
    return services;
  };
  let mut next = 0;
  while let Some(service) = services.get(next) {
    let dependencies = config
      .services
      .get(service)
      .map(Service::dependencies)
      .unwrap_or_default();
    for dependency in dependencies {
      // Only the services of the config are any.
      if config.services.contains_key(dependency)
        && !services.iter().any(|service| service == dependency)
      {
        services.push(dependency.to_string());
      }
    }
    next += 1;
  }
  services
}

/// Forgets the deployed services of the Stack which its files no
/// longer declare and which have no container left, after Komodo
/// destroyed some of its services: removed from the files, and now
/// from the host, nothing is left of them. Those are the destroyed
/// services, and the ones depending on them, which compose takes
/// down with them. They would otherwise stay with the services of
/// the Stack as missing until its next deploy
/// ([current_stack_services] keeps the deployed services the latest
/// files don't declare).
///
/// Only when the latest services tell what the files declare
/// ([latest_services_are_complete]). Otherwise a deployed service
/// they don't hold may well still be declared, and stays, as
/// missing.
///
/// Call it once the status of the Stack was refreshed from its
/// Server, which tells what is left on the host. Returns whether it
/// forgot any, for the status to be refreshed again. A failure is
/// only logged: the services are destroyed either way.
pub async fn forget_removed_services(stack: &Stack) -> bool {
  let declares = |service: &StackServiceNames| {
    stack
      .info
      .latest_services
      .iter()
      .any(|latest| latest.service_name == service.service_name)
  };
  if stack.info.deployed_services.iter().flatten().all(declares) {
    return false;
  }
  // Without a status, or with the containers of the Server unknown,
  // nothing tells what is left.
  let Some(status) = stack_status_cache().get(&stack.id).await else {
    return false;
  };
  if status.curr.state == StackState::Unknown {
    return false;
  }
  // The remote contents are stored encrypted. Ones which fail to
  // open don't read as compose files, and nothing is forgotten.
  let mut info = stack.info.clone();
  resource::contents::open_info::<Stack>(&stack.id, &mut info);
  let Some(deployed_services) = without_removed_services(
    stack,
    latest_services_are_complete(stack, &info),
    |service| {
      status.curr.services.iter().any(|listed| {
        listed.service == service
          && (listed.container.is_some()
            || listed.swarm_service.is_some())
      })
    },
  ) else {
    return false;
  };
  let info = forgotten_info(deployed_services);
  match resource::update_info_fields::<Stack>(
    &stack.id,
    &info,
    &["deployed_services"],
  )
  .await
  {
    Ok(()) => true,
    Err(e) => {
      warn!(
        "Failed to forget the removed services of Stack {} after destroying them | {e:#}",
        stack.name
      );
      false
    }
  }
}

/// The info [forget_removed_services] writes: the deployed services
/// it `kept`. With none of them left the record is empty, which reads
/// as no record ([current_stack_services]), but is still one: none
/// (null) stays what a Stack none of whose deploys succeeded has, as
/// a Core before v2.4 left it, which the startup clears the deployed
/// project name of (`startup::clear_projects_of_failed_deploys`).
fn forgotten_info(kept: Vec<StackServiceNames>) -> StackInfo {
  StackInfo {
    deployed_services: Some(kept),
    ..Default::default()
  }
}

/// Whether the latest services of the Stack hold every service its
/// files declare, so that a service they don't hold was removed from
/// the files: the last refresh read each compose file (the pull of
/// the repo didn't fail, the Server returned the file, it parses),
/// and none declares services where Core doesn't read them
/// ([declares_elsewhere]). `info`: the info of the Stack, opened.
fn latest_services_are_complete(
  stack: &Stack,
  info: &StackInfo,
) -> bool {
  // Whether Core reads every service a compose file declares.
  let complete = |contents: &str| {
    let mut services = Vec::new();
    extract_services_into_res(
      "",
      contents,
      &HashMap::new(),
      &mut services,
    )
    .is_ok()
      && !declares_elsewhere(contents)
      // A YAML merge of services is read as a service by that
      // name, not as the services it merges.
      && !services.iter().any(|service| service.service_name == "<<")
  };
  // The source the refresh reads: files on host, then a repo, then
  // the compose file defined in the UI (the config of the Stack).
  let ui_defined = !stack.config.files_on_host
    && stack.config.linked_repo.is_empty()
    && stack.config.repo.is_empty();
  let compose_files = stack.compose_file_paths();
  if ui_defined {
    // The file defined in the UI is the first compose file. Others
    // are only on the host, where the refresh doesn't read them.
    return compose_files.len() == 1
      && complete(&stack.config.file_contents);
  }
  compose_files.iter().all(|compose_file| {
    // One which is also an additional file isn't read for services.
    stack.is_compose_file(compose_file)
      // One which wasn't read isn't among the remote contents.
      && info
        .remote_contents
        .iter()
        .flatten()
        .find(|file| &file.path == compose_file)
        .is_some_and(|file| complete(&file.contents))
  })
}

/// Whether a compose file brings in what Core doesn't read: other
/// files it `include`s, or a YAML merge at its top level (which can
/// hold services, or includes). One which doesn't read here may.
fn declares_elsewhere(compose_contents: &str) -> bool {
  #[derive(serde::Deserialize)]
  struct Elsewhere {
    include: Option<serde_yaml_ng::Value>,
    #[serde(rename = "<<")]
    merge: Option<serde_yaml_ng::Value>,
  }
  serde_yaml_ng::from_str::<Elsewhere>(compose_contents).map_or(
    true,
    |compose| {
      compose.include.is_some_and(|include| !include.is_null())
        || compose.merge.is_some()
    },
  )
}

/// [forget_removed_services]: the deployed services of the Stack
/// without the ones its files no longer declare which aren't
/// `on_host` either, or None when there is none of those to forget.
/// `latest_complete`: whether the latest services tell what the
/// files declare ([latest_services_are_complete]).
fn without_removed_services(
  stack: &Stack,
  latest_complete: bool,
  on_host: impl Fn(&str) -> bool,
) -> Option<Vec<StackServiceNames>> {
  if !latest_complete {
    return None;
  }
  let deployed = stack.info.deployed_services.as_ref()?;
  let kept =
    deployed
      .iter()
      .filter(|deployed| {
        on_host(&deployed.service_name)
          || stack.info.latest_services.iter().any(|latest| {
            latest.service_name == deployed.service_name
          })
      })
      .cloned()
      .collect::<Vec<_>>();
  (kept.len() < deployed.len()).then_some(kept)
}

/// The services the compose files among `files` (path, contents)
/// declare, as Core reads them from the files: what the cache
/// refresh lists as the latest services, and what a deploy adds to
/// the ones it resolved ([latest_services_after_deploy]). One
/// function for both, or the latest services would change with every
/// deploy and change back with the next refresh. A file it fails to
/// read declares none. `image_digests`: the latest image digest of
/// each service known so far ([latest_image_digests]), kept on it.
pub fn declared_services<'a>(
  stack: &Stack,
  project_name: &str,
  files: impl IntoIterator<Item = (&'a str, &'a str)>,
  image_digests: &HashMap<String, ImageDigest>,
) -> Vec<StackServiceNames> {
  let mut services = Vec::new();
  for (path, contents) in files {
    // The additional files aren't read for services.
    if !stack.is_compose_file(path) {
      continue;
    }
    if let Err(e) = extract_services_into_res(
      project_name,
      contents,
      image_digests,
      &mut services,
    ) {
      warn!(
        stack = stack.id,
        stack_name = stack.name,
        path,
        "Failed to read the services of a compose file | {e:#}",
      );
    }
  }
  services
}

/// The latest image digest of each service of the Stack, which the
/// update check stored on its latest services: kept when they are
/// read again from the files ([declared_services]).
pub fn latest_image_digests(
  stack: &Stack,
) -> HashMap<String, ImageDigest> {
  stack
    .info
    .latest_services
    .iter()
    .filter_map(|service| {
      Some((
        service.service_name.clone(),
        service.image_digest.clone()?,
      ))
    })
    .collect()
}

/// The latest services to store after a deploy: the ones it
/// `resolved` (`docker compose config`), and the ones only the
/// `files` it deployed declare. Compose leaves the services of
/// inactive profiles out of its config, while the cache refresh
/// lists them from the files: without them here, they would go from
/// the services of the Stack with every deploy, to come back with
/// the next refresh.
pub fn latest_services_after_deploy(
  stack: &Stack,
  project_name: &str,
  resolved: &[StackServiceNames],
  files: &[StackRemoteFileContents],
) -> Vec<StackServiceNames> {
  let mut latest = resolved.to_vec();
  let declared = declared_services(
    stack,
    project_name,
    files
      .iter()
      .map(|file| (file.path.as_str(), file.contents.as_str())),
    &latest_image_digests(stack),
  );
  for service in declared {
    if !latest
      .iter()
      .any(|l| l.service_name == service.service_name)
    {
      latest.push(service);
    }
  }
  // In the order the cache refresh lists them
  // ([extract_services_into_res]), which otherwise finds them
  // changed after every deploy.
  latest.sort_by(|a, b| a.service_name.cmp(&b.service_name));
  latest
}

pub fn extract_services_into_res(
  project_name: &str,
  compose_contents: &str,
  service_image_digests: &HashMap<String, ImageDigest>,
  res: &mut Vec<StackServiceNames>,
) -> anyhow::Result<()> {
  let compose =
    serde_yaml_ng::from_str::<ComposeFile>(compose_contents)
      .context(
        "failed to parse service names from compose contents",
      )?;

  for (
    service_name,
    ComposeService {
      container_name,
      image,
      ..
    },
  ) in compose.services
  {
    if let Some(existing) =
      res.iter_mut().find(|s| s.service_name == service_name)
    {
      // Override any defined fields
      if let Some(container_name) = container_name {
        existing.container_name = container_name;
      }
      if let Some(image) = image {
        existing.image = image;
      }
    } else {
      res.push(StackServiceNames {
        container_name: container_name.unwrap_or_else(|| {
          format!("{project_name}-{service_name}")
        }),
        image_digest: service_image_digests
          .get(&service_name)
          .cloned(),
        image: image.unwrap_or_default(),
        service_name,
      });
    }
  }

  // By name. The services of a compose file are read as a map, in
  // another order every time: stored as read, the latest services of
  // an unchanged file differ from the stored ones on most refreshes,
  // which then writes them again every time.
  res.sort_by(|a, b| a.service_name.cmp(&b.service_name));

  Ok(())
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    FileContents,
    stack::{StackConfig, StackFileDependency},
  };

  use super::*;

  fn service(name: &str, image: &str) -> StackServiceNames {
    service_of("app", name, image)
  }

  fn service_of(
    project: &str,
    name: &str,
    image: &str,
  ) -> StackServiceNames {
    StackServiceNames {
      service_name: name.to_string(),
      container_name: format!("{project}-{name}"),
      image: image.to_string(),
      image_digest: None,
    }
  }

  fn stack(
    deployed: Option<Vec<StackServiceNames>>,
    latest: Vec<StackServiceNames>,
  ) -> Stack {
    Stack {
      info: StackInfo {
        deployed_services: deployed,
        latest_services: latest,
        ..Default::default()
      },
      ..Default::default()
    }
  }

  /// The services of the Stack, given the names of the containers on
  /// its host: `name=image` each, followed by `declared` for one
  /// taken as the latest files declare it, and by `uncounted` for
  /// one which doesn't count for the state.
  fn current(stack: &Stack, on_host: &[&str]) -> Vec<String> {
    current_stack_services(stack, |service, _| {
      on_host.contains(&service.container_name.as_str())
    })
    .into_iter()
    .map(|service| {
      format!(
        "{}={}{}{}",
        service.names.service_name,
        service.names.image,
        if service.declared { " declared" } else { "" },
        if service.counts { "" } else { " uncounted" },
      )
    })
    .collect()
  }

  /// Without deployed services the Stack is its latest ones, and
  /// each of them counts: the ones not up are missing.
  #[test]
  fn never_deployed_stack_is_its_latest_services() {
    let stack = stack(
      None,
      vec![service("web", "web:1"), service("db", "db:1")],
    );
    let latest = ["web=web:1 declared", "db=db:1 declared"];
    assert_eq!(current(&stack, &[]), latest);
    // Also with some of them up (eg. deployed one by one).
    assert_eq!(current(&stack, &["app-db"]), latest);
  }

  /// Deployed as `web` and `old`, with files which now declare `web`
  /// (another image) and `new`.
  fn changed_stack() -> Stack {
    stack(
      Some(vec![service("web", "web:1"), service("old", "old:1")]),
      vec![service("web", "web:2"), service("new", "new:1")],
    )
  }

  /// A service added to the files is listed before it is deployed,
  /// without counting for the state. The deployed ones are listed
  /// as they were deployed, also the one the files no longer
  /// declare.
  #[test]
  fn deployed_stack_lists_what_is_declared_and_what_was_deployed() {
    assert_eq!(
      current(&changed_stack(), &["app-web", "app-old"]),
      ["web=web:1", "new=new:1 declared uncounted", "old=old:1"]
    );
  }

  /// A deployed service the files don't declare stays without its
  /// container too: Core may just not read it from the files (eg.
  /// one of an `include`d file), and it must show as missing then.
  #[test]
  fn undeclared_deployed_service_stays_without_its_container() {
    assert_eq!(
      current(&changed_stack(), &["app-web"]),
      ["web=web:1", "new=new:1 declared uncounted", "old=old:1"]
    );
  }

  /// A deployed service the files still declare stays listed without
  /// its container, as the files declare it now. It still counts:
  /// it was deployed, and is missing.
  #[test]
  fn deployed_service_taken_down_is_listed_as_declared() {
    assert_eq!(
      current(&changed_stack(), &["app-old"]),
      [
        "web=web:2 declared",
        "new=new:1 declared uncounted",
        "old=old:1"
      ]
    );
  }

  /// With nothing of the last deploy left on the host (taken down
  /// outside Komodo, or destroyed by a Core which kept the deployed
  /// services), the Stack is what its files declare now, as one
  /// never deployed.
  #[test]
  fn stack_taken_down_is_its_latest_services() {
    // The one its last deploy never brought up doesn't count.
    assert_eq!(
      current(&changed_stack(), &[]),
      ["web=web:2 declared", "new=new:1 declared uncounted"]
    );
    // Nothing was deployed by an empty record.
    let empty = stack(Some(Vec::new()), vec![service("web", "")]);
    assert_eq!(current(&empty, &[]), ["web= declared"]);
  }

  /// A service the latest files declare which is on the host without
  /// being recorded (eg. a new dependency, started by a deploy of
  /// only the service needing it, or one of an inactive profile, run
  /// by a cron job) is listed like one which isn't: it doesn't count
  /// for the state either.
  #[test]
  fn undeployed_service_doesnt_count_on_the_host_either() {
    let stack = stack(
      Some(vec![service("web", "web:1")]),
      vec![
        service("web", "web:1"),
        service("cache", "cache:1"),
        service("later", "later:1"),
      ],
    );
    assert_eq!(
      current(&stack, &["app-web", "app-cache"]),
      [
        "web=web:1",
        "cache=cache:1 declared uncounted",
        "later=later:1 declared uncounted"
      ]
    );
  }

  /// Whether a service is on the host is asked for it as recorded,
  /// or as declared: only a container found for the recorded
  /// service tells that the last deploy is still there.
  #[test]
  fn services_are_looked_for_as_recorded_or_as_declared() {
    let stack = stack(
      Some(vec![
        service_of("old", "web", "web:1"),
        service_of("app", "db", "db:1"),
      ]),
      vec![
        service_of("new", "web", "web:1"),
        service_of("app", "db", "db:1"),
      ],
    );
    let containers = |on_host: &dyn Fn(&str, bool) -> bool| {
      current_stack_services(&stack, |service, declared| {
        on_host(&service.container_name, declared)
      })
      .into_iter()
      .map(|service| {
        format!(
          "{}{}",
          service.names.container_name,
          if service.declared { " declared" } else { "" }
        )
      })
      .collect::<Vec<_>>()
    };
    // `web` isn't found as it was deployed, and is taken as declared.
    assert_eq!(
      containers(&|name, _| name == "app-db" || name == "new-web"),
      ["new-web declared", "app-db"]
    );
    // Containers which are only found for the services as declared
    // (eg. of another Stack, named in the files) aren't the deploy.
    assert_eq!(
      containers(&|_, declared| declared),
      ["new-web declared", "app-db declared"]
    );
  }

  /// An empty record (each of its services destroyed and forgotten)
  /// reads as none: the services are the latest ones.
  #[test]
  fn empty_record_reads_as_none() {
    let latest = vec![service("web", "web:2")];
    let names = |stack: &Stack| {
      extract_services_from_stack(stack)
        .into_iter()
        .map(|service| service.service_name)
        .collect::<Vec<_>>()
    };
    assert_eq!(
      names(&stack(Some(Vec::new()), latest.clone())),
      ["web"]
    );
    assert_eq!(names(&stack(None, latest)), ["web"]);
  }

  /// An image the deploy didn't resolve comes from the latest files.
  #[test]
  fn deployed_service_without_image_takes_the_latest() {
    let stack = stack(
      Some(vec![service("web", "")]),
      vec![service("web", "web:2")],
    );
    assert_eq!(current(&stack, &["app-web"]), ["web=web:2"]);
  }

  /// A Periphery before v2.4 recorded a service with replicas as a
  /// service for each replica. They stay the services listed for
  /// it, as they were: the one the files declare isn't listed too.
  #[test]
  fn replicas_recorded_as_services_stay_listed_so() {
    let replicated = stack(
      Some(vec![
        service("web-1", "web:1"),
        service("web-2", "web:1"),
        service("db", "db:1"),
      ]),
      vec![service("db", "db:1"), service("web", "web:1")],
    );
    let listed = ["db=db:1", "web-1=web:1", "web-2=web:1"];
    assert_eq!(
      current(&replicated, &["app-web-1", "app-web-2", "app-db"]),
      listed
    );
    // Also with a replica down: it is the one missing.
    assert_eq!(
      current(&replicated, &["app-web-1", "app-db"]),
      listed
    );
    // A service the files declare by that name is no replica: the
    // other one is a service of its own, still to be deployed.
    let distinct = stack(
      Some(vec![service("web-1", "one:1")]),
      vec![service("web", "web:1"), service("web-1", "one:1")],
    );
    assert_eq!(
      current(&distinct, &["app-web-1"]),
      ["web=web:1 declared uncounted", "web-1=one:1"]
    );
    // Neither is one only numbered like one (replicas are recorded
    // from the first on): renamed in the files, the service of the
    // new name is still to be deployed.
    let renamed = stack(
      Some(vec![service("postgres-15", "postgres:15")]),
      vec![service("postgres", "postgres:16")],
    );
    assert_eq!(
      current(&renamed, &["app-postgres-15"]),
      [
        "postgres=postgres:16 declared uncounted",
        "postgres-15=postgres:15"
      ]
    );
  }

  const COMPOSE: &str = "services:
  web:
    image: web:1
  old:
    image: old:1
";

  /// Deployed as `web`, `old` and `inc`. The files now declare
  /// `web`.
  fn stack_with_removed_services() -> Stack {
    stack(
      Some(vec![
        service("web", "web:1"),
        service("old", "old:1"),
        service("inc", "inc:1"),
      ]),
      vec![service("web", "web:1")],
    )
  }

  /// The deployed services left once the removed ones are
  /// forgotten, given the ones with a container left on the host.
  fn kept(
    stack: &Stack,
    latest_complete: bool,
    on_host: &[&str],
  ) -> Option<Vec<String>> {
    without_removed_services(stack, latest_complete, |service| {
      on_host.contains(&service)
    })
    .map(|services| {
      services
        .into_iter()
        .map(|service| service.service_name)
        .collect()
    })
  }

  /// A service which was removed from the files is forgotten once
  /// it has no container left: nothing is left of it. Whether it is
  /// the one Komodo destroyed, or one compose took down with it.
  #[test]
  fn removed_service_without_container_is_forgotten() {
    let stack = stack_with_removed_services();
    assert_eq!(
      kept(&stack, true, &["web", "inc"]).unwrap(),
      ["web", "inc"]
    );
    assert_eq!(kept(&stack, true, &["web"]).unwrap(), ["web"]);
    // Down to none: stored as an empty record.
    let last =
      self::stack(Some(vec![service("old", "")]), Vec::new());
    assert!(kept(&last, true, &[]).unwrap().is_empty());
  }

  /// Forgetting the last deployed service stores an empty record, not
  /// none: a Stack Komodo deployed keeps a record.
  #[test]
  fn forgetting_every_service_stores_an_empty_record() {
    let update = crate::resource::partial_info_update(
      &forgotten_info(Vec::new()),
      &["deployed_services"],
    )
    .unwrap();
    assert_eq!(
      update,
      database::mungos::mongodb::bson::doc! {
        "$set": { "info.deployed_services": [] }
      }
    );
  }

  /// One which still has a container stays. So does one the files
  /// still declare, to show as missing. And so does every one while
  /// the latest services don't tell what the files declare: Core
  /// can't tell that it was removed from them.
  #[test]
  fn service_possibly_still_deployed_or_declared_is_kept() {
    let stack = stack_with_removed_services();
    assert_eq!(kept(&stack, true, &["web", "old", "inc"]), None);
    assert_eq!(kept(&stack, true, &["old", "inc"]), None);
    assert_eq!(kept(&stack, false, &[]), None);
    assert_eq!(kept(&stack, false, &["web"]), None);
    // Nothing to forget without a record.
    let never = self::stack(None, vec![service("web", "")]);
    assert_eq!(kept(&never, true, &[]), None);
  }

  /// The latest services tell what the files declare when the last
  /// refresh read every compose file of the Stack, and none of them
  /// declares services where Core doesn't read.
  #[test]
  fn latest_services_are_complete_when_the_files_were_read() {
    let repo_stack = |file_paths: &[&str]| Stack {
      config: StackConfig {
        repo: String::from("org/repo"),
        file_paths: file_paths
          .iter()
          .map(|path| path.to_string())
          .collect(),
        config_files: vec![StackFileDependency::full_redeploy(
          String::from("config/app.yaml"),
        )],
        ..Default::default()
      },
      ..Default::default()
    };
    let file = |path: &str, contents: &str| StackRemoteFileContents {
      path: path.to_string(),
      contents: contents.to_string(),
      ..Default::default()
    };
    let read = |files: Vec<StackRemoteFileContents>| StackInfo {
      remote_contents: Some(files),
      ..Default::default()
    };
    let complete = latest_services_are_complete;
    let compose = || file("compose.yaml", COMPOSE);
    let stack = repo_stack(&[]);
    assert!(complete(&stack, &read(vec![compose()])));
    // An additional file declares no services, read or not.
    let mut additional = read(vec![compose()]);
    additional.missing_files = vec![String::from("config/app.yaml")];
    additional.remote_errors = Some(vec![FileContents {
      path: String::from("config/app.yaml"),
      contents: String::from("No such file or directory"),
    }]);
    assert!(complete(&stack, &additional));

    // No compose file read (eg. the pull of the repo failed).
    assert!(!complete(&stack, &read(Vec::new())));
    assert!(!complete(&stack, &StackInfo::default()));
    // One of the compose files not read.
    let both = repo_stack(&["compose.yaml", "compose.override.yaml"]);
    assert!(!complete(&both, &read(vec![compose()])));
    let override_file =
      || file("compose.override.yaml", "services: {}");
    assert!(complete(&both, &read(vec![compose(), override_file()])));
    // A compose file Core reads no services from, or one which
    // failed to open.
    let unparsed = file("compose.yaml", "services: nope");
    assert!(!complete(&stack, &read(vec![unparsed])));
    let sealed = file("compose.yaml", "enc:v1:key:ciphertext");
    assert!(!complete(&stack, &read(vec![sealed])));

    // Services declared where Core doesn't read: in an included
    // file, in a YAML merge at the top level, or in a compose file
    // which is also an additional file (not read for services).
    let includes = file(
      "compose.yaml",
      "include:\n  - extra.yaml\nservices:\n  web: {}\n",
    );
    assert!(!complete(&stack, &read(vec![includes])));
    let merges = file(
      "compose.yaml",
      "x-all: &all\n  services:\n    web: {}\n<<: *all\n",
    );
    assert!(!complete(&stack, &read(vec![merges])));
    let mut additional = both.clone();
    additional.config.config_files =
      vec![StackFileDependency::full_redeploy(String::from(
        "compose.override.yaml",
      ))];
    assert!(!complete(&additional, &read(vec![compose()])));

    // A Stack defined in the UI: its compose file is in its config.
    let ui_defined =
      |file_contents: &str, file_paths: &[&str]| Stack {
        config: StackConfig {
          file_contents: file_contents.to_string(),
          file_paths: file_paths
            .iter()
            .map(|path| path.to_string())
            .collect(),
          ..Default::default()
        },
        ..Default::default()
      };
    let info = StackInfo::default();
    assert!(complete(&ui_defined(COMPOSE, &[]), &info));
    assert!(!complete(
      &ui_defined("include: [extra.yaml]", &[]),
      &info
    ));
    assert!(!complete(&ui_defined("services: nope", &[]), &info));
    // Its other compose files are only on the host: not read.
    let two = ["compose.yaml", "extra.yaml"];
    assert!(!complete(&ui_defined(COMPOSE, &two), &info));
  }

  /// Services merged into the services of a compose file (a YAML
  /// merge key) are either read, or taken as declared where Core
  /// doesn't read: never as removed from the files.
  #[test]
  fn merged_services_arent_taken_as_removed() {
    let compose = "x-services: &services
  merged:
    image: merged:1
services:
  <<: *services
  web:
    image: web:1
";
    let mut services = Vec::new();
    extract_services_into_res(
      "app",
      compose,
      &HashMap::new(),
      &mut services,
    )
    .unwrap();
    let reads_merged = services
      .iter()
      .any(|service| service.service_name == "merged");
    let stack = Stack {
      config: StackConfig {
        file_contents: compose.to_string(),
        ..Default::default()
      },
      ..Default::default()
    };
    assert!(
      reads_merged
        || !latest_services_are_complete(
          &stack,
          &StackInfo::default()
        )
    );
  }

  /// The services of a compose file are a map, read in another
  /// order every time: they are listed by name.
  #[test]
  fn declared_services_are_listed_by_name() {
    let names = |services: &[StackServiceNames]| {
      services
        .iter()
        .map(|service| service.service_name.clone())
        .collect::<Vec<_>>()
    };
    let mut services = Vec::new();
    extract_services_into_res(
      "app",
      "services:
  web: {}
  db: {}
  worker: {}
  cache: {}
  api: {}
",
      &HashMap::new(),
      &mut services,
    )
    .unwrap();
    assert_eq!(
      names(&services),
      ["api", "cache", "db", "web", "worker"]
    );
    // Also with the ones a second file adds.
    extract_services_into_res(
      "app",
      "services:\n  auth: {}\n  web: {}\n",
      &HashMap::new(),
      &mut services,
    )
    .unwrap();
    assert_eq!(
      names(&services),
      ["api", "auth", "cache", "db", "web", "worker"]
    );
  }

  /// `docker compose config` leaves the services of inactive
  /// profiles out: the files still declare them, and they stay in
  /// the latest services after a deploy.
  #[test]
  fn latest_services_after_deploy_keep_the_declared_ones() {
    let stack = stack(None, Vec::new());
    let files = [StackRemoteFileContents {
      path: String::from("compose.yaml"),
      contents: String::from(
        "services:
  web:
    image: web:${TAG}
  debug:
    image: debug:1
    profiles: [debug]
",
      ),
      ..Default::default()
    }];
    let resolved = [service("web", "web:1")];
    let latest =
      latest_services_after_deploy(&stack, "app", &resolved, &files)
        .into_iter()
        .map(|service| {
          format!(
            "{}={} ({})",
            service.service_name,
            service.image,
            service.container_name
          )
        })
        .collect::<Vec<_>>();
    // The resolved service as resolved, the other as declared,
    // listed by name as the cache refresh lists them.
    assert_eq!(
      latest,
      ["debug=debug:1 (app-debug)", "web=web:1 (app-web)"]
    );
  }

  /// The services read from the files keep the image digest the
  /// update check stored on the latest services, in the cache
  /// refresh and after a deploy alike: one function reads them for
  /// both.
  #[test]
  fn declared_services_keep_the_latest_image_digests() {
    let stack = stack(
      None,
      vec![StackServiceNames {
        service_name: String::from("debug"),
        container_name: String::from("app-debug"),
        image: String::from("debug:1"),
        image_digest: Some(ImageDigest::new("debug:1", "sha256:abc")),
      }],
    );
    let files = [StackRemoteFileContents {
      path: String::from("compose.yaml"),
      contents: String::from(
        "services:
  web:
    image: web:1
  debug:
    image: debug:1
    profiles: [debug]
",
      ),
      ..Default::default()
    }];
    let digest_of_debug = |services: &[StackServiceNames]| {
      services
        .iter()
        .find(|service| service.service_name == "debug")
        .and_then(|service| service.image_digest.as_ref())
        .and_then(|digest| digest.digest().map(str::to_string))
    };
    let deployed = latest_services_after_deploy(
      &stack,
      "app",
      &[service("web", "web:1")],
      &files,
    );
    assert_eq!(
      digest_of_debug(&deployed).as_deref(),
      Some("sha256:abc")
    );
    let refreshed = declared_services(
      &stack,
      "app",
      files
        .iter()
        .map(|file| (file.path.as_str(), file.contents.as_str())),
      &latest_image_digests(&stack),
    );
    assert_eq!(
      digest_of_debug(&refreshed).as_deref(),
      Some("sha256:abc")
    );
  }

  fn recorded(
    recorded: Option<Vec<StackServiceNames>>,
    resolved: &[StackServiceNames],
    requested: &[&str],
  ) -> Vec<String> {
    let requested = requested
      .iter()
      .map(|service| service.to_string())
      .collect::<Vec<_>>();
    record_deployed_services(recorded, resolved, &requested)
      .into_iter()
      .map(|service| {
        format!("{}={}", service.service_name, service.image)
      })
      .collect()
  }

  /// A deploy of some services records theirs as it resolved them,
  /// and leaves the others as they were recorded.
  #[test]
  fn partial_deploy_records_the_requested_services() {
    let before =
      Some(vec![service("web", "web:1"), service("db", "db:1")]);
    let resolved = [
      service("web", "web:2"),
      service("db", "db:2"),
      service("cache", "cache:1"),
      service("later", "later:1"),
    ];
    assert_eq!(
      recorded(before.clone(), &resolved, &["web"]),
      ["web=web:2", "db=db:1"]
    );
    // One which wasn't deployed before is added.
    assert_eq!(
      recorded(before.clone(), &resolved, &["cache", "db"]),
      ["web=web:1", "db=db:2", "cache=cache:1"]
    );
    // One the files don't declare can't have been deployed.
    assert_eq!(
      recorded(before, &resolved, &["nope"]),
      ["web=web:1", "db=db:1"]
    );
  }

  /// A service which replaces its replicas, recorded as services by
  /// a Periphery before v2.4, takes their place in the record.
  #[test]
  fn partial_deploy_replaces_recorded_replicas() {
    let before = Some(vec![
      service("web-1", "web:1"),
      service("web-2", "web:1"),
      service("web-3", "web:1"),
      service("db", "db:1"),
    ]);
    let resolved = [service("web", "web:2"), service("db", "db:1")];
    assert_eq!(
      recorded(before.clone(), &resolved, &["web"]),
      ["db=db:1", "web=web:2"]
    );
    // Not when it wasn't deployed.
    assert_eq!(
      recorded(before, &resolved, &["db"]),
      ["web-1=web:1", "web-2=web:1", "web-3=web:1", "db=db:1"]
    );
    // Services of their own by those names stay.
    let distinct = Some(vec![
      service("web-1", "one:1"),
      service("web-2", "two:1"),
    ]);
    let resolved = [
      service("web", "web:1"),
      service("web-1", "one:1"),
      service("web-2", "two:1"),
    ];
    assert_eq!(
      recorded(distinct, &resolved, &["web"]),
      ["web-1=one:1", "web-2=two:1", "web=web:1"]
    );
  }

  /// A deploy of some services also brings up the ones they depend
  /// on, in either form of `depends_on`, and theirs.
  #[test]
  fn requested_services_bring_their_dependencies() {
    let config = "name: app
services:
  web:
    image: web:1
    depends_on:
      api:
        condition: service_started
        required: true
  api:
    depends_on: [db, cache]
  db:
    depends_on:
  cache:
    depends_on:
      db:
        condition: service_healthy
  worker:
    depends_on: [db]
  other: {}
";
    let with = |requested: &[&str], config: &str| {
      let requested = requested
        .iter()
        .map(|service| service.to_string())
        .collect::<Vec<_>>();
      let mut services = with_dependencies(&requested, config);
      // The requested ones come first, as requested.
      assert_eq!(services[..requested.len()], requested[..]);
      services.sort();
      services
    };
    assert_eq!(with(&["web"], config), ["api", "cache", "db", "web"]);
    assert_eq!(
      with(&["worker", "other"], config),
      ["db", "other", "worker"]
    );
    assert_eq!(with(&["db"], config), ["db"]);
    // One the config doesn't hold, or no config to read them from.
    assert_eq!(with(&["nope"], config), ["nope"]);
    assert_eq!(with(&["web"], ""), ["web"]);
    assert_eq!(with(&["web"], "services: nope"), ["web"]);
    // Services depending on each other (compose refuses those).
    let cycle = "services:
  a:
    depends_on: [b]
  b:
    depends_on: [a]
";
    assert_eq!(with(&["a"], cycle), ["a", "b"]);
  }

  /// A service also depends on the ones it shares something with,
  /// which compose brings up with it just the same.
  #[test]
  fn requested_services_bring_the_services_they_share_with() {
    let config = "services:
  app:
    network_mode: service:vpn
  vpn: {}
  web:
    links:
      - db
      - cache:redis
      - elsewhere
  db: {}
  cache: {}
  backup:
    volumes_from:
      - data:ro
      - container:outside
  data: {}
  debug:
    pid: service:web
    ipc: service:data
  host:
    network_mode: host
    pid: host
    ipc: container:outside
";
    let with = |service: &str| {
      let mut services =
        with_dependencies(&[service.to_string()], config);
      services.sort();
      services
    };
    assert_eq!(with("app"), ["app", "vpn"]);
    // Not `elsewhere`, which is no service of the config.
    assert_eq!(with("web"), ["cache", "db", "web"]);
    assert_eq!(with("backup"), ["backup", "data"]);
    assert_eq!(
      with("debug"),
      ["cache", "data", "db", "debug", "web"]
    );
    assert_eq!(with("host"), ["host"]);
  }

  /// An update is available for a service whose image the update
  /// check found a newer digest of. Not for one no deploy of the
  /// Stack brought up: an exited job of an inactive profile would
  /// otherwise have auto update redeploy the Stack on every run, or
  /// start the job.
  #[test]
  fn update_available_only_for_deployed_services() {
    let latest = |digest: &str| StackServiceNames {
      service_name: String::from("job"),
      image_digest: Some(ImageDigest::new("org/job:1", digest)),
      ..Default::default()
    };
    let running = |digest: &str, not_deployed: bool| StackService {
      service: String::from("job"),
      image_digests: Some(vec![ImageDigest::new(
        "org/job:1",
        digest,
      )]),
      not_deployed,
      ..Default::default()
    };
    let newer = [latest("sha256:new")];
    assert!(service_update_available(
      &running("sha256:old", false),
      &newer
    ));
    assert!(!service_update_available(
      &running("sha256:old", true),
      &newer
    ));
    // Running the latest digest already.
    assert!(!service_update_available(
      &running("sha256:new", false),
      &newer
    ));
    // Not checked yet, or no container (no digests).
    assert!(!service_update_available(
      &running("sha256:old", false),
      &[StackServiceNames {
        service_name: String::from("job"),
        ..Default::default()
      }]
    ));
    let no_container = StackService {
      service: String::from("job"),
      ..Default::default()
    };
    assert!(!service_update_available(&no_container, &newer));
  }

  /// Without a record (never deployed, or destroyed since), a deploy
  /// of some services records every service it resolved: the Stack
  /// is read by what compose resolved from then on, with the ones
  /// not deployed missing, as they are without a record.
  #[test]
  fn partial_deploy_starts_a_record_of_every_service() {
    let resolved = [service("web", "web:1"), service("db", "db:1")];
    let all = ["web=web:1", "db=db:1"];
    assert_eq!(recorded(None, &resolved, &["web"]), all);
    // An empty record is none.
    assert_eq!(recorded(Some(Vec::new()), &resolved, &["web"]), all);
  }
}
