use std::{
  cmp::Ordering,
  collections::HashMap,
  sync::{Arc, OnceLock},
};

use anyhow::{Context, anyhow};
use async_timing_util::{
  FIFTEEN_SECONDS_MS, get_timelength_in_ms, unix_timestamp_ms,
};
use database::mungos::{
  find::find_collect,
  mongodb::{bson::doc, options::FindOptions},
};
use komodo_client::{
  api::read::*,
  entities::{
    I64,
    deployment::Deployment,
    permission::PermissionLevel,
    repo::Repo,
    server::{
      Server, ServerActionState, ServerListItem, ServerSortBy,
      ServerState,
    },
    stack::Stack,
    stats::{MinimalSystemStats, SystemInformation, SystemProcess},
    user::User,
  },
};
use mogh_error::AddStatusCode;
use mogh_resolver::Resolve;
use periphery_client::api as periphery;
use reqwest::StatusCode;
use tokio::sync::Mutex;

use crate::{
  helpers::{
    all_resources::AllResourcesById,
    query::{get_all_tags, get_cached_server_state},
    reachable_periphery_client,
    status::bad_request,
  },
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  state::{
    action_states, all_resources_cache, db_client,
    server_status_cache,
  },
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetServersSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetServersSummaryResponse> {
    Ok(
      servers_summary(&all_resources_cache().load_full(), user)
        .await?,
    )
  }
}

/// The user's Servers counted by state, from the all resources cache
/// and the status cache (where the list items read the state and the
/// version too): the dashboard polls this every 10 s.
async fn servers_summary(
  all: &AllResourcesById,
  user: &User,
) -> anyhow::Result<GetServersSummaryResponse> {
  let servers = cached_resources_for_user::<Server>(
    all,
    user,
    PermissionLevel::Read.into(),
  )
  .await?;

  let core_version = env!("CARGO_PKG_VERSION");
  let mut res = GetServersSummaryResponse::default();

  for server in servers {
    res.total += 1;
    let status = server_status_cache().get(&server.id).await;
    let state = status.as_ref().map(|s| s.state).unwrap_or_default();
    let version = status
      .as_ref()
      .and_then(|s| s.periphery_info.as_ref())
      .map(|info| info.version.as_str());
    match state {
      ServerState::Ok => {
        // Check for version mismatch
        if matches!(version, Some(version) if version != core_version)
        {
          res.warning += 1;
        } else {
          res.healthy += 1;
        }
      }
      ServerState::NotOk => {
        res.unhealthy += 1;
      }
      ServerState::Disabled => {
        if !server.template {
          res.disabled += 1;
        }
      }
    }
  }
  Ok(res)
}

impl Resolve<ReadArgs> for GetServerResourceCounts {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetServerResourceCountsResponse> {
    Ok(
      server_resource_counts(
        &all_resources_cache().load_full(),
        user,
        self.server_ids,
      )
      .await?,
    )
  }
}

/// The user's Stacks, Deployments and Repos counted by their
/// `server_id`, for each of `server_ids` (in order), from the all
/// resources cache: the Servers table shows the counts, which it
/// read by listing every one of them.
async fn server_resource_counts(
  all: &AllResourcesById,
  user: &User,
  server_ids: Vec<String>,
) -> anyhow::Result<Vec<ServerResourceCounts>> {
  let read = || PermissionLevel::Read.into();
  let stacks =
    cached_resources_for_user::<Stack>(all, user, read()).await?;
  let deployments =
    cached_resources_for_user::<Deployment>(all, user, read())
      .await?;
  let repos =
    cached_resources_for_user::<Repo>(all, user, read()).await?;
  // [stacks, deployments, repos] by server id.
  let mut counts = HashMap::<&str, [I64; 3]>::new();
  let on_servers = stacks
    .iter()
    .map(|stack| (0, &stack.config.server_id))
    .chain(deployments.iter().map(|d| (1, &d.config.server_id)))
    .chain(repos.iter().map(|repo| (2, &repo.config.server_id)));
  for (kind, server_id) in on_servers {
    // Not on a Server (eg. a Swarm Stack).
    if !server_id.is_empty() {
      counts.entry(server_id).or_default()[kind] += 1;
    }
  }
  Ok(
    server_ids
      .into_iter()
      .map(|server_id| {
        let [stacks, deployments, repos] =
          counts.get(server_id.as_str()).copied().unwrap_or_default();
        ServerResourceCounts {
          server_id,
          stacks,
          deployments,
          repos,
        }
      })
      .collect(),
  )
}

