use std::{
  collections::HashMap,
  net::IpAddr,
  str::FromStr,
  sync::{Arc, LazyLock},
  time::Duration,
};

use anyhow::anyhow;
use axum::{Router, extract::Path, http::HeaderMap, routing::post};
use database::mungos::mongodb::bson::oid::ObjectId;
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
  config::core_config, helpers::refusal::Refusal,
  resource::KomodoResource, state::all_resources_cache,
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
/// it bad signatures. See [webhook_key] for the key.
static WEBHOOK_RATE_LIMITER: LazyLock<Arc<KeyedRateLimiter<String>>> =
  LazyLock::new(|| {
    let config = core_config();
    KeyedRateLimiter::new(
      config.auth_rate_limit_disabled,
      config.auth_rate_limit_max_attempts as usize,
      Duration::from_secs(config.auth_rate_limit_window_seconds),
    )
  });

/// The key the failed webhooks for `id_or_name` count under: what the
/// request names. That is the id of the resource when it exists (by
/// the all resources cache, which takes no database read: a client
/// refused for the key is refused before the resource is read), so
/// naming it by id or by name spends one budget, and the trimmed name
/// otherwise.
///
/// An unknown name has a budget of its own, as an existing resource
/// does, so the answer never tells whether a name exists: when every
/// unknown name shared one budget, a client which spent it was
/// answered `429` for the next unknown name and `401` for an existing
/// one, enumerating the resource names (`postgres`, `prod-db`)
/// without a credential. A made up name guards no secret, so its
/// fresh budget gives nothing away, and the limiter's pruning bounds
/// the entries made up names add (they leave once their failures are
/// out of the window, and the oldest go first past its
/// `max_entries`).
///
/// An id is keyed in its one canonical form, found or not: the
/// resource lookup ([crate::resource::get]) takes whatever parses as
/// an ObjectId for an id, and that parse takes upper and lower case
/// hex alike. Keyed as written, each spelling of one id (`65F0...`,
/// `65f0...`, about 2^9 of them for a typical id) would reach the
/// same resource and its secret with a budget of its own.
fn webhook_key<R: CustomSecret>(id_or_name: &str) -> String {
  resource_key(R::cached(&all_resources_cache().load()), id_or_name)
}

fn resource_key<C: Default, I: Default>(
  resources: &HashMap<String, Resource<C, I>>,
  id_or_name: &str,
) -> String {
  // Read as the lookup reads it ([id_or_name_filter]): an ObjectId
  // is an id, never a name (a resource name can't be one).
  //
  // [id_or_name_filter]: crate::helpers::query::id_or_name_filter
  if let Ok(id) = ObjectId::from_str(id_or_name) {
    return id.to_hex();
  }
  if resources.contains_key(id_or_name) {
    return id_or_name.to_string();
  }
  resources
    .values()
    .find(|resource| resource.name == id_or_name)
    .map(|resource| resource.id.clone())
    .unwrap_or_else(|| id_or_name.trim().to_string())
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
      "{}",
      failed_webhook_message(e)
    );
  })
}

