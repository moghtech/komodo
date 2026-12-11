use std::{sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use axum::http::{self, HeaderValue};
use bytes::Bytes;
use encoding::CastBytes as _;
use futures_util::{
  SinkExt, Stream, StreamExt, TryStreamExt,
  stream::{SplitSink, SplitStream},
};
use mogh_error::AddStatusCodeError;
use periphery_client::transport::EncodedTransportMessage;
use rustls::{ClientConfig, client::danger::ServerCertVerifier};
use tokio::net::TcpStream;
use tokio_tungstenite::{
  Connector, MaybeTlsStream, WebSocketStream,
  tungstenite::{
    self,
    client::IntoClientRequest as _,
    handshake::client::Response,
    protocol::{CloseFrame, WebSocketConfig},
  },
};
use tokio_util::sync::CancellationToken;

use crate::{MAX_FRAME_SIZE, timeout::MaybeWithTimeout};

use super::{
  Websocket, WebsocketMessage, WebsocketReceiver, WebsocketSender,
  session::SessionWebsocket,
};

pub type InnerWebsocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub struct TungsteniteWebsocket(pub InnerWebsocket);

impl Websocket for TungsteniteWebsocket {
  fn split(self) -> (impl WebsocketSender, impl WebsocketReceiver) {
    let (tx, rx) = self.0.split();
    (
      TungsteniteWebsocketSender(tx),
      TungsteniteWebsocketReceiver::new(rx),
    )
  }

  fn recv_inner(
    &mut self,
  ) -> MaybeWithTimeout<
    impl Future<Output = anyhow::Result<WebsocketMessage>>,
  > {
    MaybeWithTimeout::new(try_next(&mut self.0))
  }

  async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
    self
      .0
      .send(tungstenite::Message::Binary(bytes))
      .await
      .context("Failed to send message over websocket")
  }

  async fn close(&mut self) -> anyhow::Result<()> {
    self
      .0
      .close(None)
      .await
      .context("Failed to send websocket close frame")
  }
}

pub type InnerWebsocketSender = SplitSink<
  WebSocketStream<MaybeTlsStream<TcpStream>>,
  tungstenite::Message,
>;

pub struct TungsteniteWebsocketSender(pub InnerWebsocketSender);

impl WebsocketSender for TungsteniteWebsocketSender {
  async fn ping(&mut self) -> anyhow::Result<()> {
    self
      .0
      .send(tungstenite::Message::Ping(Bytes::new()))
      .await
      .context("Failed to send ping over websocket")
  }

  async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
    self
      .0
      .send(tungstenite::Message::Binary(bytes))
      .await
      .context("Failed to send message over websocket")
  }

  async fn close(&mut self) -> anyhow::Result<()> {
    self
      .0
      .send(tungstenite::Message::Close(None))
      .await
      .context("Failed to send websocket close frame")
  }
}

async fn try_next<S>(
  stream: &mut S,
) -> anyhow::Result<WebsocketMessage>
where
  S: Stream<Item = Result<tungstenite::Message, tungstenite::Error>>
    + Unpin,
{
  loop {
    match stream.try_next().await? {
      Some(tungstenite::Message::Binary(bytes)) => {
        return Ok(WebsocketMessage::Message(
          EncodedTransportMessage::from_vec(bytes.into()),
        ));
      }
      Some(tungstenite::Message::Text(text)) => {
        let bytes: Bytes = text.into();
        return Ok(WebsocketMessage::Message(
          EncodedTransportMessage::from_vec(bytes.into()),
        ));
      }
      Some(tungstenite::Message::Ping(_)) => {
        return Ok(WebsocketMessage::Ping);
      }
      Some(tungstenite::Message::Close(_)) => {
        return Ok(WebsocketMessage::Close);
      }
      None => return Ok(WebsocketMessage::Closed),
      // Ignored messages
      Some(tungstenite::Message::Pong(_))
      | Some(tungstenite::Message::Frame(_)) => continue,
    }
  }
}

pub type InnerWebsocketReceiver =
  SplitStream<WebSocketStream<MaybeTlsStream<TcpStream>>>;

pub struct TungsteniteWebsocketReceiver {
  receiver: InnerWebsocketReceiver,
  cancel: Option<CancellationToken>,
}

impl TungsteniteWebsocketReceiver {
  pub fn new(receiver: InnerWebsocketReceiver) -> Self {
    Self {
      receiver,
      cancel: None,
    }
  }
}

