//! The time zone `km` shows times in and names its backup folders
//! after.

use std::{ffi::OsStr, sync::OnceLock};

use jiff::tz::{TimeZone, TimeZoneDatabase};

/// The zone of `km`'s times, read from `TZ` once.
///
/// A `TZ` which names a zone is looked up in the tz database compiled
/// into `km`, as Core looks up its `timezone` (which `TZ` also sets):
/// the `km` in Core's image, which the Backup Core Database procedure
/// runs, then names the backups in the zone Core's schedules use, and
/// both read the same rules for it. The host's tzdata can't be relied
/// on for this: Debian 13 (the Core image) leaves the older names like
/// `US/Pacific` to `tzdata-legacy`, and a name it lacks was read as
/// UTC. Any other `TZ` (a POSIX rule, a file path), or none, is read
/// as the system reads it, `/etc/localtime` when `TZ` isn't set.
pub fn local_timezone() -> &'static TimeZone {
  static LOCAL: OnceLock<TimeZone> = OnceLock::new();
  LOCAL.get_or_init(|| {
    timezone_from_tz(std::env::var_os("TZ").as_deref())
  })
}

/// [local_timezone] for the given value of `TZ` (`None`: not set).
fn timezone_from_tz(tz: Option<&OsStr>) -> TimeZone {
  if let Some(name) = tz.and_then(OsStr::to_str) {
    // `:America/New_York` is POSIX's way to write the same name.
    let name = name.strip_prefix(':').unwrap_or(name);
    if !name.is_empty()
      && let Ok(timezone) = TimeZoneDatabase::bundled().get(name)
    {
      return timezone;
    }
  }
  // As jiff's `TimeZone::system` falls back: a zone which can't be
  // told behaves like UTC.
  TimeZone::try_system_with_tz_env(tz.map(OsStr::as_encoded_bytes))
    .unwrap_or_else(|_| TimeZone::unknown())
}

#[cfg(test)]
mod tests {
  use jiff::{Timestamp, tz::offset};

  use super::*;

  /// The UTC offset which `TZ=tz` gives at `at` (RFC 3339 in UTC).
  fn offset_at(tz: &str, at: &str) -> jiff::tz::Offset {
    timezone_from_tz(Some(OsStr::new(tz)))
      .to_offset(at.parse::<Timestamp>().unwrap())
  }

  const WINTER: &str = "2026-12-01T00:00:00Z";
  const SUMMER: &str = "2027-07-01T00:00:00Z";

  /// Fails if the name is read from the host's tz database on a
  /// Debian 13 host without `tzdata-legacy` (it was read as UTC
  /// there), or if `tzdb-bundle-always` is dropped from km's jiff.
  #[test]
  fn older_names_resolve_without_the_hosts_tzdata() {
    for name in ["US/Pacific", ":US/Pacific", "America/Los_Angeles"] {
      assert_eq!(offset_at(name, WINTER), offset(-8), "{name}");
      assert_eq!(offset_at(name, SUMMER), offset(-7), "{name}");
    }
    assert_eq!(offset_at("Asia/Tokyo", WINTER), offset(9));
  }

  /// A `TZ` which is no zone name is read as the system reads it.
  #[test]
  fn other_tz_values_are_read_as_the_system_reads_them() {
    // A POSIX rule.
    assert_eq!(
      offset_at("EST5EDT,M3.2.0,M11.1.0", WINTER),
      offset(-5)
    );
    assert_eq!(
      offset_at("EST5EDT,M3.2.0,M11.1.0", SUMMER),
      offset(-4)
    );
    // Set but empty means UTC, as for the C library.
    assert_eq!(offset_at("", WINTER), offset(0));
    // A zone nobody knows behaves like UTC.
    assert_eq!(offset_at("Mars/Base", WINTER), offset(0));
    // Not set: the system zone, `/etc/localtime`.
    assert_eq!(
      timezone_from_tz(None),
      TimeZone::try_system_with_tz_env(None)
        .unwrap_or_else(|_| TimeZone::unknown())
    );
  }
}
