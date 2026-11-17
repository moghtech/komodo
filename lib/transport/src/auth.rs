//! Implementes both sides of Noise handshake
//! using asymmetric private-public key authentication.

use std::time::Duration;

use anyhow::Context;
use axum::http::HeaderMap;
use data_encoding::BASE64;
use mogh_pki::{
  PkiKind, SpkiPublicKey, mutual::MutualNoiseHandshake,
};
use periphery_client::transport::LoginMessage;
use rand::Rng as _;
use sha2::{Digest, Sha256};
use tracing::debug;

use crate::websocket::{
  Websocket, WebsocketExt, login::LoginWebsocketExt,
};

pub trait PublicKeyValidator {
  type ValidationResult;
  fn validate(
    &self,
    public_key: String,
  ) -> impl Future<Output = anyhow::Result<Self::ValidationResult>>;
}

pub struct LoginFlowArgs<'a, 's, V, W> {
  pub identifiers: ConnectionIdentifiers<'a>,
  pub private_key: &'a str,
  pub public_key_validator: V,
  pub should_close: bool,
  pub socket: &'s mut W,
}

pub trait LoginFlow {
  fn login<'a, 's, V: PublicKeyValidator, W: Websocket>(
    args: LoginFlowArgs<'a, 's, V, W>,
  ) -> impl Future<Output = anyhow::Result<V::ValidationResult>>;
}

pub const AUTH_TIMEOUT: Duration = Duration::from_secs(2);

pub struct ServerLoginFlow;

impl LoginFlow for ServerLoginFlow {
  async fn login<'a, 's, V: PublicKeyValidator, W: Websocket>(
    LoginFlowArgs {
      identifiers,
      private_key,
      public_key_validator,
      should_close,
      socket,
    }: LoginFlowArgs<'a, 's, V, W>,
  ) -> anyhow::Result<V::ValidationResult> {
    // Server generates random nonce / uuid and sends to client
    let nonce = nonce();

    let res = async {
      socket
        .send_message(LoginMessage::Nonce(nonce))
        .await
        .context("[Server] Failed to send connection nonce")?;

      let mut handshake = MutualNoiseHandshake::new_responder(
        private_key,
        // Builds the handshake using the connection-unique prologue hash.
        // The prologue must be the same on both sides of connection.
        &identifiers.hash(&nonce),
      )
      .context("[Server] Failed to initialize handshake")?;

      // Receive and read handshake_m1
      let handshake_m1 = socket
        .recv_login_handshake_bytes()
        .await
        .context("[Server] Failed to get handshake_m1")?;
      handshake
        .read_message(&handshake_m1)
        .context("[Server] Failed to read handshake_m1")?;

      // Send handshake_m2
      let handshake_m2 = handshake
        .next_message()
        .context("[Server] Failed to write handshake_m2")?;
      socket
        .send_message(LoginMessage::Handshake(handshake_m2))
        .await
        .context("[Server] Failed to send handshake_m2")?;

      // Receive and read handshake_m3
      let handshake_m3 = socket
        .recv_login_handshake_bytes()
        .await
        .context("[Server] Failed to get handshake_m3")?;
      handshake
        .read_message(&handshake_m3)
        .context("[Server] Failed to read handshake_m3")?;

      // Server now has client public key
      let public_key = SpkiPublicKey::from_raw_bytes(
        PkiKind::Mutual,
        handshake.remote_public_key()?,
      )
      .context("[Server] Invalid public key")?
      .into_inner();

      public_key_validator.validate(public_key).await
    }
    .await;

    match res {
      Ok(res) => {
        socket.send_message(LoginMessage::Success).await.context(
          "[Server] Failed to send login successful to client",
        )?;
        Ok(res)
      }
      Err(e) => {
        if let Err(e) = socket
          .send_login_error(&e)
          .await
          .context("[Server] Failed to send login failed to client")
        {
          // Log additional error
          debug!("{e:#}");
        }
        if should_close {
          // Close socket
          let _ = socket.close().await;
        }
        // Return the original error
        Err(e)
      }
    }
  }
}

pub struct ClientLoginFlow;