/// The line Core logs for a webhook which failed, `e` as the limiter
/// returned it: the error once, with its causes ([Refusal]). Each
/// failure the limiter counts carries the attempts left, which show
/// the error already.
fn failed_webhook_message(e: &mogh_error::Error) -> String {
  format!("Incoming webhook failed | ERROR: {}", Refusal(&e.error))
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

  /// A resource is keyed by its id, named by id or name; an unknown
  /// name by itself, trimmed.
  #[test]
  fn webhooks_are_keyed_by_the_resource_they_name() {
    let stacks = HashMap::from([
      (String::from("a1"), stack("a1", "web")),
      (String::from("b2"), stack("b2", "db")),
    ]);
    assert_eq!(resource_key(&stacks, "a1"), "a1");
    assert_eq!(resource_key(&stacks, "web"), "a1");
    assert_eq!(resource_key(&stacks, "db"), "b2");
    assert_eq!(resource_key(&stacks, "deleted"), "deleted");
    assert_eq!(resource_key(&stacks, " deleted "), "deleted");
  }

  /// Every spelling of an id is keyed as the id (K-B-1): the lookup
  /// finds the resource by any case of its hex, so a budget per
  /// spelling multiplied the guesses at its webhook secret. An
  /// unknown id is keyed by its canonical form too.
  #[tokio::test]
  async fn every_spelling_of_an_id_spends_one_budget() {
    let id = "65f0c0ffee65f0c0ffee65fb";
    let upper = id.to_uppercase();
    let mixed = "65F0c0FfEe65f0C0ffee65fB";
    // The lookup reads every spelling as the one id.
    for spelling in [upper.as_str(), mixed] {
      assert_eq!(
        crate::helpers::query::id_or_name_filter(spelling),
        crate::helpers::query::id_or_name_filter(id),
      );
    }
    let stacks =
      HashMap::from([(String::from(id), stack(id, "web"))]);
    for spelling in [id, upper.as_str(), mixed, "web"] {
      assert_eq!(resource_key(&stacks, spelling), id, "{spelling}");
    }
    let unknown = "65f0c0ffee65f0c0ffee65fc";
    assert_eq!(
      resource_key(&stacks, &unknown.to_uppercase()),
      unknown
    );

    // Spent under one spelling, the budget is spent for all.
    let limiter: Arc<KeyedRateLimiter<String>> =
      KeyedRateLimiter::new(false, 2, Duration::from_secs(60));
    let guesser = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
    let bad_webhook = |id_or_name: &str| {
      attempt(
        &limiter,
        guesser,
        resource_key(&stacks, id_or_name),
        false,
      )
    };
    for _ in 0..2 {
      assert_eq!(
        bad_webhook(&upper).await,
        Err(StatusCode::UNAUTHORIZED)
      );
    }
    for spelling in [id, mixed, "web"] {
      assert_eq!(
        bad_webhook(spelling).await,
        Err(StatusCode::TOO_MANY_REQUESTS),
        "{spelling}"
      );
    }
  }

  /// One webhook attempt from `ip` counting under `key`, which
  /// authenticates when `ok`: its status, as the listener answers it.
  async fn attempt(
    limiter: &Arc<KeyedRateLimiter<String>>,
    ip: IpAddr,
    key: String,
    ok: bool,
  ) -> Result<(), StatusCode> {
    limited_attempt(limiter, ip, key, ok)
      .await
      .map_err(|e| e.status)
  }

  /// [attempt], with the error as the limiter returns it.
  async fn limited_attempt(
    limiter: &Arc<KeyedRateLimiter<String>>,
    ip: IpAddr,
    key: String,
    ok: bool,
  ) -> mogh_error::Result<()> {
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
      limiter, &ip, key,
    )
    .await
  }

  /// One stale webhook from a git host's ip only blocks itself: the
  /// valid webhooks of other resources from the same ip still go
  /// through, and so do the ones of another name (K1-8: unknown names
  /// no longer share one budget).
  #[tokio::test]
  async fn a_failing_webhook_only_blocks_its_resource() {
    let limiter: Arc<KeyedRateLimiter<String>> =
      KeyedRateLimiter::new(false, 2, Duration::from_secs(60));
    let git_host = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
    let attempt = |key: &str, ok: bool| {
      attempt(&limiter, git_host, key.to_string(), ok)
    };
    // The stale webhook of a deleted resource, again and again.
    for status in [
      StatusCode::UNAUTHORIZED,
      StatusCode::UNAUTHORIZED,
      StatusCode::TOO_MANY_REQUESTS,
    ] {
      assert_eq!(attempt("deleted", false).await, Err(status));
    }
    // Another name has its own budget.
    assert_eq!(attempt("other", true).await, Ok(()));
    // A misconfigured one blocks only itself.
    for _ in 0..2 {
      assert!(attempt("stale", false).await.is_err());
    }
    assert_eq!(
      attempt("stale", true).await,
      Err(StatusCode::TOO_MANY_REQUESTS)
    );
    // The valid webhook of another resource goes through.
    assert_eq!(attempt("web", true).await, Ok(()));
  }

  /// O-K-23: a refused webhook is logged with its error once
  /// ([failed_webhook_message]). On a failure the limiter counts, it
  /// puts the attempts left on top, which shows the error already: the
  /// whole chain (`{:#}`) showed "Unauthorized | You have 1 attempts
  /// remaining: Unauthorized". The `429` which follows shows its own
  /// text.
  #[tokio::test]
  async fn a_refused_webhook_is_logged_with_its_error_once() {
    let limiter: Arc<KeyedRateLimiter<String>> =
      KeyedRateLimiter::new(false, 2, Duration::from_secs(60));
    let git_host = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 11));
    let refused = async || {
      limited_attempt(
        &limiter,
        git_host,
        String::from("stale"),
        false,
      )
      .await
      .unwrap_err()
    };
    assert_eq!(
      failed_webhook_message(&refused().await),
      "Incoming webhook failed | ERROR: Unauthorized | You have 1 attempts remaining"
    );
    refused().await;
    let e = refused().await;
    assert_eq!(e.status, StatusCode::TOO_MANY_REQUESTS);
    let message = failed_webhook_message(&e);
    assert!(
      message.starts_with(
        "Incoming webhook failed | ERROR: Too many attempts | Try again in "
      ),
      "{message}"
    );
  }

  /// The keyed limit is no resource existence oracle (K1-8): once a
  /// client spent the budget of one unknown name, a bad webhook for
  /// another unknown name is answered as one for an existing
  /// resource, `401`, by id or by name. Keyed as the listener keys
  /// them ([resource_key]).
  #[tokio::test]
  async fn spent_budgets_tell_nothing_about_other_names() {
    let stacks = HashMap::from([
      (String::from("a1"), stack("a1", "postgres")),
      (String::from("b2"), stack("b2", "web")),
    ]);
    let limiter: Arc<KeyedRateLimiter<String>> =
      KeyedRateLimiter::new(false, 2, Duration::from_secs(60));
    let prober = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
    let bad_webhook = |id_or_name: &str| {
      attempt(
        &limiter,
        prober,
        resource_key(&stacks, id_or_name),
        false,
      )
    };
    for status in [
      StatusCode::UNAUTHORIZED,
      StatusCode::UNAUTHORIZED,
      StatusCode::TOO_MANY_REQUESTS,
    ] {
      assert_eq!(bad_webhook("zz-nonexistent").await, Err(status));
    }
    for candidate in ["vault", "prod-db", "postgres", "a1", "web"] {
      assert_eq!(
        bad_webhook(candidate).await,
        Err(StatusCode::UNAUTHORIZED),
        "{candidate}"
      );
    }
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
