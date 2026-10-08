use axum::{
  Extension, Router,
  body::Body,
  extract::{OriginalUri, Request},
  http::{HeaderValue, header},
  middleware::Next,
  response::Response,
  routing::get,
};
use komodo_client::{entities::user::User, openapi::KomodoApi};
use mogh_error::{Json, Serror};
use mogh_server::{
  cors::cors_layer, openapi::serve_docs,
  session::memory_session_layer, ui::serve_static_ui,
};
use utoipa::OpenApi as _;

use crate::{
  auth::{self, KomodoAuthImpl},
  config::core_config,
  ts_client,
};

pub mod execute;
pub mod read;
pub mod write;

mod listener;
mod terminal;
mod ws;

#[derive(serde::Deserialize)]
struct Variant {
  variant: String,
}

pub fn app() -> Router {
  let config = core_config();
  Router::new()
    .merge(serve_docs("Komodo API Docs", &KomodoApi::openapi()))
    .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
    .nest(
      "/auth",
      mogh_auth_server::api::router::<KomodoAuthImpl>()
        .layer(axum::middleware::from_fn(auth::audit::layer))
        .layer(axum::middleware::from_fn(auth::session::layer))
        .layer(axum::middleware::from_fn(
          hide_unauthenticated_server_errors,
        ))
        .layer(axum::middleware::from_fn(
          auth::login_start::limit_login_starts,
        )),
    )
    // The supporter key (mogh_supporter): the badge's signed key for
    // every user, and its management for super admins.
    .nest(
      "/supporter",
      mogh_supporter::server::router::<KomodoAuthImpl>(),
    )
    .nest("/user", user_router())
    .nest("/read", read::router())
    .nest("/write", write::router())
    .nest("/execute", execute::router())
    .nest("/terminal", terminal::router())
    .nest(
      "/listener",
      listener::router().layer(axum::middleware::from_fn(
        hide_unauthenticated_server_errors,
      )),
    )
    .nest("/ws", ws::router())
    .nest("/client", ts_client::router())
    .layer(memory_session_layer(config))
    .fallback_service(serve_static_ui(
      &config.ui_path,
      config.ui_index_force_no_cache,
    ))
    .layer(cors_layer(config))
}

fn user_router() -> Router {
  auth::authenticated::<false>(Router::new().route(
    "/",
    get(|Extension(user): Extension<User>| async { Json(user) }),
  ))
}

/// Server errors (5xx) of the routes reachable without authentication
/// (the login flows of `/auth`, the webhook `/listener`) carry no
/// details, only the status reason: their messages can name internal
/// hosts, urls or paths (eg. a database error), or tell about a user.
/// The full error is logged instead.
///
/// `/auth/manage` is authenticated, and like the other authenticated
/// apis keeps the details (mogh_error's default, not changed process
/// wide), which the UI and `km` show. Authenticating a request
/// carries none itself ([crate::auth::authentication_failed]).
///
/// `/auth/token` (token exchange) answers with RFC 6749 errors,
/// which the auth server already strips of internal details. They
/// are kept, so clients can tell eg. `temporarily_unavailable`.
async fn hide_unauthenticated_server_errors(
  req: Request,
  next: Next,
) -> Response {
  // Within the nested router, ie. without `/auth`.
  let nested = req.uri().path();
  let authenticated = nested.starts_with("/manage");
  let oauth_errors = nested == "/token";
  let path = req
    .extensions()
    .get::<OriginalUri>()
    .map(|uri| uri.path().to_string())
    .unwrap_or_else(|| req.uri().path().to_string());
  let res = next.run(req).await;
  if authenticated || oauth_errors || !res.status().is_server_error()
  {
    return res;
  }
  hide_server_error_details(res, &path).await
}

/// Replaces the body of a server error response with the status
/// reason, logging what it held.
async fn hide_server_error_details(
  res: Response,
  path: &str,
) -> Response {
  const MAX_LOGGED_BYTES: usize = 64 * 1024;
  let status = res.status();
  let (mut parts, body) = res.into_parts();
  match axum::body::to_bytes(body, MAX_LOGGED_BYTES).await {
    Ok(body) => warn!(
      "{path} | {status} (details hidden from the caller) | {}",
      String::from_utf8_lossy(&body)
    ),
    Err(e) => warn!(
      "{path} | {status} (details hidden from the caller) | Failed to read the error | {e:?}"
    ),
  }
  let body = serde_json::to_vec(&Serror {
    error: status
      .canonical_reason()
      .unwrap_or("Server Error")
      .to_string(),
    trace: Vec::new(),
  })
  .unwrap_or_default();
  parts.headers.remove(header::CONTENT_LENGTH);
  parts.headers.insert(
    header::CONTENT_TYPE,
    HeaderValue::from_static("application/json"),
  );
  Response::from_parts(parts, Body::from(body))
}

#[cfg(test)]
mod tests {
  use axum::{Router, http::StatusCode, routing::post};
  use mogh_error::AddStatusCodeError as _;

  use super::*;

  fn app() -> Router {
    let failing = || async {
      mogh_error::Result::<()>::Err(
        anyhow::anyhow!("inner detail: mongo:27017")
          .context("outer detail")
          .into(),
      )
    };
    let refused = || async {
      mogh_error::Result::<()>::Err(
        anyhow::anyhow!("Invalid login credentials")
          .status_code(StatusCode::UNAUTHORIZED),
      )
    };
    let unavailable = || async {
      (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(serde_json::json!({
          "error": "temporarily_unavailable",
          "error_description": "Try again later",
        })),
      )
    };
    Router::new().nest(
      "/auth",
      Router::new()
        .route("/login/LoginLocalUser", post(failing))
        .route("/login/Refused", post(refused))
        .route("/manage/GetUserId", post(failing))
        .route("/token", post(unavailable))
        .layer(axum::middleware::from_fn(
          hide_unauthenticated_server_errors,
        )),
    )
  }

  async fn call(
    addr: std::net::SocketAddr,
    path: &str,
  ) -> (StatusCode, Serror) {
    let res = reqwest::Client::builder()
      .no_proxy()
      .build()
      .unwrap()
      .post(format!("http://{addr}{path}"))
      .send()
      .await
      .unwrap();
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
    (status, res.json().await.unwrap())
  }

  #[tokio::test]
  async fn unauthenticated_server_errors_carry_no_details() {
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
      tokio::spawn(async move { axum::serve(listener, app()).await });
    let call = |path| call(addr, path);
    let (status, error) = call("/auth/login/LoginLocalUser").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.error, "Internal Server Error");
    assert!(error.trace.is_empty());
    // Client errors keep their message, it is meant for the caller.
    let (status, error) = call("/auth/login/Refused").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error.error, "Invalid login credentials");
    // The authenticated manage api keeps the details.
    let (status, error) = call("/auth/manage/GetUserId").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.error, "outer detail");
    assert_eq!(error.trace, ["inner detail: mongo:27017"]);
    // Token exchange keeps its OAuth error, the auth server
    // already strips it of details.
    let res = reqwest::Client::builder()
      .no_proxy()
      .build()
      .unwrap()
      .post(format!("http://{addr}/auth/token"))
      .send()
      .await
      .unwrap();
    assert_eq!(res.status().as_u16(), 503);
    let error = res.json::<serde_json::Value>().await.unwrap();
    assert_eq!(error["error"], "temporarily_unavailable");
    assert_eq!(error["error_description"], "Try again later");
    server.abort();
  }
}
