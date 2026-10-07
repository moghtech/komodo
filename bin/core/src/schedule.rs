use std::{
  collections::HashMap,
  sync::{OnceLock, RwLock},
};

use anyhow::{Context, anyhow};
use async_timing_util::Timelength;
use chrono::Local;
use croner::{Cron, parser::CronParser};
use database::mungos::find::find_collect;
use formatting::format_serror;
use komodo_client::{
  api::execute::{RunAction, RunProcedure},
  entities::{
    ResourceTarget, ResourceTargetVariant, ScheduleFormat,
    action::Action,
    alert::{Alert, AlertData, SeverityLevel},
    komodo_timestamp,
    procedure::Procedure,
    resource::Resource,
    user::{action_user, procedure_user},
  },
};
use mogh_resolver::Resolve;
use uuid::Uuid;

use crate::{
  alert::send_alerts,
  api::execute::{ExecuteArgs, ExecuteRequest},
  config::core_config,
  helpers::{
    query::id_or_name_filter,
    update::{handle_resolve_result, init_execution_update},
  },
  resource::KomodoResource,
  state::db_client,
};

pub fn spawn_schedule_executor() {
  // Arms the schedules of every Procedure / Action, retrying until
  // they can be read: one not armed now would otherwise wait for an
  // edit of its resource, or a restart.
  tokio::spawn(async move {
    let mut retry = std::time::Duration::from_secs(1);
    while let Err(e) = update_schedules().await {
      error!(
        "Failed to load the schedules, retrying in {retry:?} | {e:#}"
      );
      tokio::time::sleep(retry).await;
      retry = (retry * 2).min(std::time::Duration::from_secs(60));
    }
  });
  // Executor thread
  tokio::spawn(async move {
    loop {
      let current_time = async_timing_util::wait_until_timelength(
        Timelength::OneSecond,
        0,
      )
      .await as i64;
      let mut lock = schedules().write().unwrap();
      let drained = lock.drain().collect::<Vec<_>>();
      for (target, next_run) in drained {
        match next_run {
          Ok(next_run_time) if current_time >= next_run_time => {
            tokio::spawn(async move {
              match target {
                ResourceTarget::Action(id) => {
                  let Some(action) =
                    get_scheduled_resource::<Action>(
                      &id,
                      current_time + SCHEDULE_RETRY_MS,
                    )
                    .await
                  else {
                    return;
                  };

                  // Schedule the next run before running, so any
                  // schedule change made during the run is authoritative.
                  update_schedule(&action);

                  if action.config.schedule_alert {
                    let alert = Alert {
                      id: Default::default(),
                      target: ResourceTarget::Action(id.clone()),
                      ts: komodo_timestamp(),
                      resolved_ts: Some(komodo_timestamp()),
                      resolved: true,
                      level: SeverityLevel::Ok,
                      data: AlertData::ScheduleRun {
                        resource_type: ResourceTargetVariant::Action,
                        id: id.clone(),
                        name: action.name.clone(),
                      },
                    };
                    send_alerts(&[alert]).await
                  }

                  let request =
                    ExecuteRequest::RunAction(RunAction {
                      action: id.clone(),
                      args: Default::default(),
                    });
                  let update = match init_execution_update(
                    &request,
                    action_user(),
                  )
                  .await
                  {
                    Ok(update) => update,
                    Err(e) => {
                      error!(
                        "Failed to make update for scheduled action run, action {id} is not being run | {e:#}"
                      );
                      return;
                    }
                  };

                  let ExecuteRequest::RunAction(request) = request
                  else {
                    unreachable!()
                  };

                  let update_id = update.id.clone();
                  // Finalize the update on Err, it is not
                  // going through the /execute handler monitor.
                  if let Err(e) = handle_resolve_result(
                    request
                      .resolve(&ExecuteArgs {
                        user: action_user().to_owned(),
                        update,
                        task_id: Uuid::new_v4(),
                      })
                      .await
                      .map_err(|e| e.error),
                    &update_id,
                  )
                  .await
                  {
                    warn!(
                      "Scheduled action run on {id} failed | {e:?}"
                    );
                  }
                }
                ResourceTarget::Procedure(id) => {
                  let Some(procedure) =
                    get_scheduled_resource::<Procedure>(
                      &id,
                      current_time + SCHEDULE_RETRY_MS,
                    )
                    .await
                  else {
                    return;
                  };

                  // Schedule the next run before running, so any
                  // schedule change made during the run is authoritative.
                  update_schedule(&procedure);

                  if procedure.config.schedule_alert {
                    let alert = Alert {
                      id: Default::default(),
                      target: ResourceTarget::Procedure(id.clone()),
                      ts: komodo_timestamp(),
                      resolved_ts: Some(komodo_timestamp()),
                      resolved: true,
                      level: SeverityLevel::Ok,
                      data: AlertData::ScheduleRun {
                        resource_type:
                          ResourceTargetVariant::Procedure,
                        id: id.clone(),
                        name: procedure.name.clone(),
                      },
                    };
                    send_alerts(&[alert]).await
                  }

                  let request =
                    ExecuteRequest::RunProcedure(RunProcedure {
                      procedure: id.clone(),
                    });
                  let update = match init_execution_update(
                    &request,
                    procedure_user(),
                  )
                  .await
                  {
                    Ok(update) => update,
                    Err(e) => {
                      error!(
                        "Failed to make update for scheduled procedure run, procedure {id} is not being run | {e:#}"
                      );
                      return;
                    }
                  };

                  let ExecuteRequest::RunProcedure(request) = request
                  else {
                    unreachable!()
                  };
                  let update_id = update.id.clone();
                  // Finalize the update on Err, it is not
                  // going through the /execute handler monitor.
                  if let Err(e) = handle_resolve_result(
                    request
                      .resolve(&ExecuteArgs {
                        user: procedure_user().to_owned(),
                        update,
                        task_id: Uuid::new_v4(),
                      })
                      .await
                      .map_err(|e| e.error),
                    &update_id,
                  )
                  .await
                  {
                    warn!(
                      "Scheduled procedure run on {id} failed | {e:?}"
                    );
                  }
                }
                _ => unreachable!(),
              }
            });
          }
          other => {
            lock.insert(target, other);
            continue;
          }
        };
      }
    }
  });
}

