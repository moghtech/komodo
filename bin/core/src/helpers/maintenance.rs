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

  let timezone =
    match (window.timezone.as_str(), core_config().timezone.as_str())
    {
      ("", "") => TimeZone::system(),
      ("", timezone) | (timezone, _) => {
        match named_timezone(timezone) {
          Ok(timezone) => timezone,
          Err(e) => {
            warn!(
              "Failed to parse maintenance window timezone: {e:#}"
            );
            return false;
          }
        }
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

  fn utc_ms(day: i8, hour: i8, minute: i8) -> i64 {
    let local =
      jiff::civil::datetime(2026, 10, day, hour, minute, 0, 0);
    TimeZone::UTC.to_timestamp(local).unwrap().as_millisecond()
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
