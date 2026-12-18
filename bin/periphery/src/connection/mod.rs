use std::{path::Path, time::Duration};

use anyhow::anyhow;
use encoding::{CastBytes as _, Decode as _, Encode as _};
use mogh_pki::{SpkiPublicKey, pq::HybridPublicKey};
use mogh_resolver::Resolve;
use periphery_client::transport::{
  EncodedRequestMessage, EncodedTransportMessage, RequestMessage,
  TransportMessage,
};
use tokio::sync::mpsc;
use transport::{
  auth::{
    ConnectionIdentifiers, LoginFlow, LoginFlowArgs,
    PublicKeyValidator,
  },
  channel::{BufferedReceiver, Sender, UndeliveredMessage},
  websocket::{
    Websocket, WebsocketReceiverExt as _, WebsocketSender as _,
    session::SessionWebsocket,
  },
};

use crate::{
  api::{Args, PeripheryRequest},
  config::periphery_config,
  keys::{
    CoreKeyVerdict, CorePublicKeys, core_public_keys, periphery_keys,
    post_quantum::PostQuantumPin,
  },
};

pub mod client;
pub mod server;

impl PublicKeyValidator for &CorePublicKeys {
  type ValidationResult = ();

  /// A Core whose key this Periphery doesn't pin is refused before
  /// Periphery sends its own key (a login to Core). Pins nothing.
  #[instrument(
    "LookAtCorePublicKey",
    skip_all,
    fields(public_key = %public_key)
  )]
  async fn validate_classical(
    &self,
    public_key: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    if self.could_accept(public_key) {
      Ok(())
    } else {
      Err(unknown_core_key(public_key))
    }
  }

  #[instrument(
    "ValidateCorePublicKey",
    skip_all,
    fields(public_key = %public_key)
  )]
  async fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> anyhow::Result<()> {
    match self.check(&public_key).await {
      CoreKeyVerdict::Accepted => Ok(()),
      CoreKeyVerdict::Unknown => Err(unknown_core_key(&public_key)),
      CoreKeyVerdict::PostQuantumRequired { pinned } => {
        Err(post_quantum_key_not_proved(
          &public_key,
          &pinned,
          self.post_quantum_pins_path(),
        ))
      }
      CoreKeyVerdict::PostQuantumPinsUnreadable { error } => {
        Err(post_quantum_pins_unreadable(&public_key, error))
      }
    }
  }
}

/// The login error for a Core key this Periphery doesn't pin.
fn unknown_core_key(
  public_key: impl std::fmt::Display,
) -> anyhow::Error {
  anyhow!("{public_key} is invalid")
    .context("Ensure public key matches one of the 'core_public_keys' in periphery config (PERIPHERY_CORE_PUBLIC_KEYS)")
    .context("Periphery failed to validate Core public key")
}

/// The login error for a Core which proved a pinned public key
/// without the post-quantum key pinned with it (`pinned`): it says
/// which one is pinned, what Core proved, and how to accept this
/// Core when it is the right one (`pins`: the file Periphery
/// records the post-quantum keys in).
fn post_quantum_key_not_proved(
  proved: &HybridPublicKey,
  pinned: &PostQuantumPin,
  pins: &Path,
) -> anyhow::Error {
  let got = match &proved.post_quantum {
    Some(other) => format!("it proved another one ({other})"),
    None => String::from(
      "it proved none (a Core before v2.4, or one whose private key lost its post-quantum key)",
    ),
  };
  let fix = match &pinned.given {
    Some(given_in) => format!(
      "If this is your Core, set the fingerprint behind its public key in {given_in} to the one Core shows (Komodo Settings page), or remove the fingerprint, and restart Periphery"
    ),
    None => format!(
      "If this is your Core, remove the line of its public key from {pins:?} on the Periphery host and restart Periphery: it pins the post-quantum key Core proves next"
    ),
  };
  anyhow!(
    "Core proved the public key {}, which this Periphery trusts, but not the post-quantum key pinned with it ({}): {got}",
    proved.public_key,
    pinned.fingerprint
  )
  .context(fix)
  .context("Periphery failed to validate Core public key")
}

