//! # Komodo
//! *A system to build and deploy software across many servers*. [**https://komo.do**](https://komo.do)
//!
//! This is a client library for the Komodo Core API.
//! It contains:
//! - Definitions for the application [api] and [entities].
//! - A [client][KomodoClient] to interact with the Komodo Core API.
//! - Information on configuring Komodo [Core][entities::config::core] and [Periphery][entities::config::periphery].
//!
//! ## Client Configuration
//!
//! The client includes a convenenience method to parse the Komodo API url and credentials from the environment:
//! - `KOMODO_ADDRESS`
//! - `KOMODO_API_KEY`
//! - `KOMODO_API_SECRET`
//!
//! ## Client Example
//! ```text
//! dotenvy::dotenv().ok();
//!
//! let client = KomodoClient::new_from_env()?;
//!
//! // Get all the deployments
//! let deployments = client.read(ListDeployments::default()).await?;
//!
//! println!("{deployments:#?}");
//!
//! let update = client.execute(RunBuild { build: "test-build".to_string() }).await?:
//! ```

use std::{sync::OnceLock, time::Duration};

use anyhow::Context;
use api::read::GetVersion;
use serde::Deserialize;

pub mod api;
pub mod busy;
pub mod deserializers;
pub mod entities;
pub mod parsers;
pub mod ws;

#[cfg(feature = "utoipa")]
pub mod openapi;

mod poll;
mod request;

pub use poll::DEFAULT_POLL_TIMEOUT;
pub use request::{MAX_RESPONSE_BYTES, error_status};

/// &'static KomodoClient initialized from environment ([KomodoEnv]),
/// an error when it isn't set.
pub fn komodo_client() -> anyhow::Result<&'static KomodoClient> {
  static KOMODO_CLIENT: OnceLock<KomodoClient> = OnceLock::new();
  if let Some(client) = KOMODO_CLIENT.get() {
    return Ok(client);
  }
  let client = KomodoClient::new_from_env().context(
    "Missing KOMODO_ADDRESS, KOMODO_API_KEY, KOMODO_API_SECRET from env",
  )?;
  Ok(KOMODO_CLIENT.get_or_init(|| client))
}

/// Default environment variables for the [KomodoClient].
#[derive(Deserialize)]
pub struct KomodoEnv {
  /// KOMODO_ADDRESS
  pub komodo_address: String,
  /// KOMODO_API_KEY
  pub komodo_api_key: String,
  /// KOMODO_API_SECRET
  pub komodo_api_secret: String,
}

/// How long connecting to Core may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a request to Core may take by default, see
/// [KomodoClient::with_request_timeout]. The execute requests answer
/// once the execution started, not when it is done.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Client to interface with [Komodo](https://komo.do/docs/api#rust-client)
#[derive(Clone)]
pub struct KomodoClient {
  #[cfg(not(feature = "blocking"))]
  reqwest: reqwest::Client,
  #[cfg(feature = "blocking")]
  reqwest: reqwest::blocking::Client,
  address: String,
  key: String,
  secret: String,
  /// How long a request, or connecting and logging in to a
  /// websocket, may take.
  request_timeout: Duration,
}

impl KomodoClient {
  /// Initializes KomodoClient. It doesn't contact Core: chain
  /// [Self::with_healthcheck] to check the address and credentials.
  ///
  /// Requests time out ([CONNECT_TIMEOUT], [DEFAULT_REQUEST_TIMEOUT]),
  /// and redirects aren't followed. The address may end with `/`
  /// (eg. `https://komodo.example.com/`): it is trimmed, the endpoint
  /// paths start with one.
  ///
  /// Panics like [reqwest::Client::new], if the TLS backend can't be
  /// initialized.
  pub fn new(
    address: impl Into<String>,
    key: impl Into<String>,
    secret: impl Into<String>,
  ) -> KomodoClient {
    KomodoClient {
      reqwest: default_reqwest(DEFAULT_REQUEST_TIMEOUT),
      address: address.into().trim_end_matches('/').to_string(),
      key: key.into(),
      secret: secret.into(),
      request_timeout: DEFAULT_REQUEST_TIMEOUT,
    }
  }

