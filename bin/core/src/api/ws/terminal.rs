use anyhow::anyhow;
use axum::{
  extract::{FromRequestParts, WebSocketUpgrade, ws},
  http::request,
  response::IntoResponse,
};
use bytes::Bytes;
use colored::Colorize;
use futures_util::{SinkExt, StreamExt as _};
use komodo_client::{
  api::terminal::ConnectTerminalQuery,
  entities::{terminal::TerminalTarget, user::User},
};
use mogh_auth_server::request_ip::RequestIp;
use periphery_client::api::terminal::DisconnectTerminal;
use serde::de::DeserializeOwned;
use tokio_util::sync::CancellationToken;

use crate::{
  auth::{ApiListener, Credential},
  helpers::terminal::{
    check_target_permission, setup_target_for_user,
  },
  periphery::{PeripheryClient, terminal::ConnectTerminalResponse},
  state::periphery_connections,
};

/// The largest message a client can send on a terminal socket, read
/// before the login too: the login, then keystrokes and pastes.
/// Below the 16 MiB Periphery takes.
const MAX_TERMINAL_MESSAGE_BYTES: usize = 1024 * 1024;

#[instrument("ConnectTerminal", skip(ws, signed))]
pub async fn handler(
  RequestIp(ip): RequestIp,
  listener: ApiListener,
  super::MaybeSignedLogin(signed): super::MaybeSignedLogin,
  Qs(query): Qs<ConnectTerminalQuery>,
  ws: WebSocketUpgrade,
) -> impl IntoResponse {
  ws.max_message_size(MAX_TERMINAL_MESSAGE_BYTES)
    .max_frame_size(MAX_TERMINAL_MESSAGE_BYTES)
    .on_upgrade(move |socket| async move {
      let Some((mut client_socket, user, credential)) =
        super::user_ws_login(socket, ip, listener, signed).await
      else {
        return;
      };

      let (periphery, target, response) =
        match setup_forwarding(query, &user).await {
          Ok(response) => response,
          Err(e) => {
            let _ = client_socket
              .send(ws::Message::text(format!("ERROR: {e:#}")))
              .await;
            let _ = client_socket.close().await;
            return;
          }
        };

      forward_ws_channel(
        periphery,
        client_socket,
        response,
        &user.id,
        &credential,
        &target,
      )
      .await
    })
}

async fn setup_forwarding(
  ConnectTerminalQuery {
    target,
    terminal,
    init,
  }: ConnectTerminalQuery,
  user: &User,
) -> anyhow::Result<(
  PeripheryClient,
  TerminalTarget,
  ConnectTerminalResponse,
)> {
  let (target, terminal, periphery) =
    setup_target_for_user(target, terminal, init, user).await?;
  let response =
    periphery.connect_terminal(terminal, target.clone()).await?;
  Ok((periphery, target, response))
}

/// The socket outlives the login which opened it, and every
/// keystroke acts on the target. Checked again on every keep-alive
/// ping: a credential which no longer authenticates (a login token
/// expired, an api key deleted or its whitelist narrowed past the
/// socket's ip, an Action's run over), a user deleted
/// or disabled (eg. the workload user of a disabled trusted issuer
/// rule), whose login session ended, or no longer permitted to use
/// the target's terminals, is disconnected.
async fn check_terminal_access(
  credential: &Credential,
  target: &TerminalTarget,
) -> anyhow::Result<()> {
  let user = super::check_user_valid(credential).await?;
  check_target_permission(target, &user).await
}

