use std::{str::FromStr, sync::OnceLock};

use anyhow::Context;
use chrono::{Datelike, Local};
use komodo_client::entities::{
  DayOfWeek, MaintenanceScheduleType, MaintenanceWindow,
};

use crate::config::core_config;

/// Serializes the key rotations of Core and the Servers
/// (RotateCoreKeys, RotateAllServerKeys, RotateServerKeys).
/// Overlapping rotations can store a Server public key which
/// isn't the one its Periphery ends up with, disconnecting it.
pub fn key_rotation_lock() -> &'static tokio::sync::Mutex<()> {
  static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
  LOCK.get_or_init(Default::default)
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
