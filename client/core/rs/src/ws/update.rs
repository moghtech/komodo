use std::time::{Duration, Instant};

use anyhow::Context;
use futures_util::TryStreamExt;
use mogh_error::serialize_error;
use thiserror::Error;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::{
  KomodoClient, entities::update::UpdateListItem, ws::LoginRefused,
};

#[derive(Debug, Clone)]
pub enum UpdateWsMessage {
  Update(UpdateListItem),
  Error(UpdateWsError),
  Disconnected,
  Reconnected,
}

#[derive(Error, Debug, Clone)]
pub enum UpdateWsError {
  #[error("Failed to connect | {0}")]
  ConnectionError(String),
  #[error("Failed to recieve message | {0}")]
  MessageError(String),
  #[error("Did not recognize message | {0}")]
  MessageUnrecognized(String),
  /// Core refused the login (eg. `401` for a deleted api key or a
  /// disabled user). The subscription ends with it: logging in again
  /// would be refused the same way, and each refused login counts
  /// against Core's auth rate limit for the client's ip. Not for a
  /// signed upgrade refused for its timestamp (a slow connect, clocks
  /// apart): that one is a [UpdateWsError::ConnectionError], retried
  /// with the backoff.
  #[error("Login refused, stopped reconnecting | {0}")]
  LoginRefused(String),
}

/// The delay before reconnecting after a failed attempt, doubled
/// after each one up to [MAX_RETRY_DELAY].
const MIN_RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
/// A connection which lasted this long reconnects right away
/// when it drops, and the backoff starts over.
const STABLE_CONNECTION: Duration = Duration::from_secs(30);

impl KomodoClient {
  /// Subscribes to the Komodo Core update websocket,
  /// and forwards the updates over a channel.
  /// Handles reconnection internally, with backoff.
  ///
  /// The subscription ends, and the channel closes, when the token
  /// is cancelled, every receiver is dropped, or Core refuses the
  /// login ([UpdateWsError::LoginRefused]).
  ///
  /// ```text
  /// let (mut rx, _) = komodo.subscribe_to_updates()?;
  /// loop {
  ///   let update = match rx.recv().await {
  ///     Ok(msg) => msg,
  ///     Err(e) => {
  ///       error!("🚨 recv error | {e:?}");
  ///       break;
  ///     }
  ///   };
  ///   // Handle the update
  ///   info!("Got update: {update:?}");
  /// }
  /// ```
  pub fn subscribe_to_updates(
    self,
    // retry_cooldown_secs: u64,
  ) -> anyhow::Result<(
    broadcast::Receiver<UpdateWsMessage>,
    CancellationToken,
  )> {
    let (tx, rx) = broadcast::channel(128);
    let cancel = CancellationToken::new();
    tokio::spawn(self.forward_updates(tx, cancel.clone()));
    Ok((rx, cancel))
  }

