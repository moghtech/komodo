use std::cmp::Ordering;

use async_timing_util::wait_until_timelength;
use komodo_client::entities::stats::{
  SingleDiskUsage, SystemInformation, SystemLoadAverage,
  SystemProcess, SystemStats,
};
use sysinfo::{
  CpuRefreshKind, MemoryRefreshKind, ProcessRefreshKind,
  ProcessesToUpdate, RefreshKind, System, UpdateKind,
};

use crate::{config::periphery_config, state::stats_client};

mod mem;
mod net;

/// This should be called before starting the server in main.rs.
/// Keeps the cached stats up to date
pub fn spawn_polling_thread() {
  // Initialized here rather than in the task, so that a platform
  // sysinfo doesn't support fails startup instead of just the task.
  let client = stats_client();
  tokio::spawn(async move {
    let polling_rate = periphery_config()
      .stats_polling_rate
      .to_string()
      .parse()
      .expect("invalid stats polling rate");
    loop {
      let ts = wait_until_timelength(polling_rate, 1).await;
      let mut client = client.write().await;
      client.refresh();
      client.stats = client.get_system_stats();
      client.stats.refresh_ts = ts as i64;
    }
  });
}

pub struct StatsClient {
  /// Cached system stats
  pub stats: SystemStats,
  /// Cached system information
  pub info: SystemInformation,

  // the handles used to get the stats
  system: sysinfo::System,
  disks: sysinfo::Disks,
  network: net::NetworkTraffic,
}

const BYTES_PER_GB: f64 = 1073741824.0;
const BYTES_PER_MB: f64 = 1048576.0;
const BYTES_PER_KB: f64 = 1024.0;

impl Default for StatsClient {
  fn default() -> Self {
    // These only fail on a platform sysinfo doesn't support.
    let system = sysinfo::System::new_with_specifics(
      RefreshKind::nothing()
        .with_cpu(CpuRefreshKind::everything())
        .with_memory(MemoryRefreshKind::everything())
        .with_processes(process_refresh_kind()),
    )
    .expect("Failed to initialize sysinfo System");
    let disks = sysinfo::Disks::new_with_refreshed_list()
      .expect("Failed to initialize sysinfo Disks");
    let stats = SystemStats {
      polling_rate: periphery_config().stats_polling_rate,
      ..Default::default()
    };
    StatsClient {
      info: get_system_information(&system),
      system,
      disks,
      network: Default::default(),
      stats,
    }
  }
}

impl StatsClient {
  fn refresh(&mut self) {
    self.system.refresh_cpu_all();
    self.system.refresh_memory();
    self.system.refresh_processes_specifics(
      ProcessesToUpdate::All,
      true,
      process_refresh_kind(),
    );
    self.disks.refresh(true);
    self.network.refresh();
  }

  pub fn get_system_stats(&self) -> SystemStats {
    let memory = mem::read(&self.system);

    let (network_ingress_bytes, network_egress_bytes) =
      self.network.traffic();

    // Zeros where unsupported (Windows).
    let load_avg = System::load_average().unwrap_or_default();

    SystemStats {
      cpu_perc: self.system.global_cpu_usage(),
      load_average: SystemLoadAverage {
        one: load_avg.one,
        five: load_avg.five,
        fifteen: load_avg.fifteen,
      },
      mem_free_gb: memory.free as f64 / BYTES_PER_GB,
      mem_used_gb: memory.used as f64 / BYTES_PER_GB,
      mem_total_gb: memory.total as f64 / BYTES_PER_GB,
      mem_buff_cache_gb: memory.buff_cache as f64 / BYTES_PER_GB,
      mem_zfs_arc_gb: memory.zfs_arc as f64 / BYTES_PER_GB,
      swap_total_gb: self.system.total_swap() as f64 / BYTES_PER_GB,
      swap_used_gb: self.system.used_swap() as f64 / BYTES_PER_GB,
      network_ingress_bytes: network_ingress_bytes as f64,
      network_egress_bytes: network_egress_bytes as f64,
      disks: self.get_disks(),
      polling_rate: self.stats.polling_rate,
      refresh_ts: self.stats.refresh_ts,
      refresh_list_ts: self.stats.refresh_list_ts,
    }
  }

  fn get_disks(&self) -> Vec<SingleDiskUsage> {
    let config = periphery_config();
    self
      .disks
      .iter()
      .filter(|d| {
        if d.file_system() == "overlay" {
          return false;
        }
        let path = d.mount_point();
        for mount in config.exclude_disk_mounts.iter() {
          if path == mount {
            return false;
          }
        }
        if config.include_disk_mounts.is_empty() {
          return true;
        }
        for mount in config.include_disk_mounts.iter() {
          if path == mount {
            return true;
          }
        }
        false
      })
      .map(|disk| {
        let file_system =
          disk.file_system().to_string_lossy().to_string();
        let disk_total = disk.total_space() as f64 / BYTES_PER_GB;
        let disk_free = disk.available_space() as f64 / BYTES_PER_GB;
        SingleDiskUsage {
          mount: disk.mount_point().to_owned(),
          used_gb: disk_total - disk_free,
          total_gb: disk_total,
          file_system,
        }
      })
      .collect()
  }

