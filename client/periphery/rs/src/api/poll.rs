use komodo_client::entities::{
  docker::DockerLists,
  server::PeripheryInformation,
  stats::{SystemInformation, SystemStats},
};
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};

/// This is the data Core uses to update all Server-related status caches.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(PollStatusResponse)]
#[error(anyhow::Error)]
pub struct PollStatus {
  /// Include system stats
  pub include_stats: bool,
  /// Include docker info
  pub include_docker: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PollStatusResponse {
  pub periphery_info: PeripheryInformation,
  /// Basic system information
  pub system_info: SystemInformation,
  /// Current System Stats (Cpu, Mem, Disk)
  pub system_stats: Option<SystemStats>,
  /// Docker lists. None without a Docker client, or when the
  /// containers couldn't be listed (see `docker_error`).
  pub docker: Option<DockerLists>,
  /// Why the Docker lists are missing although Periphery has a Docker
  /// client: listing the containers failed (eg. the daemon restarts,
  /// or hangs past the request timeout). The containers are what Core
  /// reads the Stack / Deployment states from, so it marks them
  /// unknown then, rather than taking "no containers" for the truth.
  /// Never set by a Periphery before v2.4, and ignored by a Core
  /// before it.
  #[serde(default)]
  pub docker_error: Option<String>,
}
