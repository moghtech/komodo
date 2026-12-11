use std::cmp::Ordering;

use futures_util::future::join_all;
use komodo_client::{
  api::read::*,
  entities::{
    ResourceTarget,
    action::{Action, ActionQuerySpecifics},
    permission::PermissionLevel,
    procedure::{Procedure, ProcedureQuerySpecifics},
    resource::{ResourceQuery, TemplatesQueryBehavior},
    schedule::{Schedule, ScheduleSortBy},
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::{get_all_tags, get_last_run_at},
  resource::{
    ACTION_LAST_RUNS, PROCEDURE_LAST_RUNS, list_full_for_user,
  },
  schedule::get_schedule_item_info,
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for ListSchedules {
  async fn resolve(
    self,
    args: &ReadArgs,
  ) -> mogh_error::Result<Vec<Schedule>> {
    let all_tags = get_all_tags(None).await?;
    let (actions, procedures) = tokio::try_join!(
      list_full_for_user::<Action>(
        ResourceQuery {
          templates: TemplatesQueryBehavior::Include,
          tag_behavior: self.tag_behavior,
          tags: self.tags.clone(),
          terms: self.terms.clone(),
          specific: ActionQuerySpecifics {
            scheduled: Some(true),
            ..Default::default()
          },
          ..Default::default()
        },
        None,
        None,
        &args.user,
        PermissionLevel::Read.into(),
        &all_tags,
      ),
      list_full_for_user::<Procedure>(
        ResourceQuery {
          templates: TemplatesQueryBehavior::Include,
          tag_behavior: self.tag_behavior,
          tags: self.tags.clone(),
          terms: self.terms,
          specific: ProcedureQuerySpecifics {
            scheduled: Some(true),
            ..Default::default()
          },
          ..Default::default()
        },
        None,
        None,
        &args.user,
        PermissionLevel::Read.into(),
        &all_tags,
      )
    )?;
    let actions = actions.into_iter().map(async |action| {
      let (next_scheduled_run, schedule_error) =
        get_schedule_item_info(&ResourceTarget::Action(
          action.id.clone(),
        ));
      let last_run_at =
        get_last_run_at(&ACTION_LAST_RUNS, &action.id)
          .await
          .unwrap_or(None);
      Schedule {
        target: ResourceTarget::Action(action.id),
        name: action.name,
        enabled: action.config.schedule_enabled,
        schedule_format: action.config.schedule_format,
        schedule: action.config.schedule,
        schedule_timezone: action.config.schedule_timezone,
        tags: action.tags,
        last_run_at,
        next_scheduled_run,
        schedule_error,
      }
    });
    let procedures = procedures.into_iter().map(async |procedure| {
      let (next_scheduled_run, schedule_error) =
        get_schedule_item_info(&ResourceTarget::Procedure(
          procedure.id.clone(),
        ));
      let last_run_at =
        get_last_run_at(&PROCEDURE_LAST_RUNS, &procedure.id)
          .await
          .unwrap_or(None);
      Schedule {
        target: ResourceTarget::Procedure(procedure.id),
        name: procedure.name,
        enabled: procedure.config.schedule_enabled,
        schedule_format: procedure.config.schedule_format,
        schedule: procedure.config.schedule,
        schedule_timezone: procedure.config.schedule_timezone,
        tags: procedure.tags,
        last_run_at,
        next_scheduled_run,
        schedule_error,
      }
    });
    let (actions, procedures) =
      tokio::join!(join_all(actions), join_all(procedures));

    // The terms / scheduled filters are already applied
    // at the db level by the queries above.
    let mut schedules =
      actions.into_iter().chain(procedures).collect::<Vec<_>>();

    // The schedules are composed in memory across resource types,
    // so all matching schedules are collected and sorted
    // before applying pagination.
    // All comparators fall back to name based sorting for equal
    // sort keys, inside `compare`, so descending sorts are fully
    // descending, matching the List<Resource> apis.
    let compare: fn(&Schedule, &Schedule) -> Ordering =
      match self.sort_by {
        ScheduleSortBy::Name => |a, b| a.name.cmp(&b.name),
        ScheduleSortBy::Schedule => |a, b| {
          a.schedule
            .cmp(&b.schedule)
            .then_with(|| a.name.cmp(&b.name))
        },
        // Order unscheduled (None) last, matching the UI.
        ScheduleSortBy::NextRun => |a, b| {
          (a.next_scheduled_run.is_none(), a.next_scheduled_run)
            .cmp(&(
              b.next_scheduled_run.is_none(),
              b.next_scheduled_run,
            ))
            .then_with(|| a.name.cmp(&b.name))
        },
        ScheduleSortBy::Enabled => |a, b| {
          a.enabled.cmp(&b.enabled).then_with(|| a.name.cmp(&b.name))
        },
      };
    if self.sort_desc {
      schedules.sort_by(|a, b| compare(b, a));
    } else {
      schedules.sort_by(compare);
    }

    let limit = list_limit(self.limit);
    let skip = limit.saturating_mul(self.page) as usize;
    let take = if limit == 0 {
      usize::MAX
    } else {
      limit as usize
    };
    Ok(schedules.into_iter().skip(skip).take(take).collect())
  }
}
