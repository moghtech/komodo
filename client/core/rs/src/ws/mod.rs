use std::{fmt::Write, sync::Arc};

use anyhow::{Context, anyhow};
use futures_util::{SinkExt as _, TryStreamExt};
use mogh_pki::EncodedKeyPair;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio_tungstenite::{
  MaybeTlsStream, WebSocketStream, tungstenite,
};
use typeshare::typeshare;

use crate::{Credentials, KomodoClient};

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
    // The path Core receives, which a signed upgrade is signed for.
    let mut path_and_query = format!("/ws{path}");
    if let Some(query) = query {
      write!(&mut path_and_query, "?{query}")?;
    }
    let endpoint = format!("{ws_address}{path_and_query}");
    let login = match &self.credentials {
      Credentials::ApiKey { key, secret } => WsLogin::Message(
        WsLoginMessage::ApiKeys {
          key: key.clone(),
          secret: secret.clone(),
        }
        .to_json_string()?,
      ),
      Credentials::SigningKey { keys, host } => WsLogin::Signed {
        keys: keys.clone(),
        host: host.clone(),
        path_and_query,
      },
    };
    // A Core (or proxy) which takes the connection and never
    // answers fails the connection, rather than hanging it.
    tokio::time::timeout(
      self.request_timeout,
      connect_and_log_in(&endpoint, login),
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

/// How a websocket is logged in.
enum WsLogin {
  /// The login message (a jwt or an api key), sent first thing after
  /// the socket opens.
  Message(String),
  /// The upgrade request is signed with the signing key (the six
  /// signature headers of a signature by both of its keys, over the
  /// `GET` of `path_and_query` with an empty body: about 7 KB): Core
  /// logs the socket in from it, and sends
  /// `LOGGED_IN` without a login message.
  Signed {
    keys: Arc<EncodedKeyPair>,
    host: String,
    path_and_query: String,
  },
}

/// Connects to the websocket at `endpoint`, and logs in with
/// `login`.
async fn connect_and_log_in(
  endpoint: &str,
  login: WsLogin,
) -> anyhow::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
  let mut ws = match &login {
    WsLogin::Message(_) => {
      tokio_tungstenite::connect_async(endpoint)
        .await
        .with_context(|| {
          format!(
            "failed to connect to Komodo websocket at {endpoint}"
          )
        })?
        .0
    }
    WsLogin::Signed {
      keys,
      host,
      path_and_query,
    } => connect_signed(endpoint, keys, host, path_and_query).await?,
  };
  if let WsLogin::Message(login_msg) = login {
    ws.send(tungstenite::Message::Text(login_msg.into()))
      .await
      .context("Failed to send websocket login message")?;
  }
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

/// Connects to the websocket at `endpoint` with the upgrade request
/// signed by `keys` for `host` and `path_and_query`, the way every
/// request of a signing key client is signed. Signed right before
/// the connect, and once more when Core refused the timestamp (the
/// first connect was slow, see mogh_auth_client's `signed_post`).
async fn connect_signed(
  endpoint: &str,
  keys: &EncodedKeyPair,
  host: &str,
  path_and_query: &str,
) -> anyhow::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
  match connect_signed_once(endpoint, keys, host, path_and_query)
    .await
  {
    Err(e)
      if e
        .downcast_ref::<LoginRefused>()
        .is_some_and(LoginRefused::signed_at_another_time) =>
    {
      connect_signed_once(endpoint, keys, host, path_and_query).await
    }
    res => res,
  }
}