/// A due schedule whose resource cannot be read is retried after this
/// delay, instead of being dropped.
const SCHEDULE_RETRY_MS: i64 = 60_000;

/// Loads the resource for a schedule which is due to run.
///
/// The due entry has already been drained from the schedule map, and
/// the caller is what re-arms it. So a database error has to put the
/// schedule back here, or it is silently lost until Core restarts
/// (`update_schedules` only runs at startup).
async fn get_scheduled_resource<T: KomodoResource>(
  id: &str,
  retry_at: UnixTimestampMs,
) -> Option<Resource<T::Config, T::Info>> {
  match T::coll().find_one(id_or_name_filter(id)).await {
    Ok(Some(resource)) => Some(resource),
    // Deleted since the schedule was armed. `post_delete` already
    // cancels the schedule, so leaving it off the map is correct.
    Ok(None) => {
      info!(
        "Scheduled {} run on {id} skipped, resource no longer exists",
        T::resource_type()
      );
      None
    }
    Err(e) => {
      warn!(
        "Scheduled {} run on {id} failed | failed to get resource, retrying | {e:?}",
        T::resource_type()
      );
      schedules()
        .write()
        .unwrap()
        .insert(T::resource_target(id), Ok(retry_at));
      None
    }
  }
}

type UnixTimestampMs = i64;
type Schedules =
  HashMap<ResourceTarget, Result<UnixTimestampMs, String>>;

fn schedules() -> &'static RwLock<Schedules> {
  static SCHEDULES: OnceLock<RwLock<Schedules>> = OnceLock::new();
  SCHEDULES.get_or_init(Default::default)
}

