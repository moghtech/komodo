use std::{
  collections::HashMap,
  sync::{OnceLock, RwLock},
};

use anyhow::{Context, anyhow};
use async_timing_util::Timelength;
use chrono::Local;
use croner::parser::CronParser;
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
  // Executor thread
  tokio::spawn(async move {
    update_schedules().await;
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

pub async fn update_schedules() {
  let (procedures, actions) = tokio::join!(
    find_collect(&db_client().procedures, None, None),
    find_collect(&db_client().actions, None, None),
  );
  let procedures = match procedures
    .context("failed to get all procedures from db")
  {
    Ok(procedures) => procedures,
    Err(e) => {
      error!("failed to get procedures for schedule update | {e:#}");
      Vec::new()
    }
  };
  let actions =
    match actions.context("failed to get all actions from db") {
      Ok(actions) => actions,
      Err(e) => {
        error!("failed to get actions for schedule update | {e:#}");
        Vec::new()
      }
    };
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
  let cron = match schedule.format() {
    ScheduleFormat::Cron => cron_parser()
      .parse(schedule.schedule())
      .context("Invalid CRON schedule")?,
    ScheduleFormat::English => {
      let cron =
        english_to_cron::str_cron_syntax(schedule.schedule())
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
        .with_context(|| format!("English expression produced invalid CRON schedule | produced: {cron}"))?
    }
  };
  let next =
    match (schedule.timezone(), core_config().timezone.as_str()) {
      ("", "") => {
        let tz_time = chrono::Local::now().with_timezone(&Local);
        cron
          .find_next_occurrence(&tz_time, false)
          .context("Failed to find next run time")?
          .timestamp_millis()
      }
      ("", timezone) | (timezone, _) => {
        let tz: chrono_tz::Tz =
          timezone.parse().context("Failed to parse timezone")?;
        let tz_time = chrono::Local::now().with_timezone(&tz);
        cron
          .find_next_occurrence(&tz_time, false)
          .context("Failed to find next run time")?
          .timestamp_millis()
      }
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