impl LoginFlow for ClientLoginFlow {
  async fn login<'a, 's, V: PublicKeyValidator, W: Websocket>(
    LoginFlowArgs {
      identifiers,
      private_key,
      public_key_validator,
      should_close,
      socket,
    }: LoginFlowArgs<'a, 's, V, W>,
  ) -> anyhow::Result<V::ValidationResult> {
    let res = async {
      // Receive nonce and channel from server
      let nonce = socket
        .recv_login_nonce()
        .await
        .context("[Client] Failed to receive connection nonce")?;

      let mut handshake = MutualNoiseHandshake::new_initiator(
        private_key,
        // Builds the handshake using the connection-unique prologue hash.
        // The prologue must be the same on both sides of connection.
        &identifiers.hash(&nonce),
      )
      .context("[Client] Failed to initialize handshake")?;

      // Send handshake_m1
      let handshake_m1 = handshake
        .next_message()
        .context("[Client] Failed to write handshake m1")?;
      socket
        .send_message(LoginMessage::Handshake(handshake_m1))
        .await
        .context("[Client] Failed to send handshake_m1")?;

      // Receive and read handshake_m2
      let handshake_m2 = socket
        .recv_login_handshake_bytes()
        .await
        .context("[Client] Failed to get handshake_m2")?;
      // The first message the prologue (the connection identifiers)
      // authenticates: one the other side bound differently fails
      // here. The host is named, for the other side's log too.
      handshake.read_message(&handshake_m2).with_context(|| {
        format!(
          "{READ_M2_FAILED}, bound to the host {:?}",
          String::from_utf8_lossy(identifiers.host)
        )
      })?;

      // Client now has server public key.
      // Perform validation before proceeding.
      let public_key = SpkiPublicKey::from_raw_bytes(
        PkiKind::Mutual,
        handshake.remote_public_key()?,
      )
      .context("[Client] Invalid public key")?
      .into_inner();
      let validation_result =
        public_key_validator.validate(public_key).await?;

      // Send handshake_m3
      let handshake_m3 = handshake
        .next_message()
        .context("[Client] Failed to write handshake_m3")?;
      socket
        .send_message(LoginMessage::Handshake(handshake_m3))
        .await
        .context("[Client] Failed to send handshake_m3")?;

      // Receive login sucessful
      socket.recv_login_success().await.context(
        "[Client] Failed to receive Login Success message",
      )?;

      anyhow::Ok(validation_result)
    }
    .await;

    match res {
      Ok(res) => Ok(res),
      Err(e) => {
        if let Err(e) = socket
          .send_login_error(&e)
          .await
          .context("[Client] Failed to send login failed to client")
        {
          // Log additional error
          debug!("{e:#}");
        }
        if should_close {
          // Close socket
          let _ = socket.close().await;
        }
        // Return the original error
        Err(e)
      }
    }
  }
}

/// The start of the error of a client which couldn't read the
/// server's `m2`: the first handshake message authenticated with the
/// prologue, so the one a connection bound to other identifiers (a
/// host, mostly) fails on. Sent to the server as the login error, see
/// [is_binding_failure].
const READ_M2_FAILED: &str = "[Client] Failed to read handshake_m2";

/// Whether a failed login failed on the connection identifiers the
/// handshake binds (the prologue: host, query, `Sec-WebSocket-Accept`,
/// nonce), rather than on a key: the client couldn't read the server's
/// `m2`. On the server side, the client's login error says so. In
/// practice the host: the client binds the host it connected to, the
/// server the one the request names ([HeaderConnectionIdentifiers]),
/// and a proxy between them which rewrites the `Host` header makes
/// them differ.
pub fn is_binding_failure(e: &anyhow::Error) -> bool {
  e.chain().any(|e| e.to_string().contains(READ_M2_FAILED))
}

fn nonce() -> [u8; 32] {
  let mut out = [0u8; 32];
  rand::rng().fill_bytes(&mut out);
  out
}

#[derive(Clone, Copy)]
pub struct ConnectionIdentifiers<'a> {
  /// Server hostname
  pub host: &'a [u8],
  /// Query: 'server=<SERVER>'
  pub query: &'a [u8],
  /// Sec-Websocket-Accept, unique for each connection
  pub accept: &'a [u8],
}

impl ConnectionIdentifiers<'_> {
  /// nonce: Server computed random connection nonce, sent to client before auth handshake
  pub fn hash(&self, nonce: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"noise-wss-v1|");
    hash.update(self.host);
    hash.update(b"|");
    hash.update(self.query);
    hash.update(b"|");
    hash.update(self.accept);
    hash.update(b"|");
    hash.update(nonce);
    hash.finalize().into()
  }
}

