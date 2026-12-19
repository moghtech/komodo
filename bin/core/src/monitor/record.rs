use std::collections::HashSet;

use komodo_client::entities::stats::{
  SystemStatsRecord, TotalDiskUsage, sum_disk_usage,
};

use crate::state::{db_client, server_status_cache};

/// Records the stats of the Servers refreshed this tick. A Server
/// still refreshing has the stats of an earlier tick cached.
pub async fn record_server_stats(
  ts: i64,
  refreshed: &HashSet<String>,
) {
  let status = server_status_cache().get_values().await;
  let records = status
    .into_iter()
    .filter(|status| refreshed.contains(&status.id))
    .filter_map(|status| {
      let stats = status.system_stats.as_ref()?;

      let TotalDiskUsage {
        used_gb: disk_used_gb,
        total_gb: disk_total_gb,
      } = sum_disk_usage(&stats.disks);

      Some(SystemStatsRecord {
        ts,
        sid: status.id.clone(),
        cpu_perc: stats.cpu_perc,
        load_average: stats.load_average,
        mem_total_gb: stats.mem_total_gb,
        mem_used_gb: stats.mem_used_gb,
        mem_buff_cache_gb: stats.mem_buff_cache_gb,
        mem_zfs_arc_gb: stats.mem_zfs_arc_gb,
        swap_total_gb: stats.swap_total_gb,
        swap_used_gb: stats.swap_used_gb,
        disk_total_gb,
        disk_used_gb,
        disks: stats.disks.clone(),
        network_ingress_bytes: stats.network_ingress_bytes,
        network_egress_bytes: stats.network_egress_bytes,
      })
    })
    .collect::<Vec<_>>();
  if !records.is_empty() {
    let res = db_client().stats.insert_many(records).await;
    if let Err(e) = res {
      error!("failed to record server stats | {e:#}");
    }
  }
}
