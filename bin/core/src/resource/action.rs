use std::time::Duration;

use database::encryption::FieldId;
use database::mungos::mongodb::Collection;
use komodo_client::entities::{
  NoData, Operation, ResourceTarget, ResourceTargetVariant,
  action::{
    Action, ActionConfig, ActionConfigDiff, ActionListItem,
    ActionListItemInfo, ActionQuerySpecifics, ActionState,
    PartialActionConfig,
  },
  resource::Resource,
  update::Update,
  user::User,
};

use crate::{
  encryption::{ACTION_FILE_CONTENTS, ACTION_WEBHOOK_SECRET},
  helpers::{
    query::{StateRuns, get_action_state, get_last_run_at},
    update::UpdateRun,
  },
  schedule::{
    cancel_schedule, get_schedule_item_info, update_schedule,
    validate_update_schedule,
  },
  state::{action_state_cache, action_states, db_client},
};

use super::build::resource_ids;

impl super::KomodoResource for Action {
  type Config = ActionConfig;
  type PartialConfig = PartialActionConfig;
  type ConfigDiff = ActionConfigDiff;
  type Info = NoData;
  type ListItem = ActionListItem;
  type QuerySpecifics = ActionQuerySpecifics;

  fn resource_type() -> ResourceTargetVariant {
    ResourceTargetVariant::Action
  }

  fn resource_target(id: impl Into<String>) -> ResourceTarget {
    ResourceTarget::Action(id.into())
  }

  fn config_secrets(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(ACTION_WEBHOOK_SECRET, &mut config.webhook_secret)]
  }

  fn partial_config_secrets(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .webhook_secret
      .iter_mut()
      .map(|secret| (ACTION_WEBHOOK_SECRET, secret))
      .collect()
  }

  /// The script, which can hold anything (and interpolates the
  /// secret Variables when it runs).
  fn config_contents(
    config: &mut Self::Config,
  ) -> Vec<(FieldId, &mut String)> {
    vec![(ACTION_FILE_CONTENTS, &mut config.file_contents)]
  }

  fn partial_config_contents(
    config: &mut Self::PartialConfig,
  ) -> Vec<(FieldId, &mut String)> {
    config
      .file_contents
      .iter_mut()
      .map(|value| (ACTION_FILE_CONTENTS, value))
      .collect()
  }

  fn coll() -> &'static Collection<Resource<Self::Config, Self::Info>>
  {
    &db_client().actions
  }

  fn cached(
    all: &crate::helpers::all_resources::AllResourcesById,
  ) -> &std::collections::HashMap<
    String,
    Resource<Self::Config, Self::Info>,
  > {
    &all.actions
  }

  async fn to_list_item(
    action: Resource<Self::Config, Self::Info>,
  ) -> Self::ListItem {
    let (state, last_run_at) = tokio::join!(
      get_action_state(&action.id),
      get_last_run_at(&ACTION_LAST_RUNS, &action.id)
    );
    let (next_scheduled_run, schedule_error) = get_schedule_item_info(
      &ResourceTarget::Action(action.id.clone()),
    );
    ActionListItem {
      name: action.name,
      id: action.id,
      template: action.template,
      tags: action.tags,
      resource_type: ResourceTargetVariant::Action,
      info: ActionListItemInfo {
        state,
        last_run_at: last_run_at.unwrap_or(None),
        next_scheduled_run,
        schedule_error,
      },
    }
  }

  async fn busy(id: &String) -> anyhow::Result<bool> {
    action_states()
      .action
      .get(id)
      .await
      .unwrap_or_default()
      .busy()
  }

  // CREATE

  fn create_operation() -> Operation {
    Operation::CreateAction
  }

  fn user_can_create(user: &User) -> bool {
    user.admin
  }

  async fn validate_create_config(
    config: &mut Self::PartialConfig,
    _user: &User,
  ) -> anyhow::Result<()> {
    if config.file_contents.is_none() {
      config.file_contents =
        Some(DEFAULT_ACTION_FILE_CONTENTS.to_string());
    }
    Ok(())
  }

  async fn post_create(
    created: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    update_schedule(created);
    refresh_action_state(&created.id).await;
    Ok(())
  }

  // UPDATE

  fn update_operation() -> Operation {
    Operation::UpdateAction
  }

  async fn validate_update_config(
    id: &str,
    config: &mut Self::PartialConfig,
    _user: &User,
  ) -> anyhow::Result<()> {
    if config.schedule.is_some() || config.schedule_format.is_some() {
      let current = super::get::<Action>(id).await?;
      validate_update_schedule(
        config.schedule.as_deref(),
        config.schedule_format,
        &current.config.schedule,
        current.config.schedule_format,
      )?;
    }
    Ok(())
  }

  async fn post_update(
    updated: &Self,
    update: &mut Update,
  ) -> anyhow::Result<()> {
    Self::post_create(updated, update).await
  }

  // RENAME

  fn rename_operation() -> Operation {
    Operation::RenameAction
  }

  // DELETE

  fn delete_operation() -> Operation {
    Operation::DeleteAction
  }

  async fn pre_delete(
    _resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn post_delete(
    resource: &Resource<Self::Config, Self::Info>,
    _update: &mut Update,
  ) -> anyhow::Result<()> {
    cancel_schedule(&ResourceTarget::Action(resource.id.clone()));
    action_state_cache().remove(&resource.id).await;
    Ok(())
  }
}