  pub fn get_processes(&self) -> Vec<SystemProcess> {
    let mut procs: Vec<_> = self
      .system
      .processes()
      .iter()
      .map(|(pid, p)| {
        let disk_usage = p.disk_usage();
        SystemProcess {
          pid: pid.as_u32(),
          name: p.name().to_string_lossy().to_string(),
          exe: p
            .exe()
            .map(|exe| exe.to_str().unwrap_or_default())
            .unwrap_or_default()
            .to_string(),
          cmd: p
            .cmd()
            .iter()
            .map(|cmd| cmd.to_string_lossy().to_string())
            .collect(),
          start_time: (p.start_time() * 1000) as f64,
          cpu_perc: p.cpu_usage(),
          mem_mb: p.memory() as f64 / BYTES_PER_MB,
          disk_read_kb: disk_usage.read_bytes as f64 / BYTES_PER_KB,
          disk_write_kb: disk_usage.written_bytes as f64
            / BYTES_PER_KB,
        }
      })
      .collect();
    procs.sort_by(|a, b| {
      if a.cpu_perc > b.cpu_perc {
        Ordering::Less
      } else {
        Ordering::Greater
      }
    });
    procs
  }
}

/// What a stats tick refreshes of each process: what
/// [StatsClient::get_processes] reads (the name and start time come
/// with every refresh), nothing more.
///
/// `ProcessRefreshKind::everything()` also read each new process's
/// environment, cwd, root and user (kept in Periphery's memory, the
/// environment of every process on the host, never read), and since
/// sysinfo 0.40 its GPU usage: on Linux a walk of `/proc/<pid>/fd`
/// with a `statx` per descriptor, of every process, on every tick.
fn process_refresh_kind() -> ProcessRefreshKind {
  ProcessRefreshKind::nothing()
    .without_tasks()
    .with_cpu()
    .with_memory()
    .with_disk_usage()
    .with_exe(UpdateKind::OnlyIfNotSet)
    .with_cmd(UpdateKind::OnlyIfNotSet)
}

fn get_system_information(
  sys: &sysinfo::System,
) -> SystemInformation {
  SystemInformation {
    name: System::name().ok(),
    os: System::long_os_version().ok(),
    kernel: System::kernel_version().ok(),
    host_name: System::host_name().ok(),
    core_count: System::physical_core_count().ok().map(|c| c as u32),
    logical_core_count: Some(sys.cpus().len() as u32),
    cpu_brand: sys
      .cpus()
      .iter()
      .next()
      .map(|cpu| cpu.brand().to_string())
      .unwrap_or_default(),
    cpu_arch: System::cpu_arch(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A tick refreshes what the process list shows, and none of the
  /// rest: no GPU pass, no environment / cwd / root / user.
  #[test]
  fn processes_refresh_only_what_periphery_reads() {
    let kind = process_refresh_kind();
    assert!(kind.cpu() && kind.memory() && kind.disk_usage());
    assert_eq!(kind.exe(), UpdateKind::OnlyIfNotSet);
    assert_eq!(kind.cmd(), UpdateKind::OnlyIfNotSet);
    assert!(!kind.gpu_usage() && !kind.gpu_memory());
    assert!(!kind.tasks());
    for unread in
      [kind.environ(), kind.cwd(), kind.root(), kind.user()]
    {
      assert_eq!(unread, UpdateKind::Never);
    }

    let mut system = System::new().unwrap();
    system.refresh_processes_specifics(
      ProcessesToUpdate::All,
      true,
      kind,
    );
    let pid = sysinfo::get_current_pid().unwrap();
    // Nothing unread is held.
    let own = system.process(pid).unwrap();
    assert!(own.environ().is_empty());
    assert!(own.cwd().is_none());

    // What the process list shows is there, for this process.
    let client = StatsClient {
      stats: Default::default(),
      info: Default::default(),
      system,
      disks: sysinfo::Disks::new().unwrap(),
      network: Default::default(),
    };
    let processes = client.get_processes();
    let own = processes
      .iter()
      .find(|process| process.pid == pid.as_u32())
      .unwrap();
    assert!(!own.name.is_empty(), "{own:?}");
    assert!(!own.exe.is_empty(), "{own:?}");
    assert!(!own.cmd.is_empty(), "{own:?}");
    assert!(own.start_time > 0.0, "{own:?}");
    assert!(own.mem_mb > 0.0, "{own:?}");
  }
}
