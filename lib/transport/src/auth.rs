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
      handshake
        .read_message(&handshake_m2)
        .context("[Client] Failed to read handshake_m2")?;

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
}

impl HeaderConnectionIdentifiers {
  /// `tls`: Whether this server serves TLS itself, which tells the
  /// scheme the client used when no proxy says (`X-Forwarded-Proto`).
  pub fn extract(
    headers: &mut HeaderMap,
    tls: bool,
  ) -> anyhow::Result<HeaderConnectionIdentifiers> {
    let host = headers
      .remove("x-forwarded-host")
      .or(headers.remove("host"))
      .context("Failed to get connection host")?;
    let host = host
      .to_str()
      .context("Failed to parse header host to string")?;
    let tls = forwarded_tls(headers).unwrap_or(tls);
    let host = normalize_header_host(host, tls);
    let key = headers
      .remove("sec-websocket-key")
      .context("Headers do not contain Sec-Websocket-Key")?;
    let accept = compute_sec_websocket_accept(key.as_bytes());
    Ok(HeaderConnectionIdentifiers { host, accept })
  }

  pub fn host(&self) -> &str {
    &self.host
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
  use super::*;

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
      let server =
        HeaderConnectionIdentifiers::extract(&mut headers, tls)
          .unwrap();
      assert_eq!(server.host(), client, "{address}");
    }
  }

  #[test]
  fn proxies_tell_the_scheme_and_client_facing_host() {
    let extract = |headers: &[(&'static str, &'static str)], tls| {
      let mut map = HeaderMap::new();
      for (name, value) in headers {
        map.insert(*name, value.parse().unwrap());
      }
      map.insert(
        "sec-websocket-key",
        "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
      );
      HeaderConnectionIdentifiers::extract(&mut map, tls)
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
}