pub fn spawn_action_state_refresh_loop() {
  tokio::spawn(async move {
    loop {
      refresh_action_state_cache().await;
      tokio::time::sleep(Duration::from_secs(60)).await;
    }
  });
}

pub async fn refresh_action_state_cache() {
  let _ = async {
    let ids = resource_ids(&db_client().actions).await?;
    let cache = action_state_cache();
    for id in ids {
      let state = get_action_state_from_db(&id).await;
      cache.insert(id, state).await;
    }
    anyhow::Ok(())
  }
  .await
  .inspect_err(|e| {
    error!("Failed to refresh Action state cache | {e:#}")
  });
}

/// Reads the state of one Action back from its Updates.
pub async fn refresh_action_state(id: &str) {
  let state = get_action_state_from_db(id).await;
  action_state_cache().insert(id.to_string(), state).await;
}

/// Records the state a finished RunAction leaves its Action in: its
/// result, known from its finalized Update without a query. Called
/// before the Update's final broadcast (clients requery the state
/// on it).
pub async fn set_action_state(id: &str, finished: &Update) {
  action_state_cache()
    .insert(
      id.to_string(),
      action_state(Some(&UpdateRun::from(finished))),
    )
    .await;
}

/// The state the latest run gives an Action.
fn action_state(latest_run: Option<&UpdateRun>) -> ActionState {
  match latest_run {
    Some(run) if !run.success => ActionState::Failed,
    _ => ActionState::Ok,
  }
}

/// The run an Action's state is read from: its latest one.
pub const ACTION_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Action,
  operations: &[Operation::RunAction],
  latest: 1,
  complete_only: false,
};

/// The run an Action's last run time is read from: its latest
/// completed one.
pub const ACTION_LAST_RUNS: StateRuns = StateRuns {
  target: ResourceTargetVariant::Action,
  operations: &[Operation::RunAction],
  latest: 1,
  complete_only: true,
};

async fn get_action_state_from_db(id: &str) -> ActionState {
  async {
    let runs = ACTION_RUNS.read(id).await?;
    anyhow::Ok(action_state(runs.first()))
  }
  .await
  .inspect_err(|e| {
    warn!("Failed to get Action state for {id} | {e:#}")
  })
  .unwrap_or(ActionState::Unknown)
}

const DEFAULT_ACTION_FILE_CONTENTS: &str =
  "// Run actions using the pre initialized 'komodo' client.
const version: Types.GetVersionResponse = await komodo.read('GetVersion', {});
console.log('🦎 Komodo version:', version.version, '🦎\\n');

// Access arguments using the 'ARGS' object.
console.log(ARGS);";