pub fn get_schedule_item_info(
  target: &ResourceTarget,
) -> (Option<i64>, Option<String>) {
  match schedules().read().unwrap().get(target) {
    Some(Ok(time)) => (Some(*time), None),
    Some(Err(e)) => (None, Some(e.clone())),
    None => (None, None),
  }
}

pub fn cancel_schedule(target: &ResourceTarget) {
  schedules().write().unwrap().remove(target);
}

/// Re/arms the schedule of every Procedure / Action. Changes nothing
/// if they can't be read.
pub async fn update_schedules() -> anyhow::Result<()> {
  let (procedures, actions) = tokio::try_join!(
    async {
      find_collect(&db_client().procedures, None, None)
        .await
        .context("failed to get all procedures from db")
    },
    async {
      find_collect(&db_client().actions, None, None)
        .await
        .context("failed to get all actions from db")
    },
  )?;
  // clear out any schedules which don't match to existing resources
  {
    let mut lock = schedules().write().unwrap();
    lock.retain(|target, _| match target {
      ResourceTarget::Action(id) => {
        actions.iter().any(|action| &action.id == id)
      }
      ResourceTarget::Procedure(id) => {
        procedures.iter().any(|procedure| &procedure.id == id)
      }
      _ => unreachable!(),
    });
  }
  for procedure in procedures {
    update_schedule(&procedure);
  }
  for action in actions {
    update_schedule(&action);
  }
  Ok(())
}

/// Re/spawns the schedule for the given procedure
pub fn update_schedule(schedule: impl HasSchedule) {
  // Cancel any existing schedule for the procedure
  cancel_schedule(&schedule.target());

  if !schedule.enabled() || schedule.schedule().is_empty() {
    return;
  }

  schedules().write().unwrap().insert(
    schedule.target(),
    find_next_occurrence(schedule)
      .map_err(|e| format_serror(&e.into())),
  );
}

fn cron_parser() -> &'static CronParser {
  static CRON_PARSER: OnceLock<CronParser> = OnceLock::new();
  CRON_PARSER.get_or_init(|| {
    CronParser::builder()
      .seconds(croner::parser::Seconds::Required)
      .dom_and_dow(true)
      // croner v4 requires .sloppy_ranges(true) to accept shortcut
      // step syntax produced by english_to_cron.
      // https://github.com/moghtech/komodo/issues/1616
      .sloppy_ranges(true)
      .build()
  })
}

/// Finds the next run occurence in UTC ms.
fn find_next_occurrence(
  schedule: impl HasSchedule,
) -> anyhow::Result<i64> {
  let cron =
    parse_schedule_cron(schedule.format(), schedule.schedule())?;
  // The resource timezone wins, falling back to the Core timezone,
  // and finally to the system local timezone when both are empty.
  let timezone =
    match (schedule.timezone(), core_config().timezone.as_str()) {
      ("", "") => "",
      ("", timezone) | (timezone, _) => timezone,
    };
  next_occurrence_ms(&cron, timezone)
}

/// Parses the schedule expression into a [Cron],
/// first converting from english if the format calls for it.
fn parse_schedule_cron(
  format: ScheduleFormat,
  schedule: &str,
) -> anyhow::Result<Cron> {
  match format {
    ScheduleFormat::Cron => cron_parser()
      .parse(schedule)
      .context("Invalid CRON schedule"),
    ScheduleFormat::English => {
      let cron = english_to_cron::str_cron_syntax(schedule)
        .map_err(|e| {
          anyhow!("Failed to parse english to cron | {e:?}")
        })?
        .split(' ')
        // croner does not accept year
        .take(6)
        .collect::<Vec<_>>()
        .join(" ");
      cron_parser()
        .parse(&cron)
        .with_context(|| format!("English expression produced invalid CRON schedule | produced: {cron}"))
    }
  }
}