/// The login error for a Core which proved a pinned public key
/// this Periphery knows no post-quantum key for, while the file
/// these are recorded in can't be read (`error`, which names the
/// file and what to do).
fn post_quantum_pins_unreadable(
  proved: &HybridPublicKey,
  error: String,
) -> anyhow::Error {
  anyhow!(error)
    .context(format!(
      "Core proved the public key {}, which this Periphery trusts, but Periphery can't read which post-quantum key is pinned with it",
      proved.public_key
    ))
    .context("Periphery failed to validate Core public key")
}

#[instrument("StandardCoreLoginFlow", skip(socket, identifiers))]
async fn handle_login<W: Websocket, L: LoginFlow>(
  socket: &mut SessionWebsocket<W>,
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

/// Runs the connection over the socket Core logged in on: every
/// message goes through the session of the login from here on too.
async fn handle_socket<W: Websocket>(
  socket: SessionWebsocket<W>,
  core: &str,
  sender: &Sender<EncodedTransportMessage>,
  receiver: &mut BufferedReceiver<EncodedTransportMessage>,
) {
  let legacy = socket.legacy();
  let (mut ws_write, mut ws_read) = match socket.into_connection() {
    Ok(halves) => halves,
    Err(e) => {
      warn!("No connection with Komodo Core {core} | {e:#}");
      return;
    }
  };
  if legacy {
    warn!(
      "Komodo Core {core} runs a version before v2.4, which doesn't encrypt the connection with the keys of the login: it is protected by TLS alone. Update Core to v2.4 or newer."
    );
  }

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

/// Whether Core asks for the logs of the request's commands while
/// they run, which it does with `"live_log": true` next to the
/// request: Core v2.4.0 fails on them. A Periphery from before them
/// ignores the field.
fn wants_live_log(json: &[u8]) -> bool {
  #[derive(serde::Deserialize)]
  struct LiveLog {
    #[serde(default)]
    live_log: bool,
  }
  serde_json::from_slice::<LiveLog>(json)
    .is_ok_and(|request| request.live_log)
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

    let (live_log, mut live_logs) = mpsc::channel(10);
    let live_log = wants_live_log(&json).then_some(live_log);

    let resolve_response = async {
      let args = Args {
        core,
        id: channel,
        live_log,
      };
      let response = match request.resolve(&args).await {
        Ok(res) => res,
        Err(e) => (&e).encode(),
      };
      if let Err(e) = sender.send_response(channel, response).await {
        error!("Failed to send response over channel | {e:#}");
      }
    };

    // Also sends the logs of running commands.
    let ping_in_progress = async {
      loop {
        tokio::select! {
          Some(log) = live_logs.recv() => {
            if let Err(e) = sender.send_progress(channel, &log).await {
              error!("Failed to send live log over channel | {e:?}");
            }
          }
          _ = tokio::time::sleep(Duration::from_secs(4)) => {
            if let Err(e) = sender.send_in_progress(channel).await {
              error!("Failed to ping in progress over channel | {e:?}");
            }
          }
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
  use crate::test_dir::test_dir;

  fn error(json: &str) -> String {
    let e =
      serde_json::from_str::<PeripheryRequest>(json).unwrap_err();
    unreadable_request(json.as_bytes(), &e).to_string()
  }

  /// Periphery from before `live_log` reads such a request too.
  #[test]
  fn live_log_is_asked_for_next_to_the_request() {
    let json = r#"{"type":"GetHealth","params":{},"live_log":true}"#;
    assert!(serde_json::from_str::<PeripheryRequest>(json).is_ok());
    assert!(wants_live_log(json.as_bytes()));
    assert!(!wants_live_log(br#"{"type":"GetHealth","params":{}}"#));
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

  /// A Core which proves its public key without the post-quantum key
  /// pinned with it is refused with the place that one is pinned in,
  /// where the operator can change it: the Core public key file (also
  /// the default one, with 'core_public_keys' unset), the config, or
  /// the file Periphery records these keys in.
  #[tokio::test]
  async fn a_refused_post_quantum_key_names_where_it_is_pinned() {
    use komodo_client::entities::config::periphery::PeripheryConfig;
    use mogh_pki::{EncodedKeyPair, PkiKind};

    let root = test_dir("connection_pinned_in");
    let core = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let proved = core.hybrid_public_key(PkiKind::Mutual).unwrap();
    let default = root.join("keys/core.pub");
    let file = root.join("keys/my-core.pub");
    let recorded = root.join("keys/core.pq");
    let in_config = "'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS)";
    for (core_public_keys, pinned_in) in [
      (None, format!("{default:?}")),
      (
        Some(format!("file:{}", file.display())),
        format!("{file:?}"),
      ),
      (Some(proved.to_string()), in_config.to_string()),
      (Some(core.public.to_string()), format!("{recorded:?}")),
    ] {
      let _ = std::fs::remove_dir_all(&root);
      std::fs::create_dir_all(root.join("keys")).unwrap();
      for file in [&default, &file] {
        std::fs::write(file, proved.to_string()).unwrap();
      }
      let config: &'static PeripheryConfig =
        Box::leak(Box::new(PeripheryConfig {
          root_directory: root.to_path_buf(),
          core_addresses: vec![String::from(
            "wss://komodo.example.com",
          )],
          core_public_keys: core_public_keys.map(|key| vec![key]),
          ..Default::default()
        }));
      let keys = CorePublicKeys::try_new(config).ok().unwrap();
      (&keys).validate(proved.clone()).await.unwrap();
      let e =
        (&keys).validate(proved.to_classical()).await.unwrap_err();
      let e = format!("{e:#}");
      for place in [
        format!("{default:?}"),
        format!("{file:?}"),
        in_config.to_string(),
        format!("{recorded:?}"),
      ] {
        assert_eq!(e.contains(&place), place == pinned_in, "{e}");
      }
    }
  }

  /// A Core whose key has no post-quantum key pinned yet is refused
  /// while the file these are recorded in can't be read, with an
  /// error which names the file.
  #[tokio::test]
  async fn a_core_is_refused_while_the_recorded_keys_are_unreadable()
  {
    use komodo_client::entities::config::periphery::PeripheryConfig;
    use mogh_pki::{EncodedKeyPair, PkiKind};

    let root = test_dir("connection_unreadable");
    std::fs::create_dir_all(root.join("keys")).unwrap();
    let core = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let proved = core.hybrid_public_key(PkiKind::Mutual).unwrap();
    let config: &'static PeripheryConfig =
      Box::leak(Box::new(PeripheryConfig {
        root_directory: root.to_path_buf(),
        core_addresses: vec![String::from(
          "wss://komodo.example.com",
        )],
        core_public_keys: Some(vec![core.public.to_string()]),
        ..Default::default()
      }));
    let keys = CorePublicKeys::try_new(config).ok().unwrap();

    let path = root.join("keys/core.pq");
    std::fs::write(&path, [0xff]).unwrap();
    let e = (&keys).validate(proved.clone()).await.unwrap_err();
    let e = format!("{e:#}");
    assert!(
      e.starts_with(&format!(
        "Periphery failed to validate Core public key: Core proved the public key {}, which this Periphery trusts, but Periphery can't read which post-quantum key is pinned with it: Failed to read the post-quantum keys pinned for Core at {path:?}.",
        core.public
      )),
      "{e}"
    );

    std::fs::remove_file(&path).unwrap();
    (&keys).validate(proved).await.unwrap();
  }
}