  async fn forward_updates(
    self,
    tx: broadcast::Sender<UpdateWsMessage>,
    cancel: CancellationToken,
  ) {
    let mut retry_delay = MIN_RETRY_DELAY;
    loop {
      let connect = tokio::select! {
        _ = cancel.cancelled() => return,
        res = self.connect_login_user_websocket("/update", None) => res,
      };
      let mut ws = match connect {
        Ok(ws) => ws,
        Err(e) => {
          if let Some(refused) = e.downcast_ref::<LoginRefused>()
            && refused.is_final()
          {
            let _ = tx.send(UpdateWsMessage::Error(
              UpdateWsError::LoginRefused(
                refused.reply().to_string(),
              ),
            ));
            return;
          }
          // Stops when no receiver is left, or when cancelled.
          if tx
            .send(UpdateWsMessage::Error(
              UpdateWsError::ConnectionError(serialize_error(&e)),
            ))
            .is_err()
            || !sleep_or_cancel(retry_delay, &cancel).await
          {
            return;
          }
          retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
          continue;
        }
      };

      let connected_at = Instant::now();
      let mut sent = tx.send(UpdateWsMessage::Reconnected);

      // ==================
      // HANLDE MSGS
      // ==================
      while sent.is_ok() {
        let msg = tokio::select! {
          _ = cancel.cancelled() => {
            let _ = ws.close(None).await;
            return;
          }
          msg = ws.try_next() => msg,
        };
        sent = match msg.context("failed to recieve message") {
          Ok(Some(Message::Text(msg))) => {
            match serde_json::from_str::<UpdateListItem>(&msg) {
              Ok(msg) => tx.send(UpdateWsMessage::Update(msg)),
              Err(_) => tx.send(UpdateWsMessage::Error(
                UpdateWsError::MessageUnrecognized(msg.to_string()),
              )),
            }
          }
          Ok(Some(Message::Close(_))) | Ok(None) => {
            let _ = ws.close(None).await;
            if tx.send(UpdateWsMessage::Disconnected).is_err() {
              return;
            }
            break;
          }
          Err(e) => {
            let _ = tx.send(UpdateWsMessage::Error(
              UpdateWsError::MessageError(serialize_error(&e)),
            ));
            let _ = ws.close(None).await;
            if tx.send(UpdateWsMessage::Disconnected).is_err() {
              return;
            }
            break;
          }
          // ignore
          Ok(Some(_)) => continue,
        };
      }

      // Every receiver was dropped, nothing to forward to.
      if sent.is_err() {
        let _ = ws.close(None).await;
        return;
      }

      if connected_at.elapsed() >= STABLE_CONNECTION {
        retry_delay = MIN_RETRY_DELAY;
      } else {
        // Dropped right after it logged in: don't reconnect in a loop.
        if !sleep_or_cancel(retry_delay, &cancel).await {
          return;
        }
        retry_delay = (retry_delay * 2).min(MAX_RETRY_DELAY);
      }
    }
  }
}

/// False when cancelled before the delay is over.
async fn sleep_or_cancel(
  delay: Duration,
  cancel: &CancellationToken,
) -> bool {
  tokio::select! {
    _ = cancel.cancelled() => false,
    _ = tokio::time::sleep(delay) => true,
  }
}