  /// How long a request may take, instead of
  /// [DEFAULT_REQUEST_TIMEOUT]. Also bounds connecting and logging in
  /// to a websocket (not the messages after). Replaces a client
  /// given with [Self::set_reqwest].
  pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
    self.reqwest = default_reqwest(timeout);
    self.request_timeout = timeout;
    self
  }

  /// Initializes KomodoClient from environment: [KomodoEnv]
  pub fn new_from_env() -> anyhow::Result<KomodoClient> {
    let KomodoEnv {
      komodo_address,
      komodo_api_key,
      komodo_api_secret,
    } = envy::from_env()
      .context("failed to parse environment for komodo client")?;
    Ok(KomodoClient::new(
      komodo_address,
      komodo_api_key,
      komodo_api_secret,
    ))
  }

  /// Add a healthcheck in the initialization pipeline:
  ///
  /// ```text
  /// let komodo = KomodoClient::new_from_env()?
  ///   .with_healthcheck().await?;
  /// ```
  #[cfg(not(feature = "blocking"))]
  pub async fn with_healthcheck(self) -> anyhow::Result<Self> {
    self.health_check().await?;
    Ok(self)
  }

  /// Add a healthcheck in the initialization pipeline:
  ///
  /// ```text
  /// let komodo = KomodoClient::new_from_env()?
  ///   .with_healthcheck().await?;
  /// ```
  #[cfg(feature = "blocking")]
  pub fn with_healthcheck(self) -> anyhow::Result<Self> {
    self.health_check()?;
    Ok(self)
  }

  /// Get the Core version.
  #[cfg(not(feature = "blocking"))]
  pub async fn core_version(&self) -> anyhow::Result<String> {
    self.read(GetVersion {}).await.map(|r| r.version)
  }

  /// Get the Core version.
  #[cfg(feature = "blocking")]
  pub fn core_version(&self) -> anyhow::Result<String> {
    self.read(GetVersion {}).map(|r| r.version)
  }

  /// Send a health check.
  #[cfg(not(feature = "blocking"))]
  pub async fn health_check(&self) -> anyhow::Result<()> {
    self.read(GetVersion {}).await.map(|_| ())
  }

  /// Send a health check.
  #[cfg(feature = "blocking")]
  pub fn health_check(&self) -> anyhow::Result<()> {
    self.read(GetVersion {}).map(|_| ())
  }

  /// Use a custom reqwest client. Mind that the default one doesn't
  /// follow redirects: the api key goes with every request, and would
  /// go to wherever a redirect points.
  #[cfg(not(feature = "blocking"))]
  pub fn set_reqwest(mut self, reqwest: reqwest::Client) -> Self {
    self.reqwest = reqwest;
    self
  }

  /// Use a custom reqwest client. Mind that the default one doesn't
  /// follow redirects: the api key goes with every request, and would
  /// go to wherever a redirect points.
  #[cfg(feature = "blocking")]
  pub fn set_reqwest(
    mut self,
    reqwest: reqwest::blocking::Client,
  ) -> Self {
    self.reqwest = reqwest;
    self
  }
}

/// The reqwest client of [KomodoClient::new]: requests time out, so a
/// Core (or proxy) which takes the connection and never answers fails
/// the request instead of hanging it, and redirects aren't followed,
/// as the api key headers would go along to wherever they point.
#[cfg(not(feature = "blocking"))]
fn default_reqwest(timeout: Duration) -> reqwest::Client {
  reqwest::Client::builder()
    .connect_timeout(CONNECT_TIMEOUT)
    .timeout(timeout)
    .redirect(reqwest::redirect::Policy::none())
    .build()
    .expect("Failed to initialize the reqwest client")
}

/// See the async [default_reqwest].
#[cfg(feature = "blocking")]
fn default_reqwest(timeout: Duration) -> reqwest::blocking::Client {
  reqwest::blocking::Client::builder()
    .connect_timeout(CONNECT_TIMEOUT)
    .timeout(timeout)
    .redirect(reqwest::redirect::Policy::none())
    .build()
    .expect("Failed to initialize the reqwest client")
}

