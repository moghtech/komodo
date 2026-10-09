use std::{
  collections::HashMap,
  net::IpAddr,
  sync::{Arc, LazyLock},
  time::Duration,
};

use anyhow::anyhow;
use axum::{Router, extract::Path, http::HeaderMap, routing::post};
use komodo_client::entities::{
  action::Action, build::Build, procedure::Procedure, repo::Repo,
  resource::Resource, stack::Stack, sync::ResourceSync,
};
use mogh_auth_server::request_ip::RequestIp;
use mogh_error::AddStatusCodeError;
use mogh_rate_limit::{KeyedRateLimiter, WithFailureRateLimit};
use reqwest::StatusCode;
use serde::Deserialize;
use tracing::Instrument;

use crate::{
  config::core_config, resource::KomodoResource,
  state::all_resources_cache,
};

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

/// The Procedure / Action webhook routes. The branch is the rest of
/// the path, slashes included: the UI's webhook url percent-encodes
/// it (`release%2F2.4`), which a reverse proxy may decode before
/// forwarding (nginx's `proxy_pass` with a URI part) or refuse
/// (Traefik's encoded character rules), so the branch as separate
/// segments (`release/2.4`) is taken as well. `Path` percent-decodes
/// it: both reach the handler as `release/2.4`.
const PROCEDURE_ROUTE: &str = "/procedure/{id}/{*branch}";
const ACTION_ROUTE: &str = "/action/{id}/{*branch}";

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
    PROCEDURE_ROUTE,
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
    ACTION_ROUTE,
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

/// The failed webhooks per client ip and resource, apart from the auth
/// rate limit of logins and api requests (the config's
/// `auth_rate_limit_*`). Git hosts send every webhook from one ip (a
/// self hosted Gitea / GitLab) or a small shared pool (GitHub): keyed
/// by the ip alone, one stale or misconfigured webhook (a deleted
/// Stack's, a rotated secret) blocked the valid webhooks of every
/// repo on the host, and the logins of the users behind the ip. A
/// guessed secret stays bounded per ip and resource. Keyed by the
/// resource alone, anyone could block a resource's webhooks by sending
/// it bad signatures.
static WEBHOOK_RATE_LIMITER: LazyLock<
  Arc<KeyedRateLimiter<Option<String>>>,
> = LazyLock::new(|| {
  let config = core_config();
  KeyedRateLimiter::new(
    config.auth_rate_limit_disabled,
    config.auth_rate_limit_max_attempts as usize,
    Duration::from_secs(config.auth_rate_limit_window_seconds),
  )
});

/// The key the failed webhooks for `id_or_name` count under: the id of
/// the resource, when it exists (the all resources cache, which takes
/// no database read: a client refused for the key is refused before
/// the resource is read), `None` for every unknown one, so made up
/// names share one budget rather than each get a new one.
fn webhook_key<R: CustomSecret>(id_or_name: &str) -> Option<String> {
  resource_key(R::cached(&all_resources_cache().load()), id_or_name)
}

