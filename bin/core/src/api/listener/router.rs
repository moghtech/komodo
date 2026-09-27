use std::net::IpAddr;

use anyhow::anyhow;
use axum::{Router, extract::Path, http::HeaderMap, routing::post};
use komodo_client::entities::{
  action::Action, build::Build, procedure::Procedure, repo::Repo,
  resource::Resource, stack::Stack, sync::ResourceSync,
};
use mogh_auth_server::request_ip::RequestIp;
use mogh_error::AddStatusCodeError;
use mogh_rate_limit::WithFailureRateLimit;
use reqwest::StatusCode;
use serde::Deserialize;
use tracing::Instrument;

use crate::{auth::GENERAL_RATE_LIMITER, resource::KomodoResource};

use super::{
  CustomSecret, ExtractBranch, VerifySecret,
  resources::{
    RepoWebhookOption, StackWebhookOption, SyncWebhookOption,
    handle_action_webhook, handle_build_webhook,
    handle_procedure_webhook, handle_repo_webhook,
    handle_stack_webhook, handle_sync_webhook,
  },
};

#[derive(Deserialize)]
struct Id {
  id: String,
}

#[derive(Deserialize)]
struct IdAndOption<T> {
  id: String,
  option: T,
}

#[derive(Deserialize)]
struct IdAndBranch {
  id: String,
  #[serde(default = "default_branch")]
  branch: String,
}

fn default_branch() -> String {
  String::from("main")
}

pub fn router<P: VerifySecret + ExtractBranch>() -> Router {
  Router::new()
  .route(
    "/build/{id}",
    post(
      |Path(Id { id }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let build =
          auth_webhook::<P, Build>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("BuildWebhook", id);
          async {
            let res = handle_build_webhook::<P>(
              build, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for build {id} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
  .route(
    "/repo/{id}/{option}",
    post(
      |Path(IdAndOption::<RepoWebhookOption> { id, option }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let repo =
          auth_webhook::<P, Repo>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("RepoWebhook", id);
          async {
            let res = handle_repo_webhook::<P>(
              option, repo, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for repo {id} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
  .route(
    "/stack/{id}/{option}",
    post(
      |Path(IdAndOption::<StackWebhookOption> { id, option }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let stack =
          auth_webhook::<P, Stack>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("StackWebhook", id);
          async {
            let res = handle_stack_webhook::<P>(
              option, stack, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for stack {id} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
  .route(
    "/sync/{id}/{option}",
    post(
      |Path(IdAndOption::<SyncWebhookOption> { id, option }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let sync =
          auth_webhook::<P, ResourceSync>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("ResourceSyncWebhook", id);
          async {
            let res = handle_sync_webhook::<P>(
              option, sync, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for resource sync {id} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
  .route(
    "/procedure/{id}/{branch}",
    post(
      |Path(IdAndBranch { id, branch }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let procedure =
          auth_webhook::<P, Procedure>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("ProcedureWebhook", id);
          async {
            let res = handle_procedure_webhook::<P>(
              procedure, &branch, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for procedure {id} | target branch: {branch} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
  .route(
    "/action/{id}/{branch}",
    post(
      |Path(IdAndBranch { id, branch }), RequestIp(ip), headers: HeaderMap, body: String| async move {
        let action =
          auth_webhook::<P, Action>(&id, &headers, ip, &body).await?;
        tokio::spawn(async move {
          let span = info_span!("ActionWebhook", id);
          async {
            let res = handle_action_webhook::<P>(
              action, &branch, body,
            )
            .await;
            if let Err(e) = res {
              warn!(
                "Failed at running webhook for action {id} | target branch: {branch} | {e:#}"
              );
            }
          }
          .instrument(span)
          .await
        });
        mogh_error::Result::Ok(())
      },
    ),
  )
}

async fn auth_webhook<P, R>(
  id: &str,
  headers: &HeaderMap,
  ip: IpAddr,
  body: &str,
) -> mogh_error::Result<Resource<R::Config, R::Info>>
where
  P: VerifySecret,
  R: KomodoResource + CustomSecret,
{
  async {
    // Unknown resources and bad secrets both produce the same
    // response, so unauthenticated callers cannot probe resource
    // names / ids. The specific cause is only logged.
    let resource = match crate::resource::get::<R>(id).await {
      Ok(resource) => resource,
      Err(e) => {
        warn!(
          resource_id = id,
          source_ip = ip.to_string(),
          "Incoming webhook for unknown resource | {e:#}"
        );
        // Do comparable work to the found case.
        let _ = P::verify_secret(headers, body, "");
        return Err(
          anyhow!("Unauthorized")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }
    };
    // Empty if the resource doesn't configure a custom secret,
    // then the Core config 'webhook_secret' is used.
    let secret = match R::custom_secret(&resource) {
      Ok(secret) => secret,
      Err(e) => {
        error!(
          resource_id = id,
          source_ip = ip.to_string(),
          "Incoming webhook | Failed to decrypt the resource webhook secret | {e:#}"
        );
        return Err(
          anyhow!("Unauthorized")
            .status_code(StatusCode::UNAUTHORIZED),
        );
      }
    };
    if let Err(e) = P::verify_secret(headers, body, &secret) {
      warn!(
        resource_id = id,
        source_ip = ip.to_string(),
        "Incoming webhook failed secret verification | {e:#}"
      );
      return Err(
        anyhow!("Unauthorized").status_code(StatusCode::UNAUTHORIZED),
      );
    }

    info!(
      resource_type = R::resource_type().to_string(),
      resource_id = id,
      source_ip = ip.to_string(),
      "Successfully authenticated incoming webhook"
    );

    debug!(
      resource_type = R::resource_type().to_string(),
      resource_id = id,
      source_ip = ip.to_string(),
      "Webhook body: {body}"
    );

    mogh_error::Result::Ok(resource)
  }
  // Strict: webhook secrets are chosen by users and may be weak,
  // so a burst of concurrent guesses must not go past the limit.
  // Valid webhooks arriving together only wait for the ones in
  // flight (milliseconds), they are not refused.
  .with_strict_failure_rate_limit_using_ip(&GENERAL_RATE_LIMITER, &ip)
  .await
  .inspect_err(|e| {
    warn!(
      resource_id = id,
      source_ip = ip.to_string(),
      "Incoming webhook failed | ERROR: {:#}",
      e.error
    );
  })
}
