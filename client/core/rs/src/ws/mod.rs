use std::fmt::Write;

use anyhow::{Context, anyhow};
use futures_util::{SinkExt as _, TryStreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_tungstenite::{
  MaybeTlsStream, WebSocketStream, tungstenite,
};
use typeshare::typeshare;

use crate::KomodoClient;

pub mod terminal;
pub mod update;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "type", content = "params")]
pub enum WsLoginMessage {
  Jwt { jwt: String },
  ApiKeys { key: String, secret: String },
}

impl WsLoginMessage {
  pub fn from_json_str(json: &str) -> anyhow::Result<WsLoginMessage> {
    serde_json::from_str(json)
      .context("failed to parse json as WsLoginMessage")
  }

  pub fn to_json_string(&self) -> anyhow::Result<String> {
    serde_json::to_string(self)
      .context("failed to serialize WsLoginMessage to json string")
  }
}

impl KomodoClient {
  async fn connect_login_user_websocket(
    &self,
    path: &str,
    query: Option<&str>,
  ) -> anyhow::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
    let ws_address = if let Some(rest) =
      self.address.strip_prefix("http://")
    {
      format!("ws://{rest}")
    } else if let Some(rest) = self.address.strip_prefix("https://") {
      format!("wss://{rest}")
    } else {
      self.address.clone()
    };
    let mut endpoint = format!("{ws_address}/ws{path}");
    if let Some(query) = query {
      write!(&mut endpoint, "?{query}")?;
    }
    let login_msg = WsLoginMessage::ApiKeys {
      key: self.key.clone(),
      secret: self.secret.clone(),
    }
    .to_json_string()?;
    // A Core (or proxy) which takes the connection and never
    // answers fails the connection, rather than hanging it.
    tokio::time::timeout(
      self.request_timeout,
      connect_and_log_in(&endpoint, login_msg),
    )
    .await
    .unwrap_or_else(|_| {
      Err(anyhow!(
        "Timed out after {:?} connecting and logging in to the Komodo websocket at {endpoint}",
        self.request_timeout
      ))
    })
  }
}

/// Connects to the websocket at `endpoint`, and logs in with
/// `login_msg`.
async fn connect_and_log_in(
  endpoint: &str,
  login_msg: String,
) -> anyhow::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
  let (mut ws, _) = tokio_tungstenite::connect_async(endpoint)
    .await
    .with_context(|| {
      format!("failed to connect to Komodo websocket at {endpoint}")
    })?;
  ws.send(tungstenite::Message::Text(login_msg.into()))
    .await
    .context("Failed to send websocket login message")?;
  loop {
    match ws
      .try_next()
      .await
      .context("Failed to receive websocket login response")?
    {
      Some(tungstenite::Message::Text(msg)) => {
        if msg == "LOGGED_IN" {
          return Ok(ws);
        } else {
          let _ = ws.close(None).await;
          return Err(LoginRefused::from_reply(&msg).into());
        }
      }
      Some(tungstenite::Message::Close(_)) | None => {
        let _ = ws.close(None).await;
        return Err(anyhow!("Socket closed before login"));
      }
      // Keep looping on other message types
      Some(_) => {}
    };
  }
}

/// Core's answer to a websocket login it refused:
/// `[<status>]: <reason>`, eg. `[401 Unauthorized]: ...`.
#[derive(Debug)]
pub(crate) struct LoginRefused {
  reply: String,
  /// The http status of the refusal.
  status: Option<u16>,
}

impl LoginRefused {
  fn from_reply(reply: &str) -> LoginRefused {
    let status = reply.strip_prefix('[').and_then(|rest| {
      let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
      rest[..end].parse().ok()
    });
    LoginRefused {
      reply: reply.to_string(),
      status,
    }
  }

  /// The reply Core sent.
  pub(crate) fn reply(&self) -> &str {
    &self.reply
  }

  /// Whether logging in again the same way would be refused the same
  /// way: a 4xx refusal (eg. a deleted api key, a disabled user), but
  /// for the timeout waiting for the login (408) and the rate limit
  /// (429). Each refused login counts against Core's auth rate limit
  /// for the client's ip, which then refuses every request from it.
  pub(crate) fn is_final(&self) -> bool {
    self.status.is_some_and(|status| {
      (400..500).contains(&status) && !matches!(status, 408 | 429)
    })
  }
}

impl std::fmt::Display for LoginRefused {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "Failed to log in | {}", self.reply)
  }
}

impl std::error::Error for LoginRefused {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn login_refusals_retried_or_not() {
    let refused = |reply| LoginRefused::from_reply(reply).is_final();
    assert!(refused("[401 Unauthorized]: Invalid user credentials"));
    assert!(refused("[403 Forbidden]: ip not allowed"));
    assert!(refused("[400 Bad Request]: Invalid login message"));
    assert!(!refused("[429 Too Many Requests]: Too many attempts"));
    assert!(!refused("[408 Request Timeout]: Timed out"));
    assert!(!refused(
      "[503 Service Unavailable]: Service Unavailable"
    ));
    assert!(!refused("[500 Internal Server Error]: Server Error"));
    assert!(!refused("Unexpected reply"));
    assert_eq!(
      LoginRefused::from_reply("[401 Unauthorized]: x").to_string(),
      "Failed to log in | [401 Unauthorized]: x"
    );
  }
}
