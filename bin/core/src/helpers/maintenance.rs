use std::str::FromStr;

use jiff::{
  SignedDuration, Timestamp, ToSpan,
  civil::{Date, DateTime, Time, Weekday},
  tz::TimeZone,
};
use komodo_client::entities::{
  DayOfWeek, MaintenanceScheduleType, MaintenanceWindow,
};

use crate::{
  config::core_config,
  helpers::{status::bad_request, timezone::named_timezone},
};

/// Refuses maintenance windows which can't be evaluated as written,
/// rather than storing them to be read as eg. midnight or Monday.
pub fn validate_maintenance_windows(
  windows: &[MaintenanceWindow],
) -> anyhow::Result<()> {
  for window in windows {
    let invalid = |message: String| {
      bad_request(format!(
        "Maintenance window '{}': {message}",
        window.name
      ))
    };
    if window.hour > 23 {
      return Err(invalid(format!(
        "hour must be 0 - 23, got {}",
        window.hour
      )));
    }
    if window.minute > 59 {
      return Err(invalid(format!(
        "minute must be 0 - 59, got {}",
        window.minute
      )));
    }
    match window.schedule_type {
      MaintenanceScheduleType::Daily => {}
      // Empty is the default, Monday.
      MaintenanceScheduleType::Weekly => {
        if !window.day_of_week.is_empty()
          && DayOfWeek::from_str(&window.day_of_week).is_err()
        {
          return Err(invalid(format!(
            "unknown day of week '{}'",
            window.day_of_week
          )));
        }
      }
      MaintenanceScheduleType::OneTime => {
        if parse_date(&window.date).is_err() {
          return Err(invalid(format!(
            "date must be YYYY-MM-DD, got '{}'",
            window.date
          )));
        }
      }
    }
    if !window.timezone.is_empty()
      && named_timezone(&window.timezone).is_err()
    {
      return Err(invalid(format!(
        "unknown timezone '{}'",
        window.timezone
      )));
    }
  }
  Ok(())
}

/// Check if a timestamp is currently in a maintenance window, given a list of windows.
pub fn is_in_maintenance(
  windows: &[MaintenanceWindow],
  timestamp: i64,
) -> bool {
  windows
    .iter()
    .any(|window| is_maintenance_window_active(window, timestamp))
}

/// Check if the current timestamp falls within this maintenance window
pub fn is_maintenance_window_active(
  window: &MaintenanceWindow,
  timestamp: i64,
) -> bool {
  if !window.enabled {
    return false;
  }

  let timestamp = Timestamp::from_second(timestamp / 1000)
    .unwrap_or_else(|_| Timestamp::now());

  let timezone = match window_timezone(
    &window.timezone,
    &core_config().timezone,
  ) {
    Ok(timezone) => timezone,
    Err(e) => {
      warn!("Failed to parse maintenance window timezone: {e:#}");
      return false;
    }
  };
  let local_dt = timezone.to_datetime(timestamp);
  let local_date = local_dt.date();

  // An hour / minute out of range starts the window at midnight.
  let start_time = Time::new(
    i8::try_from(window.hour).unwrap_or(i8::MAX),
    i8::try_from(window.minute).unwrap_or(i8::MAX),
    0,
    0,
  )
  .unwrap_or(Time::midnight());
  let duration =
    SignedDuration::from_mins(window.duration_minutes.into());
  // Compare full datetimes, so windows which cross midnight
  // (or span multiple days) are handled uniformly.
  let in_window = |start: DateTime| {
    let since_start = local_dt.duration_since(start);
    SignedDuration::ZERO <= since_start && since_start <= duration
  };

  match window.schedule_type {
    MaintenanceScheduleType::Daily => {
      if duration >= SignedDuration::from_hours(24) {
        return true;
      }
      // Today's window, or yesterday's which may still be active.
      in_window(local_date.to_datetime(start_time))
        || in_window(
          local_date.saturating_sub(1.day()).to_datetime(start_time),
        )
    }
    MaintenanceScheduleType::Weekly => {
      let day_of_week =
        DayOfWeek::from_str(&window.day_of_week).unwrap_or_default();
      // The most recent occurrence of the configured day (on or before
      // today), and the one before it for windows longer than a week.
      let days_back =
        local_date.weekday().since(convert_day_of_week(day_of_week));
      let start_date = local_date.saturating_sub(days_back.days());
      in_window(start_date.to_datetime(start_time))
        || in_window(
          start_date.saturating_sub(7.days()).to_datetime(start_time),
        )
    }
    MaintenanceScheduleType::OneTime => {
      match parse_date(&window.date) {
        Ok(maintenance_date) => {
          in_window(maintenance_date.to_datetime(start_time))
        }
        Err(_) => false,
      }
    }
  }
}

