use std::{collections::HashMap, time::Duration};

use anyhow::anyhow;
use axum::{
  extract::{WebSocketUpgrade, ws::Message},
  response::IntoResponse,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use komodo_client::entities::{
  ResourceTarget, permission::PermissionLevel,
  update::UpdateListItem, user::User,
};
use mogh_auth_server::request_ip::RequestIp;
use mogh_error::serialize_error;
use serde_json::json;
use tokio::{select, time::Instant};
use tokio_util::sync::CancellationToken;

use crate::{
  auth::ApiListener,
  helpers::{
    channel::update_channel, query::get_user_permission_on_target,
    status::NotFound,
  },
  permission::{check_user_target_access, is_own_send_alert},
};

/// The largest message a client can send on the update socket, read
/// before the login: the login itself, after it only Close.
const MAX_UPDATE_MESSAGE_BYTES: usize = 64 * 1024;

/// How often a socket checks its credential and user again while
/// updates flow (every keep-alive ping too, when none do). An update
/// is broadcast on every stage of every execution, so checking before
/// each one cost every socket several queries per update.
const RECHECK_INTERVAL: Duration = Duration::from_secs(10);

pub async fn handler(
  RequestIp(ip): RequestIp,
  listener: ApiListener,
  super::MaybeSignedLogin(signed): super::MaybeSignedLogin,
  ws: WebSocketUpgrade,
) -> impl IntoResponse {
  // handle http -> ws updgrade
  ws.max_message_size(MAX_UPDATE_MESSAGE_BYTES)
    .max_frame_size(MAX_UPDATE_MESSAGE_BYTES)
    .on_upgrade(move |socket| async move {
    let Some((client_socket, user, credential)) =
      super::user_ws_login(socket, ip, listener, signed).await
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
      let mut user = user;
      let mut checked_at = Instant::now();
      let mut visible = VisibleTargets::default();
      loop {
        // poll for updates off the receiver / await cancel / send keep-alive ping.
        let (update, recheck) = select! {
          _ = cancel_clone.cancelled() => break,
          _ = keep_alive.tick() => {
            if ws_sender.send(Message::Ping(Bytes::new())).await.is_err() {
              cancel_clone.cancel();
              break;
            }
            (None, true)
          }
          update = receiver.recv() => match update {
            Ok(update) => {
              (Some(update), checked_at.elapsed() >= RECHECK_INTERVAL)
            }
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

        // Every few seconds, verify the credential and the user are
        // still valid, and kill the connection if not.
        if recheck {
          match super::check_user_valid(&credential).await {
            Ok(checked) => {
              user = checked;
              checked_at = Instant::now();
              // What the user can see may have changed too.
              visible.clear();
            }
            Err(e) => {
              let _ = ws_sender
                .send(Message::text(json!({ "type": "INVALID_USER", "msg": serialize_error(&e) }).to_string()))
                .await;
              let _ = ws_sender.close().await;
              return;
            }
          }
        }

        let Some(update) = update else {
          continue;
        };

        // Only send if user has permission on the target resource.
        if user_can_see_update(&user, &update, &mut visible).await {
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

/// Whether the user can read each target an update was about, known
/// since the user was last checked ([RECHECK_INTERVAL]): the updates of
/// an execution all have its target, and each permission lookup costs
/// several queries.
#[derive(Default)]
struct VisibleTargets(HashMap<ResourceTarget, bool>);

impl VisibleTargets {
  fn get(&self, target: &ResourceTarget) -> Option<bool> {
    self.0.get(target).copied()
  }

  fn insert(&mut self, target: ResourceTarget, visible: bool) {
    self.0.insert(target, visible);
  }

  fn clear(&mut self) {
    self.0.clear();
  }
}

/// Whether the update goes to the user: an admin's, the user's own
/// SendAlert, or one of a target the user can read ([target_readable],
/// remembered in `visible`).
async fn user_can_see_update(
  user: &User,
  update: &UpdateListItem,
  visible: &mut VisibleTargets,
) -> bool {
  if user.admin
    || is_own_send_alert(
      &update.target,
      update.operation,
      &update.operator,
      user,
    )
  {
    return true;
  }
  if let Some(visible) = visible.get(&update.target) {
    return visible;
  }
  let readable = target_readable(user, &update.target).await.is_ok();
  visible.insert(update.target.clone(), readable);
  readable
}

async fn target_readable(
  user: &User,
  update_target: &ResourceTarget,
) -> anyhow::Result<()> {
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

#[cfg(test)]
mod tests {
  use super::*;

  /// The visibility of a target is remembered until the next check
  /// of the user, which forgets it.
  #[test]
  fn visible_targets_are_kept_until_the_user_is_checked_again() {
    let mut visible = VisibleTargets::default();
    let stack = ResourceTarget::Stack(String::from("a1"));
    let build = ResourceTarget::Build(String::from("b2"));
    assert_eq!(visible.get(&stack), None);
    visible.insert(stack.clone(), true);
    visible.insert(build.clone(), false);
    assert_eq!(visible.get(&stack), Some(true));
    assert_eq!(visible.get(&build), Some(false));
    visible.clear();
    assert_eq!(visible.get(&stack), None);
  }
}