// The blocking reqwest client of the `blocking` feature
// can't be created inside an async test.
#[cfg(all(test, not(feature = "blocking")))]
mod tests {
  use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
  };

  use futures_util::{SinkExt, StreamExt};
  use tokio::{
    net::TcpListener,
    sync::{broadcast::error::RecvError, oneshot},
    time::timeout,
  };
  use tokio_tungstenite::{WebSocketStream, accept_async};

  use super::*;

  const WAIT: Duration = Duration::from_secs(10);

  /// A stand-in for Core on a local port: each websocket gets the
  /// next login reply, and is then handed to `then`.
  async fn core<F, Fut>(replies: Vec<&'static str>, then: F) -> String
  where
    F: Fn(WebSocketStream<tokio::net::TcpStream>) -> Fut
      + Send
      + 'static,
    Fut: Future<Output = ()> + Send,
  {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address =
      format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
      for reply in replies {
        let (socket, _) = listener.accept().await.unwrap();
        let mut ws = accept_async(socket).await.unwrap();
        // The login message
        ws.next().await.unwrap().unwrap();
        ws.send(Message::Text(reply.into())).await.unwrap();
        if reply == "LOGGED_IN" {
          then(ws).await;
        } else {
          let _ = ws.close(None).await;
        }
      }
    });
    address
  }

  /// Waits for the client to close the socket.
  async fn closed(mut ws: WebSocketStream<tokio::net::TcpStream>) {
    while let Some(Ok(msg)) = ws.next().await {
      if msg.is_close() {
        break;
      }
    }
  }

  async fn recv(
    rx: &mut broadcast::Receiver<UpdateWsMessage>,
  ) -> Result<UpdateWsMessage, RecvError> {
    timeout(WAIT, rx.recv()).await.unwrap()
  }

  #[tokio::test]
  async fn refused_login_is_not_retried() {
    let logins = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address =
      format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn({
      let logins = logins.clone();
      async move {
        loop {
          let (socket, _) = listener.accept().await.unwrap();
          let mut ws = accept_async(socket).await.unwrap();
          ws.next().await.unwrap().unwrap();
          logins.fetch_add(1, Ordering::SeqCst);
          let _ = ws
            .send(Message::Text(
              "[401 Unauthorized]: Invalid user credentials".into(),
            ))
            .await;
          let _ = ws.close(None).await;
        }
      }
    });
    let (mut rx, _cancel) =
      KomodoClient::new(address, "key", "secret")
        .subscribe_to_updates()
        .unwrap();
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Error(UpdateWsError::LoginRefused(reply)))
        if reply.starts_with("[401 Unauthorized]")
    ));
    // The subscription ended after the one login.
    assert!(matches!(recv(&mut rx).await, Err(RecvError::Closed)));
    assert_eq!(logins.load(Ordering::SeqCst), 1);
  }

  #[tokio::test]
  async fn unavailable_core_is_retried() {
    let address = core(
      vec![
        "[503 Service Unavailable]: Service Unavailable",
        "LOGGED_IN",
      ],
      closed,
    )
    .await;
    let (mut rx, cancel) =
      KomodoClient::new(address, "key", "secret")
        .subscribe_to_updates()
        .unwrap();
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Error(UpdateWsError::ConnectionError(e)))
        if e.contains("503")
    ));
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Reconnected)
    ));
    cancel.cancel();
  }

  /// A login refused for the signature's timestamp (a slow connect,
  /// clocks briefly apart) is no reason to stop: the subscription
  /// retries, and the error says what is wrong.
  #[tokio::test]
  async fn timestamp_refusals_are_retried() {
    let refusal: &'static str = Box::leak(
      format!(
        "[401 Unauthorized]: {}: X-API-TIMESTAMP is 1500ms from it, 1000ms are tolerated",
        mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
      )
      .into_boxed_str(),
    );
    let address = core(vec![refusal, "LOGGED_IN"], closed).await;
    let (mut rx, cancel) =
      KomodoClient::new(address, "key", "secret")
        .subscribe_to_updates()
        .unwrap();
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Error(UpdateWsError::ConnectionError(e)))
        if e.contains("signed_request_timestamp_tolerance_ms")
    ));
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Reconnected)
    ));
    cancel.cancel();
  }

  /// Cancelling closes the socket while it waits for messages.
  #[tokio::test]
  async fn cancel_closes_the_connection() {
    let (closed_tx, closed_rx) = oneshot::channel();
    let closed_tx = Arc::new(std::sync::Mutex::new(Some(closed_tx)));
    let address = core(vec!["LOGGED_IN"], move |ws| {
      let closed_tx = closed_tx.clone();
      async move {
        closed(ws).await;
        if let Some(tx) = closed_tx.lock().unwrap().take() {
          let _ = tx.send(());
        }
      }
    })
    .await;
    let (mut rx, cancel) =
      KomodoClient::new(address, "key", "secret")
        .subscribe_to_updates()
        .unwrap();
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Reconnected)
    ));
    cancel.cancel();
    timeout(WAIT, closed_rx).await.unwrap().unwrap();
    assert!(matches!(recv(&mut rx).await, Err(RecvError::Closed)));
  }

  /// Once every receiver is dropped, the next message
  /// closes the socket rather than going nowhere.
  #[tokio::test]
  async fn dropped_receivers_close_the_connection() {
    let (send_tx, send_rx) = oneshot::channel::<()>();
    let (closed_tx, closed_rx) = oneshot::channel();
    let channels =
      Arc::new(std::sync::Mutex::new(Some((send_rx, closed_tx))));
    let address = core(vec!["LOGGED_IN"], move |mut ws| {
      let channels = channels.clone();
      async move {
        let (send_rx, closed_tx) =
          channels.lock().unwrap().take().unwrap();
        send_rx.await.unwrap();
        ws.send(Message::Text("{}".into())).await.unwrap();
        closed(ws).await;
        let _ = closed_tx.send(());
      }
    })
    .await;
    let (mut rx, _cancel) =
      KomodoClient::new(address, "key", "secret")
        .subscribe_to_updates()
        .unwrap();
    assert!(matches!(
      recv(&mut rx).await,
      Ok(UpdateWsMessage::Reconnected)
    ));
    drop(rx);
    send_tx.send(()).unwrap();
    timeout(WAIT, closed_rx).await.unwrap().unwrap();
  }
}