/// The zone a window is evaluated in: its own `timezone`, else Core's
/// `timezone` (which `TZ` sets when `KOMODO_TIMEZONE` doesn't), and
/// with neither set the system zone of Core's host. A named zone
/// which doesn't resolve is an error, so the caller leaves the window
/// inactive rather than reading it in another zone.
fn window_timezone(
  window_timezone: &str,
  core_timezone: &str,
) -> anyhow::Result<TimeZone> {
  match (window_timezone, core_timezone) {
    ("", "") => Ok(TimeZone::system()),
    ("", timezone) | (timezone, _) => named_timezone(timezone),
  }
}

/// The date of a `OneTime` window, written `YYYY-MM-DD`.
fn parse_date(date: &str) -> Result<Date, jiff::Error> {
  Date::strptime("%Y-%m-%d", date)
}

fn convert_day_of_week(value: DayOfWeek) -> Weekday {
  match value {
    DayOfWeek::Monday => Weekday::Monday,
    DayOfWeek::Tuesday => Weekday::Tuesday,
    DayOfWeek::Wednesday => Weekday::Wednesday,
    DayOfWeek::Thursday => Weekday::Thursday,
    DayOfWeek::Friday => Weekday::Friday,
    DayOfWeek::Saturday => Weekday::Saturday,
    DayOfWeek::Sunday => Weekday::Sunday,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn weekly(day: &str) -> MaintenanceWindow {
    MaintenanceWindow {
      name: String::from("weekly"),
      description: String::new(),
      schedule_type: MaintenanceScheduleType::Weekly,
      day_of_week: day.to_string(),
      date: String::new(),
      hour: 10,
      minute: 0,
      duration_minutes: 60,
      timezone: String::from("UTC"),
      enabled: true,
    }
  }

  fn daily(
    hour: u8,
    minute: u8,
    duration_minutes: u32,
    timezone: &str,
  ) -> MaintenanceWindow {
    MaintenanceWindow {
      schedule_type: MaintenanceScheduleType::Daily,
      hour,
      minute,
      duration_minutes,
      timezone: timezone.to_string(),
      ..weekly("")
    }
  }

  fn utc_ms(day: i8, hour: i8, minute: i8) -> i64 {
    let local =
      jiff::civil::datetime(2026, 10, day, hour, minute, 0, 0);
    TimeZone::UTC.to_timestamp(local).unwrap().as_millisecond()
  }

  /// The instant `at` (RFC 3339 in UTC) in ms.
  fn ms(at: &str) -> i64 {
    at.parse::<Timestamp>().unwrap().as_millisecond()
  }

  /// The UI writes the full day name. 2026-10-06 is a Tuesday.
  #[test]
  fn weekly_window_is_active_on_its_day_only() {
    let window = weekly("Tuesday");
    assert!(is_maintenance_window_active(&window, utc_ms(6, 10, 30)));
    assert!(!is_maintenance_window_active(
      &window,
      utc_ms(6, 11, 30)
    ));
    // Monday, which an unparsed day used to fall back to.
    assert!(!is_maintenance_window_active(
      &window,
      utc_ms(5, 10, 30)
    ));
  }

  /// A Daily window which crosses midnight is still active the next
  /// day, through yesterday's window. Berlin is UTC+2 in early
  /// October, so 23:30 there is 21:30 UTC.
  #[test]
  fn daily_window_crosses_midnight() {
    let window = daily(23, 30, 60, "Europe/Berlin");
    let active = |at| is_maintenance_window_active(&window, ms(at));
    // 23:29 local, before the start.
    assert!(!active("2026-10-06T21:29:00Z"));
    // 23:45 local.
    assert!(active("2026-10-06T21:45:00Z"));
    // 00:15 local, on the next day.
    assert!(active("2026-10-06T22:15:00Z"));
    // 00:30 local, the end is inside the window.
    assert!(active("2026-10-06T22:30:00Z"));
    // 00:31 local.
    assert!(!active("2026-10-06T22:31:00Z"));
  }

  /// A Weekly window from Sunday night into Monday: on Monday the
  /// window of the day before counts. 2026-10-04 is a Sunday.
  #[test]
  fn weekly_window_crosses_into_the_next_day() {
    let window = MaintenanceWindow {
      hour: 23,
      duration_minutes: 120,
      ..weekly("Sunday")
    };
    let active = |day, hour, minute| {
      is_maintenance_window_active(&window, utc_ms(day, hour, minute))
    };
    assert!(!active(4, 22, 59));
    assert!(active(4, 23, 30));
    // Monday.
    assert!(active(5, 0, 30));
    assert!(active(5, 1, 0));
    assert!(!active(5, 1, 1));
    // Saturday night, the night before the window's day.
    assert!(!active(3, 23, 30));
  }

  #[test]
  fn one_time_window_is_active_on_its_date_only() {
    let window = MaintenanceWindow {
      schedule_type: MaintenanceScheduleType::OneTime,
      date: String::from("2026-12-01"),
      duration_minutes: 30,
      ..weekly("")
    };
    let active = |at| is_maintenance_window_active(&window, ms(at));
    assert!(active("2026-12-01T10:15:00Z"));
    assert!(!active("2026-12-01T09:59:00Z"));
    assert!(!active("2026-12-01T10:31:00Z"));
    // The same time on the day before and the day after.
    assert!(!active("2026-11-30T10:15:00Z"));
    assert!(!active("2026-12-02T10:15:00Z"));
  }

  /// New York skips 02:00 - 03:00 on 2027-03-14: 07:00 UTC is 03:00
  /// EDT. A Daily window from 02:30 for an hour runs from the end of
  /// the gap until 03:30 that day, half its length, as the window's
  /// wall clock times are compared.
  #[test]
  fn daily_window_in_the_spring_forward_gap() {
    let window = daily(2, 30, 60, "America/New_York");
    let active = |at| is_maintenance_window_active(&window, ms(at));
    // The day before: 02:45 EST.
    assert!(active("2027-03-13T07:45:00Z"));
    // 01:59 EST, before the gap.
    assert!(!active("2027-03-14T06:59:00Z"));
    // 03:00 and 03:30 EDT.
    assert!(active("2027-03-14T07:00:00Z"));
    assert!(active("2027-03-14T07:30:00Z"));
    // 03:31 EDT.
    assert!(!active("2027-03-14T07:31:00Z"));
  }

  /// New York repeats 01:00 - 02:00 on 2026-11-01, first in EDT
  /// (05:00 - 06:00 UTC), then in EST (06:00 - 07:00 UTC). A Daily
  /// window from 01:30 is active on both passes.
  #[test]
  fn daily_window_in_the_fall_back_fold() {
    let window = daily(1, 30, 20, "America/New_York");
    let active = |at| is_maintenance_window_active(&window, ms(at));
    // 01:29 EDT.
    assert!(!active("2026-11-01T05:29:00Z"));
    // 01:40 EDT, the first pass.
    assert!(active("2026-11-01T05:40:00Z"));
    // 01:51 EDT.
    assert!(!active("2026-11-01T05:51:00Z"));
    // 01:40 EST, the second pass.
    assert!(active("2026-11-01T06:40:00Z"));
    // 01:51 EST.
    assert!(!active("2026-11-01T06:51:00Z"));
  }

  /// A window without a zone runs in Core's `timezone`, and with
  /// neither set in the system zone of Core's host (not UTC, and not
  /// an error). A zone which doesn't resolve is an error.
  #[test]
  fn a_window_takes_its_zone_then_cores_then_the_systems() {
    let tokyo = named_timezone("Asia/Tokyo").unwrap();
    assert_eq!(window_timezone("", "Asia/Tokyo").unwrap(), tokyo);
    assert_eq!(
      window_timezone("Asia/Tokyo", "Europe/Berlin").unwrap(),
      tokyo
    );
    assert_eq!(window_timezone("", "").unwrap(), TimeZone::system());
    assert!(window_timezone("", "Mars/Base").is_err());
    assert!(window_timezone("Mars/Base", "Asia/Tokyo").is_err());
  }

  #[test]
  fn invalid_maintenance_windows_are_refused() {
    assert!(
      validate_maintenance_windows(&[weekly("Tuesday")]).is_ok()
    );
    // Empty is the default day, Monday.
    assert!(validate_maintenance_windows(&[weekly("")]).is_ok());
    let invalid = |change: fn(&mut MaintenanceWindow)| {
      let mut window = weekly("Tuesday");
      change(&mut window);
      validate_maintenance_windows(&[window]).is_err()
    };
    assert!(invalid(|w| w.hour = 24));
    assert!(invalid(|w| w.minute = 60));
    assert!(invalid(|w| w.day_of_week = String::from("Tuesdy")));
    assert!(invalid(|w| w.timezone = String::from("Mars/Base")));
    assert!(invalid(|w| {
      w.schedule_type = MaintenanceScheduleType::OneTime;
      w.date = String::from("2026-13-01");
    }));
    assert!(!invalid(|w| {
      w.schedule_type = MaintenanceScheduleType::OneTime;
      w.date = String::from("2026-12-01");
    }));
  }
}