impl Resolve<ReadArgs> for GetServer {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Server> {
    let mut server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    resource::secrets::open_or_redact_for_user::<Server>(
      &mut server,
      user,
    )
    .await?;
    Ok(server)
  }
}

impl Resolve<ReadArgs> for ListServers {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<ServerListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<ServerListItem> = match self
      .sort_by
    {
      ServerSortBy::Name => resource::ListItemSort::Name,
      ServerSortBy::Region => {
        resource::ListItemSort::DbField("config.region")
      }
      ServerSortBy::Version => {
        resource::ListItemSort::InMemory(Box::new(|a, b| {
          a.info
            .version
            .cmp(&b.info.version)
            .then_with(|| a.name.cmp(&b.name))
        }))
      }
      ServerSortBy::State => {
        resource::ListItemSort::InMemory(Box::new(|a, b| {
          a.info
            .state
            .cmp(&b.info.state)
            .then_with(|| a.name.cmp(&b.name))
        }))
      }
      ServerSortBy::Cpu => stats_sort(|stats| stats.cpu_perc as f64),
      ServerSortBy::Memory => stats_sort(|stats| {
        usage_percent(stats.mem_used_gb, stats.mem_total_gb)
      }),
      ServerSortBy::Disk => stats_sort(|stats| {
        usage_percent(stats.disk_used_gb, stats.disk_total_gb)
      }),
      ServerSortBy::LoadAverage => {
        stats_sort(|stats| stats.load_average.one)
      }
      ServerSortBy::Network => stats_sort(|stats| {
        stats.network_ingress_bytes + stats.network_egress_bytes
      }),
    };
    let mut servers = resource::list_items_for_user::<Server>(
      self.query,
      resource::ListItemsQueryOptions {
        limit,
        page: self.page,
        sort_desc: self.sort_desc,
        sort_by,
      },
      user,
      PermissionLevel::Read.into(),
      &all_tags,
      |server| {
        states.is_empty() || states.contains(&server.info.state)
      },
    )
    .await?;
    crate::connection::name_key_holders(&mut servers, user).await;
    Ok(servers)
  }
}

/// Build an in memory sort on the list item stats,
/// matching the stats displayed on the server stats table.
/// Servers without stats (unreachable / disabled) order last.
fn stats_sort(
  metric: fn(&MinimalSystemStats) -> f64,
) -> resource::ListItemSort<ServerListItem> {
  resource::ListItemSort::InMemory(Box::new(move |a, b| {
    match (a.info.stats.as_ref(), b.info.stats.as_ref()) {
      (Some(a_stats), Some(b_stats)) => {
        metric(a_stats).total_cmp(&metric(b_stats))
      }
      (Some(_), None) => Ordering::Greater,
      (None, Some(_)) => Ordering::Less,
      (None, None) => Ordering::Equal,
    }
    .then_with(|| a.name.cmp(&b.name))
  }))
}

fn usage_percent(used: f64, total: f64) -> f64 {
  if total > 0.0 {
    100.0 * used / total
  } else {
    0.0
  }
}

impl Resolve<ReadArgs> for ListFullServers {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullServersResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let mut resources =
      resource::list_full_for_user_filtered::<Server, _>(
        self.query,
        limit,
        self.page,
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |server| {
          let states = states.clone();
          async move {
            if states.is_empty()
              || states
                .contains(&get_cached_server_state(&server.id).await)
            {
              Some(server)
            } else {
              None
            }
          }
        },
      )
      .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Server>(
      &mut resources,
      user,
    );
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetServerState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetServerStateResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let status = server_status_cache()
      .get(&server.id)
      .await
      .ok_or(anyhow!("did not find cached status for server"))?;
    let response = GetServerStateResponse {
      status: status.state,
    };
    Ok(response)
  }
}

