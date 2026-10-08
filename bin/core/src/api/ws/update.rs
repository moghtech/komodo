use anyhow::anyhow;
use axum::{
  extract::{WebSocketUpgrade, ws::Message},
  response::IntoResponse,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use komodo_client::entities::{
  permission::PermissionLevel, update::UpdateListItem, user::User,
};
use mogh_auth_server::request_ip::RequestIp;
use mogh_error::serialize_error;
use serde_json::json;
use tokio::select;
use tokio_util::sync::CancellationToken;

use crate::{
  auth::action_key::RequestOrigin,
  helpers::{
    channel::update_channel, query::get_user_permission_on_target,
    status::NotFound,
  },
  permission::{check_user_target_access, is_own_send_alert},
};

pub async fn handler(
  RequestIp(ip): RequestIp,
  origin: RequestOrigin,
  ws: WebSocketUpgrade,
) -> impl IntoResponse {
  // handle http -> ws updgrade
  ws.on_upgrade(move |socket| async move {
    let Some((client_socket, user, session)) =
      super::user_ws_login(socket, ip, origin).await
    else {
      return;
    };

    // get a reveiver for internal update messages,
    // only once the client is logged in.
    let mut receiver = update_channel().receiver.resubscribe();

    let (mut ws_sender, mut ws_reciever) = client_socket.split();

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();

    tokio::spawn(async move {
      let mut keep_alive =
        tokio::time::interval(super::WS_KEEP_ALIVE_INTERVAL);
      loop {
        // poll for updates off the receiver / await cancel / send keep-alive ping.
        let update = select! {
          _ = cancel_clone.cancelled() => break,
          _ = keep_alive.tick() => {
            if ws_sender.send(Message::Ping(Bytes::new())).await.is_err() {
              cancel_clone.cancel();
              break;
            }
            continue;
          }
          update = receiver.recv() => match update {
            Ok(update) => update,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
              warn!(
                "Update websocket for user {} lagged, skipped {skipped} updates",
                user.id
              );
              continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
              cancel_clone.cancel();
              break;
            }
          }
        };

        // before sending every update, verify user is still valid.
        // kill the connection is user if found to be invalid.
        let user =
          super::check_user_valid(&user.id, session.as_ref()).await;
        let user = match user {
          Err(e) => {
            let _ = ws_sender
              .send(Message::text(json!({ "type": "INVALID_USER", "msg": serialize_error(&e) }).to_string()))
              .await;
            let _ = ws_sender.close().await;
            return;
          },
          Ok(user) => user,
        };

        // Only send if user has permission on the target resource.
        if user_can_see_update(&user, &update).await.is_ok() {
          let _ = ws_sender
            .send(Message::text(serde_json::to_string(&update).unwrap()))
            .await;
        }
      }
    });

    // Handle messages from the client.
    // After login, only handles close message.
    while let Some(msg) = ws_reciever.next().await {
      match msg {
        Ok(msg) => {
          if let Message::Close(_) = msg {
            cancel.cancel();
            return;
          }
        }
        Err(_) => {
          cancel.cancel();
          return;
        }
      }
    }
    })
}

async fn user_can_see_update(
  user: &User,
  update: &UpdateListItem,
) -> anyhow::Result<()> {
  if user.admin
    || is_own_send_alert(
      &update.target,
      update.operation,
      &update.operator,
      user,
    )
  {
    return Ok(());
  }
  let update_target = &update.target;
  let permission =
    match get_user_permission_on_target(user, update_target).await {
      Ok(permission) => permission,
      // The target was deleted, eg. by this Update.
      // Sent when GetUpdate would allow it.
      Err(e) if e.downcast_ref::<NotFound>().is_some() => {
        return check_user_target_access(
          update_target,
          user,
          PermissionLevel::Read.into(),
        )
        .await;
      }
      Err(e) => return Err(e),
    };
  if permission.level > PermissionLevel::None {
    Ok(())
  } else {
    Err(anyhow!(
      "user does not have permissions on {update_target:?}"
    ))
  }
}