/// The host a connection is bound to: the host of the url as the url
/// crate normalizes it (ascii lowercased, ip addresses in canonical
/// form), with the port unless it is the default port of the scheme.
fn url_host(url: &::url::Url) -> Option<String> {
  let mut host = url.host()?.to_string();
  if let Some(port) = url.port() {
    host.push(':');
    host.push_str(&port.to_string());
  };
  Some(host)
}

pub struct AddressConnectionIdentifiers {
  host: String,
}

impl AddressConnectionIdentifiers {
  pub fn extract(address: &str) -> anyhow::Result<Self> {
    let url = ::url::Url::parse(address)
      .context("Failed to parse server address")?;
    let host = url_host(&url).context("url has no host")?;
    Ok(Self { host })
  }

  pub fn host(&self) -> &String {
    &self.host
  }

  pub fn build<'a>(
    &'a self,
    accept: &'a [u8],
    query: &'a [u8],
  ) -> ConnectionIdentifiers<'a> {
    ConnectionIdentifiers {
      host: self.host.as_bytes(),
      query,
      accept,
    }
  }
}

/// Used to extract owned connection identifier
/// in server side connection handler.
pub struct HeaderConnectionIdentifiers {
  /// The host the client connected to, normalized like the client
  /// side does ([AddressConnectionIdentifiers]).
  pub host: String,
  pub accept: String,
  /// The headers `host` was read from, for [Self::binding_hint].
  source: HostSource,
}

/// The host headers of a request, see
/// [HeaderConnectionIdentifiers::binding_hint].
struct HostSource {
  /// The `Host` header.
  host: Option<String>,
  /// The `X-Forwarded-Host` header.
  forwarded: Option<String>,
  /// Whether `host` was read from `X-Forwarded-Host`.
  forwarded_used: bool,
  /// The default port of the scheme the client didn't use (`443`
  /// for `http`, `80` for `https`) when the bound host still names
  /// it, as nothing said the client used the other scheme. The
  /// likely cause of a host the client bound without the port.
  default_port_kept: Option<u16>,
}

impl HeaderConnectionIdentifiers {
  /// `tls`: Whether this server serves TLS itself, which tells the
  /// scheme the client used when no `X-Forwarded-Proto` does.
  ///
  /// `trust_forwarded`: whether the peer which sent the request may
  /// set the host bound (`X-Forwarded-Host`): a proxy the server
  /// trusts. From any other peer it is ignored, and the `Host` header
  /// is the host: whoever set it could otherwise name its own host,
  /// and hand the handshake of a client which connected to it on to
  /// this server (both sides would bind the same host), staying in
  /// the session.
  ///
  /// `X-Forwarded-Proto` is read from any peer, but only to pick which
  /// default port is dropped from the host bound (`:443` for `https`,
  /// `:80` for `http`): the one the client left out of the host it
  /// bound. That gives a peer no other host name, as the peer chooses
  /// its `Host` header anyway, with or without the port. A proxy which
  /// terminates TLS in front of a server serving plain http needs it
  /// for an address written with `:443`, trusted or not.
  pub fn extract(
    headers: &mut HeaderMap,
    tls: bool,
    trust_forwarded: bool,
  ) -> anyhow::Result<HeaderConnectionIdentifiers> {
    let header = |value: Option<axum::http::HeaderValue>| {
      value
        .map(|value| {
          value
            .to_str()
            .map(str::to_string)
            .context("Failed to parse header host to string")
        })
        .transpose()
    };
    let host_header = header(headers.remove("host"))?;
    let forwarded = header(headers.remove("x-forwarded-host"))?;
    let (host, forwarded_used) = match (&forwarded, trust_forwarded) {
      (Some(forwarded), true) => (forwarded, true),
      _ => (
        host_header
          .as_ref()
          .context("Failed to get connection host")?,
        false,
      ),
    };
    let tls = forwarded_tls(headers).unwrap_or(tls);
    let host = normalize_header_host(host, tls);
    let default_port_kept = other_default_port_kept(&host, tls);
    let key = headers
      .remove("sec-websocket-key")
      .context("Headers do not contain Sec-Websocket-Key")?;
    let accept = compute_sec_websocket_accept(key.as_bytes());
    Ok(HeaderConnectionIdentifiers {
      host,
      accept,
      source: HostSource {
        host: host_header,
        forwarded,
        forwarded_used,
        default_port_kept,
      },
    })
  }

