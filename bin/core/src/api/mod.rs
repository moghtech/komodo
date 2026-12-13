use axum::{Extension, Router, routing::get};
use komodo_client::{entities::user::User, openapi::KomodoApi};
use mogh_error::{
  HideServerErrorDetailsLayer, Json, ServerErrorDetail,
  hide_server_error_details,
};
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

pub mod action_listener;
pub mod execute;
pub mod read;
pub mod write;

mod listener;
mod terminal;
pub(crate) mod ws;

pub fn app() -> Router {
  let config = core_config();
  Router::new()
    .merge(serve_docs("Komodo API Docs", &KomodoApi::openapi()))
    .route("/version", get(|| async { env!("CARGO_PKG_VERSION") }))
    .nest(
      "/auth",
      mogh_auth_server::api::router::<KomodoAuthImpl>()
        .layer(hide_auth_server_errors()),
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
    // Webhooks are unauthenticated: no details for any 5xx.
    .nest(
      "/listener",
      listener::router()
        .layer(hide_server_error_details(ServerErrorDetail::Generic)),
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

/// How the routes of `/auth` reachable without authentication (the
/// logins, sign ups and external login flows) answer a server error
/// (5xx): with its top-level message alone, the chain of causes only
/// in Core's log (target `mogh_error`). The causes of a database
/// error name internals (the database host, the query), while the
/// top-level message is Core's own: every database call of the auth
/// hooks ([crate::auth]) adds one ("Failed to query database for
/// user"), and some are meant for the user, eg. "An admin can reset
/// the users 2fa if this persists" when a user's 2fa credentials
/// can't be decrypted, which the status' reason alone would lose
/// (X1a-4, as Cicada's auth router). The webhook `/listener` answers
/// only the status' reason.
///
/// `/auth/manage` is authenticated, and like the other authenticated
/// apis keeps the details (mogh_error's default, not changed process
/// wide), which the UI and `km` show. Authenticating a request
/// carries none itself ([crate::auth::authentication_failed]).
///
/// `/auth/token` (token exchange) answers with RFC 6749 errors,
/// which the auth server already strips of internal details. They
/// are kept, so clients can tell eg. `temporarily_unavailable`.
fn hide_auth_server_errors() -> HideServerErrorDetailsLayer {
  // The paths within the nested router, ie. without `/auth`.
  hide_server_error_details(ServerErrorDetail::Message)
    .except(|path| path.starts_with("/manage") || path == "/token")
}

#[cfg(test)]
mod tests {
  use axum::{Router, http::StatusCode, routing::post};
  use mogh_error::{AddStatusCodeError as _, Serror};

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
    // The local login's user lookup (`find_user_with_username`) with
    // the database call failing as an unreachable database does,
    // naming its host.
    let database_down = || async {
      let unreachable = database::mungos::mongodb::error::Error::from(
        std::io::Error::other(
          "Server selection timeout: No available servers. \
          Topology: { Servers: [ { Address: mongo:27017 } ] }",
        ),
      );
      crate::auth::login_user(Err(unreachable)).await.map(|_| ())
    };
    // ... and finding a user whose 2fa credentials can't be read.
    let undecryptable = || async {
      let user = User {
        id: String::from("6566c4fbc3e5d8a7a6a9f0e1"),
        username: String::from("locked-out"),
        passkey: komodo_client::entities::user::UserPasskeyConfig {
          passkey: Some(serde_json::json!(1)),
          created_at: 1,
        },
        ..Default::default()
      };
      crate::auth::login_user(Ok(Some(user))).await.map(|_| ())
    };
    Router::new().nest(
      "/auth",
      Router::new()
        .route("/login/LoginLocalUser", post(failing))
        .route("/login/DatabaseDown", post(database_down))
        .route("/login/Undecryptable", post(undecryptable))
        .route("/login/Refused", post(refused))
        .route("/manage/GetUserId", post(failing))
        .route("/token", post(unavailable))
        .layer(hide_auth_server_errors()),
    )
  }

  async fn call(
    addr: std::net::SocketAddr,
    path: &str,
  ) -> (StatusCode, Serror, String) {
    let res = reqwest::Client::builder()
      .no_proxy()
      .build()
      .unwrap()
      .post(format!("http://{addr}{path}"))
      .send()
      .await
      .unwrap();
    let status = StatusCode::from_u16(res.status().as_u16()).unwrap();
    let body = res.text().await.unwrap();
    (status, serde_json::from_str(&body).unwrap(), body)
  }

  /// Core's app under a configured Content-Security-Policy, as
  /// mogh_server serves it: the API docs page (`/docs`) is answered
  /// with the sources it loads added (mogh_server 4.0's
  /// `docs_content_security_policy`: before, every page had the
  /// policy as configured, a blank `/docs` unless the operator added
  /// the sources for every page), every other page with the policy
  /// as configured.
  #[tokio::test]
  async fn the_docs_page_gets_the_sources_it_loads() {
    let policy = "default-src 'self'; object-src 'none'";
    let config = komodo_client::entities::config::core::CoreConfig {
      content_security_policy: policy.to_string(),
      ..Default::default()
    };
    let app = mogh_server::configure_app(super::app(), &&config)
      .unwrap()
      .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
      tokio::spawn(async move { axum::serve(listener, app).await });
    let policy_of = async |path: &str| {
      let res = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{addr}{path}"))
        .send()
        .await
        .unwrap();
      assert!(res.status().is_success(), "{path}: {}", res.status());
      res.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string()
    };
    let docs = policy_of("/docs").await;
    assert_eq!(
      docs,
      mogh_server::docs_content_security_policy(policy)
    );
    assert!(docs.starts_with(policy), "{docs}");
    assert!(
      docs.contains(
        "script-src 'self' https://cdn.jsdelivr.net/npm/@scalar/"
      ),
      "{docs}"
    );
    assert!(
      docs.contains("font-src 'self' https://fonts.scalar.com"),
      "{docs}"
    );
    assert_eq!(policy_of("/version").await, policy);
    server.abort();
  }

  /// The login routes answer a server error with its top-level
  /// message only (X1a-4): Core's own context of a database error,
  /// never the driver's message naming the database host, and the
  /// hint Komodo writes for a user whose 2fa can't be read (both
  /// were "Internal Server Error"). The authenticated manage api
  /// keeps the whole error, token exchange its OAuth error.
  #[tokio::test]
  async fn auth_server_errors_carry_their_message_only() {
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
      tokio::spawn(async move { axum::serve(listener, app()).await });
    let call = |path| call(addr, path);
    let (status, error, body) =
      call("/auth/login/LoginLocalUser").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.error, "outer detail");
    assert!(error.trace.is_empty());
    assert!(!body.contains("mongo:27017"), "{body}");
    let (status, error, body) =
      call("/auth/login/DatabaseDown").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(error.error, "Failed to query database for user");
    assert!(error.trace.is_empty());
    assert!(!body.contains("mongo:27017"), "{body}");
    assert!(!body.contains("Server selection"), "{body}");
    let (status, error, _) = call("/auth/login/Undecryptable").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
      error.error,
      "Failed to load the users credentials. \
      An admin can reset the users 2fa if this persists."
    );
    assert!(error.trace.is_empty());
    // Client errors keep their message, it is meant for the caller.
    let (status, error, _) = call("/auth/login/Refused").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(error.error, "Invalid login credentials");
    // The authenticated manage api keeps the details.
    let (status, error, _) = call("/auth/manage/GetUserId").await;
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