impl Resolve<ReadArgs> for GetServerActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ServerActionState> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .server
      .get(&server.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetPeripheryInformation {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetPeripheryInformationResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    server_status_cache()
      .get(&server.id)
      .await
      .context("Missing server status")?
      .periphery_info
      .as_ref()
      .cloned()
      .context("Server status missing Periphery Info. The Server may be disconnected.")
      .status_code(StatusCode::INTERNAL_SERVER_ERROR)
  }
}

impl Resolve<ReadArgs> for GetSystemInformation {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SystemInformation> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    server_status_cache()
      .get(&server.id)
      .await
      .context("Missing server status")?
      .system_info
      .as_ref()
      .cloned()
      .context("Server status missing system Info. The Server may be disconnected.")
      .status_code(StatusCode::INTERNAL_SERVER_ERROR)
  }
}

impl Resolve<ReadArgs> for GetSystemStats {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetSystemStatsResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    server_status_cache()
      .get(&server.id)
      .await
      .context("Missing server status")?
      .system_stats
      .as_ref()
      .cloned()
      .context("Server status missing system stats. The Server may be disconnected.")
      .status_code(StatusCode::INTERNAL_SERVER_ERROR)
  }
}

// This protects the peripheries from spam requests
const PROCESSES_EXPIRY: u128 = FIFTEEN_SECONDS_MS;

/// A Server's processes, with when they expire.
type CachedProcesses = Mutex<Option<(Vec<SystemProcess>, u128)>>;

/// The cached processes of each Server, each behind its own lock: a
/// request waits only for the fetch of the same Server (and then
/// shares its result), not for the other Servers'.
fn server_processes(server_id: &str) -> Arc<CachedProcesses> {
  static PROCESSES_CACHE: OnceLock<
    std::sync::Mutex<HashMap<String, Arc<CachedProcesses>>>,
  > = OnceLock::new();
  PROCESSES_CACHE
    .get_or_init(Default::default)
    .lock()
    .unwrap_or_else(|e| e.into_inner())
    .entry(server_id.to_string())
    .or_default()
    .clone()
}

/// The cached processes, or the ones `fetch` gets (cached for
/// [PROCESSES_EXPIRY]) once they expired.
async fn processes_or_fetch(
  cached: &CachedProcesses,
  fetch: impl Future<Output = anyhow::Result<Vec<SystemProcess>>>,
) -> anyhow::Result<Vec<SystemProcess>> {
  let mut cached = cached.lock().await;
  if let Some((processes, expiry)) = &*cached
    && *expiry > unix_timestamp_ms()
  {
    return Ok(processes.clone());
  }
  let processes = fetch.await?;
  *cached =
    Some((processes.clone(), unix_timestamp_ms() + PROCESSES_EXPIRY));
  Ok(processes)
}

impl Resolve<ReadArgs> for ListSystemProcesses {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSystemProcessesResponse> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Read.processes(),
    )
    .await?;
    let processes =
      processes_or_fetch(&server_processes(&server.id), async {
        reachable_periphery_client(&server, "list processes")
          .await?
          .request(periphery::stats::GetSystemProcesses {})
          .await
      })
      .await?;
    Ok(processes)
  }
}

const STATS_PER_PAGE: i64 = 200;

/// The timestamps of the stats on `page` of a Server's history at
/// `granularity` (ms), newest first: [STATS_PER_PAGE] of them, the
/// first the latest multiple of the granularity at `now`, minus the
/// pages before. `page` is the caller's: a page so far back that a
/// timestamp overflows is refused (`400`), not wrapped into a query
/// of meaningless timestamps (or a panic in a debug build).
fn stats_page_timestamps(
  now: i64,
  granularity: i64,
  page: u32,
) -> anyhow::Result<Vec<i64>> {
  let out_of_range =
    || bad_request(format!("Stats page {page} is out of range"));
  let newest = granularity
    .checked_mul(i64::from(page) * STATS_PER_PAGE)
    .and_then(|offset| (now - now % granularity).checked_sub(offset))
    .ok_or_else(out_of_range)?;
  (0..STATS_PER_PAGE)
    .map(|i| {
      granularity
        .checked_mul(i)
        .and_then(|back| newest.checked_sub(back))
        .ok_or_else(out_of_range)
    })
    .collect()
}

