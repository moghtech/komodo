use std::{convert::Infallible, net::IpAddr};

use anyhow::{Context, anyhow};
use axum::{
  Router,
  extract::{
    FromRequestParts, OriginalUri, Request,
    ws::{self, WebSocket},
  },
  http::request::Parts,
  middleware::Next,
  response::Response,
  routing::get,
};
use komodo_client::{
  entities::user::{User, action_user},
  ws::WsLoginMessage,
};
use mogh_auth_client::signature::API_SIGNATURE_HEADER;
use mogh_auth_server::{
  RequestAuthentication,
  middleware::{
    accept_signed_request, accepted_signature,
    extract_request_authentication_rate_limited,
    read_signed_request_body,
  },
  request_ip::RequestIp,
};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_rate_limit::WithFailureRateLimit;
use reqwest::StatusCode;

use crate::{
  auth::{
    ApiListener, Credential, GENERAL_RATE_LIMITER, KomodoAuthImpl,
    check_credential, middleware::authenticate_session, session,
    workload_access::check_workload_user,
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
  user_router()
    // Periphery facing
    .route("/periphery", get(crate::connection::server::handler))
}

/// The user facing sockets, also served on the Action listener
/// ([crate::api::action_listener]). An upgrade request signed with
/// a signing key logs the socket in ([signed_upgrade]), the others
/// log in with their first message ([user_ws_login]).
pub fn user_router() -> Router {
  Router::new()
    .route("/update", get(update::handler))
    .route("/terminal", get(terminal::handler))
    .layer(axum::middleware::from_fn(signed_upgrade))
}

/// A socket logged in from its upgrade request, which was signed
/// with a signing key ([signed_upgrade]): no login message is
/// expected from it. The handlers extract it with
/// [MaybeSignedLogin].
#[derive(Clone)]
pub struct SignedLogin {
  user: User,
  credential: Credential,
}

/// The [SignedLogin] of the request, if its upgrade was signed.
pub struct MaybeSignedLogin(pub Option<SignedLogin>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeSignedLogin {
  type Rejection = Infallible;

  async fn from_request_parts(
    parts: &mut Parts,
    _: &S,
  ) -> Result<Self, Self::Rejection> {
    Ok(MaybeSignedLogin(
      parts.extensions.get::<SignedLogin>().cloned(),
    ))
  }
}

/// Logs a websocket in from its upgrade request when that is signed
/// with a signing key (it carries `X-API-SIGNATURE`), as the auth
/// server's middleware authenticates a signed http request: the
/// signature is verified over the `GET` (an empty body), its signer
/// authenticated like on the request apis ([authenticate_session]:
/// the key usable and its whitelist, the user enabled), and the
/// signature refused a second time (the replay check, through
/// [accept_signed_request]). The socket then carries a [SignedLogin],
/// and is told `LOGGED_IN` once it opens. A refused upgrade is
/// answered before the switch (a `4xx`), which the client reads like
/// a refused login message.
///
/// Unsigned upgrades go on to log in with their first message, as
/// the UI's and api key clients' do: the UI never signs.
async fn signed_upgrade(
  RequestIp(ip): RequestIp,
  OriginalUri(uri): OriginalUri,
  req: Request,
  next: Next,
) -> mogh_error::Result<Response> {
  if !req.headers().contains_key(API_SIGNATURE_HEADER) {
    return Ok(next.run(req).await);
  }
  let auth = KomodoAuthImpl;
  let listener = ApiListener::of(req.extensions());
  let (mut req, body) =
    read_signed_request_body(&auth, ip, req).await?;
  let req_auth = extract_request_authentication_rate_limited(
    &auth,
    ip,
    req.method(),
    &uri,
    req.headers(),
    &body,
  )
  .await?;
  let accepted = accepted_signature(&req_auth, req.headers())?;
  let (user, credential) =
    authenticate_session(req_auth, ip, listener, true)
      .with_failure_rate_limit_using_ip(&GENERAL_RATE_LIMITER, &ip)
      .await?;
  accept_signed_request(&auth, ip, accepted, &mut req).await?;
  req
    .extensions_mut()
    .insert(SignedLogin { user, credential });
  Ok(next.run(req).await)
}

/// Logs the socket in with its first message, unless its upgrade
/// request did ([signed_upgrade]: `signed`). Gives the credential,
/// which the socket checks again while open ([check_user_valid]).
async fn user_ws_login(
  mut socket: WebSocket,
  ip: IpAddr,
  listener: ApiListener,
  signed: Option<SignedLogin>,
) -> Option<(WebSocket, User, Credential)> {
  if let Some(SignedLogin { user, credential }) = signed {
    let _ = socket.send(ws::Message::text("LOGGED_IN")).await;
    return Some((socket, user, credential));
  }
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
    authenticate_session(auth, ip, listener, true).await
  }
  // Best effort, like the auth server counts request authentication:
  // jwts and api key secrets can't be guessed, and a UI opens
  // several sockets at once. The refusals which are no guesses (an
  // ended session, an out of sync workload user, a disabled user)
  // are marked uncounted, server errors are never counted.
  .with_failure_rate_limit_using_ip(&GENERAL_RATE_LIMITER, &ip)
  .await;
  match res {
    Ok((user, credential)) => {
      let _ = socket.send(ws::Message::text("LOGGED_IN")).await;
      Some((socket, user, credential))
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

/// Checks the credential which opened a socket and its user again,
/// while the socket is open: its login token expired or its session
/// ended (log out everywhere, a credential change elsewhere), its api
/// key deleted or expired, its Action's run ended, the user deleted
/// or disabled, or a workload user's rule no longer granting it
/// access. The socket closes on an error.
async fn check_user_valid(
  credential: &Credential,
) -> anyhow::Result<User> {
  check_credential(credential).await?;
  let user = match credential {
    Credential::Session { id, .. }
    | Credential::ApiKey { id, .. }
    | Credential::SigningKey { id, .. } => get_user(id).await?,
    // Lives as long as its run, which [check_credential] checked.
    Credential::Action { .. } => return Ok(action_user().to_owned()),
  };
  if !user.enabled {
    return Err(anyhow!("User not enabled"));
  }
  // A workload user whose rule no longer grants it access.
  check_workload_user(&user).await.map_err(|e| e.error)?;
  if let Credential::Session { session, .. } = credential {
    session::check(&user, Some(session)).map_err(|e| e.error)?;
  }
  Ok(user)
}

#[cfg(test)]
mod tests {
  use std::net::SocketAddr;

  use futures_util::{SinkExt as _, StreamExt as _};
  use tokio_tungstenite::tungstenite::Message;

  use super::*;

  /// The reply of the update socket to a first message of `len`
  /// bytes, None when it closes without one.
  async fn reply_to_message_of(len: usize) -> Option<String> {
    let app = Router::new().route("/update", get(update::handler));
    let listener =
      tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
      axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
      )
      .await
    });
    let (mut socket, _) =
      tokio_tungstenite::connect_async(format!("ws://{addr}/update"))
        .await
        .unwrap();
    let _ = socket.send(Message::text("x".repeat(len))).await;
    let reply = loop {
      match socket.next().await {
        Some(Ok(Message::Text(text))) => {
          break Some(text.to_string());
        }
        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
          break None;
        }
        Some(Ok(_)) => continue,
      }
    };
    server.abort();
    reply
  }

  /// The login message is read before any credential is checked: a
  /// large one is refused as it arrives, rather than buffered (up to
  /// 64 MiB by default, for the 10 s of the login timeout). A small
  /// one is read, and refused as no login.
  #[tokio::test]
  async fn update_sockets_refuse_large_messages() {
    let reply = reply_to_message_of(100).await.unwrap();
    assert!(reply.contains("Invalid login message"), "{reply}");
    let reply = reply_to_message_of(100 * 1024).await;
    assert!(
      !reply
        .as_deref()
        .is_some_and(|reply| reply.contains("Invalid login message")),
      "{reply:?}"
    );
  }
}