impl WebsocketReceiver for TungsteniteWebsocketReceiver {
  type CloseFrame = CloseFrame;

  fn set_cancel(&mut self, cancel: CancellationToken) {
    self.cancel = Some(cancel);
  }

  async fn recv(&mut self) -> anyhow::Result<WebsocketMessage> {
    let fut = try_next(&mut self.receiver);
    if let Some(cancel) = &self.cancel {
      tokio::select! {
        res = fut => res,
        _ = cancel.cancelled() => Err(anyhow!("Cancelled before receive"))
      }
    } else {
      fut.await
    }
  }
}

/// How long connecting a websocket may take, all told: the TCP
/// connect, the TLS handshake and the upgrade answer. Every login
/// step after it is bounded too ([crate::auth::AUTH_TIMEOUT]); without
/// this, a peer (or a proxy) which accepts the connection and never
/// answers would hold the connection loop there for good, as nothing
/// else races it.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// A websocket which just connected: the socket the login runs on,
/// and the connection after it.
pub type Connected = SessionWebsocket<TungsteniteWebsocket>;

impl TungsteniteWebsocket {
  pub async fn connect_maybe_tls_insecure(
    url: &str,
    insecure: bool,
  ) -> mogh_error::Result<(Connected, HeaderValue)> {
    if insecure {
      Self::connect_tls_insecure(url).await
    } else {
      Self::connect(url).await
    }
  }

  pub async fn connect(
    url: &str,
  ) -> mogh_error::Result<(Connected, HeaderValue)> {
    Self::connect_within(url, None, CONNECT_TIMEOUT).await
  }

  pub async fn connect_tls_insecure(
    url: &str,
  ) -> mogh_error::Result<(Connected, HeaderValue)> {
    Self::connect_within(
      url,
      Some(insecure_connector()),
      CONNECT_TIMEOUT,
    )
    .await
  }

  /// Connects with the `connector` (None: the default one, which
  /// verifies certificates), failing after `timeout`.
  async fn connect_within(
    url: &str,
    connector: Option<Connector>,
    timeout: Duration,
  ) -> mogh_error::Result<(Connected, HeaderValue)> {
    let connect = tokio_tungstenite::connect_async_tls_with_config(
      make_request(url)?,
      Some(websocket_config()),
      false,
      connector,
    );
    let Ok(res) = tokio::time::timeout(timeout, connect).await else {
      return Err(
        anyhow!(
          "Timed out after {}s connecting to websocket | url: {}",
          timeout.as_secs_f32(),
          display_url(url)
        )
        .into(),
      );
    };
    Self::handle_connection_result(url, res)
  }

  fn handle_connection_result(
    url: &str,
    res: Result<
      (WebSocketStream<MaybeTlsStream<TcpStream>>, Response),
      tungstenite::Error,
    >,
  ) -> mogh_error::Result<(Connected, HeaderValue)> {
    let (ws, mut response) = res
      .map_err(|e| {
        let status = if let tungstenite::Error::Http(response) = &e {
          response.status()
        } else {
          return anyhow::Error::from(e).into();
        };
        e.status_code(status)
      })
      .map_err(|mut e| {
        e.error = e.error.context({
          format!(
            "Failed to connect to websocket | url: {}",
            display_url(url)
          )
        });
        e
      })?;

    let accept = response
      .headers_mut()
      .remove("sec-websocket-accept")
      .context("Headers do not contain Sec-Websocket-Accept")?;

    Ok((SessionWebsocket::new(Self(ws)), accept))
  }
}

/// A TLS connector which skips the certificate checks.
fn insecure_connector() -> Connector {
  Connector::Rustls(Arc::new(
    ClientConfig::builder()
      .dangerous()
      .with_custom_certificate_verifier(Arc::new(InsecureVerifier))
      .with_no_client_auth(),
  ))
}

/// The url as errors show it: without the user info and the query,
/// which may hold credentials.
fn display_url(url: &str) -> String {
  let Ok(mut url) = url::Url::parse(url) else {
    return String::from("<invalid url>");
  };
  let _ = url.set_username("");
  let _ = url.set_password(None);
  url.set_query(None);
  url.set_fragment(None);
  url.to_string()
}

/// Receives messages up to [MAX_FRAME_SIZE] (the largest message,
/// as the session sends it), the limit the server side applies too
/// ([super::axum::limit_message_size]).
fn websocket_config() -> WebSocketConfig {
  WebSocketConfig::default()
    .max_message_size(Some(MAX_FRAME_SIZE))
    .max_frame_size(Some(MAX_FRAME_SIZE))
}