fn resource_key<C: Default, I: Default>(
  resources: &HashMap<String, Resource<C, I>>,
  id_or_name: &str,
) -> Option<String> {
  if resources.contains_key(id_or_name) {
    return Some(id_or_name.to_string());
  }
  resources
    .values()
    .find(|resource| resource.name == id_or_name)
    .map(|resource| resource.id.clone())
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
  .with_strict_failure_rate_limit_using_ip_and_key(
    &WEBHOOK_RATE_LIMITER,
    &ip,
    webhook_key::<R>(id),
  )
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

#[cfg(test)]
mod tests {
  use std::net::Ipv4Addr;

  use komodo_client::entities::stack::Stack;

  use super::*;

  fn stack(id: &str, name: &str) -> Stack {
    Stack {
      id: id.to_string(),
      name: name.to_string(),
      ..Default::default()
    }
  }

  /// A resource is keyed by its id, named by id or name; every
  /// unknown name shares the `None` key.
  #[test]
  fn webhooks_are_keyed_by_the_resource_they_name() {
    let stacks = HashMap::from([
      (String::from("a1"), stack("a1", "web")),
      (String::from("b2"), stack("b2", "db")),
    ]);
    assert_eq!(resource_key(&stacks, "a1").as_deref(), Some("a1"));
    assert_eq!(resource_key(&stacks, "web").as_deref(), Some("a1"));
    assert_eq!(resource_key(&stacks, "db").as_deref(), Some("b2"));
    assert_eq!(resource_key(&stacks, "deleted"), None);
  }

  /// One stale webhook from a git host's ip only blocks itself: the
  /// valid webhooks of other resources from the same ip still go
  /// through, and unknown resources share one budget.
  #[tokio::test]
  async fn a_failing_webhook_only_blocks_its_resource() {
    let limiter: Arc<KeyedRateLimiter<Option<String>>> =
      KeyedRateLimiter::new(false, 2, Duration::from_secs(60));
    let git_host = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
    let attempt = |key: Option<&str>, ok: bool| {
      let key = key.map(str::to_string);
      let limiter = limiter.clone();
      async move {
        async move {
          if ok {
            Ok(())
          } else {
            Err(
              anyhow!("Unauthorized")
                .status_code(StatusCode::UNAUTHORIZED),
            )
          }
        }
        .with_strict_failure_rate_limit_using_ip_and_key(
          &limiter, &git_host, key,
        )
        .await
        .map_err(|e| e.status)
      }
    };
    // The stale webhook of a deleted resource, again and again.
    for status in [
      StatusCode::UNAUTHORIZED,
      StatusCode::UNAUTHORIZED,
      StatusCode::TOO_MANY_REQUESTS,
    ] {
      assert_eq!(attempt(None, false).await, Err(status));
    }
    // Another made up name shares the unknown budget.
    assert_eq!(
      attempt(None, true).await,
      Err(StatusCode::TOO_MANY_REQUESTS)
    );
    // A misconfigured one blocks only itself.
    for _ in 0..2 {
      assert!(attempt(Some("stale"), false).await.is_err());
    }
    assert_eq!(
      attempt(Some("stale"), true).await,
      Err(StatusCode::TOO_MANY_REQUESTS)
    );
    // The valid webhook of another resource goes through.
    assert_eq!(attempt(Some("web"), true).await, Ok(()));
  }

  /// A branch with `/` reaches the Procedure / Action handlers whole,
  /// percent-encoded (as the UI's webhook url has it) or not (as a
  /// proxy which decodes `%2F` forwards it).
  #[tokio::test]
  async fn branches_with_slashes_are_routed() {
    let echo = || {
      post(|Path(IdAndBranch { id, branch })| async move {
        format!("{id} {branch}")
      })
    };
    let app = Router::new()
      .route(PROCEDURE_ROUTE, echo())
      .route(ACTION_ROUTE, echo());
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
      tokio::spawn(async move { axum::serve(listener, app).await });
    let client =
      reqwest::Client::builder().no_proxy().build().unwrap();
    for (path, expected) in [
      ("/procedure/deploy/main", "deploy main"),
      ("/procedure/deploy/__ANY__", "deploy __ANY__"),
      ("/procedure/deploy/release%2F2.4", "deploy release/2.4"),
      ("/procedure/deploy/release/2.4", "deploy release/2.4"),
      ("/action/ci/feature/a/b", "ci feature/a/b"),
      ("/action/ci/feature%2Fa/b", "ci feature/a/b"),
    ] {
      let res = client
        .post(format!("http://{addr}{path}"))
        .send()
        .await
        .unwrap();
      assert_eq!(res.status().as_u16(), 200, "{path}");
      assert_eq!(res.text().await.unwrap(), expected, "{path}");
    }
    // A branch is required.
    let res = client
      .post(format!("http://{addr}/procedure/deploy/"))
      .send()
      .await
      .unwrap();
    assert_eq!(res.status().as_u16(), 404);
    server.abort();
  }
}
