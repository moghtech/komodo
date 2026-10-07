use std::{str::FromStr, sync::OnceLock};

use anyhow::Context;
use chrono::{Datelike, Local};
use komodo_client::entities::{
  DayOfWeek, MaintenanceScheduleType, MaintenanceWindow,
};

use crate::{config::core_config, helpers::status::bad_request};

/// Serializes the key rotations of Core and the Servers
/// (RotateCoreKeys, RotateAllServerKeys, RotateServerKeys).
/// Overlapping rotations can store a Server public key which
/// isn't the one its Periphery ends up with, disconnecting it.
pub fn key_rotation_lock() -> &'static tokio::sync::Mutex<()> {
  static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
}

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
        if chrono::NaiveDate::parse_from_str(&window.date, "%Y-%m-%d")
          .is_err()
        {
          return Err(invalid(format!(
            "date must be YYYY-MM-DD, got '{}'",
            window.date
          )));
        }
      }
    }
    if !window.timezone.is_empty()
      && window.timezone.parse::<chrono_tz::Tz>().is_err()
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

  let dt = chrono::DateTime::from_timestamp(timestamp / 1000, 0)
    .unwrap_or_else(chrono::Utc::now);

  let (local_time, local_date) =
    match (window.timezone.as_str(), core_config().timezone.as_str())
    {
      ("", "") => {
        let local_dt = dt.with_timezone(&Local);
        (local_dt.time(), local_dt.date_naive())
      }
      ("", timezone) | (timezone, _) => {
        let tz: chrono_tz::Tz = match timezone
          .parse()
          .context("Failed to parse timezone")
        {
          Ok(tz) => tz,
          Err(e) => {
            warn!(
              "Failed to parse maintenance window timezone: {e:#}"
            );
            return false;
          }
        };
        let local_dt = dt.with_timezone(&tz);
        (local_dt.time(), local_dt.date_naive())
      }
    };

  let start_time = chrono::NaiveTime::from_hms_opt(
    window.hour as u32,
    window.minute as u32,
    0,
  )
  .unwrap_or(chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap());
  let duration =
    chrono::Duration::minutes(window.duration_minutes as i64);
  // Compare full datetimes, so windows which cross midnight
  // (or span multiple days) are handled uniformly.
  let local_dt = local_date.and_time(local_time);
  let in_window = |start: chrono::NaiveDateTime| {
    start <= local_dt && local_dt <= start + duration
  };

  match window.schedule_type {
    MaintenanceScheduleType::Daily => {
      if duration >= chrono::Duration::days(1) {
        return true;
      }
      // Today's window, or yesterday's which may still be active.
      in_window(local_date.and_time(start_time))
        || in_window(
          (local_date - chrono::Duration::days(1))
            .and_time(start_time),
        )
    }
    MaintenanceScheduleType::Weekly => {
      let day_of_week =
        DayOfWeek::from_str(&window.day_of_week).unwrap_or_default();
      // The most recent occurrence of the configured day (on or before
      // today), and the one before it for windows longer than a week.
      let days_back = (0..7).find(|days_back| {
        convert_day_of_week(
          (local_date - chrono::Duration::days(*days_back)).weekday(),
        ) == day_of_week
      });
      let Some(days_back) = days_back else {
        return false;
      };
      let start_date = local_date - chrono::Duration::days(days_back);
      in_window(start_date.and_time(start_time))
        || in_window(
          (start_date - chrono::Duration::days(7))
            .and_time(start_time),
        )
    }
    MaintenanceScheduleType::OneTime => {
      match chrono::NaiveDate::parse_from_str(
        &window.date,
        "%Y-%m-%d",
      ) {
        Ok(maintenance_date) => {
          in_window(maintenance_date.and_time(start_time))
        }
        Err(_) => false,
      }
    }
  }
}

fn convert_day_of_week(value: chrono::Weekday) -> DayOfWeek {
  match value {
    chrono::Weekday::Mon => DayOfWeek::Monday,
    chrono::Weekday::Tue => DayOfWeek::Tuesday,
    chrono::Weekday::Wed => DayOfWeek::Wednesday,
    chrono::Weekday::Thu => DayOfWeek::Thursday,
    chrono::Weekday::Fri => DayOfWeek::Friday,
    chrono::Weekday::Sat => DayOfWeek::Saturday,
    chrono::Weekday::Sun => DayOfWeek::Sunday,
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

  fn utc_ms(day: u32, hour: u32, minute: u32) -> i64 {
    chrono::NaiveDate::from_ymd_opt(2026, 10, day)
      .unwrap()
      .and_hms_opt(hour, minute, 0)
      .unwrap()
      .and_utc()
      .timestamp_millis()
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
