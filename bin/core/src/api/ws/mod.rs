use std::net::IpAddr;

use anyhow::{Context, anyhow};
use axum::{
  Router,
  extract::ws::{self, WebSocket},
  routing::get,
};
use komodo_client::{entities::user::User, ws::WsLoginMessage};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_rate_limit::WithFailureRateLimit;
use reqwest::StatusCode;

use mogh_auth_server::RequestAuthentication;

use crate::{
  auth::{
    GENERAL_RATE_LIMITER,
    action_key::RequestOrigin,
    middleware::authenticate_session,
    session::{self, Session, SessionEnded},
    workload_access::{OutOfSync, check_workload_user},
  },
  helpers::query::get_user,
};

mod terminal;
mod update;

pub(super) const WS_KEEP_ALIVE_INTERVAL: std::time::Duration =
  std::time::Duration::from_secs(30);

/// How long a client has to send its login message after the
/// websocket opens, so unauthenticated sockets can't stay open.
const WS_LOGIN_TIMEOUT: std::time::Duration =
  std::time::Duration::from_secs(10);

pub fn router() -> Router {
  Router::new()
    // Periphery facing
    .route("/periphery", get(crate::connection::server::handler))
    // User facing
    .route("/update", get(update::handler))
    .route("/terminal", get(terminal::handler))
}

/// Logs the socket in with its first message. Gives the login
/// session (`None` for an api key), which the socket checks
/// again while open ([check_user_valid]).
async fn user_ws_login(
  mut socket: WebSocket,
  ip: IpAddr,
  origin: RequestOrigin,
) -> Option<(WebSocket, User, Option<Session>)> {
  let res = async {
    let message =
      match tokio::time::timeout(WS_LOGIN_TIMEOUT, socket.recv())
        .await
        .context("Timed out waiting for the login message")
        .status_code(StatusCode::REQUEST_TIMEOUT)?
        .context("Failed to receive message over socket: Closed")
        .status_code(StatusCode::BAD_REQUEST)?
        .context("Failed to recieve message over socket: Error")
        .status_code(StatusCode::BAD_REQUEST)?
      {
        ws::Message::Text(utf8_bytes) => utf8_bytes.to_string(),
        ws::Message::Binary(bytes) => String::from_utf8(bytes.into())
          .context("Received invalid message bytes: Not UTF-8")
          .status_code(StatusCode::BAD_REQUEST)?,
        message => {
          return Err(
            anyhow!("Received invalid message: {message:?}")
              .status_code(StatusCode::BAD_REQUEST),
          );
        }
      };

    let auth = match WsLoginMessage::from_json_str(&message)
      .context("Invalid login message")
      .status_code(StatusCode::BAD_REQUEST)?
    {
      WsLoginMessage::Jwt { jwt } => RequestAuthentication::Jwt(jwt),
      WsLoginMessage::ApiKeys { key, secret } => {
        RequestAuthentication::ApiKey { key, secret }
      }
    };
    match authenticate_session(auth, ip, origin, true).await {
      // Not a refused credential, answered without counting it
      // against the auth rate limit (see [OutOfSync::is]).
      Err(e) if OutOfSync::is(&e) || SessionEnded::is(&e) => {
        Ok(Err(e))
      }
      res => res.map(Ok),
    }
  }
  // Best effort, like the auth server counts request authentication:
  // jwts and api key secrets can't be guessed, and a UI opens
  // several sockets at once.
  .with_failure_rate_limit_using_ip(&GENERAL_RATE_LIMITER, &ip)
  .await
  .and_then(|res| res);
  match res {
    Ok((user, session)) => {
      let _ = socket.send(ws::Message::text("LOGGED_IN")).await;
      Some((socket, user, session))
    }
    // Not logged in yet: like the other unauthenticated routes,
    // server errors carry no details (logged instead).
    Err(e) if e.status.is_server_error() => {
      warn!("Websocket login failed | {} | {:#}", e.status, e.error);
      let _ = socket
        .send(ws::Message::text(format!(
          "[{}]: {}",
          e.status,
          e.status.canonical_reason().unwrap_or("Server Error")
        )))
        .await;
      None
    }
    Err(e) => {
      let _ = socket
        .send(ws::Message::text(format!(
          "[{}]: {:#}",
          e.status, e.error
        )))
        .await;
      None
    }
  }
}

async fn check_user_valid(
  user_id: &str,
  session: Option<&Session>,
) -> anyhow::Result<User> {
  let user = get_user(user_id).await?;
  if !user.enabled {
    return Err(anyhow!("User not enabled"));
  }
  // A workload user whose rule no longer grants it access.
  check_workload_user(&user).await.map_err(|e| e.error)?;
  // A login session ended since (log out everywhere, a password
  // or 2FA change elsewhere).
  session::check(&user, session).map_err(|e| e.error)?;
  Ok(user)
}