/// Finds the next occurrence of the cron after now, in UTC ms.
/// An empty `timezone` uses the system local timezone.
fn next_occurrence_ms(
  cron: &Cron,
  timezone: &str,
) -> anyhow::Result<i64> {
  next_occurrence_ms_after(cron, timezone, chrono::Utc::now())
}

/// Finds the next occurrence of the cron strictly after `after`, in UTC ms.
fn next_occurrence_ms_after(
  cron: &Cron,
  timezone: &str,
  after: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<i64> {
  let next = if timezone.is_empty() {
    let tz_time = after.with_timezone(&Local);
    cron
      .find_next_occurrence(&tz_time, false)
      .context("Failed to find next run time")?
      .timestamp_millis()
  } else {
    let tz: chrono_tz::Tz =
      timezone.parse().context("Failed to parse timezone")?;
    let tz_time = after.with_timezone(&tz);
    cron
      .find_next_occurrence(&tz_time, false)
      .context("Failed to find next run time")?
      .timestamp_millis()
  };
  Ok(next)
}

pub trait HasSchedule {
  fn target(&self) -> ResourceTarget;
  fn enabled(&self) -> bool;
  fn format(&self) -> ScheduleFormat;
  fn schedule(&self) -> &str;
  fn timezone(&self) -> &str;
}

impl HasSchedule for &Procedure {
  fn target(&self) -> ResourceTarget {
    ResourceTarget::Procedure(self.id.clone())
  }
  fn enabled(&self) -> bool {
    self.config.schedule_enabled
  }
  fn format(&self) -> ScheduleFormat {
    self.config.schedule_format
  }
  fn schedule(&self) -> &str {
    &self.config.schedule
  }
  fn timezone(&self) -> &str {
    &self.config.schedule_timezone
  }
}

impl HasSchedule for &Action {
  fn target(&self) -> ResourceTarget {
    ResourceTarget::Action(self.id.clone())
  }
  fn enabled(&self) -> bool {
    self.config.schedule_enabled
  }
  fn format(&self) -> ScheduleFormat {
    self.config.schedule_format
  }
  fn schedule(&self) -> &str {
    &self.config.schedule
  }
  fn timezone(&self) -> &str {
    &self.config.schedule_timezone
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// English expressions Komodo users are likely to write, alongside
  /// the CRON that english_to_cron produces for them today.
  /// The produced CRON must stay parsable by croner - a croner bump
  /// tightening its syntax broke this before:
  /// https://github.com/moghtech/komodo/issues/1616
  /// The `0/N` steps below are the ones that regressed: croner v4
  /// rejects single number steps unless `.sloppy_ranges(true)` is set.
  const ENGLISH_CASES: &[(&str, &str)] = &[
    // Seconds
    ("Run second", "* * * * * ?"),
    ("every 5 second", "0/5 * * * * ?"),
    ("every 5 second on september", "0/5 * * * SEP ?"),
    ("Every 2 seconds, only on thursday", "0/2 * * ? * THU"),
    ("Run every 2 second on the 12th day", "0/2 0 0 12 * ?"),
    (
      "Run every 2 second on Monday thursday",
      "0/2 * * ? * MON,THU",
    ),
    (
      "Run every 10 seconds Monday through thursday between 6:00 am and 8:00 pm",
      "0/10 * 6-20 ? * MON-THU",
    ),
    (
      "Run every 30 seconds only on weekends",
      "0/30 * * ? * SAT,SUN",
    ),
    // Minutes
    ("Run every minute", "0 * * * * ?"),
    ("Run every 5 minutes", "0 0/5 * * * ?"),
    ("Run every 15 minutes", "0 0/15 * * * ?"),
    ("every minutes on thursday", "0 * * ? * THU"),
    ("every 2 minutes on Thursday", "0 0/2 * ? * THU"),
    (
      "Run every 10 minutes Monday through Friday every month",
      "0 0/10 * ? * MON-FRI",
    ),
    (
      "Run every 5 minutes Monday through Thursday between 6:00 am and 9:00 am",
      "0 0/5 6-9 ? * MON-THU",
    ),
    ("Every 5 minutes, only on Friday", "0 0/5 * ? * FRI"),
    // Hours
    ("Run every hour", "0 0 * * * ?"),
    ("Run every 3 hours", "0 0 0/3 * * ?"),
    (
      "Run every 6 hours, starting at 1:00 pm on day Monday",
      "0 0 0/6 ? * MON",
    ),
    ("Run every 1 hour only on weekends", "0 0 0/1 ? * SAT,SUN"),
    ("Run every hour only on Monday", "0 0 * ? * MON"),
    (
      "2pm on Tuesday, Wednesday and Thursday",
      "0 0 14 ? * TUE,WED,THU",
    ),
    // Days
    ("Run every day", "0 0 0 */1 * ?"),
    ("Run every 4 days", "0 0 0 */4 * ?"),
    ("Every day at 03:00", "0 0 3 */1 * ?"),
    ("every day at 4:00 pm", "0 0 16 */1 * ?"),
    ("every 2 day at 4:00 pm", "0 0 16 */2 * ?"),
    (
      "every 5 day at 4:30 pm only in September",
      "0 30 16 */5 SEP ?",
    ),
    (
      "every 5 day at 4:30 pm Monday through Thursday",
      "0 30 16 ? * MON-THU",
    ),
    ("Run every day from January to March", "0 0 0 */1 JAN-MAR ?"),
    ("Run every 3 days at noon", "0 0 12 */3 * ?"),
    ("Run every 2nd day of the month", "0 0 0 2 * ?"),
    // Month
    (
      "Run every minute from January to March",
      "0 * * * JAN-MAR ?",
    ),
    ("Run every hours from January to March", "0 0 * * JAN-MAR ?"),
    // Year - the year field is dropped before croner sees it
    (
      "every 2 day from January to August in 2020 and 2024",
      "0 0 0 */2 JAN-AUG ?",
    ),
    // Specific times
    ("Run at 10:00 am", "0 0 10 * * ?"),
    ("Run at 12:15 pm", "0 15 12 * * ?"),
    (
      "Run at 6:00 pm every Monday through Friday",
      "0 0 18 ? * MON-FRI",
    ),
    ("Run at noon every Sunday", "0 0 12 ? * SUN"),
    ("Every Monday at 09:00", "0 0 9 ? * MON"),
    (
      "At midnight on the 1st and 15th of the month",
      "0 0 0 1,15 * ?",
    ),
    ("midnight on Tuesdays", "0 0 0 ? * TUE"),
    ("Run at 5:15am every Tuesday", "0 15 5 ? * TUE"),
    ("7pm every Thursday", "0 0 19 ? * THU"),
    ("2pm and 6pm", "0 0 14,18 * * ?"),
    ("5am, 10am and 3pm", "0 0 5,10,15 * * ?"),
    ("4pm, 5pm, and 7pm", "0 0 16,17,19 * * ?"),
  ];

  /// The english to cron output must survive the year field trim
  /// and land on the 6 field CRON croner is configured to parse.
  #[test]
  fn english_produces_expected_cron() {
    for (english, expected) in ENGLISH_CASES {
      let produced = english_to_cron::str_cron_syntax(english)
        .unwrap_or_else(|e| {
          panic!(
            "Failed to convert english to cron: {english:?} | {e:?}"
          )
        })
        .split(' ')
        .take(6)
        .collect::<Vec<_>>()
        .join(" ");
      assert_eq!(
        &produced, expected,
        "Unexpected cron for english expression {english:?}"
      );
    }
  }

  #[test]
  fn english_schedules_parse() {
    for (english, _) in ENGLISH_CASES {
      if let Err(e) =
        parse_schedule_cron(ScheduleFormat::English, english)
      {
        panic!(
          "Failed to parse english schedule {english:?} | {e:#}"
        );
      }
    }
  }

  /// Every english schedule must also resolve to a real future run time.
  #[test]
  fn english_schedules_find_next_occurrence() {
    let after = chrono::Utc::now();
    for (english, _) in ENGLISH_CASES {
      let cron =
        parse_schedule_cron(ScheduleFormat::English, english)
          .unwrap_or_else(|e| {
            panic!(
              "Failed to parse english schedule {english:?} | {e:#}"
            )
          });
      for timezone in ["", "UTC", "America/New_York", "Asia/Tokyo"] {
        let next = next_occurrence_ms_after(&cron, timezone, after)
          .unwrap_or_else(|e| {
            panic!(
              "Failed to find next occurrence for {english:?} in {timezone:?} | {e:#}"
            )
          });
        assert!(
          next > after.timestamp_millis(),
          "Next occurrence for {english:?} in {timezone:?} is not in the future"
        );
      }
    }
  }

  /// The 6 field CRON expressions documented in docsite/docs/automate/schedules.md.
  #[test]
  fn documented_cron_schedules_parse() {
    for cron in [
      "0 0 3 * * ?",
      "0 */5 * * * ?",
      "0 0 0 1,15 * ?",
      "0 0 9 ? * MON",
      "0 30 8 * * MON-FRI",
      "*/10 * * * * *",
    ] {
      if let Err(e) = parse_schedule_cron(ScheduleFormat::Cron, cron)
      {
        panic!("Failed to parse cron schedule {cron:?} | {e:#}");
      }
    }
  }

  /// Seconds are required, so a standard 5 field CRON must be rejected
  /// rather than silently interpreted with the fields shifted over.
  #[test]
  fn five_field_cron_is_rejected() {
    assert!(
      parse_schedule_cron(ScheduleFormat::Cron, "0 3 * * *").is_err()
    );
  }

  #[test]
  fn invalid_schedules_are_rejected() {
    assert!(parse_schedule_cron(ScheduleFormat::Cron, "").is_err());
    assert!(
      parse_schedule_cron(ScheduleFormat::Cron, "not a cron")
        .is_err()
    );
    assert!(
      parse_schedule_cron(ScheduleFormat::Cron, "0 0 99 * * ?")
        .is_err()
    );
    assert!(
      parse_schedule_cron(ScheduleFormat::English, "").is_err()
    );
    assert!(
      parse_schedule_cron(
        ScheduleFormat::English,
        "whenever it feels right"
      )
      .is_err()
    );
  }

  #[test]
  fn timezone_shifts_the_next_occurrence() {
    let cron = parse_schedule_cron(
      ScheduleFormat::English,
      "Every day at 03:00",
    )
    .unwrap();
    // 2026-09-10T00:00:00Z
    let after = chrono::DateTime::from_timestamp(1_788_048_000, 0)
      .expect("valid timestamp");

    let utc = next_occurrence_ms_after(&cron, "UTC", after).unwrap();
    let new_york =
      next_occurrence_ms_after(&cron, "America/New_York", after)
        .unwrap();
    let tokyo =
      next_occurrence_ms_after(&cron, "Asia/Tokyo", after).unwrap();

    // 2026-09-10 03:00 in each zone. New York is UTC-4 (EDT) and
    // Tokyo is UTC+9 on this date, and 03:00 Tokyo has already passed,
    // so it lands on the next day.
    assert_eq!(utc, 1_788_058_800_000);
    assert_eq!(new_york, 1_788_073_200_000);
    assert_eq!(tokyo, 1_788_112_800_000);
  }

  #[test]
  fn invalid_timezone_is_rejected() {
    let cron =
      parse_schedule_cron(ScheduleFormat::Cron, "0 0 3 * * ?")
        .unwrap();
    assert!(next_occurrence_ms(&cron, "Not/AZone").is_err());
    assert!(next_occurrence_ms(&cron, "UTC+5").is_err());
  }
}