// The blocking reqwest client of the `blocking` feature
// can't be created inside an async test.
#[cfg(all(test, not(feature = "blocking")))]
mod tests {
  use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
  };

  use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
  };

  use super::*;

  async fn listen() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address =
      format!("http://{}", listener.local_addr().unwrap());
    (listener, address)
  }

  /// A Core (or proxy) which takes the connection and never answers
  /// fails the request instead of hanging it.
  #[tokio::test]
  async fn requests_time_out() {
    let (listener, address) = listen().await;
    tokio::spawn(async move {
      let mut sockets = Vec::new();
      loop {
        let (socket, _) = listener.accept().await.unwrap();
        // Kept open, never answered.
        sockets.push(socket);
      }
    });
    let client = KomodoClient::new(address, "key", "secret")
      .with_request_timeout(Duration::from_millis(300));
    let start = std::time::Instant::now();
    let e = client.health_check().await.unwrap_err();
    assert!(start.elapsed() < Duration::from_secs(5), "{e:#}");
    // Connecting and logging in to a websocket too.
    let start = std::time::Instant::now();
    let e = client
      .connect_server_terminal(String::from("server"), None, None)
      .await
      .err()
      .unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "{e:#}");
    assert!(format!("{e:#}").contains("Timed out"), "{e:#}");
  }

  /// The api key headers never go to where a redirect points.
  #[tokio::test]
  async fn redirects_are_not_followed() {
    let (target, target_address) = listen().await;
    let reached = Arc::new(AtomicUsize::new(0));
    tokio::spawn({
      let reached = reached.clone();
      async move {
        loop {
          let _ = target.accept().await.unwrap();
          reached.fetch_add(1, Ordering::SeqCst);
        }
      }
    });
    let (listener, address) = listen().await;
    tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      let mut request = [0u8; 4096];
      let _ = socket.read(&mut request).await.unwrap();
      let answer = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: {target_address}/read\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
      );
      socket.write_all(answer.as_bytes()).await.unwrap();
    });
    let e = KomodoClient::new(address, "key", "secret")
      .health_check()
      .await
      .unwrap_err();
    let message = format!("{e:#}");
    assert!(message.contains("redirect"), "{message}");
    assert_eq!(error_status(&e), Some(307));
    assert_eq!(reached.load(Ordering::SeqCst), 0);
  }

  /// One answer to the first request on `listen()`'s listener.
  fn answer_once(
    listener: TcpListener,
    status: &'static str,
    body: &'static str,
  ) {
    tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      let mut request = [0u8; 4096];
      let _ = socket.read(&mut request).await.unwrap();
      let answer = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
      );
      socket.write_all(answer.as_bytes()).await.unwrap();
    });
  }

  /// A successful body which doesn't parse (eg. from a Core of
  /// another version) leaves its values out of the error: they may be
  /// tokens or secrets, which end up in logs.
  #[tokio::test]
  async fn response_errors_leave_out_the_values_of_the_body() {
    let (listener, address) = listen().await;
    // serde's message would quote the string.
    answer_once(listener, "200 OK", r#""s3cr3t-value""#);
    let e = KomodoClient::new(address, "key", "secret")
      .core_version()
      .await
      .unwrap_err();
    let message = format!("{e:#}");
    assert!(!message.contains("s3cr3t"), "{message}");
    assert!(message.contains("invalid type: string"), "{message}");
    assert_eq!(error_status(&e), Some(200));
  }

  /// An error answer keeps Core's message and its status.
  #[tokio::test]
  async fn error_answers_keep_the_message_and_status() {
    let (listener, address) = listen().await;
    answer_once(
      listener,
      "404 Not Found",
      r#"{"error":"No variable found","trace":["by name: DB"]}"#,
    );
    let e = KomodoClient::new(address, "key", "secret")
      .core_version()
      .await
      .unwrap_err();
    let message = format!("{e:#}");
    assert!(message.contains("No variable found"), "{message}");
    assert_eq!(error_status(&e), Some(404));
  }

  /// `https://komodo.example.com/` (a common way to write the host)
  /// makes `/read`, not `//read`, which no route matches.
  #[tokio::test]
  async fn trailing_slash_of_the_address_is_trimmed() {
    let (listener, address) = listen().await;
    let server = tokio::spawn(async move {
      let (mut socket, _) = listener.accept().await.unwrap();
      let mut request = [0u8; 4096];
      let read = socket.read(&mut request).await.unwrap();
      let body = r#"{"version":"2.4.0"}"#;
      let answer = format!(
        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
      );
      socket.write_all(answer.as_bytes()).await.unwrap();
      String::from_utf8_lossy(&request[..read]).into_owned()
    });
    let version =
      KomodoClient::new(format!("{address}//"), "key", "secret")
        .core_version()
        .await
        .unwrap();
    assert_eq!(version, "2.4.0");
    let request = server.await.unwrap();
    assert!(request.starts_with("POST /read HTTP/1.1"), "{request}");
  }
}
