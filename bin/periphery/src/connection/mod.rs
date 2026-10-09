use std::time::Duration;

use anyhow::anyhow;
use encoding::{CastBytes as _, Decode as _, Encode as _};
use mogh_resolver::Resolve;
use periphery_client::transport::{
  EncodedRequestMessage, EncodedTransportMessage, RequestMessage,
  TransportMessage,
};
use transport::{
  auth::{
    ConnectionIdentifiers, LoginFlow, LoginFlowArgs,
    PublicKeyValidator,
  },
  channel::{BufferedReceiver, Sender, UndeliveredMessage},
  websocket::{
    Websocket, WebsocketReceiverExt as _, WebsocketSender as _,
  },
};

use crate::{
  api::{Args, PeripheryRequest},
  config::periphery_config,
  state::{CorePublicKeys, core_public_keys, periphery_keys},
};

pub mod client;
pub mod server;

impl PublicKeyValidator for &CorePublicKeys {
  type ValidationResult = ();
  #[instrument("ValidateCorePublicKey", skip(self))]
  async fn validate(&self, public_key: String) -> anyhow::Result<()> {
    if self.is_valid(&public_key).await {
      Ok(())
    } else {
      Err(
        anyhow!("{public_key} is invalid")
          .context("Ensure public key matches one of the 'core_public_keys' in periphery config (PERIPHERY_CORE_PUBLIC_KEYS)")
          .context("Periphery failed to validate Core public key"),
      )
    }
  }
}

#[instrument("StandardCoreLoginFlow", skip(socket, identifiers))]
async fn handle_login<W: Websocket, L: LoginFlow>(
  socket: &mut W,
  identifiers: ConnectionIdentifiers<'_>,
  should_close: bool,
) -> anyhow::Result<()> {
  L::login(LoginFlowArgs {
    socket,
    identifiers,
    private_key: periphery_keys().load().private.as_str(),
    public_key_validator: core_public_keys(),
    should_close,
  })
  .await
}

async fn handle_socket<W: Websocket>(
  socket: W,
  core: &str,
  sender: &Sender<EncodedTransportMessage>,
  receiver: &mut BufferedReceiver<EncodedTransportMessage>,
) {
  let config = periphery_config();
  info!(
    "Logged in to Komodo Core {core} websocket{}",
    if !config.core_addresses.is_empty()
      && !config.connect_as.is_empty()
    {
      format!(" as Server {}", config.connect_as)
    } else {
      String::new()
    }
  );

  crate::health::core_connected(core).await;

  let (mut ws_write, mut ws_read) = socket.split();

  let forward_writes = async {
    // A resend cut off by the last connection closing,
    // as this future is dropped once the reads end.
    if let Some(message) = receiver.take_undelivered() {
      answer_undelivered(sender, message);
    }
    loop {
      let message = match tokio::time::timeout(
        Duration::from_secs(5),
        receiver.recv(),
      )
      .await
      {
        Ok(Ok(message)) => message,
        Ok(Err(_)) => break,
        // Handle sending Ping
        Err(_) => {
          if let Err(e) = ws_write.ping().await {
            warn!("Failed to send ping | {e:?}");
            break;
          }
          continue;
        }
      };
      match ws_write.send(message.into_bytes()).await {
        // Clears the stored message from receiver buffer.
        Ok(_) => receiver.clear_buffer(),
        Err(e) => {
          warn!("Failed to send response | {e:?}");
          if let Some(message) = receiver.take_undelivered() {
            answer_undelivered(sender, message);
          }
          break;
        }
      }
    }
    let _ = ws_write.close().await;
  };

  let handle_reads = async {
    loop {
      let message = match ws_read.recv_message().await {
        Ok(res) => res,
        Err(e) => {
          warn!("{e:#}");
          break;
        }
      };
      match message {
        TransportMessage::Request(message) => {
          handle_request(core.to_string(), sender.clone(), message)
        }
        TransportMessage::Terminal(message) => {
          crate::terminal::handle_message(message).await
        }
        // Rest shouldn't be received by Periphery
        _ => {}
      }
    }
  };

  tokio::select! {
    _ = forward_writes => {},
    _ = handle_reads => {},
  }

  crate::health::core_disconnected(core).await;
}

/// Answers the channel of a message which failed to send also after
/// reconnecting, so Core gets an error rather than waiting for it
/// until it times out.
fn answer_undelivered(
  sender: &Sender<EncodedTransportMessage>,
  message: EncodedTransportMessage,
) {
  warn!(
    "Dropped a message to Core which failed to send, also after reconnecting"
  );
  let Some(answer) = UndeliveredMessage::of(message)
    .and_then(|message| message.answer())
  else {
    return;
  };
  // Not waiting for space: this is the loop draining the channel.
  if let Err(e) = sender.try_send(answer) {
    warn!("Failed to answer the dropped message | {e:#}");
  }
}