  pub fn host(&self) -> &str {
    &self.host
  }

  /// Which host this side bound, and from which header, for the log
  /// of a login which failed on it ([is_binding_failure]). The
  /// client's error names the host it bound. Header values only.
  pub fn binding_hint(&self) -> String {
    let HostSource {
      host,
      forwarded,
      forwarded_used,
      default_port_kept,
    } = &self.source;
    let bound = &self.host;
    let mut hint = match (forwarded, forwarded_used) {
      (Some(forwarded), true) => match host {
        Some(host) => format!(
          "this side bound the host {bound:?} from X-Forwarded-Host {forwarded:?} (Host: {host:?})"
        ),
        None => format!(
          "this side bound the host {bound:?} from X-Forwarded-Host {forwarded:?}"
        ),
      },
      (Some(forwarded), false) => format!(
        "this side bound the host {bound:?} from the Host header, and ignored X-Forwarded-Host {forwarded:?}: the peer isn't a trusted proxy"
      ),
      (None, _) => format!(
        "this side bound the host {bound:?} from the Host header"
      ),
    };
    // Passing the Host header through doesn't help here: the client
    // left the port out of the host it bound, as the default of the
    // scheme it dialled, which this side can't tell.
    if let Some(port) = default_port_kept {
      let scheme = if *port == 443 { "https" } else { "http" };
      hint.push_str(&format!(
        ". It keeps the port {port}, as nothing said the client dialled {scheme} (X-Forwarded-Proto): if a proxy in front of this side terminates TLS, have it send X-Forwarded-Proto, or leave ':{port}' out of the address the other side dials"
      ));
    }
    hint
  }

  pub fn build<'a>(
    &'a self,
    query: &'a [u8],
  ) -> ConnectionIdentifiers<'a> {
    ConnectionIdentifiers {
      host: self.host.as_bytes(),
      accept: self.accept.as_bytes(),
      query,
    }
  }
}

/// Whether a proxy in front of the server says the client connected
/// over TLS (`X-Forwarded-Proto: https`), from the first, client
/// facing, entry.
fn forwarded_tls(headers: &HeaderMap) -> Option<bool> {
  let proto = headers.get("x-forwarded-proto")?.to_str().ok()?;
  let proto = proto.split(',').next()?.trim();
  if proto.eq_ignore_ascii_case("https")
    || proto.eq_ignore_ascii_case("wss")
  {
    Some(true)
  } else if proto.eq_ignore_ascii_case("http")
    || proto.eq_ignore_ascii_case("ws")
  {
    Some(false)
  } else {
    None
  }
}

/// The client binds the handshake to the host of the address it
/// connects to, as the url crate normalizes it ([url_host]). The
/// `Host` header carries the host as written in that address, so
/// eg. `https://NAS.lan:8120` or `https://komodo.example.com:443`
/// arrive as `NAS.lan:8120` / `komodo.example.com:443`, while the
/// client bound `nas.lan:8120` / `komodo.example.com`. The header is
/// normalized the same way, the default port being the one of the
/// scheme the client used (`tls`). The first entry of a list (a
/// proxy chain's `X-Forwarded-Host`) is the client facing host.
///
/// A header which isn't a plain host and port is kept as received.
fn normalize_header_host(host: &str, tls: bool) -> String {
  let first = host.split(',').next().unwrap_or_default().trim();
  let scheme = if tls { "wss" } else { "ws" };
  ::url::Url::parse(&format!("{scheme}://{first}/"))
    .ok()
    .filter(|url| {
      url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
    })
    .and_then(|url| url_host(&url))
    .unwrap_or_else(|| host.to_string())
}

/// The default port of the other scheme than the one taken for the
/// client's (`tls`), when the normalized `host` still ends with it:
/// `:443` taken for `http`, `:80` for `https`. A client which dialled
/// that other scheme bound the host without it.
fn other_default_port_kept(host: &str, tls: bool) -> Option<u16> {
  let port = if tls { 80 } else { 443 };
  host.ends_with(&format!(":{port}")).then_some(port)
}