impl Resolve<ReadArgs> for GetHistoricalServerStats {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetHistoricalServerStatsResponse> {
    let GetHistoricalServerStats {
      server,
      granularity,
      page,
    } = self;
    let server = get_check_permissions::<Server>(
      &server,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let granularity =
      get_timelength_in_ms(granularity.to_string().parse().unwrap())
        as i64;
    let ts_vec = stats_page_timestamps(
      unix_timestamp_ms() as i64,
      granularity,
      page,
    )?;

    let stats = find_collect(
      &db_client().stats,
      doc! {
        "sid": server.id,
        "ts": { "$in": ts_vec },
      },
      FindOptions::builder()
        .sort(doc! { "ts": -1 })
        .limit(STATS_PER_PAGE)
        .build(),
    )
    .await
    .context("failed to pull stats from db")?;
    let next_page = if stats.len() == STATS_PER_PAGE as usize {
      page.checked_add(1)
    } else {
      None
    };
    let res = GetHistoricalServerStatsResponse { stats, next_page };
    Ok(res)
  }
}

#[cfg(test)]
mod tests {
  use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
  };

  use komodo_client::entities::server::{
    PeripheryInformation, ServerConfig,
  };

  use crate::state::CachedServerStatus;

  use super::*;

  /// K2-6: a stats page is the 200 timestamps aligned to the
  /// granularity, going back a page at a time; a page so far back
  /// that a timestamp overflows is a `400`, never a wrap or a panic.
  #[test]
  fn stats_pages_refuse_overflowing_pages() {
    const MINUTE: i64 = 60_000;
    let now = 1_700_000_012_345;
    let first = stats_page_timestamps(now, MINUTE, 0).unwrap();
    assert_eq!(first.len(), STATS_PER_PAGE as usize);
    assert_eq!(first[0], now - now % MINUTE);
    assert_eq!(first[1], first[0] - MINUTE);
    let second = stats_page_timestamps(now, MINUTE, 1).unwrap();
    assert_eq!(second[0], first[199] - MINUTE);
    // The largest page at a minute stays in range (far before the
    // epoch, so it finds nothing).
    stats_page_timestamps(now, MINUTE, u32::MAX).unwrap();
    // 30 days (2.592e9 ms) overflows from page ~17.8 million.
    const THIRTY_DAYS: i64 = 30 * 24 * 60 * MINUTE;
    for page in [17_800_000, 4_000_000_000, u32::MAX] {
      let e =
        stats_page_timestamps(now, THIRTY_DAYS, page).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        StatusCode::BAD_REQUEST,
        "{page}"
      );
    }
  }

  /// The summary counts the Servers the user can read from the
  /// caches (there is no database in the tests), as the list items
  /// show their state and version.
  #[tokio::test]
  async fn servers_are_counted_from_the_caches() {
    let server = |id: &str, template: bool| {
      let server = Server {
        id: format!("servers-summary-{id}"),
        template,
        config: ServerConfig::default(),
        ..Default::default()
      };
      (server.id.clone(), server)
    };
    let all = AllResourcesById {
      servers: HashMap::from([
        server("ok", false),
        server("old", false),
        server("down", false),
        server("disabled", false),
        server("template", true),
        server("unpolled", false),
      ]),
      ..Default::default()
    };
    let current = env!("CARGO_PKG_VERSION");
    for (id, state, version) in [
      ("ok", ServerState::Ok, current),
      ("old", ServerState::Ok, "0.0.1"),
      ("down", ServerState::NotOk, current),
      ("disabled", ServerState::Disabled, current),
      ("template", ServerState::Disabled, current),
    ] {
      let id = format!("servers-summary-{id}");
      server_status_cache()
        .insert(
          id.clone(),
          CachedServerStatus {
            id,
            state,
            periphery_info: Some(PeripheryInformation {
              version: version.to_string(),
              ..Default::default()
            }),
            ..Default::default()
          }
          .into(),
        )
        .await;
    }
    let admin = User {
      admin: true,
      ..Default::default()
    };
    let res = servers_summary(&all, &admin).await.unwrap();
    assert_eq!(res.total, 6);
    assert_eq!(res.healthy, 1);
    assert_eq!(res.warning, 1);
    // Not polled yet: as the list shows it.
    assert_eq!(
      res.unhealthy,
      1 + i64::from(ServerState::default() == ServerState::NotOk)
    );
    // Templates are no disabled Servers.
    assert_eq!(
      res.disabled,
      1 + i64::from(ServerState::default() == ServerState::Disabled)
    );
  }

  /// The Stacks, Deployments and Repos on each given Server, in the
  /// given order: unknown ids count nothing, resources on no Server
  /// (eg. on a Swarm) count for none.
  #[tokio::test]
  async fn resources_are_counted_per_server() {
    let stack = |id: &str, server_id: &str| {
      let mut stack = Stack {
        id: id.to_string(),
        ..Default::default()
      };
      stack.config.server_id = server_id.to_string();
      (stack.id.clone(), stack)
    };
    let deployment = |id: &str, server_id: &str| {
      let mut deployment = Deployment {
        id: id.to_string(),
        ..Default::default()
      };
      deployment.config.server_id = server_id.to_string();
      (deployment.id.clone(), deployment)
    };
    let repo = |id: &str, server_id: &str| {
      let mut repo = Repo {
        id: id.to_string(),
        ..Default::default()
      };
      repo.config.server_id = server_id.to_string();
      (repo.id.clone(), repo)
    };
    let all = AllResourcesById {
      stacks: HashMap::from([
        stack("s1", "a"),
        stack("s2", "a"),
        stack("s3", "b"),
        stack("swarm", ""),
      ]),
      deployments: HashMap::from([deployment("d1", "a")]),
      repos: HashMap::from([repo("r1", "b"), repo("r2", "")]),
      ..Default::default()
    };
    let admin = User {
      admin: true,
      ..Default::default()
    };
    let ids = ["b", "unknown", "a", ""].map(String::from).to_vec();
    let counts =
      server_resource_counts(&all, &admin, ids).await.unwrap();
    let counts = counts
      .into_iter()
      .map(|c| (c.server_id, c.stacks, c.deployments, c.repos))
      .collect::<Vec<_>>();
    assert_eq!(
      counts,
      [
        (String::from("b"), 1, 0, 1),
        (String::from("unknown"), 0, 0, 0),
        (String::from("a"), 2, 1, 0),
        (String::new(), 0, 0, 0),
      ]
    );
  }

  #[tokio::test]
  async fn process_fetches_are_per_server_and_shared() {
    let fetches = &AtomicUsize::new(0);
    let slow = |delay: u64| async move {
      fetches.fetch_add(1, Ordering::SeqCst);
      tokio::time::sleep(Duration::from_millis(delay)).await;
      anyhow::Ok(vec![SystemProcess {
        pid: 1,
        name: String::from("init"),
        exe: String::new(),
        cmd: Vec::new(),
        start_time: 0.0,
        cpu_perc: 0.0,
        mem_mb: 0.0,
        disk_read_kb: 0.0,
        disk_write_kb: 0.0,
      }])
    };
    let slow_server = server_processes("slow-server");
    let other_server = server_processes("other-server");

    let started = std::time::Instant::now();
    let (a, b, other) = tokio::join!(
      processes_or_fetch(&slow_server, slow(300)),
      processes_or_fetch(&slow_server, slow(300)),
      async {
        // While the slow Server is being fetched.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let res = processes_or_fetch(&other_server, slow(0)).await;
        (res, started.elapsed())
      },
    );
    assert_eq!(a.unwrap().len(), 1);
    assert_eq!(b.unwrap().len(), 1);
    // The other Server didn't wait for the slow one.
    let (other, elapsed) = other;
    assert_eq!(other.unwrap().len(), 1);
    assert!(elapsed < Duration::from_millis(250), "{elapsed:?}");
    // The two requests for the slow Server shared one fetch.
    assert_eq!(fetches.load(Ordering::SeqCst), 2);
  }
}
