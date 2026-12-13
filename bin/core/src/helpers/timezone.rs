use anyhow::Context;
use jiff::tz::{TimeZone, TimeZoneDatabase};

/// The timezone with the TZ identifier `name`, eg. `America/New_York`.
///
/// Read from the tz database compiled into Core rather than the one
/// on the host, so every identifier resolves wherever Core runs: the
/// `tzdata` of Debian 13 (the Core image) leaves the older ones like
/// `US/Eastern` to `tzdata-legacy`.
pub fn named_timezone(name: &str) -> anyhow::Result<TimeZone> {
  TimeZoneDatabase::bundled()
    .get(name)
    .context("Failed to parse timezone")
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Fails if the lookup reads the tz database of a Debian 13 host
  /// (or if `tzdb-bundle-always` is dropped from the jiff features).
  #[test]
  fn older_identifiers_resolve() {
    for name in [
      "America/New_York",
      "Etc/UTC",
      "UTC",
      "US/Eastern",
      "US/Pacific",
      "Asia/Calcutta",
      "Europe/Kiev",
      "EST5EDT",
      "Japan",
      "GB",
    ] {
      assert!(named_timezone(name).is_ok(), "{name}");
    }
  }

  #[test]
  fn unknown_identifiers_are_rejected() {
    for name in
      ["", "Not/AZone", "UTC+5", "+05:00", " America/New_York"]
    {
      assert!(named_timezone(name).is_err(), "{name:?}");
    }
  }
}