pub(crate) fn make_request(
  url: &str,
) -> mogh_error::Result<http::Request<()>> {
  let mut request =
    url.into_client_request().context("Invalid websocket URL")?;
  request.headers_mut().insert(
    "user-agent",
    HeaderValue::from_static(concat!(
      "komodo/",
      env!("CARGO_PKG_VERSION")
    )),
  );
  Ok(request)
}

#[derive(Debug)]
struct InsecureVerifier;

impl ServerCertVerifier for InsecureVerifier {
  fn verify_server_cert(
    &self,
    _end_entity: &rustls::pki_types::CertificateDer<'_>,
    _intermediates: &[rustls::pki_types::CertificateDer<'_>],
    _server_name: &rustls::pki_types::ServerName<'_>,
    _ocsp_response: &[u8],
    _now: rustls::pki_types::UnixTime,
  ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error>
  {
    Ok(rustls::client::danger::ServerCertVerified::assertion())
  }

  fn verify_tls12_signature(
    &self,
    _message: &[u8],
    _cert: &rustls::pki_types::CertificateDer<'_>,
    _dss: &rustls::DigitallySignedStruct,
  ) -> Result<
    rustls::client::danger::HandshakeSignatureValid,
    rustls::Error,
  > {
    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
  }

  fn verify_tls13_signature(
    &self,
    _message: &[u8],
    _cert: &rustls::pki_types::CertificateDer<'_>,
    _dss: &rustls::DigitallySignedStruct,
  ) -> Result<
    rustls::client::danger::HandshakeSignatureValid,
    rustls::Error,
  > {
    Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
  }

  fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
    vec![
      rustls::SignatureScheme::RSA_PKCS1_SHA1,
      rustls::SignatureScheme::ECDSA_SHA1_Legacy,
      rustls::SignatureScheme::RSA_PKCS1_SHA256,
      rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
      rustls::SignatureScheme::RSA_PKCS1_SHA384,
      rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
      rustls::SignatureScheme::RSA_PKCS1_SHA512,
      rustls::SignatureScheme::ECDSA_NISTP521_SHA512,
      rustls::SignatureScheme::RSA_PSS_SHA256,
      rustls::SignatureScheme::RSA_PSS_SHA384,
      rustls::SignatureScheme::RSA_PSS_SHA512,
      rustls::SignatureScheme::ED25519,
      rustls::SignatureScheme::ED448,
    ]
  }
}

#[cfg(test)]
mod tests {
  use std::time::Instant;

  use tokio::net::TcpListener;

  use super::*;

  /// K4-11: a peer which accepts the TCP connection and never
  /// answers (the upgrade, or the TLS handshake) fails the connect
  /// after the timeout, with an error naming the url without its
  /// query, so the connection loops go on to their retry.
  #[tokio::test]
  async fn a_connect_which_is_never_answered_times_out() {
    // As Core and Periphery do at startup: the workspace enables
    // more than one rustls provider, so none is picked by default.
    let _ =
      rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // Accepts every connection, and holds it without a word.
    let silent = tokio::spawn(async move {
      let mut held = Vec::new();
      loop {
        let (socket, _) = listener.accept().await.unwrap();
        held.push(socket);
      }
    });
    for (scheme, connector) in
      [("ws", None), ("wss", Some(insecure_connector()))]
    {
      let url = format!("{scheme}://{address}/ws?token=hunter2");
      let started = Instant::now();
      let e = TungsteniteWebsocket::connect_within(
        &url,
        connector,
        Duration::from_millis(300),
      )
      .await
      .map(|_| ())
      .unwrap_err();
      assert!(started.elapsed() < Duration::from_secs(5));
      let message = format!("{:#}", e.error);
      assert_eq!(
        message,
        format!(
          "Timed out after 0.3s connecting to websocket | url: {scheme}://{address}/ws"
        )
      );
    }
    silent.abort();
  }

  #[test]
  fn urls_in_errors_hold_no_credentials() {
    assert_eq!(
      display_url(
        "wss://user:secret@core.example.com:8120/ws/periphery?server=web-1&token=hunter2#f"
      ),
      "wss://core.example.com:8120/ws/periphery"
    );
    assert_eq!(display_url("not a url"), "<invalid url>");
  }
}