/// One attempt of [connect_signed]. Core refusing the upgrade (a
/// `4xx` before the switch, with the reason it answers a refused
/// login message with) is a [LoginRefused].
async fn connect_signed_once(
  endpoint: &str,
  keys: &EncodedKeyPair,
  host: &str,
  path_and_query: &str,
) -> anyhow::Result<WebSocketStream<MaybeTlsStream<TcpStream>>> {
  use tungstenite::client::IntoClientRequest as _;
  let mut request =
    endpoint.into_client_request().with_context(|| {
      format!("Invalid Komodo websocket address {endpoint}")
    })?;
  let headers =
    mogh_auth_client::signature::signed_request_headers_with_keys(
      keys,
      host,
      "GET",
      path_and_query,
      b"",
    )
    .context("Failed to sign the websocket upgrade")?;
  for (header, value) in headers {
    request.headers_mut().insert(
      header,
      value.parse().context("Invalid signature header")?,
    );
  }
  match tokio_tungstenite::connect_async(request).await {
    Ok((ws, _)) => Ok(ws),
    Err(tungstenite::Error::Http(response)) => {
      Err(LoginRefused::from_http(&response).into())
    }
    Err(e) => Err(anyhow::Error::from(e).context(format!(
      "failed to connect to Komodo websocket at {endpoint}"
    ))),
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

  /// Core's refusal of a signed upgrade request, before the switch
  /// to the websocket: its status and body, in the form of a
  /// refused login message.
  fn from_http(
    response: &tungstenite::http::Response<Option<Vec<u8>>>,
  ) -> LoginRefused {
    let status = response.status();
    let body = response
      .body()
      .as_deref()
      .map(String::from_utf8_lossy)
      .unwrap_or_default();
    LoginRefused {
      reply: format!(
        "[{} {}]: {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or_default(),
        body.trim()
      ),
      status: Some(status.as_u16()),
    }
  }

  /// The reply Core sent.
  pub(crate) fn reply(&self) -> &str {
    &self.reply
  }

  /// Whether Core refused a signed upgrade for its timestamp
  /// (mogh_auth_client's `SIGNED_AT_ANOTHER_TIME`): the clocks
  /// disagree, or the request took too long to arrive. The key is
  /// fine, and an upgrade signed anew may get through.
  pub(crate) fn signed_at_another_time(&self) -> bool {
    self
      .reply
      .contains(mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME)
  }

  /// Whether logging in again the same way would be refused the same
  /// way: a 4xx refusal (eg. a deleted api key, a disabled user), but
  /// for the timeout waiting for the login (408), the rate limit
  /// (429) and a signed upgrade refused for its timestamp
  /// ([Self::signed_at_another_time]: a slow connect or clocks
  /// briefly apart, eg. a VM resumed before NTP stepped its clock,
  /// which the next attempt may not meet). Each refused login counts
  /// against Core's auth rate limit for the client's ip, which then
  /// refuses every request from it.
  pub(crate) fn is_final(&self) -> bool {
    !self.signed_at_another_time()
      && self.status.is_some_and(|status| {
        (400..500).contains(&status) && !matches!(status, 408 | 429)
      })
  }
}

impl std::fmt::Display for LoginRefused {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(f, "Failed to log in | {}", self.reply)?;
    if self.signed_at_another_time() {
      // Read like a bad credential otherwise.
      write!(
        f,
        " | The clocks of this client and Core are further apart, or connecting took longer, \
        than Core's signed_request_timestamp_tolerance_ms allows: a websocket upgrade is \
        signed before its connection is made (DNS, TCP, TLS), which can't be warmed up \
        the way an http request is"
      )?;
    }
    Ok(())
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
    // A signed upgrade refused for its timestamp (twice, see
    // `connect_signed`): the key is fine, the next attempt may get
    // through. The error says what is wrong.
    let timestamp = format!(
      "[401 Unauthorized]: {}: X-API-TIMESTAMP is 1500ms from it, 1000ms are tolerated",
      mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
    );
    assert!(!refused(&timestamp));
    let message = LoginRefused::from_reply(&timestamp).to_string();
    assert!(
      message.contains("signed_request_timestamp_tolerance_ms"),
      "{message}"
    );
    // The same refused before the switch, as Core answers the
    // upgrade request.
    let response = tungstenite::http::Response::builder()
      .status(401)
      .body(Some(
        mogh_auth_client::signature::SIGNED_AT_ANOTHER_TIME
          .as_bytes()
          .to_vec(),
      ))
      .unwrap();
    assert!(!LoginRefused::from_http(&response).is_final());
  }

  /// A signed upgrade Core refuses before the switch reads like a
  /// refused login message, with its status.
  #[test]
  fn refused_signed_upgrades_are_login_refusals() {
    let response = tungstenite::http::Response::builder()
      .status(401)
      .body(Some(b"Invalid client credentials\n".to_vec()))
      .unwrap();
    let refused = LoginRefused::from_http(&response);
    assert_eq!(
      refused.reply(),
      "[401 Unauthorized]: Invalid client credentials"
    );
    assert!(refused.is_final());
    let response = tungstenite::http::Response::builder()
      .status(429)
      .body(None)
      .unwrap();
    let refused = LoginRefused::from_http(&response);
    assert_eq!(refused.reply(), "[429 Too Many Requests]: ");
    assert!(!refused.is_final());
  }
}