async fn forward_ws_channel(
  periphery: PeripheryClient,
  client_socket: axum::extract::ws::WebSocket,
  ConnectTerminalResponse {
    channel,
    sender: periphery_sender,
    receiver: mut periphery_receiver,
  }: ConnectTerminalResponse,
  user_id: &str,
  credential: &Credential,
  target: &TerminalTarget,
) {
  let (mut client_send, mut client_receive) = client_socket.split();
  let cancel = CancellationToken::new();

  periphery_receiver.set_cancel(cancel.clone());

  trace!("starting ws exchange");

  let core_to_periphery = async {
    loop {
      let client_recv_res = tokio::select! {
        res = client_receive.next() => res,
        _ = cancel.cancelled() => break,
      };
      let bytes = match client_recv_res {
        Some(Ok(ws::Message::Binary(bytes))) => bytes.into(),
        Some(Ok(ws::Message::Text(text))) => {
          let bytes: Bytes = text.into();
          bytes.into()
        }
        Some(Ok(ws::Message::Close(_frame))) => {
          break;
        }
        Some(Err(_e)) => {
          break;
        }
        None => {
          break;
        }
        // Ignore
        Some(Ok(_)) => continue,
      };
      if let Err(_e) =
        periphery_sender.send_terminal(channel, Ok(bytes)).await
      {
        break;
      };
    }
    cancel.cancel();
    let _ = periphery_sender
      .send_terminal(channel, Err(anyhow!("Client disconnected")))
      .await;
  };

  let periphery_to_core = async {
    let mut keep_alive =
      tokio::time::interval(super::WS_KEEP_ALIVE_INTERVAL);
    loop {
      // Already adheres to cancellation token
      let recv = tokio::select! {
        // Websocket keep-alive ping, and access check
        _ = keep_alive.tick() => {
          if client_send
            .send(ws::Message::Ping(Bytes::new()))
            .await
            .is_err()
          {
            break;
          }
          if let Err(e) =
            check_terminal_access(credential, target).await
          {
            warn!(
              "Disconnecting terminal of user {user_id}: access check failed | {e:#}"
            );
            // No details: the user may no longer be allowed any.
            let _ = client_send
              .send(ws::Message::text(format!(
                "\r\n\n{}: Terminal access was revoked, or could not be checked",
                "ERROR".red().bold()
              )))
              .await;
            break;
          }
          continue;
        }
        recv = periphery_receiver.recv() => recv,
      };
      match recv {
        Ok(Ok(bytes)) => {
          if let Err(e) =
            client_send.send(ws::Message::Binary(bytes.into())).await
          {
            debug!("{e:?}");
            break;
          };
        }
        Ok(Err(e)) => {
          let message = format!("{}: {e:#}", "ERROR".red().bold());
          if message.contains("pty exited") {
            let _ = client_send
              .send(ws::Message::text(format!(
                "\n{} {}",
                "pty".bold(),
                "exited".red().bold()
              )))
              .await;
          } else {
            let _ = client_send
              .send(ws::Message::text(message.replace('\n', "\r\n")))
              .await;
          }
          break;
        }
        Err(_) => {
          let _ = client_send
            .send(ws::Message::text("\r\n\nSTREAM EOF"))
            .await;
          break;
        }
      }
    }
    let _ = client_send.close().await;
    cancel.cancel();
  };

  tokio::join!(core_to_periphery, periphery_to_core);

  // Cleanup
  if let Err(e) =
    periphery.request(DisconnectTerminal { channel }).await
  {
    warn!(
      "Failed to disconnect Periphery terminal forwarding | {e:#}",
    )
  }
  if let Some(connection) =
    periphery_connections().get(&periphery.id).await
  {
    connection.terminals.remove(&channel).await;
  }
}

pub struct Qs<T>(pub T);

impl<S, T> FromRequestParts<S> for Qs<T>
where
  S: Send + Sync,
  T: DeserializeOwned,
{
  type Rejection = axum::response::Response;

  async fn from_request_parts(
    parts: &mut request::Parts,
    _state: &S,
  ) -> Result<Self, Self::Rejection> {
    let raw = parts.uri.query().unwrap_or_default();
    serde_qs::from_str::<T>(raw).map(Qs).map_err(|e| {
      axum::response::IntoResponse::into_response((
        axum::http::StatusCode::BAD_REQUEST,
        format!("Failed to parse request query: {e}"),
      ))
    })
  }
}