pub fn compute_sec_websocket_accept(
  sec_websocket_key: &[u8],
) -> String {
  // This is standard GUID to compute Sec-Websocket-Accept
  const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
  let mut sha1 = sha1::Sha1::new();
  sha1.update(sec_websocket_key);
  sha1.update(GUID);
  let digest = sha1.finalize();
  BASE64.encode(&digest)
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicUsize, Ordering};

  use anyhow::anyhow;
  use bytes::Bytes;
  use encoding::CastBytes as _;
  use mogh_pki::EncodedKeyPair;
  use periphery_client::transport::EncodedTransportMessage;
  use tokio::sync::mpsc;
  use tokio_util::sync::CancellationToken;

  use crate::{
    timeout::MaybeWithTimeout,
    websocket::{
      WebsocketMessage, WebsocketReceiver, WebsocketSender,
    },
  };

  use super::*;

  /// One end of an in-memory websocket pair ([socket_pair]).
  struct MemorySocket {
    tx: mpsc::UnboundedSender<Bytes>,
    rx: mpsc::UnboundedReceiver<Bytes>,
  }

  fn socket_pair() -> (MemorySocket, MemorySocket) {
    let (a_tx, a_rx) = mpsc::unbounded_channel();
    let (b_tx, b_rx) = mpsc::unbounded_channel();
    (
      MemorySocket { tx: a_tx, rx: b_rx },
      MemorySocket { tx: b_tx, rx: a_rx },
    )
  }

  /// The login flows never split the socket.
  struct Unsplit;

  impl WebsocketSender for Unsplit {
    async fn ping(&mut self) -> anyhow::Result<()> {
      unreachable!()
    }
    async fn send(&mut self, _: Bytes) -> anyhow::Result<()> {
      unreachable!()
    }
    async fn close(&mut self) -> anyhow::Result<()> {
      unreachable!()
    }
  }

  impl WebsocketReceiver for Unsplit {
    type CloseFrame = ();
    fn set_cancel(&mut self, _: CancellationToken) {}
    async fn recv(&mut self) -> anyhow::Result<WebsocketMessage> {
      unreachable!()
    }
  }

  impl Websocket for MemorySocket {
    fn split(self) -> (impl WebsocketSender, impl WebsocketReceiver) {
      (Unsplit, Unsplit)
    }

    async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
      self.tx.send(bytes).map_err(|_| anyhow!("Peer is gone"))
    }

    async fn close(&mut self) -> anyhow::Result<()> {
      Ok(())
    }

    fn recv_inner(
      &mut self,
    ) -> MaybeWithTimeout<
      impl Future<Output = anyhow::Result<WebsocketMessage>> + Send,
    > {
      MaybeWithTimeout::new(async {
        Ok(match self.rx.recv().await {
          Some(bytes) => WebsocketMessage::Message(
            EncodedTransportMessage::from_vec(bytes.into()),
          ),
          None => WebsocketMessage::Closed,
        })
      })
    }
  }

  /// Accepts only `expected`, counting the keys it is asked about.
  struct Expect<'a> {
    expected: &'a str,
    asked: &'a AtomicUsize,
  }

  impl PublicKeyValidator for Expect<'_> {
    type ValidationResult = String;
    async fn validate(
      &self,
      public_key: String,
    ) -> anyhow::Result<String> {
      self.asked.fetch_add(1, Ordering::SeqCst);
      if public_key == self.expected {
        Ok(public_key)
      } else {
        Err(anyhow!("{public_key} is invalid"))
      }
    }
  }

  struct Side<'a> {
    keys: &'a EncodedKeyPair,
    /// The peer key it accepts.
    expects: &'a str,
    identifiers: ConnectionIdentifiers<'a>,
    asked: AtomicUsize,
  }

  impl<'a> Side<'a> {
    fn new(keys: &'a EncodedKeyPair, expects: &'a str) -> Self {
      Side {
        keys,
        expects,
        identifiers: ConnectionIdentifiers {
          host: b"komodo.example.com",
          query: b"server=web-1",
          accept: b"accept",
        },
        asked: AtomicUsize::new(0),
      }
    }
  }

  /// Runs the client's and the server's login against each other.
  async fn login(
    client: &Side<'_>,
    server: &Side<'_>,
  ) -> (anyhow::Result<String>, anyhow::Result<String>) {
    let (mut client_socket, mut server_socket) = socket_pair();
    let client_login = ClientLoginFlow::login(LoginFlowArgs {
      identifiers: client.identifiers,
      private_key: client.keys.private.as_str(),
      public_key_validator: Expect {
        expected: client.expects,
        asked: &client.asked,
      },
      should_close: true,
      socket: &mut client_socket,
    });
    let server_login = ServerLoginFlow::login(LoginFlowArgs {
      identifiers: server.identifiers,
      private_key: server.keys.private.as_str(),
      public_key_validator: Expect {
        expected: server.expects,
        asked: &server.asked,
      },
      should_close: true,
      socket: &mut server_socket,
    });
    tokio::time::timeout(Duration::from_secs(10), async {
      tokio::join!(client_login, server_login)
    })
    .await
    .expect("a login flow hung")
  }

  /// K4-12: the Noise login of both sides, run against each other:
  /// each side logs in only with the peer key it accepts, and only
  /// over a handshake bound to the same connection identifiers.
  #[tokio::test]
  async fn logins_need_the_expected_keys_and_identifiers() {
    let generate =
      || EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let (client_keys, server_keys, other) =
      (generate(), generate(), generate());
    let (client_public, server_public, other_public) = (
      client_keys.public.as_str(),
      server_keys.public.as_str(),
      other.public.as_str(),
    );

    // Each accepts the other's key: both log in, with that key.
    let client = Side::new(&client_keys, server_public);
    let server = Side::new(&server_keys, client_public);
    let (client_res, server_res) = login(&client, &server).await;
    assert_eq!(client_res.unwrap(), server_public);
    assert_eq!(server_res.unwrap(), client_public);

    // The server refuses the client's key: neither logs in.
    let client = Side::new(&client_keys, server_public);
    let server = Side::new(&server_keys, other_public);
    let (client_res, server_res) = login(&client, &server).await;
    let e = server_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");

    // The client refuses the server's key, before it sends its own
    // last handshake message: the server never gets to check it.
    let client = Side::new(&client_keys, other_public);
    let server = Side::new(&server_keys, client_public);
    let (client_res, server_res) = login(&client, &server).await;
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    assert!(server_res.is_err());
    assert_eq!(client.asked.load(Ordering::SeqCst), 1);
    assert_eq!(server.asked.load(Ordering::SeqCst), 0);

    // Any identifier differing (the handshake prologue): the
    // handshake itself fails, no key is ever checked.
    for differ in 0..3 {
      let client = Side::new(&client_keys, server_public);
      let mut server = Side::new(&server_keys, client_public);
      match differ {
        0 => server.identifiers.host = b"relay.example.com",
        1 => server.identifiers.query = b"server=web-2",
        _ => server.identifiers.accept = b"other-accept",
      }
      let (client_res, server_res) = login(&client, &server).await;
      assert!(client_res.is_err(), "{differ}");
      assert!(server_res.is_err(), "{differ}");
      assert_eq!(client.asked.load(Ordering::SeqCst), 0, "{differ}");
      assert_eq!(server.asked.load(Ordering::SeqCst), 0, "{differ}");
    }
  }

  /// The host the server binds a connection to is the one the
  /// client bound it to, from the `Host` header the client sends.
  #[test]
  fn server_and_client_bind_the_same_host() {
    for address in [
      "wss://komodo.example.com",
      "wss://komodo.example.com:443",
      "wss://Komodo.Example.com:443",
      "wss://NAS.lan:8120",
      "ws://NAS.lan:80",
      "ws://192.168.1.10:9120",
      "ws://192.168.1.10:443",
      "wss://192.168.1.10:80",
      "wss://[::1]:8120",
      "wss://[0:0:0:0:0:0:0:1]:8120",
      "wss://user@komodo.example.com",
    ] {
      let client = AddressConnectionIdentifiers::extract(address)
        .unwrap()
        .host()
        .clone();
      let request = crate::websocket::tungstenite::make_request(
        &format!("{address}/ws/periphery?server=a"),
      )
      .unwrap();
      let header = request.headers().get("host").unwrap();
      let mut headers = HeaderMap::new();
      headers.insert("host", header.clone());
      headers.insert(
        "sec-websocket-key",
        "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
      );
      let tls = address.starts_with("wss");
      for trust_forwarded in [false, true] {
        let server = HeaderConnectionIdentifiers::extract(
          &mut headers.clone(),
          tls,
          trust_forwarded,
        )
        .unwrap();
        assert_eq!(server.host(), client, "{address}");
      }
    }
  }

  fn header_map(
    headers: &[(&'static str, &'static str)],
  ) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
      map.insert(*name, value.parse().unwrap());
    }
    map.insert(
      "sec-websocket-key",
      "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
    );
    map
  }

  #[test]
  fn proxies_tell_the_scheme_and_client_facing_host() {
    // A trusted proxy.
    let extract = |headers: &[(&'static str, &'static str)], tls| {
      HeaderConnectionIdentifiers::extract(
        &mut header_map(headers),
        tls,
        true,
      )
      .unwrap()
      .host
    };
    // A TLS proxy in front of Core serving plain http.
    assert_eq!(
      extract(
        &[
          ("host", "komodo.example.com:443"),
          ("x-forwarded-proto", "https")
        ],
        false
      ),
      "komodo.example.com"
    );
    // The forwarded host wins over the host, the first entry being
    // the one the client connected to.
    assert_eq!(
      extract(
        &[
          ("host", "core:9120"),
          ("x-forwarded-host", "Komodo.Example.com, proxy.internal"),
          ("x-forwarded-proto", "https, http"),
        ],
        false
      ),
      "komodo.example.com"
    );
    // Without a proxy, the server's own TLS tells the scheme.
    assert_eq!(
      extract(&[("host", "periphery:443")], true),
      "periphery"
    );
    assert_eq!(
      extract(&[("host", "periphery:443")], false),
      "periphery:443"
    );
    assert_eq!(
      extract(&[("host", "periphery:80")], false),
      "periphery"
    );
    // Something which isn't a host is kept as received.
    assert_eq!(
      extract(&[("host", "periphery/path")], false),
      "periphery/path"
    );
  }

  /// D-K13: a peer which isn't a trusted proxy can't choose the host
  /// the handshake binds: its X-Forwarded-Host is ignored, the Host
  /// header is the host. Its X-Forwarded-Proto tells only the default
  /// port of the scheme the client dialled, as from a trusted proxy.
  #[test]
  fn forwarded_headers_count_only_from_a_trusted_proxy() {
    let headers = [
      ("host", "komodo.example.com"),
      ("x-forwarded-host", "relay.example.net"),
      ("x-forwarded-proto", "http"),
    ];
    let extract = |trust_forwarded| {
      HeaderConnectionIdentifiers::extract(
        &mut header_map(&headers),
        true,
        trust_forwarded,
      )
      .unwrap()
    };
    let untrusted = extract(false);
    assert_eq!(untrusted.host(), "komodo.example.com");
    assert_eq!(
      untrusted.binding_hint(),
      "this side bound the host \"komodo.example.com\" from the Host header, and ignored X-Forwarded-Host \"relay.example.net\": the peer isn't a trusted proxy"
    );
    // Its proto tells the default port only (K-C-2, it was ignored):
    // `:443` dialled over http is no default, as from a trusted proxy.
    let untrusted = HeaderConnectionIdentifiers::extract(
      &mut header_map(&[
        ("host", "komodo.example.com:443"),
        ("x-forwarded-proto", "http"),
      ]),
      true,
      false,
    )
    .unwrap();
    assert_eq!(untrusted.host(), "komodo.example.com:443");

    // From a trusted proxy both count: plain http, so `:443` stays.
    let trusted = extract(true);
    assert_eq!(trusted.host(), "relay.example.net");
    assert_eq!(
      trusted.binding_hint(),
      "this side bound the host \"relay.example.net\" from X-Forwarded-Host \"relay.example.net\" (Host: \"komodo.example.com\")"
    );
    let trusted = HeaderConnectionIdentifiers::extract(
      &mut header_map(&[
        ("host", "komodo.example.com:443"),
        ("x-forwarded-proto", "http"),
      ]),
      true,
      true,
    )
    .unwrap();
    assert_eq!(trusted.host(), "komodo.example.com:443");

    // No Host header: no host, whatever is forwarded.
    assert!(
      HeaderConnectionIdentifiers::extract(
        &mut header_map(&[("x-forwarded-host", "relay.example.net")]),
        true,
        false,
      )
      .is_err()
    );
  }

  /// K-C-2: a client dialling `wss://p.example.com:443` binds
  /// `p.example.com` and sends `Host: p.example.com:443`. Behind a
  /// proxy which terminates TLS in front of a plain http server, and
  /// which the server doesn't trust (Periphery trusts none), the
  /// proxy's X-Forwarded-Proto tells the server the port is the
  /// default: both bind the same host. Without it the port is kept,
  /// as for a client which dialled `ws://p.example.com:443` (which
  /// binds it), and the hint says what to do.
  #[test]
  fn an_untrusted_proxy_tells_the_default_port_of_the_scheme() {
    let client = AddressConnectionIdentifiers::extract(
      "wss://p.example.com:443",
    )
    .unwrap()
    .host()
    .clone();
    assert_eq!(client, "p.example.com");
    let extract = |headers: &[(&'static str, &'static str)]| {
      HeaderConnectionIdentifiers::extract(
        &mut header_map(headers),
        false,
        false,
      )
      .unwrap()
    };
    let behind_tls_proxy = extract(&[
      ("host", "p.example.com:443"),
      ("x-forwarded-proto", "https"),
    ]);
    assert_eq!(behind_tls_proxy.host(), client);
    assert!(
      !behind_tls_proxy
        .binding_hint()
        .contains("X-Forwarded-Proto"),
      "{}",
      behind_tls_proxy.binding_hint()
    );

    // A proxy sending no X-Forwarded-Proto: the port stays, the hint
    // names the way out (the Host header passed through already).
    let no_proto = extract(&[("host", "p.example.com:443")]);
    assert_eq!(no_proto.host(), "p.example.com:443");
    assert_eq!(
      no_proto.binding_hint(),
      "this side bound the host \"p.example.com:443\" from the Host header. It keeps the port 443, as nothing said the client dialled https (X-Forwarded-Proto): if a proxy in front of this side terminates TLS, have it send X-Forwarded-Proto, or leave ':443' out of the address the other side dials"
    );
    // ... which is what a client dialling plain http on 443 bound.
    assert_eq!(
      AddressConnectionIdentifiers::extract("ws://p.example.com:443")
        .unwrap()
        .host(),
      "p.example.com:443"
    );
    // The other way around: a server serving TLS, a client dialling
    // plain http to a proxy in front of it.
    let tls_server = HeaderConnectionIdentifiers::extract(
      &mut header_map(&[
        ("host", "p.example.com:80"),
        ("x-forwarded-proto", "http"),
      ]),
      true,
      false,
    )
    .unwrap();
    assert_eq!(tls_server.host(), "p.example.com");
    let tls_server = HeaderConnectionIdentifiers::extract(
      &mut header_map(&[("host", "p.example.com:80")]),
      true,
      false,
    )
    .unwrap();
    assert_eq!(tls_server.host(), "p.example.com:80");
    assert!(tls_server.binding_hint().contains("':80'"));
    // A port which is no default is never named in the hint.
    assert!(
      !extract(&[("host", "p.example.com:8443")])
        .binding_hint()
        .contains("keeps the port")
    );
  }

  /// D-K13: a login which fails on the host binding is told apart
  /// from one which fails on a key, on the server side too (from the
  /// client's login error), and the client's error names its host.
  #[tokio::test]
  async fn binding_failures_are_told_apart_from_key_refusals() {
    let generate =
      || EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let (client_keys, server_keys, other) =
      (generate(), generate(), generate());

    let client = Side::new(&client_keys, server_keys.public.as_str());
    let mut server =
      Side::new(&server_keys, client_keys.public.as_str());
    server.identifiers.host = b"relay.example.net";
    let (client_res, server_res) = login(&client, &server).await;
    let client_e = client_res.unwrap_err();
    assert!(is_binding_failure(&client_e), "{client_e:#}");
    assert!(
      format!("{client_e:#}")
        .contains("bound to the host \"komodo.example.com\""),
      "{client_e:#}"
    );
    let server_e = server_res.unwrap_err();
    assert!(is_binding_failure(&server_e), "{server_e:#}");
    assert!(
      format!("{server_e:#}").contains("komodo.example.com"),
      "{server_e:#}"
    );

    // A key refused, on either side, is no binding failure.
    for (client_expects, server_expects) in [
      (server_keys.public.as_str(), other.public.as_str()),
      (other.public.as_str(), client_keys.public.as_str()),
    ] {
      let client = Side::new(&client_keys, client_expects);
      let server = Side::new(&server_keys, server_expects);
      let (client_res, server_res) = login(&client, &server).await;
      assert!(!is_binding_failure(&client_res.unwrap_err()));
      assert!(!is_binding_failure(&server_res.unwrap_err()));
    }
  }
}