/// Why this Periphery can't read a request: the request type, and
/// whether this version doesn't know it, or can't read its params.
/// Never the parse error's text when it quotes a value ("invalid type:
/// string \"...\""): requests carry tokens and secrets.
fn unreadable_request(
  json: &[u8],
  e: &serde_json::Error,
) -> anyhow::Error {
  #[derive(serde::Deserialize)]
  struct RequestType {
    #[serde(rename = "type")]
    kind: String,
  }
  let version = env!("CARGO_PKG_VERSION");
  let Ok(RequestType { kind }) = serde_json::from_slice(json) else {
    return anyhow!(
      "Periphery v{version} can't read the request: it isn't a Periphery request"
    );
  };
  let error = e.to_string();
  if error.starts_with(&format!("unknown variant `{kind}`")) {
    return anyhow!(
      "Periphery v{version} doesn't know the {kind} request: upgrade Periphery to the version of Core"
    );
  }
  let detail = if error.starts_with("invalid type")
    || error.starts_with("invalid value")
  {
    format!(
      "a value of the wrong type at line {} column {}",
      e.line(),
      e.column()
    )
  } else {
    error
  };
  anyhow!(
    "Periphery v{version} can't read the {kind} request ({detail}): Core and Periphery versions may differ, upgrade Periphery to the version of Core"
  )
}

fn handle_request(
  core: String,
  sender: Sender<EncodedTransportMessage>,
  message: EncodedRequestMessage,
) {
  tokio::spawn(async move {
    let (channel, json) = match message.decode() {
      Ok(message) => RequestMessage::into_parts(message),
      // Without the channel, there is nobody to answer.
      Err(e) => {
        warn!("Failed to parse Request bytes | {e:#}");
        return;
      }
    };
    // Answered on its channel when it doesn't parse (eg. a request
    // type added after this Periphery's version), rather than left for
    // Core to time out on.
    let request =
      match serde_json::from_slice::<PeripheryRequest>(&json) {
        Ok(request) => request,
        Err(e) => {
          let e = unreadable_request(&json, &e);
          warn!("{e:#}");
          if let Err(e) =
            sender.send_response(channel, (&e).encode()).await
          {
            error!("Failed to send response over channel | {e:#}");
          }
          return;
        }
      };

    let resolve_response = async {
      let response =
        match request.resolve(&Args { core, id: channel }).await {
          Ok(res) => res,
          Err(e) => (&e).encode(),
        };
      if let Err(e) = sender.send_response(channel, response).await {
        error!("Failed to send response over channel | {e:#}");
      }
    };

    let ping_in_progress = async {
      loop {
        tokio::time::sleep(Duration::from_secs(4)).await;
        if let Err(e) = sender.send_in_progress(channel).await {
          error!("Failed to ping in progress over channel | {e:?}");
        }
      }
    };

    tokio::select! {
      _ = resolve_response => {},
      _ = ping_in_progress => {},
    }
  });
}

#[cfg(test)]
mod tests {
  use encoding::EncodedJsonMessage;
  use uuid::Uuid;

  use super::*;

  fn error(json: &str) -> String {
    let e =
      serde_json::from_str::<PeripheryRequest>(json).unwrap_err();
    unreadable_request(json.as_bytes(), &e).to_string()
  }

  #[test]
  fn unreadable_requests_say_why_without_their_values() {
    let e = error(r#"{"type":"PollSwarmStatusV9","params":{}}"#);
    assert!(
      e.contains("doesn't know the PollSwarmStatusV9 request"),
      "{e}"
    );
    // A known request whose params changed type: never quoted.
    let e = error(
      r#"{"type":"CloneRepo","params":{"args":"hunter2-token","git_token":5}}"#,
    );
    assert!(e.contains("can't read the CloneRepo request"), "{e}");
    assert!(!e.contains("hunter2"), "{e}");
    assert!(error("[1, 2]").contains("isn't a Periphery request"));
  }

  /// The channel of a request which doesn't parse gets the error, so
  /// Core doesn't wait for a response until it times out.
  #[tokio::test]
  async fn an_unreadable_request_is_answered_on_its_channel() {
    let channel = Uuid::new_v4();
    let message = RequestMessage::new(
      channel,
      EncodedJsonMessage::from_vec(
        br#"{"type":"PollSwarmStatusV9","params":{}}"#.to_vec(),
      ),
    )
    .encode();
    let TransportMessage::Request(message) =
      message.decode().unwrap()
    else {
      panic!("not a request");
    };
    let (sender, mut receiver) = transport::channel::channel();
    handle_request(String::from("core"), sender, message);
    let response =
      tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    let TransportMessage::Response(response) =
      response.decode().unwrap()
    else {
      panic!("not a response");
    };
    let response = response.decode().unwrap().into_inner();
    assert_eq!(response.channel, channel);
    let e = response.data.decode().unwrap_err();
    assert!(
      format!("{e:#}").contains("doesn't know the PollSwarmStatusV9"),
      "{e:#}"
    );
  }
}
