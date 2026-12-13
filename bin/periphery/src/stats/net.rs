//! The network traffic of the host.

use std::collections::HashMap;

/// The bytes received / transmitted by the host's physical interfaces
/// between the last two refreshes.
///
/// Read from `/proc/1/net/dev`: the counters of the network namespace
/// of PID 1, which is the host's on a host install, and in the
/// Periphery container which mounts the host's `/proc` (as the bundled
/// compose file does). `/sys/class/net`, which sysinfo reads, shows the
/// container's own namespace there: its `eth0`, carrying Periphery's
/// own traffic. A container without the `/proc` mount still only sees
/// its own traffic. sysinfo is the fallback where `/proc/1/net/dev`
/// can't be read.
pub struct NetworkTraffic {
  /// The counters (received, transmitted) per interface at the last
  /// refresh, from `/proc/1/net/dev`.
  counters: HashMap<String, (u64, u64)>,
  fallback: sysinfo::Networks,
  /// (received, transmitted) between the last two refreshes.
  traffic: (u64, u64),
}

impl Default for NetworkTraffic {
  fn default() -> Self {
    NetworkTraffic {
      counters: Default::default(),
      // Only fails on a platform sysinfo doesn't support.
      fallback: sysinfo::Networks::new_with_refreshed_list()
        .expect("Failed to initialize sysinfo Networks"),
      traffic: (0, 0),
    }
  }
}

impl NetworkTraffic {
  pub fn refresh(&mut self) {
    // Linux only, elsewhere the read fails.
    if let Ok(contents) = std::fs::read_to_string("/proc/1/net/dev") {
      let counters = parse_net_dev(&contents);
      self.traffic = traffic_between(&self.counters, &counters);
      self.counters = counters;
      return;
    }
    self.fallback.refresh(true);
    self.traffic = self
      .fallback
      .iter()
      .filter(|(name, _)| is_physical(&name.to_string_lossy()))
      .fold((0, 0), |(received, transmitted), (_, network)| {
        (
          received + network.received(),
          transmitted + network.transmitted(),
        )
      });
  }

  /// (received, transmitted) bytes between the last two refreshes.
  pub fn traffic(&self) -> (u64, u64) {
    self.traffic
  }
}

/// Whether the traffic of an interface counts as the host's. Loopback,
/// bridges, the host ends of container / VM links, tunnels, bonds and
/// VLANs carry traffic which a physical interface counts as well (a
/// container sending 100 MB out was counted on its veth, on docker0 and
/// on eth0), or which never leaves the host. Told by name: the host's
/// `/sys/class/net` (where physical interfaces have a `device`) isn't
/// visible from the Periphery container.
fn is_physical(name: &str) -> bool {
  const VIRTUAL_PREFIXES: &[&str] = &[
    "lo",
    "docker",
    "br",
    "veth",
    "virbr",
    "vmbr",
    "vnet",
    "tap",
    "tun",
    "wg",
    "wt",
    "tailscale",
    "zt",
    "cni",
    "flannel",
    "cali",
    "vxlan",
    "kube",
    "bond",
    "lxc",
    "lxd",
  ];
  !VIRTUAL_PREFIXES
    .iter()
    .any(|prefix| name.starts_with(prefix))
    && !name.contains(['.', '@'])
}

/// The counters (received, transmitted bytes) per interface of a
/// `/proc/<pid>/net/dev` file.
fn parse_net_dev(contents: &str) -> HashMap<String, (u64, u64)> {
  contents
    .lines()
    // The two header lines.
    .skip(2)
    .filter_map(|line| {
      let (name, counters) = line.split_once(':')?;
      let mut counters = counters.split_whitespace();
      let received = counters.next()?.parse().ok()?;
      // 8 receive columns, then the transmit ones.
      let transmitted = counters.nth(7)?.parse().ok()?;
      Some((name.trim().to_string(), (received, transmitted)))
    })
    .collect()
}

/// The traffic of the physical interfaces between two readings of
/// their counters. An interface seen for the first time, or whose
/// counters went back (reset), counts nothing for the interval.
fn traffic_between(
  previous: &HashMap<String, (u64, u64)>,
  current: &HashMap<String, (u64, u64)>,
) -> (u64, u64) {
  current
    .iter()
    .filter(|(name, _)| is_physical(name))
    .filter_map(|(name, (received, transmitted))| {
      let (previous_received, previous_transmitted) =
        previous.get(name)?;
      Some((
        received.checked_sub(*previous_received).unwrap_or_default(),
        transmitted
          .checked_sub(*previous_transmitted)
          .unwrap_or_default(),
      ))
    })
    .fold((0, 0), |(received, transmitted), (r, t)| {
      (received + r, transmitted + t)
    })
}

#[cfg(test)]
mod tests {
  use super::*;

  const NET_DEV: &str = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 11391726395 14430383    0    0    0     0          0         0 11391726395 14430383    0    0    0     0       0          0
enp11s0: 3845965029 6204091    0 9682    0     0          0    124661 3379486312 5274263    0    0    0     0       0          0
docker0:  1000  10    0    0    0     0          0         0  2000  20    0    0    0     0       0          0
br-5b50bc7bbbfb:  1000  10    0    0    0     0          0         0  2000  20    0    0    0     0       0          0
veth0dd7bbb:  1000  10    0    0    0     0          0         0  2000  20    0    0    0     0       0          0
  eth0:500 5    0    0    0     0          0         0  700  7    0    0    0     0       0          0
";

  #[test]
  fn net_dev_parses() {
    let counters = parse_net_dev(NET_DEV);
    assert_eq!(counters["lo"], (11391726395, 11391726395));
    assert_eq!(counters["enp11s0"], (3845965029, 3379486312));
    // No space after the colon, as with large counters.
    assert_eq!(counters["eth0"], (500, 700));
    assert_eq!(counters.len(), 6);
  }

  #[test]
  fn only_physical_interfaces_count() {
    for name in
      ["enp11s0", "eth0", "eno1", "ens5", "wlp2s0", "venet0"]
    {
      assert!(is_physical(name), "{name}");
    }
    for name in [
      "lo",
      "docker0",
      "docker_gwbridge",
      "br-5b50bc7bbbfb",
      "br0",
      "veth0dd7bbb",
      "virbr0",
      "vmbr0",
      "vnet0",
      "tap100i0",
      "tun0",
      "tunl0",
      "wg0",
      "wt0",
      "tailscale0",
      "cni0",
      "flannel.1",
      "eth0.100",
      "bond0",
    ] {
      assert!(!is_physical(name), "{name}");
    }

    let previous = parse_net_dev(NET_DEV);
    let mut current = previous.clone();
    // A container sending 100 bytes out: counted on its veth, on
    // docker0 and on the physical interface.
    for name in ["veth0dd7bbb", "docker0", "enp11s0"] {
      current.get_mut(name).unwrap().1 += 100;
    }
    current.get_mut("lo").unwrap().0 += 5000;
    current.get_mut("eth0").unwrap().0 += 30;
    assert_eq!(traffic_between(&previous, &current), (30, 100));
    // A counter which went back counts nothing, nor does a new
    // interface.
    current.get_mut("eth0").unwrap().0 = 0;
    current.insert(String::from("ens5"), (999, 999));
    assert_eq!(traffic_between(&previous, &current), (0, 100));
    // Nothing to compare with yet.
    assert_eq!(traffic_between(&HashMap::new(), &current), (0, 0));
  }
}
