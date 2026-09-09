use anyhow::{Context, anyhow};
use formatting::format_serror;
use futures_util::{StreamExt, stream::FuturesUnordered};
use komodo_client::{
  api::execute::{SendAlert, TestAlerter},
  entities::{
    alert::{Alert, AlertData, AlertDataVariant, SeverityLevel},
    alerter::Alerter,
    komodo_timestamp,
    permission::PermissionLevel,
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  alert::{AlertSendResult, send_alert_to_alerter},
  helpers::update::update_update,
  permission::get_check_permissions,
  resource::list_full_for_user,
};

use super::ExecuteArgs;

impl Resolve<ExecuteArgs> for TestAlerter {
  #[instrument(
    "TestAlerter",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      alerter = self.alerter,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let alerter = get_check_permissions::<Alerter>(
      &self.alerter,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;

    let mut update = update.clone();

    if !alerter.config.enabled {
      update.push_error_log(
        "Test Alerter",
        String::from(
          "Alerter is disabled. Enable the Alerter to send alerts.",
        ),
      );
      update.finalize();
      update_update(update.clone()).await?;
      return Ok(update);
    }

    let ts = komodo_timestamp();

    let alert = Alert {
      id: Default::default(),
      ts,
      resolved: true,
      level: SeverityLevel::Ok,
      target: update.target.clone(),
      data: AlertData::Test {
        id: alerter.id.clone(),
        name: alerter.name.clone(),
      },
      resolved_ts: Some(ts),
    };

    match send_alert_to_alerter(&alerter, &alert).await {
      Err(e) => {
        update.push_error_log("Test Alerter", format_serror(&e.into()))
      }
      Ok(AlertSendResult::Skipped(reason)) => update.push_error_log(
        "Test Alerter",
        format!("The test alert was NOT sent, because {reason}."),
      ),
      Ok(AlertSendResult::Sent) => update.push_simple_log(
        "Test Alerter",
        String::from(
          "Alert sent successfully. It should be visible at your alerting destination.",
        ),
      ),
    };

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

//

impl Resolve<ExecuteArgs> for SendAlert {
  #[instrument(
    "SendAlert",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      request = format!("{self:?}"),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let alerters = list_full_for_user::<Alerter>(
      Default::default(),
      None,
      None,
      user,
      PermissionLevel::Read.into(),
      &[],
    )
    .await?
    .into_iter()
    .filter(|a| {
      a.config.enabled
        && (self.alerters.is_empty()
          || self.alerters.contains(&a.name)
          || self.alerters.contains(&a.id))
        && (a.config.alert_types.is_empty()
          || a.config.alert_types.contains(&AlertDataVariant::Custom))
    })
    .collect::<Vec<_>>();

    let alerters = if user.admin {
      alerters
    } else {
      // Only keep alerters with execute permissions
      alerters
        .into_iter()
        .map(|alerter| async move {
          get_check_permissions::<Alerter>(
            &alerter.id,
            user,
            PermissionLevel::Execute.into(),
          )
          .await
        })
        .collect::<FuturesUnordered<_>>()
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .collect()
    };

    if alerters.is_empty() {
      return Err(anyhow!(
        "Could not find any valid alerters to send to, this required Execute permissions on the Alerter"
      ).status_code(StatusCode::BAD_REQUEST));
    }

    let mut update = update.clone();

    let ts = komodo_timestamp();

    let alert = Alert {
      id: Default::default(),
      ts,
      resolved: true,
      level: self.level,
      target: update.target.clone(),
      data: AlertData::Custom {
        message: self.message,
        details: self.details,
      },
      resolved_ts: Some(ts),
    };

    update.push_simple_log(
      "Send alert",
      serde_json::to_string_pretty(&alert)
        .context("Failed to serialize alert to JSON")?,
    );

    let alert = &alert;
    let results = alerters
      .iter()
      .map(|alerter| async move {
        (alerter, send_alert_to_alerter(alerter, alert).await)
      })
      .collect::<FuturesUnordered<_>>()
      .collect::<Vec<_>>()
      .await;

    for (alerter, res) in results {
      match res {
        Err(e) => update.push_error_log(
          "Send Error",
          format_serror(&e.into()),
        ),
        // Surface filtered alerts instead of reporting success.
        Ok(AlertSendResult::Skipped(reason)) => update.push_error_log(
          "Alert Skipped",
          format!(
            "Alerter '{}' did not send the alert, because {reason}.",
            alerter.name
          ),
        ),
        Ok(AlertSendResult::Sent) => update.push_simple_log(
          "Alert Sent",
          format!("Sent alert to Alerter '{}'", alerter.name),
        ),
      }
    }

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}
