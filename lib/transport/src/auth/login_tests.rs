//! The login flows run against each other over sockets in memory:
//! with or without someone in between, and against the login a
//! version before v2.4 does (the login flows of v2.3.4, written out
//! here as that version has them).

use std::sync::{
  Arc, Mutex,
  atomic::{AtomicBool, AtomicUsize, Ordering},
};

use bytes::Bytes;
use encoding::{CastBytes as _, Decode as _, Encode as _};
use mogh_pki::{EncodedKeyPair, pq::PinVerdict};
use periphery_client::transport::{
  EncodedTransportMessage, TransportMessage,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
  MAX_FRAME_SIZE, MAX_MESSAGE_SIZE,
  timeout::MaybeWithTimeout,
  websocket::{
    WebsocketMessage, WebsocketReceiver, WebsocketReceiverExt as _,
    WebsocketSender,
    login::MAX_LOGIN_ERROR_TEXT,
    session::{MAX_LOGIN_MESSAGE_SIZE, test_sessions},
  },
};

use super::*;

// =========
//  SOCKETS
// =========

/// One end of an in-memory websocket.
struct MemorySocket {
  tx: mpsc::UnboundedSender<Bytes>,
  rx: mpsc::UnboundedReceiver<Bytes>,
}

type Socket = SessionWebsocket<MemorySocket>;

fn received(bytes: Option<Bytes>) -> WebsocketMessage {
  match bytes {
    Some(bytes) => WebsocketMessage::Message(
      EncodedTransportMessage::from_vec(bytes.into()),
    ),
    None => WebsocketMessage::Closed,
  }
}

impl Websocket for MemorySocket {
  fn split(self) -> (impl WebsocketSender, impl WebsocketReceiver) {
    (MemorySender(self.tx), MemoryReceiver(self.rx))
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
      Ok(received(self.rx.recv().await))
    })
  }
}

struct MemorySender(mpsc::UnboundedSender<Bytes>);

impl WebsocketSender for MemorySender {
  async fn ping(&mut self) -> anyhow::Result<()> {
    Ok(())
  }
  async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
    self.0.send(bytes).map_err(|_| anyhow!("Peer is gone"))
  }
  async fn close(&mut self) -> anyhow::Result<()> {
    Ok(())
  }
}

struct MemoryReceiver(mpsc::UnboundedReceiver<Bytes>);

impl WebsocketReceiver for MemoryReceiver {
  type CloseFrame = ();
  fn set_cancel(&mut self, _: CancellationToken) {}
  async fn recv(&mut self) -> anyhow::Result<WebsocketMessage> {
    Ok(received(self.0.recv().await))
  }
}

/// Two sockets connected to each other.
fn socket_pair() -> (Socket, Socket) {
  let (a_tx, a_rx) = mpsc::unbounded_channel();
  let (b_tx, b_rx) = mpsc::unbounded_channel();
  (
    SessionWebsocket::new(MemorySocket { tx: a_tx, rx: b_rx }),
    SessionWebsocket::new(MemorySocket { tx: b_tx, rx: a_rx }),
  )
}

/// Where a message is headed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum To {
  Client,
  Server,
}

/// Whoever sits between the two sockets of [intercepted]: sees every
/// message as it was sent, and can send its own.
struct Wire {
  seen: Arc<Mutex<Vec<(To, Bytes)>>>,
  /// Messages are seen, and not passed on.
  held: Arc<AtomicBool>,
  to_client: mpsc::UnboundedSender<Bytes>,
  to_server: mpsc::UnboundedSender<Bytes>,
}

impl Wire {
  fn seen(&self) -> Vec<(To, Bytes)> {
    self.seen.lock().unwrap().clone()
  }

  /// The messages seen, once there are `count` of them.
  async fn seen_at_least(&self, count: usize) -> Vec<(To, Bytes)> {
    tokio::time::timeout(Duration::from_secs(10), async {
      loop {
        let seen = self.seen();
        if seen.len() >= count {
          return seen;
        }
        tokio::task::yield_now().await;
      }
    })
    .await
    .expect("the messages never crossed")
  }

  /// From here on, nothing is passed on.
  fn hold(&self) {
    self.held.store(true, Ordering::SeqCst);
  }
}

/// A client and a server socket with someone in between: `alter`
/// gets every message on its way, and decides what arrives in its
/// place (None: nothing).
fn intercepted(
  mut alter: impl FnMut(To, Bytes) -> Option<Bytes> + Send + 'static,
) -> (Socket, Socket, Wire) {
  let (client_tx, mut from_client) = mpsc::unbounded_channel();
  let (to_client, client_rx) = mpsc::unbounded_channel();
  let (server_tx, mut from_server) = mpsc::unbounded_channel();
  let (to_server, server_rx) = mpsc::unbounded_channel();
  let wire = Wire {
    seen: Default::default(),
    held: Default::default(),
    to_client: to_client.clone(),
    to_server: to_server.clone(),
  };
  let (seen, held) = (wire.seen.clone(), wire.held.clone());
  tokio::spawn(async move {
    loop {
      let (to, bytes): (To, Bytes) = tokio::select! {
        Some(bytes) = from_client.recv() => (To::Server, bytes),
        Some(bytes) = from_server.recv() => (To::Client, bytes),
        else => break,
      };
      seen.lock().unwrap().push((to, bytes.clone()));
      if held.load(Ordering::SeqCst) {
        continue;
      }
      if let Some(bytes) = alter(to, bytes) {
        let _ = match to {
          To::Client => to_client.send(bytes),
          To::Server => to_server.send(bytes),
        };
      }
    }
  });
  (
    SessionWebsocket::new(MemorySocket {
      tx: client_tx,
      rx: client_rx,
    }),
    SessionWebsocket::new(MemorySocket {
      tx: server_tx,
      rx: server_rx,
    }),
    wire,
  )
}

/// A client and a server socket with someone in between who passes
/// every message on as it is.
fn relayed() -> (Socket, Socket, Wire) {
  intercepted(|_, bytes| Some(bytes))
}

/// The login message which crossed as `bytes`, if they are one as it
/// is encoded.
fn plain_login(bytes: &Bytes) -> Option<LoginMessage> {
  let TransportMessage::Login(message) =
    EncodedTransportMessage::from_vec(bytes.to_vec())
      .decode()
      .ok()?
  else {
    return None;
  };
  message.decode().ok()
}

/// The bytes a message crosses as outside of a session.
fn plain(message: LoginMessage) -> Vec<u8> {
  message.encode().into_vec()
}

fn contains(bytes: &[u8], part: &[u8]) -> bool {
  bytes.windows(part.len()).any(|window| window == part)
}

// =======
//  SIDES
// =======

/// Accepts only `expected` (a pin: the X25519 key alone, or with
/// the fingerprint of the ML-DSA-65 key its holder has to prove
/// too), counting the keys it is asked about.
struct Expect<'a> {
  expected: &'a str,
  looked: &'a AtomicUsize,
  asked: &'a AtomicUsize,
}

impl Expect<'_> {
  fn pin(&self) -> HybridPublicKey {
    HybridPublicKey::parse(PkiKind::Mutual, self.expected).unwrap()
  }
}

impl PublicKeyValidator for Expect<'_> {
  type ValidationResult = String;
  async fn validate_classical(
    &self,
    public_key: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    self.looked.fetch_add(1, Ordering::SeqCst);
    if self.pin().public_key == *public_key {
      Ok(())
    } else {
      Err(anyhow!("{public_key} is invalid"))
    }
  }

  /// The key which was proved, as text.
  async fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> anyhow::Result<String> {
    self.asked.fetch_add(1, Ordering::SeqCst);
    match self.pin().check(&public_key) {
      verdict if verdict.accepted() => Ok(public_key.to_string()),
      PinVerdict::PostQuantumRequired => Err(anyhow!(
        "{public_key} is invalid: the post-quantum key of the pin was not proved"
      )),
      _ => Err(anyhow!("{public_key} is invalid")),
    }
  }
}

struct Side<'a> {
  keys: &'a EncodedKeyPair,
  /// The peer key it accepts: a pin, see [Expect].
  expects: &'a str,
  identifiers: ConnectionIdentifiers<'a>,
  /// The first looks of this side as a client
  /// ([PublicKeyValidator::validate_classical]).
  looked: AtomicUsize,
  /// The keys it was asked a verdict on
  /// ([PublicKeyValidator::validate]).
  asked: AtomicUsize,
  /// Logs in as a version before v2.4 does.
  before_2_4: bool,
  should_close: bool,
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
      looked: AtomicUsize::new(0),
      asked: AtomicUsize::new(0),
      before_2_4: false,
      should_close: true,
    }
  }

  fn before_2_4(mut self, before_2_4: bool) -> Self {
    self.before_2_4 = before_2_4;
    self
  }

  /// A failed login leaves the socket open, for another one.
  fn keeps_open(mut self) -> Self {
    self.should_close = false;
    self
  }

  fn args<'s, W>(
    &'s self,
    socket: &'s mut SessionWebsocket<W>,
  ) -> LoginFlowArgs<'s, 's, Expect<'s>, W> {
    LoginFlowArgs {
      identifiers: self.identifiers,
      private_key: self.keys.private.as_str(),
      public_key_validator: Expect {
        expected: self.expects,
        looked: &self.looked,
        asked: &self.asked,
      },
      should_close: self.should_close,
      socket,
    }
  }

  async fn client<W: Websocket>(
    &self,
    socket: &mut SessionWebsocket<W>,
  ) -> anyhow::Result<String> {
    if self.before_2_4 {
      client_login_before_2_4(self.args(socket)).await
    } else {
      ClientLoginFlow::login(self.args(socket)).await
    }
  }

  async fn server<W: Websocket>(
    &self,
    socket: &mut SessionWebsocket<W>,
  ) -> anyhow::Result<String> {
    if self.before_2_4 {
      server_login_before_2_4(self.args(socket)).await
    } else {
      ServerLoginFlow::login(self.args(socket)).await
    }
  }
}

/// The client login of a version before v2.4: the `ClientLoginFlow`
/// of v2.3.4 as that version has it, with its handshake whichever
/// nonce the server sends, and its texts.
#[allow(deprecated)]
async fn client_login_before_2_4<
  V: PublicKeyValidator,
  W: Websocket,
>(
  LoginFlowArgs {
    identifiers,
    private_key,
    public_key_validator,
    should_close,
    socket,
  }: LoginFlowArgs<'_, '_, V, W>,
) -> anyhow::Result<V::ValidationResult> {
  let res = async {
    // Receive nonce and channel from server
    let nonce = socket
      .recv_login_nonce()
      .await
      .context("[Client] Failed to receive connection nonce")?;

    let mut handshake =
      mogh_pki::mutual::MutualNoiseHandshake::new_initiator(
        private_key,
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
    .context("[Client] Invalid public key")?;
    let validation_result = public_key_validator
      .validate(HybridPublicKey::classical(public_key))
      .await?;

    // Send handshake_m3
    let handshake_m3 = handshake
      .next_message()
      .context("[Client] Failed to write handshake_m3")?;
    socket
      .send_message(LoginMessage::Handshake(handshake_m3))
      .await
      .context("[Client] Failed to send handshake_m3")?;

    // Receive login sucessful
    socket
      .recv_login_success()
      .await
      .context("[Client] Failed to receive Login Success message")?;

    anyhow::Ok(validation_result)
  }
  .await;

  match res {
    Ok(res) => {
      // That version knows no session: what its socket carries is
      // plain for good, which is all these tests ask of it.
      socket.logged_in_legacy();
      Ok(res)
    }
    Err(e) => {
      let _ = socket.send_login_error(&e).await;
      if should_close {
        let _ = socket.close().await;
      }
      Err(e)
    }
  }
}

/// The server login of a version before v2.4: the `ServerLoginFlow`
/// of v2.3.4 as that version has it, with a nonce of 32 random
/// bytes, its handshake whichever first message the client sends,
/// and its texts.
#[allow(deprecated)]
async fn server_login_before_2_4<
  V: PublicKeyValidator,
  W: Websocket,
>(
  LoginFlowArgs {
    identifiers,
    private_key,
    public_key_validator,
    should_close,
    socket,
  }: LoginFlowArgs<'_, '_, V, W>,
) -> anyhow::Result<V::ValidationResult> {
  // Server generates random nonce / uuid and sends to client
  let nonce = without_mark(nonce());

  let res = async {
    socket
      .send_message(LoginMessage::Nonce(nonce))
      .await
      .context("[Server] Failed to send connection nonce")?;

    let mut handshake =
      mogh_pki::mutual::MutualNoiseHandshake::new_responder(
        private_key,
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
    .context("[Server] Invalid public key")?;

    public_key_validator
      .validate(HybridPublicKey::classical(public_key))
      .await
  }
  .await;

  match res {
    Ok(res) => {
      socket.send_message(LoginMessage::Success).await.context(
        "[Server] Failed to send login successful to client",
      )?;
      // See [client_login_before_2_4].
      socket.logged_in_legacy();
      Ok(res)
    }
    Err(e) => {
      let _ = socket.send_login_error(&e).await;
      if should_close {
        let _ = socket.close().await;
      }
      Err(e)
    }
  }
}

/// The nonce as a server before v2.4 sends it: without the mark.
fn without_mark(mut nonce: [u8; 32]) -> [u8; 32] {
  rand::rng().fill_bytes(&mut nonce[24..]);
  if has_session_mark(&nonce) {
    nonce[31] ^= 1;
  }
  nonce
}

type Logins = (anyhow::Result<String>, anyhow::Result<String>);

/// Runs the client's and the server's login against each other, on
/// their sockets.
async fn logins_on(
  client: &Side<'_>,
  client_socket: &mut Socket,
  server: &Side<'_>,
  server_socket: &mut Socket,
) -> Logins {
  tokio::time::timeout(Duration::from_secs(10), async {
    tokio::join!(
      client.client(client_socket),
      server.server(server_socket)
    )
  })
  .await
  .expect("a login flow hung")
}

/// Runs the client's and the server's login against each other.
async fn login(client: &Side<'_>, server: &Side<'_>) -> Logins {
  let (mut client_socket, mut server_socket) = socket_pair();
  logins_on(client, &mut client_socket, server, &mut server_socket)
    .await
}

/// A new key pair, as v2.4 makes them: an X25519 key which carries
/// an ML-DSA-65 key.
fn generate() -> EncodedKeyPair {
  let keys = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
  assert!(keys.private.carries_post_quantum_key());
  keys
}

/// The key the holder of `keys` proves in a login from v2.4 on, as
/// text: its public key, with the fingerprint of its ML-DSA-65 key
/// when it carries one. Also the pin which requires both.
fn proved(keys: &EncodedKeyPair) -> String {
  keys.hybrid_public_key(PkiKind::Mutual).unwrap().to_string()
}

/// The X25519 key of `keys` alone, as a key from before v2.4 is:
/// the same public key, and no ML-DSA-65 key.
fn classical(keys: &EncodedKeyPair) -> EncodedKeyPair {
  let private = mogh_pki::Pkcs8PrivateKey::from_raw_bytes(
    PkiKind::Mutual,
    &keys.private.as_raw_bytes(PkiKind::Mutual).unwrap(),
  )
  .unwrap();
  let classical = EncodedKeyPair::from_private_key(
    PkiKind::Mutual,
    private.as_str(),
  )
  .unwrap();
  assert_eq!(classical.public, keys.public);
  assert!(!classical.private.carries_post_quantum_key());
  classical
}

/// The X25519 key of `keys` with another ML-DSA-65 key: what
/// somebody holds who got the X25519 private key from its public
/// key, and made up the rest.
fn with_another_post_quantum_key(
  keys: &EncodedKeyPair,
) -> EncodedKeyPair {
  let private = classical(keys)
    .private
    .with_post_quantum_key(PkiKind::Mutual)
    .unwrap();
  let other = EncodedKeyPair::from_private_key(
    PkiKind::Mutual,
    private.as_str(),
  )
  .unwrap();
  assert_eq!(other.public, keys.public);
  assert_ne!(proved(&other), proved(keys));
  other
}

/// A client and a server from v2.4 on which logged in with each
/// other, through someone who passed every message on.
async fn relayed_login() -> (Socket, Socket, Wire) {
  let (client_keys, server_keys) = (generate(), generate());
  let client = Side::new(&client_keys, server_keys.public.as_str());
  let server = Side::new(&server_keys, client_keys.public.as_str());
  let (mut client_socket, mut server_socket, wire) = relayed();
  let (client_res, server_res) = logins_on(
    &client,
    &mut client_socket,
    &server,
    &mut server_socket,
  )
  .await;
  client_res.unwrap();
  server_res.unwrap();
  (client_socket, server_socket, wire)
}

/// What Periphery sends after an onboarding login, as a message to
/// send through a connection.
fn public_key_message(key: &str) -> LoginMessage {
  LoginMessage::PublicKey(SpkiPublicKey::from(key.to_string()))
}

async fn recv_public_key(
  socket: &mut Socket,
) -> anyhow::Result<String> {
  socket
    .recv_login_public_key()
    .await
    .map(SpkiPublicKey::into_inner)
}

const NOT_OF_THE_SESSION: &str = "not the next one of the session";

// =======
//  TESTS
// =======

/// K4-12: the Noise login of both sides, run against each other:
/// each side logs in only with the peer key it accepts, and only
/// over a handshake bound to the same connection identifiers.
#[tokio::test]
async fn logins_need_the_expected_keys_and_identifiers() {
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());
  let (client_public, server_public, other_public) = (
    client_keys.public.as_str(),
    server_keys.public.as_str(),
    other.public.as_str(),
  );

  // Each accepts the other's key: both log in, with the key the
  // other proved (its X25519 key, and the ML-DSA-65 key it carries).
  let client = Side::new(&client_keys, server_public);
  let server = Side::new(&server_keys, client_public);
  let (client_res, server_res) = login(&client, &server).await;
  assert_eq!(client_res.unwrap(), proved(&server_keys));
  assert_eq!(server_res.unwrap(), proved(&client_keys));
  assert_eq!(client.looked.load(Ordering::SeqCst), 1);
  assert_eq!(client.asked.load(Ordering::SeqCst), 1);
  // Only the client takes a first look.
  assert_eq!(server.looked.load(Ordering::SeqCst), 0);
  assert_eq!(server.asked.load(Ordering::SeqCst), 1);

  // The server refuses the client's key: neither logs in.
  let client = Side::new(&client_keys, server_public);
  let server = Side::new(&server_keys, other_public);
  let (client_res, server_res) = login(&client, &server).await;
  let e = server_res.unwrap_err();
  assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
  let e = client_res.unwrap_err();
  assert!(format!("{e:#}").contains("is invalid"), "{e:#}");

  // The client refuses the server's key at its first look, before
  // it sends its own key: the server never gets to check it.
  let client = Side::new(&client_keys, other_public);
  let server = Side::new(&server_keys, client_public);
  let (mut client_socket, mut server_socket, wire) = relayed();
  let (client_res, server_res) = logins_on(
    &client,
    &mut client_socket,
    &server,
    &mut server_socket,
  )
  .await;
  let e = client_res.unwrap_err();
  assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
  assert!(server_res.is_err());
  assert_eq!(client.looked.load(Ordering::SeqCst), 1);
  assert_eq!(client.asked.load(Ordering::SeqCst), 0);
  assert_eq!(server.asked.load(Ordering::SeqCst), 0);
  // Two handshake messages crossed, and not the one with its key.
  assert_eq!(handshake_messages(&wire), [1232, 1184]);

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
    assert_eq!(client.looked.load(Ordering::SeqCst), 0, "{differ}");
    assert_eq!(client.asked.load(Ordering::SeqCst), 0, "{differ}");
    assert_eq!(server.asked.load(Ordering::SeqCst), 0, "{differ}");
  }
}

/// The lengths of the handshake messages which crossed the wire as
/// they are (those of a first handshake on a socket), in order.
fn handshake_messages(wire: &Wire) -> Vec<usize> {
  wire
    .seen()
    .iter()
    .filter_map(|(_, bytes)| match plain_login(bytes) {
      Some(LoginMessage::Handshake(bytes)) => Some(bytes.len()),
      _ => None,
    })
    .collect()
}

/// The length of the proof of a side in the handshake: with an
/// ML-DSA-65 key (its public key and signature), and without.
const PROOF_LEN: usize = 5300;
const NO_PROOF_LEN: usize = 17;

const NOT_PROVED: &str =
  "the post-quantum key of the pin was not proved";

/// From v2.4 on each side proves two keys in a login: its X25519
/// key, and the ML-DSA-65 key its private key carries. A pin which
/// names both takes nothing less, so whoever holds the X25519
/// private key alone (computed from the public key some day, which
/// is what a quantum computer does) logs in as neither side.
#[tokio::test]
async fn a_pin_with_a_post_quantum_key_needs_its_proof() {
  let (client_keys, server_keys) = (generate(), generate());
  let (client_pin, server_pin) =
    (proved(&client_keys), proved(&server_keys));
  assert_ne!(client_pin, client_keys.public.as_str());

  // Pinned with both keys on both sides: both log in, each proof
  // after the three messages of Noise.
  let client = Side::new(&client_keys, &server_pin);
  let server = Side::new(&server_keys, &client_pin);
  let (mut client_socket, mut server_socket, wire) = relayed();
  let (client_res, server_res) = logins_on(
    &client,
    &mut client_socket,
    &server,
    &mut server_socket,
  )
  .await;
  assert_eq!(client_res.unwrap(), server_pin);
  assert_eq!(server_res.unwrap(), client_pin);
  assert_eq!(
    handshake_messages(&wire),
    [1232, 1184, 64, PROOF_LEN, PROOF_LEN]
  );

  // Whoever holds the X25519 key of a side without its ML-DSA-65
  // key: with none, or with one of its own.
  let intruders = |keys: &EncodedKeyPair| {
    [classical(keys), with_another_post_quantum_key(keys)]
  };

  // As the client: the server refuses what it proved.
  for intruder in intruders(&client_keys) {
    let client = Side::new(&intruder, &server_pin);
    let server = Side::new(&server_keys, &client_pin);
    let (client_res, server_res) = login(&client, &server).await;
    let e = server_res.unwrap_err();
    assert!(format!("{e:#}").contains(NOT_PROVED), "{e:#}");
    // Which the client is told.
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains(NOT_PROVED), "{e:#}");
    assert_eq!(server.asked.load(Ordering::SeqCst), 1);
  }

  // As the server: its X25519 key passes the client's first look,
  // and its proof doesn't. The client stops there: it proves
  // nothing of its own, and no session starts.
  for intruder in intruders(&server_keys) {
    let client = Side::new(&client_keys, &server_pin);
    let server = Side::new(&intruder, &client_pin);
    let (mut client_socket, mut server_socket, wire) = relayed();
    let (client_res, server_res) = logins_on(
      &client,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains(NOT_PROVED), "{e:#}");
    // The server got the client's refusal in place of its proof.
    let e = server_res.unwrap_err();
    assert!(
      format!("{e:#}")
        .starts_with("[Server] Failed to get handshake_m5"),
      "{e:#}"
    );
    assert!(format!("{e:#}").contains(NOT_PROVED), "{e:#}");
    assert_eq!(client.looked.load(Ordering::SeqCst), 1);
    assert_eq!(client.asked.load(Ordering::SeqCst), 1);
    assert_eq!(server.asked.load(Ordering::SeqCst), 0);
    let proof = if intruder.private.carries_post_quantum_key() {
      PROOF_LEN
    } else {
      NO_PROOF_LEN
    };
    assert_eq!(handshake_messages(&wire), [1232, 1184, 64, proof]);
    for socket in [client_socket, server_socket] {
      assert!(!socket.in_session());
      let e = socket.into_connection().map(|_| ()).unwrap_err();
      assert_eq!(e.to_string(), NO_LOGIN);
    }
  }

  // A pin of the X25519 key alone takes any of them, as before
  // v2.4: it is told what was proved, to pin both keys from then
  // on where there are two.
  for (keys, proves) in [
    (classical(&client_keys), client_keys.public.to_string()),
    (client_keys.clone(), client_pin.clone()),
  ] {
    let client = Side::new(&keys, server_keys.public.as_str());
    let server = Side::new(&server_keys, client_keys.public.as_str());
    let (client_res, server_res) = login(&client, &server).await;
    assert_eq!(client_res.unwrap(), server_pin);
    assert_eq!(server_res.unwrap(), proves);
  }
}

/// A validator which accepts every key, with its verdict after this
/// long (Core, whose verdict comes from its database).
struct AcceptsAfter(Duration);

impl PublicKeyValidator for AcceptsAfter {
  type ValidationResult = ();

  async fn validate_classical(
    &self,
    _: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn validate(&self, _: HybridPublicKey) -> anyhow::Result<()> {
    tokio::time::sleep(self.0).await;
    Ok(())
  }
}

/// A client whose verdict on the server's key comes too late finds
/// the server's error from before the session in place of an answer.
/// It can't take that for one, and says what kept it.
#[tokio::test(start_paused = true)]
async fn a_client_whose_verdict_comes_too_late_says_so() {
  let (client_keys, server_keys) = (generate(), generate());
  let server = Side::new(&server_keys, client_keys.public.as_str());
  let login = async |verdict_after: Duration| {
    let (mut client_socket, mut server_socket) = socket_pair();
    tokio::join!(
      ClientLoginFlow::login(LoginFlowArgs {
        identifiers: server.identifiers,
        private_key: client_keys.private.as_str(),
        public_key_validator: AcceptsAfter(verdict_after),
        should_close: true,
        socket: &mut client_socket,
      }),
      server.server(&mut server_socket)
    )
  };

  let (client_res, server_res) = login(AUTH_TIMEOUT / 2).await;
  client_res.unwrap();
  server_res.unwrap();

  let (client_res, server_res) = login(AUTH_TIMEOUT * 2).await;
  let e = format!("{:#}", server_res.unwrap_err());
  assert!(
    e.starts_with("[Server] Failed to get handshake_m5: "),
    "{e}"
  );
  let e = format!("{:#}", client_res.unwrap_err());
  assert!(
    e.contains(
      "checking the other side's key took longer than it waits"
    ),
    "{e}"
  );
}

/// A validator as a client has it whose own key is no secret (Core,
/// for the Periphery it connects to): its first look refuses
/// nothing, and it keeps the key its verdict refuses, as proved.
struct KeepsRefused<'a> {
  expected: &'a str,
  refused: &'a Mutex<Vec<String>>,
}

impl PublicKeyValidator for KeepsRefused<'_> {
  type ValidationResult = String;

  async fn validate_classical(
    &self,
    _: &SpkiPublicKey,
  ) -> anyhow::Result<()> {
    Ok(())
  }

  async fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> anyhow::Result<String> {
    let pin =
      HybridPublicKey::parse(PkiKind::Mutual, self.expected).unwrap();
    if pin.check(&public_key).accepted() {
      return Ok(public_key.to_string());
    }
    self.refused.lock().unwrap().push(public_key.to_string());
    Err(anyhow!("{public_key} is invalid"))
  }
}

/// A client whose first look refuses nothing gets the proof of the
/// server before its verdict: the key it refuses is known with its
/// ML-DSA-65 key, where a first look knows the X25519 key alone.
/// It still proves nothing of its own to a server it refuses, and
/// no session starts. A server before v2.4 proves its X25519 key
/// alone.
#[tokio::test]
async fn a_client_which_refuses_at_its_verdict_knows_all_the_server_proved()
 {
  let (client_keys, server_keys, expected) =
    (generate(), generate(), generate());
  for before_2_4 in [false, true] {
    let server_keys = if before_2_4 {
      classical(&server_keys)
    } else {
      server_keys.clone()
    };
    let server = Side::new(&server_keys, client_keys.public.as_str())
      .before_2_4(before_2_4);
    let refused = Mutex::new(Vec::new());
    let (mut client_socket, mut server_socket, wire) = relayed();
    let (client_res, server_res) =
      tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
          ClientLoginFlow::login(LoginFlowArgs {
            identifiers: server.identifiers,
            private_key: client_keys.private.as_str(),
            public_key_validator: KeepsRefused {
              expected: expected.public.as_str(),
              refused: &refused,
            },
            should_close: true,
            socket: &mut client_socket,
          }),
          server.server(&mut server_socket)
        )
      })
      .await
      .expect("a login flow hung");
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    let e = server_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    // The server never got to check the client's key.
    assert_eq!(server.asked.load(Ordering::SeqCst), 0);
    for socket in [client_socket, server_socket] {
      assert!(!socket.in_session());
    }
    let messages = handshake_messages(&wire);
    if before_2_4 {
      // The old handshake: the X25519 key is all there is to know.
      assert_eq!(
        *refused.lock().unwrap(),
        [server_keys.public.to_string()]
      );
      assert_eq!(messages.len(), 2);
    } else {
      // The key with its ML-DSA-65 key: the server's proof crossed,
      // and the client's refusal in place of its own.
      assert_eq!(*refused.lock().unwrap(), [proved(&server_keys)]);
      assert_ne!(proved(&server_keys), server_keys.public.as_str());
      assert_eq!(messages, [1232, 1184, 64, PROOF_LEN]);
      assert!(
        format!("{e:#}")
          .starts_with("[Server] Failed to get handshake_m5"),
        "{e:#}"
      );
    }
  }
}

/// The handshake of a version before v2.4 proves the X25519 key and
/// nothing else, so it satisfies no pin which names an ML-DSA-65
/// key, on either side: who holds the X25519 key alone gets no
/// further by logging in the old way.
#[tokio::test]
async fn the_old_handshake_satisfies_no_pin_with_a_post_quantum_key()
{
  let (client_keys, server_keys) = (generate(), generate());
  let (client_pin, server_pin) =
    (proved(&client_keys), proved(&server_keys));
  for client_before in [true, false] {
    // The side before v2.4 holds the X25519 key alone (its version
    // reads no other key file), and pins the other side's.
    let (before_keys, before_pin) = if client_before {
      (classical(&client_keys), server_keys.public.as_str())
    } else {
      (classical(&server_keys), client_keys.public.as_str())
    };

    // Pinned with both keys by the side from v2.4 on: refused.
    let (client, server) = if client_before {
      (
        Side::new(&before_keys, before_pin).before_2_4(true),
        Side::new(&server_keys, &client_pin),
      )
    } else {
      (
        Side::new(&client_keys, &server_pin),
        Side::new(&before_keys, before_pin).before_2_4(true),
      )
    };
    let (client_res, server_res) = login(&client, &server).await;
    let (refusing, refused) = if client_before {
      (server_res.unwrap_err(), client_res.unwrap_err())
    } else {
      (client_res.unwrap_err(), server_res.unwrap_err())
    };
    assert!(
      format!("{refusing:#}").contains(NOT_PROVED),
      "{client_before}: {refusing:#}"
    );
    assert!(
      format!("{refused:#}").contains(NOT_PROVED),
      "{client_before}: {refused:#}"
    );

    // Pinned with its X25519 key alone: it logs in, as before.
    let (client, server) = if client_before {
      (
        Side::new(&before_keys, before_pin).before_2_4(true),
        Side::new(&server_keys, client_keys.public.as_str()),
      )
    } else {
      (
        Side::new(&client_keys, server_keys.public.as_str()),
        Side::new(&before_keys, before_pin).before_2_4(true),
      )
    };
    let (client_res, server_res) = login(&client, &server).await;
    assert_eq!(
      client_res.unwrap(),
      server_keys.public.as_str(),
      "{client_before}"
    );
    assert_eq!(
      server_res.unwrap(),
      client_keys.public.as_str(),
      "{client_before}"
    );
  }
}

/// D-K13: a login which fails on the host binding is told apart
/// from one which fails on a key, on both sides, and the error of
/// each names the host both bound (the other's from its login
/// error): whichever log is read says what differs.
#[tokio::test]
async fn binding_failures_are_told_apart_from_key_refusals() {
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());

  // The server also when it leaves the socket open for another
  // login, as Core does for a Server with an onboarding key.
  for server_keeps_open in [false, true] {
    let client = Side::new(&client_keys, server_keys.public.as_str());
    let mut server =
      Side::new(&server_keys, client_keys.public.as_str());
    server.identifiers.host = b"relay.example.net";
    server.should_close = !server_keeps_open;
    let (client_res, server_res) = login(&client, &server).await;
    let client_e = client_res.unwrap_err();
    assert!(is_binding_failure(&client_e), "{client_e:#}");
    let server_e = server_res.unwrap_err();
    assert!(is_binding_failure(&server_e), "{server_e:#}");
    assert_eq!(
      format!("{client_e:#}"),
      "[Client] Failed to get handshake_m2: this side bound the host \"komodo.example.com\": Decoded error message over Core-Periphery communication channel: [Server] Failed to read the first handshake message: this side bound the host \"relay.example.net\": decrypt error"
    );
    assert_eq!(
      format!("{server_e:#}"),
      "[Server] Failed to read the first handshake message: this side bound the host \"relay.example.net\": decrypt error | The other side answered: [Client] The handshake is bound to another connection: this side bound the host \"komodo.example.com\""
    );
  }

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

/// K-A-1: the server tells a client which tried no key from one whose
/// key it refused. A Periphery without an onboarding key leaves the
/// login Core offers it to onboard, again and again: Core doesn't
/// count that as a refused login.
#[tokio::test]
async fn a_client_which_tried_no_key_is_told_from_a_refused_one() {
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());
  let server = Side::new(&server_keys, client_keys.public.as_str());

  // It left before it read anything, or once it got the nonce.
  for reads_nonce in [false, true] {
    let (mut client_socket, mut server_socket) = socket_pair();
    let client = async move {
      if reads_nonce {
        client_socket.recv_login_nonce().await.unwrap();
      }
    };
    let (e, ()) =
      tokio::join!(server.server(&mut server_socket), client);
    let e = e.unwrap_err();
    assert!(tried_no_key(&e), "{e:#}");
  }

  // It sent something else than a handshake message.
  let (mut client_socket, mut server_socket) = socket_pair();
  client_socket
    .send_message(LoginMessage::Success)
    .await
    .unwrap();
  let e = server.server(&mut server_socket).await.unwrap_err();
  assert!(tried_no_key(&e), "{e:#}");

  // A key was tried, which the server refuses: the one of a client
  // from v2.4 on, or before.
  for before_2_4 in [false, true] {
    let client = Side::new(&other, server_keys.public.as_str())
      .before_2_4(before_2_4);
    let (_, e) = login(&client, &server).await;
    let e = e.unwrap_err();
    assert!(!tried_no_key(&e), "{e:#}");
  }

  // So was the key of a client which left after its first message.
  let (mut client_socket, mut server_socket) = socket_pair();
  let identifiers = server.identifiers;
  let client = async move {
    let nonce = client_socket.recv_login_nonce().await.unwrap();
    let m1 = HybridNoiseHandshake::new_initiator(
      client_keys.private.as_str(),
      &identifiers.hash(&nonce),
    )
    .unwrap()
    .next_message()
    .unwrap();
    client_socket
      .send_message(LoginMessage::Handshake(m1))
      .await
      .unwrap();
  };
  let (e, ()) =
    tokio::join!(server.server(&mut server_socket), client);
  let e = e.unwrap_err();
  assert!(!tried_no_key(&e), "{e:#}");
}

/// With a side before v2.4 the client is the one which can't read a
/// handshake bound to another host, as it was. The side from v2.4 on
/// still tells that from a refused key. As the client it names the
/// host it bound, for the server's log too. A client before v2.4
/// names none: the server's error holds what that version sends.
#[tokio::test]
async fn binding_failures_with_a_side_before_2_4_are_still_told() {
  let (client_keys, server_keys) = (generate(), generate());
  for client_before in [true, false] {
    let client = Side::new(&client_keys, server_keys.public.as_str())
      .before_2_4(client_before);
    let mut server =
      Side::new(&server_keys, client_keys.public.as_str())
        .before_2_4(!client_before);
    server.identifiers.host = b"relay.example.net";
    let (client_res, server_res) = login(&client, &server).await;
    let (client_e, server_e) =
      (client_res.unwrap_err(), server_res.unwrap_err());
    if client_before {
      assert!(is_binding_failure(&server_e), "{server_e:#}");
      assert_eq!(
        format!("{server_e:#}"),
        "[Server] Failed to get handshake_m3: Decoded error message over Core-Periphery communication channel: [Client] Failed to read handshake_m2: decrypt error"
      );
    } else {
      assert!(is_binding_failure(&client_e), "{client_e:#}");
      assert_eq!(
        format!("{client_e:#}"),
        "[Client] Failed to read handshake_m2, bound to the host \"komodo.example.com\": decrypt error"
      );
      // What the server before v2.4 got from it.
      assert!(
        format!("{server_e:#}")
          .contains("bound to the host \"komodo.example.com\""),
        "{server_e:#}"
      );
    }
  }
}

/// The nonce a server from v2.4 on sends ends with the mark, and is
/// random before it.
#[test]
fn the_nonce_is_random_up_to_the_mark() {
  let (a, b) = (nonce(), nonce());
  assert!(has_session_mark(&a));
  assert!(has_session_mark(&b));
  assert_ne!(a[..24], b[..24]);
  assert_eq!(a[24..], SESSION_MARK);
  assert!(!has_session_mark(&without_mark(a)));
  assert!(!has_session_mark(&[0; 32]));
}

/// From v2.4 on a login ends in a session on both sides. The
/// handshake crosses as it is, everything after it sealed, starting
/// with the outcome of the login, and the two halves of the
/// connection carry on in the same session.
#[tokio::test]
async fn a_login_ends_in_a_session() {
  let (mut client_socket, mut server_socket, wire) =
    relayed_login().await;
  for socket in [&client_socket, &server_socket] {
    assert!(socket.in_session());
    assert!(!socket.legacy());
  }

  let seen = wire.seen();
  let directions = seen.iter().map(|(to, _)| *to).collect::<Vec<_>>();
  assert_eq!(
    directions,
    [
      To::Client,
      To::Server,
      To::Client,
      To::Server,
      To::Client,
      To::Server,
      To::Client
    ]
  );
  let Some(LoginMessage::Nonce(nonce)) = plain_login(&seen[0].1)
  else {
    panic!("The nonce crosses as it is");
  };
  assert!(has_session_mark(&nonce));
  // The five handshake messages: with the ML-KEM key, with the
  // ML-KEM ciphertext, the client's key, and the proof of the
  // ML-DSA-65 key of each side (sealed by the handshake itself).
  for (message, len) in [
    (1, 1232),
    (2, 1184),
    (3, 64),
    (4, PROOF_LEN),
    (5, PROOF_LEN),
  ] {
    let Some(LoginMessage::Handshake(bytes)) =
      plain_login(&seen[message].1)
    else {
      panic!("Handshake message {message} crosses as it is");
    };
    assert_eq!(bytes.len(), len, "{message}");
  }
  // The outcome is the first message of the session.
  let success = plain(LoginMessage::Success);
  assert_eq!(seen[6].1.len(), success.len() + 16);
  assert_ne!(seen[6].1[..success.len()], success[..]);

  // What one side sends, the other receives, and nobody else: both
  // ways, and more than once.
  let key = "the-key-periphery-sends-after-an-onboarding-login";
  for _ in 0..3 {
    client_socket
      .send_message(public_key_message(key))
      .await
      .unwrap();
    assert_eq!(
      recv_public_key(&mut server_socket).await.unwrap(),
      key
    );
    server_socket
      .send_message(LoginMessage::Success)
      .await
      .unwrap();
    client_socket.recv_login_success().await.unwrap();
  }
  let seen = wire.seen();
  assert_eq!(seen.len(), 13);
  let sent = plain(public_key_message(key));
  for (_, bytes) in &seen[6..] {
    assert!(!contains(bytes, key.as_bytes()));
  }
  assert_eq!(seen[7].1.len(), sent.len() + 16);
  // The same message never crosses as the same bytes.
  assert_ne!(seen[7].1, seen[9].1);

  // The halves of the connection are in the same session, also for
  // a message of several parts.
  let (mut client_write, mut client_read) =
    client_socket.into_connection().unwrap();
  let (mut server_write, mut server_read) =
    server_socket.into_connection().unwrap();
  let long = "k".repeat(200_000);
  for key in [key, long.as_str()] {
    client_write
      .send(plain(public_key_message(key)).into())
      .await
      .unwrap();
    let TransportMessage::Login(message) =
      server_read.recv_message().await.unwrap()
    else {
      panic!("Expected the login message sent");
    };
    let LoginMessage::PublicKey(received) = message.decode().unwrap()
    else {
      panic!("Expected the public key sent");
    };
    assert_eq!(received.into_inner(), key);

    server_write
      .send(plain(LoginMessage::Success).into())
      .await
      .unwrap();
    let TransportMessage::Login(message) =
      client_read.recv_message().await.unwrap()
    else {
      panic!("Expected the login message sent");
    };
    assert!(matches!(
      message.decode().unwrap(),
      LoginMessage::Success
    ));
  }
  let seen = wire.seen();
  assert!(!contains(&seen[seen.len() - 2].1, long.as_bytes()));
}

/// The reason for the session: whoever passes the login on between
/// the two sides (the TLS underneath only keeps out who it
/// verifies) is outside of what follows. It reads nothing, and
/// whatever it does to the messages other than passing each on
/// once, in order, ends the connection. Before v2.4 it was in the
/// connection from there on, see
/// [sides_before_2_4_log_in_without_a_session].
#[tokio::test]
async fn passing_a_login_on_gives_nothing_of_the_connection() {
  let key = "a-message-of-the-connection";
  let sent = Bytes::from(plain(public_key_message(key)));
  let refused = |e: anyhow::Error| {
    assert!(format!("{e:#}").contains(NOT_OF_THE_SESSION), "{e:#}");
  };

  // A message of its own, as the connection took it before v2.4.
  let (mut client, mut server, wire) = relayed_login().await;
  wire.to_server.send(sent.clone()).unwrap();
  refused(recv_public_key(&mut server).await.unwrap_err());
  // The connection is over: what the client sends is refused too.
  client.send_message(public_key_message(key)).await.unwrap();
  assert!(recv_public_key(&mut server).await.is_err());
  // The same towards the client.
  wire
    .to_client
    .send(plain(LoginMessage::Success).into())
    .unwrap();
  refused(client.recv_login_success().await.unwrap_err());

  // A message of the session, once more.
  let (mut client, mut server, wire) = relayed_login().await;
  client.send_message(public_key_message(key)).await.unwrap();
  assert_eq!(recv_public_key(&mut server).await.unwrap(), key);
  let (_, sealed) = wire.seen().pop().unwrap();
  wire.to_server.send(sealed).unwrap();
  refused(recv_public_key(&mut server).await.unwrap_err());

  // A message of the session, changed: in any one bit.
  for bit in [0, 7, 100, 8 * (sent.len() + 16) - 1] {
    let (mut client, mut server, wire) = relayed_login().await;
    let before = wire.seen().len();
    wire.hold();
    client.send_message(public_key_message(key)).await.unwrap();
    let (_, sealed) =
      wire.seen_at_least(before + 1).await.pop().unwrap();
    let mut changed = sealed.to_vec();
    changed[bit / 8] ^= 1 << (bit % 8);
    wire.to_server.send(changed.into()).unwrap();
    refused(recv_public_key(&mut server).await.unwrap_err());
    // ... and not taken as it was afterwards.
    wire.to_server.send(sealed).unwrap();
    assert!(recv_public_key(&mut server).await.is_err());
  }

  // A message of the session, cut short or with more behind it.
  for cut in [true, false] {
    let (mut client, mut server, wire) = relayed_login().await;
    let before = wire.seen().len();
    wire.hold();
    client.send_message(public_key_message(key)).await.unwrap();
    let (_, sealed) =
      wire.seen_at_least(before + 1).await.pop().unwrap();
    let mut changed = sealed.to_vec();
    if cut {
      changed.pop();
    } else {
      changed.push(0);
    }
    wire.to_server.send(changed.into()).unwrap();
    refused(recv_public_key(&mut server).await.unwrap_err());
  }

  // A message of the session left out: the one after it is refused.
  let (mut client, mut server, wire) = relayed_login().await;
  let before = wire.seen().len();
  wire.hold();
  client.send_message(public_key_message(key)).await.unwrap();
  client.send_message(public_key_message(key)).await.unwrap();
  let (_, second) =
    wire.seen_at_least(before + 2).await.pop().unwrap();
  wire.to_server.send(second).unwrap();
  refused(recv_public_key(&mut server).await.unwrap_err());

  // A message of the session, back to the side which sent it.
  let (mut client, mut server, wire) = relayed_login().await;
  server.send_message(LoginMessage::Success).await.unwrap();
  client.recv_login_success().await.unwrap();
  let (to, sealed) = wire.seen().pop().unwrap();
  assert_eq!(to, To::Client);
  wire.to_server.send(sealed).unwrap();
  refused(server.recv_login_success().await.unwrap_err());

  // The same holds for the halves of the connection.
  let (client, server, wire) = relayed_login().await;
  let (mut client_write, _client_read) =
    client.into_connection().unwrap();
  let (_server_write, mut server_read) =
    server.into_connection().unwrap();
  client_write.send(sent.clone()).await.unwrap();
  assert!(matches!(
    server_read.recv_message().await.unwrap(),
    TransportMessage::Login(_)
  ));
  wire.to_server.send(sent.clone()).unwrap();
  refused(server_read.recv_message().await.unwrap_err());
  client_write.send(sent).await.unwrap();
  assert!(server_read.recv_message().await.is_err());
}

/// A side from v2.4 on logs in with a side before v2.4, both ways,
/// with the handshake that version does. Keys are checked as ever.
/// The connection has no session, which the socket tells: whoever
/// passed the login on can add to it, as before v2.4.
#[tokio::test]
async fn sides_before_2_4_log_in_without_a_session() {
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());
  let (client_public, server_public, other_public) = (
    client_keys.public.as_str(),
    server_keys.public.as_str(),
    other.public.as_str(),
  );
  for (client_before, server_before) in [(true, false), (false, true)]
  {
    let case = format!("{client_before} {server_before}");
    let client = Side::new(&client_keys, server_public)
      .before_2_4(client_before);
    let server = Side::new(&server_keys, client_public)
      .before_2_4(server_before);
    let (mut client_socket, mut server_socket, wire) = relayed();
    let (client_res, server_res) = logins_on(
      &client,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    assert_eq!(client_res.unwrap(), server_public, "{case}");
    assert_eq!(server_res.unwrap(), client_public, "{case}");
    for socket in [&client_socket, &server_socket] {
      assert!(!socket.in_session(), "{case}");
      assert!(socket.legacy(), "{case}");
    }

    // The login as before v2.4: the first handshake message is the
    // key alone, and the outcome crosses as it is.
    let seen = wire.seen();
    assert_eq!(seen.len(), 5, "{case}");
    let Some(LoginMessage::Nonce(nonce)) = plain_login(&seen[0].1)
    else {
      panic!("The nonce crosses as it is");
    };
    assert_eq!(has_session_mark(&nonce), !server_before, "{case}");
    for (message, len) in [(1, 32), (2, 96), (3, 64)] {
      let Some(LoginMessage::Handshake(bytes)) =
        plain_login(&seen[message].1)
      else {
        panic!("Handshake message {message} crosses as it is");
      };
      assert_eq!(bytes.len(), len, "{case} {message}");
    }
    assert_eq!(seen[4].1, plain(LoginMessage::Success), "{case}");

    // The connection as before v2.4: a message crosses as it is,
    // and one which whoever is in between sends is taken.
    let key = "a-message-of-the-connection";
    client_socket
      .send_message(public_key_message(key))
      .await
      .unwrap();
    assert_eq!(
      recv_public_key(&mut server_socket).await.unwrap(),
      key
    );
    assert_eq!(
      wire.seen().pop().unwrap().1,
      plain(public_key_message(key)),
      "{case}"
    );
    wire
      .to_server
      .send(plain(public_key_message("of-the-one-between")).into())
      .unwrap();
    assert_eq!(
      recv_public_key(&mut server_socket).await.unwrap(),
      "of-the-one-between",
      "{case}"
    );
    let (mut client_write, _client_read) =
      client_socket.into_connection().unwrap();
    let (_server_write, mut server_read) =
      server_socket.into_connection().unwrap();
    client_write
      .send(plain(public_key_message(key)).into())
      .await
      .unwrap();
    assert!(matches!(
      server_read.recv_message().await.unwrap(),
      TransportMessage::Login(_)
    ));
    assert_eq!(
      wire.seen().pop().unwrap().1,
      plain(public_key_message(key)),
      "{case}"
    );

    // A key refused, on either side: no login.
    for (client_expects, server_expects) in
      [(server_public, other_public), (other_public, client_public)]
    {
      let client = Side::new(&client_keys, client_expects)
        .before_2_4(client_before);
      let server = Side::new(&server_keys, server_expects)
        .before_2_4(server_before);
      let (mut client_socket, mut server_socket) = socket_pair();
      let (client_res, server_res) = logins_on(
        &client,
        &mut client_socket,
        &server,
        &mut server_socket,
      )
      .await;
      assert!(client_res.is_err(), "{case}");
      assert!(server_res.is_err(), "{case}");
      for socket in [client_socket, server_socket] {
        assert!(!socket.legacy(), "{case}");
        assert!(socket.into_connection().is_err(), "{case}");
      }
    }
  }
}

/// Two sides from v2.4 on never log in with the handshake of a
/// version before, whatever the one between them does to make each
/// take the other for such a version: no login, and no connection.
#[tokio::test(start_paused = true)]
async fn sides_from_2_4_on_log_in_with_a_session_or_not_at_all() {
  let (client_keys, server_keys, between_keys) =
    (generate(), generate(), generate());

  // The handshake messages of a version before v2.4, from the one
  // in between.
  #[allow(deprecated)]
  let old_first_message = {
    let mut handshake =
      mogh_pki::mutual::MutualNoiseHandshake::new_initiator(
        between_keys.private.as_str(),
        b"",
      )
      .unwrap();
    Bytes::from(plain(LoginMessage::Handshake(
      handshake.next_message().unwrap(),
    )))
  };
  assert_eq!(
    old_first_message.len(),
    plain(LoginMessage::Handshake(vec![0; 32])).len()
  );

  type Alter = Box<dyn FnMut(To, Bytes) -> Option<Bytes> + Send>;
  let no_mark = |bytes: &Bytes| {
    let Some(LoginMessage::Nonce(nonce)) = plain_login(bytes) else {
      panic!("Expected the nonce");
    };
    Bytes::from(plain(LoginMessage::Nonce(without_mark(nonce))))
  };
  let attempts: Vec<(&str, Alter)> = vec![
    // The nonce without its mark: the client takes the server for
    // a version before v2.4, and does that handshake, which the
    // server answers. The two bind different nonces.
    ("no mark", {
      let mut count = 0;
      Box::new(move |_, bytes| {
        count += 1;
        Some(if count == 1 { no_mark(&bytes) } else { bytes })
      })
    }),
    // The nonce without its mark, where only the mark differs
    // (the rest of the nonce as the server sent it).
    ("mark cleared", {
      let mut count = 0;
      Box::new(move |_, bytes| {
        count += 1;
        if count != 1 {
          return Some(bytes);
        }
        let Some(LoginMessage::Nonce(mut nonce)) =
          plain_login(&bytes)
        else {
          panic!("Expected the nonce");
        };
        nonce[24..].fill(0);
        Some(plain(LoginMessage::Nonce(nonce)).into())
      })
    }),
    // The first handshake message of a version before v2.4 in
    // place of the client's: the server takes the client for such
    // a version, and answers with that handshake, which the client
    // can't read.
    ("old first message", {
      let old_first_message = old_first_message.clone();
      let mut count = 0;
      Box::new(move |_, bytes| {
        count += 1;
        Some(if count == 2 {
          old_first_message.clone()
        } else {
          bytes
        })
      })
    }),
    // Both, with the answer of the server kept from the client.
    ("both", {
      let old_first_message = old_first_message.clone();
      let mut count = 0;
      Box::new(move |_, bytes| {
        count += 1;
        match count {
          1 => Some(no_mark(&bytes)),
          2 => Some(old_first_message.clone()),
          _ => None,
        }
      })
    }),
  ];

  for (attempt, alter) in attempts {
    let client = Side::new(&client_keys, server_keys.public.as_str());
    let server = Side::new(&server_keys, client_keys.public.as_str());
    let (mut client_socket, mut server_socket, _wire) =
      intercepted(alter);
    let (client_res, server_res) = logins_on(
      &client,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    assert!(client_res.is_err(), "{attempt}");
    assert!(server_res.is_err(), "{attempt}");
    // The server never got to check a key.
    assert_eq!(server.asked.load(Ordering::SeqCst), 0, "{attempt}");
    for socket in [client_socket, server_socket] {
      assert!(!socket.legacy(), "{attempt}");
      assert!(!socket.in_session(), "{attempt}");
      assert!(socket.into_connection().is_err(), "{attempt}");
    }
  }
}

/// A server which refused a login and keeps the socket open (Core,
/// for a Server whose Periphery may hold an onboarding key) leaves
/// it ready for the next login: the client's answer to the refusal
/// is off the socket. From v2.4 on the next login runs inside the
/// session of the refused one, and ends in its own. With a client
/// before v2.4, as it was.
#[tokio::test]
async fn a_refused_login_leaves_the_socket_ready_for_the_next() {
  let (client_keys, onboarding_keys, server_keys) =
    (generate(), generate(), generate());
  let server_public = server_keys.public.as_str();
  let onboarding_public = onboarding_keys.public.as_str();

  for client_before in [false, true] {
    // The server accepts the onboarding key alone.
    let server =
      Side::new(&server_keys, onboarding_public).keeps_open();
    let client = Side::new(&client_keys, server_public)
      .before_2_4(client_before)
      .keeps_open();
    let (mut client_socket, mut server_socket, wire) = relayed();
    let (client_res, server_res) = logins_on(
      &client,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    let e = client_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    let e = server_res.unwrap_err();
    assert!(format!("{e:#}").contains("is invalid"), "{e:#}");
    // The handshake of the refused login finished.
    for socket in [&client_socket, &server_socket] {
      assert_eq!(socket.in_session(), !client_before);
      assert!(!socket.legacy());
    }
    // Nonce, the handshake messages (three before v2.4, five from
    // then on), the refusal and its answer.
    let handshake = if client_before { 3 } else { 5 };
    let first = wire.seen();
    assert_eq!(first.len(), handshake + 3);

    let onboarding = Side::new(&onboarding_keys, server_public)
      .before_2_4(client_before);
    let (client_res, server_res) = logins_on(
      &onboarding,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    if client_before {
      assert_eq!(client_res.unwrap(), server_public);
      assert_eq!(server_res.unwrap(), onboarding_public);
    } else {
      assert_eq!(client_res.unwrap(), proved(&server_keys));
      assert_eq!(server_res.unwrap(), proved(&onboarding_keys));
    }
    for socket in [&client_socket, &server_socket] {
      assert_eq!(socket.in_session(), !client_before);
      assert_eq!(socket.legacy(), client_before);
    }
    // Then the nonce, the handshake messages and the outcome of the
    // next login.
    let seen = wire.seen();
    let next = first.len();
    assert_eq!(seen.len(), next + handshake + 2);
    let nonce = plain(LoginMessage::Nonce([0; 32])).len();
    if client_before {
      assert_eq!(seen[next].1.len(), nonce);
    } else {
      // The next login crossed inside the session of the first.
      assert_eq!(seen[next].1.len(), nonce + 16);
      for (_, bytes) in &seen[next..] {
        assert!(!matches!(
          plain_login(bytes),
          Some(LoginMessage::Nonce(_) | LoginMessage::Handshake(_))
        ));
      }
    }

    // What follows the onboarding login: Periphery's key, and the
    // outcome of storing it.
    client_socket
      .send_message(public_key_message("periphery-key"))
      .await
      .unwrap();
    assert_eq!(
      recv_public_key(&mut server_socket).await.unwrap(),
      "periphery-key"
    );
    server_socket
      .send_message(LoginMessage::Success)
      .await
      .unwrap();
    client_socket.recv_login_success().await.unwrap();
    let seen = wire.seen();
    assert_eq!(
      contains(&seen[11].1, b"periphery-key"),
      client_before
    );
  }
}

/// The handshake of a version before v2.4 is refused on a socket
/// with a session, by either side: whoever does it there did the
/// handshake of v2.4 on the socket before, so is no such version.
#[tokio::test]
async fn the_old_handshake_is_refused_inside_a_session() {
  let (first_keys, accepted_keys, server_keys) =
    (generate(), generate(), generate());
  let server_public = server_keys.public.as_str();
  let accepted_public = accepted_keys.public.as_str();

  for old_client in [true, false] {
    // A login whose handshake finishes, with a key the server
    // refuses: both sides are left in its session.
    let (mut client_socket, mut server_socket) = socket_pair();
    let (client_res, server_res) = logins_on(
      &Side::new(&first_keys, server_public).keeps_open(),
      &mut client_socket,
      &Side::new(&server_keys, accepted_public).keeps_open(),
      &mut server_socket,
    )
    .await;
    client_res.unwrap_err();
    server_res.unwrap_err();
    assert!(client_socket.in_session(), "{old_client}");
    assert!(server_socket.in_session(), "{old_client}");

    // The next login on the socket, with a key the server accepts,
    // and one side doing the handshake of a version before v2.4.
    let client =
      Side::new(&accepted_keys, server_public).before_2_4(old_client);
    let server = Side::new(&server_keys, accepted_public)
      .before_2_4(!old_client);
    let (client_res, server_res) = logins_on(
      &client,
      &mut client_socket,
      &server,
      &mut server_socket,
    )
    .await;
    let (client_e, server_e) =
      (client_res.unwrap_err(), server_res.unwrap_err());
    // The side from v2.4 on refuses, before it looks at a key.
    let (refusing, e) = if old_client {
      (&server, server_e)
    } else {
      (&client, client_e)
    };
    assert!(
      format!("{e:#}")
        .contains("inside the session of a handshake from v2.4 on"),
      "{e:#}"
    );
    assert_eq!(
      refusing.asked.load(Ordering::SeqCst),
      0,
      "{old_client}"
    );
    for socket in [client_socket, server_socket] {
      assert!(!socket.legacy(), "{old_client}");
      assert!(socket.into_connection().is_err(), "{old_client}");
    }
  }
}

/// What that refusal is for. Whoever logged in first on a socket
/// which stays open, with a key which was refused, is in a session
/// with the server, and could pass the old handshake of a side
/// before v2.4 on inside it. The key of that side would be
/// accepted, and the one in between would stay in a connection
/// which counts as one with a session: what an onboarding sends
/// after its login (the key Core stores for the Server) would be
/// its own to write.
#[tokio::test]
async fn nobody_passes_an_old_handshake_on_inside_its_session() {
  let (between_keys, onboarding_keys, server_keys) =
    (generate(), generate(), generate());
  let server_public = server_keys.public.as_str();
  let onboarding_public = onboarding_keys.public.as_str();

  // The one in between logs in with a key of its own, which the
  // server refuses, keeping the socket open: the two are in a
  // session.
  let (mut between, mut server_socket) = socket_pair();
  let (between_res, server_res) = logins_on(
    &Side::new(&between_keys, server_public).keeps_open(),
    &mut between,
    &Side::new(&server_keys, onboarding_public).keeps_open(),
    &mut server_socket,
  )
  .await;
  between_res.unwrap_err();
  server_res.unwrap_err();
  assert!(between.in_session());
  assert!(server_socket.in_session());

  // A side before v2.4 which holds the key the server accepts logs
  // in with the one in between, which passes every message on:
  // inside its session towards the server, as it is towards that
  // side.
  let (mut old_socket, mut between_to_old) = socket_pair();
  let old =
    Side::new(&onboarding_keys, server_public).before_2_4(true);
  let server = Side::new(&server_keys, onboarding_public);
  let passing_on = async {
    loop {
      tokio::select! {
        message = between.recv_message() => match message {
          Ok(message) => {
            let _ = between_to_old.send_message(message).await;
          }
          Err(_) => tokio::task::yield_now().await,
        },
        message = between_to_old.recv_message() => match message {
          Ok(message) => {
            let _ = between.send_message(message).await;
          }
          Err(_) => tokio::task::yield_now().await,
        },
      }
    }
  };
  let logins = async {
    tokio::join!(
      old.client(&mut old_socket),
      server.server(&mut server_socket)
    )
  };
  let (old_res, server_res) =
    tokio::time::timeout(Duration::from_secs(10), async {
      tokio::select! {
        res = logins => res,
        () = passing_on => unreachable!(),
      }
    })
    .await
    .expect("a login flow hung");

  // The server refuses the handshake, and never looks at the key.
  let e = server_res.unwrap_err();
  assert!(
    format!("{e:#}")
      .contains("inside the session of a handshake from v2.4 on"),
    "{e:#}"
  );
  assert_eq!(server.asked.load(Ordering::SeqCst), 0);
  old_res.unwrap_err();
  assert!(!server_socket.legacy());
  assert!(server_socket.into_connection().is_err());
}

const NO_LOGIN: &str =
  "No login succeeded on the socket: it carries no connection";

/// A socket carries a connection once a login succeeded on it, and
/// not before: not without a login, and not over the session of a
/// handshake whose key was refused.
#[tokio::test]
async fn no_connection_without_a_login_which_succeeded() {
  let (client_socket, server_socket) = socket_pair();
  for socket in [client_socket, server_socket] {
    assert!(!socket.in_session());
    assert!(!socket.legacy());
    let e = socket.into_connection().map(|_| ()).unwrap_err();
    assert_eq!(e.to_string(), NO_LOGIN);
  }

  // The handshake finishes, and one side refuses the key of the
  // other: the server the client's, then the client the server's
  // (which ends the handshake before the session).
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());
  for (client_expects, server_expects, in_session) in [
    (server_keys.public.as_str(), other.public.as_str(), true),
    (other.public.as_str(), client_keys.public.as_str(), false),
  ] {
    for keeps_open in [false, true] {
      let mut client = Side::new(&client_keys, client_expects);
      let mut server = Side::new(&server_keys, server_expects);
      client.should_close = !keeps_open;
      server.should_close = !keeps_open;
      let (mut client_socket, mut server_socket) = socket_pair();
      let (client_res, server_res) = logins_on(
        &client,
        &mut client_socket,
        &server,
        &mut server_socket,
      )
      .await;
      client_res.unwrap_err();
      server_res.unwrap_err();
      for socket in [client_socket, server_socket] {
        assert_eq!(socket.in_session(), in_session);
        assert!(!socket.legacy());
        let e = socket.into_connection().map(|_| ()).unwrap_err();
        assert_eq!(e.to_string(), NO_LOGIN);
      }
    }
  }
}

/// Reads a handshake message of the server and gives the client's
/// next one.
type NextHandshakeMessage = Box<dyn FnMut(&[u8]) -> Vec<u8>>;

/// A login which succeeded is one whose outcome the server sent: a
/// client which is gone by then leaves a socket which carries no
/// connection, whichever handshake it did.
#[tokio::test]
#[allow(deprecated)]
async fn no_connection_when_the_outcome_was_not_sent() {
  let (client_keys, server_keys) = (generate(), generate());
  for client_before in [false, true] {
    let server = Side::new(&server_keys, client_keys.public.as_str());
    let identifiers = server.identifiers;
    let (mut client_socket, mut server_socket) = socket_pair();
    // The client's part of the login up to its last handshake
    // message, and no further.
    let client = async {
      let nonce = client_socket.recv_login_nonce().await.unwrap();
      let prologue = identifiers.hash(&nonce);
      let private_key = client_keys.private.as_str();
      // The messages the client answers one of the server with:
      // one before v2.4, two from then on.
      let (m1, mut next, answers): (
        Vec<u8>,
        NextHandshakeMessage,
        usize,
      ) = if client_before {
        let mut handshake =
          mogh_pki::mutual::MutualNoiseHandshake::new_initiator(
            private_key,
            &prologue,
          )
          .unwrap();
        (
          handshake.next_message().unwrap(),
          Box::new(move |received| {
            handshake.read_message(received).unwrap();
            handshake.next_message().unwrap()
          }),
          1,
        )
      } else {
        let mut handshake =
          HybridNoiseHandshake::new_initiator(private_key, &prologue)
            .unwrap();
        (
          handshake.next_message().unwrap(),
          Box::new(move |received| {
            handshake.read_message(received).unwrap();
            handshake.next_message().unwrap()
          }),
          2,
        )
      };
      client_socket
        .send_message(LoginMessage::Handshake(m1))
        .await
        .unwrap();
      for _ in 0..answers {
        let received =
          client_socket.recv_login_handshake_bytes().await.unwrap();
        client_socket
          .send_message(LoginMessage::Handshake(next(&received)))
          .await
          .unwrap();
      }
      drop(client_socket);
    };
    let ((), server_res) =
      tokio::join!(client, server.server(&mut server_socket));
    let e = server_res.unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      "[Server] Failed to send login successful to client: Peer is gone",
      "{client_before}"
    );
    // The key was accepted, and still: no connection.
    assert_eq!(server.asked.load(Ordering::SeqCst), 1);
    assert_eq!(server_socket.in_session(), !client_before);
    assert!(!server_socket.legacy(), "{client_before}");
    let e = server_socket.into_connection().map(|_| ()).unwrap_err();
    assert_eq!(
      e.to_string(),
      "No login succeeded on the socket: it carries no connection"
    );
  }
}

/// The refusal of a server's last check
/// ([ServerLoginFlow::login_admitting]).
#[derive(Debug)]
struct Busy;

impl std::fmt::Display for Busy {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str("Connection for web-1 is already active")
  }
}

impl std::error::Error for Busy {}

/// O-K-13: the server's last check on a client whose key it accepted
/// (`admit`). Its refusal reaches the client as the login error, in
/// place of the outcome, also a client before v2.4: the socket
/// carries no connection, and the server has the refusal as it was
/// given.
/// What it admits with comes with the validation result. A client
/// whose key is refused gets that refusal, and the check doesn't
/// run: nobody without an accepted key learns what it would say.
#[tokio::test]
async fn the_last_check_refuses_a_client_with_an_accepted_key_only() {
  let (client_keys, server_keys, other) =
    (generate(), generate(), generate());
  for client_before in [false, true] {
    for (keys, refuses) in
      [(&client_keys, true), (&client_keys, false), (&other, true)]
    {
      let accepted = keys.public == client_keys.public;
      let client = Side::new(keys, server_keys.public.as_str())
        .before_2_4(client_before);
      let server =
        Side::new(&server_keys, client_keys.public.as_str());
      let checked = AtomicUsize::new(0);
      let (mut client_socket, mut server_socket) = socket_pair();
      let (client_res, server_res) =
        tokio::time::timeout(Duration::from_secs(10), async {
          tokio::join!(
            client.client(&mut client_socket),
            ServerLoginFlow::login_admitting(
              server.args(&mut server_socket),
              |proved: &String| {
                checked.fetch_add(1, Ordering::SeqCst);
                let proved = proved.clone();
                async move {
                  if refuses {
                    Err(anyhow::Error::new(Busy))
                  } else {
                    Ok(proved)
                  }
                }
              },
            )
          )
        })
        .await
        .expect("a login flow hung");
      let case = format!("{client_before} {accepted} {refuses}");
      assert_eq!(
        checked.load(Ordering::SeqCst),
        usize::from(accepted),
        "{case}"
      );
      match (accepted, refuses) {
        (true, false) => {
          let (proved, admitted) = server_res.unwrap();
          assert_eq!(proved, admitted, "{case}");
          client_res.unwrap();
          server_socket.into_connection().unwrap();
        }
        (true, true) => {
          let e = server_res.unwrap_err();
          assert!(e.is::<Busy>(), "{case}: {e:#}");
          let e = format!("{:#}", client_res.unwrap_err());
          assert!(
            e.starts_with(
              "[Client] Failed to receive Login Success message"
            ) && e
              .ends_with("Connection for web-1 is already active"),
            "{case}: {e}"
          );
          let e = server_socket.into_connection().map(|_| ());
          assert_eq!(e.unwrap_err().to_string(), NO_LOGIN, "{case}");
        }
        (false, _) => {
          let e = format!("{:#}", server_res.unwrap_err());
          assert!(e.ends_with("is invalid"), "{case}: {e}");
          let e = format!("{:#}", client_res.unwrap_err());
          assert!(e.ends_with("is invalid"), "{case}: {e}");
        }
      }
    }
  }
}

/// A message above the limit of a login is refused as it arrives,
/// before it is opened or read, on a socket with a session or
/// without: whoever sends it didn't log in, and a login error is
/// answered with one which holds its text.
#[tokio::test]
async fn a_login_message_above_the_limit_is_refused() {
  let handshake = |len: usize| LoginMessage::Handshake(vec![7; len]);
  let framing = plain(handshake(0)).len();

  // The limit is on the message as it arrives: sealed, with a tag
  // for each part of it.
  for in_session in [false, true] {
    let (mut client_socket, mut server_socket) = if in_session {
      let (client, server, _) = relayed_login().await;
      (client, server)
    } else {
      socket_pair()
    };
    let (largest, next_arrives_as) = if in_session {
      (65519, mogh_pki::mutual::sealed_len(65520))
    } else {
      (MAX_LOGIN_MESSAGE_SIZE, MAX_LOGIN_MESSAGE_SIZE + 1)
    };
    let largest = largest - framing;
    client_socket
      .send_message(handshake(largest))
      .await
      .unwrap();
    assert_eq!(
      server_socket
        .recv_login_handshake_bytes()
        .await
        .unwrap()
        .len(),
      largest,
      "{in_session}"
    );
    client_socket
      .send_message(handshake(largest + 1))
      .await
      .unwrap();
    let e = server_socket
      .recv_login_handshake_bytes()
      .await
      .unwrap_err();
    assert_eq!(
      e.to_string(),
      format!(
        "Received a message of {next_arrives_as} bytes before the connection, where none is larger than 65536 bytes"
      ),
      "{in_session}"
    );
  }

  // A login error of 1 MiB in place of the first handshake message:
  // the server answers with a few bytes, and keeps none of it.
  let (client_keys, server_keys) = (generate(), generate());
  let server = Side::new(&server_keys, client_keys.public.as_str());
  let (mut client_socket, mut server_socket, wire) = relayed();
  let client = async {
    client_socket.recv_login_nonce().await.unwrap();
    client_socket
      .send_login_error(&anyhow!("{}", "e".repeat(1 << 20)))
      .await
      .unwrap();
    client_socket.recv_login_success().await.unwrap_err()
  };
  let (answer, server_res) =
    tokio::join!(client, server.server(&mut server_socket));
  for e in [answer, server_res.unwrap_err()] {
    let e = format!("{e:#}");
    assert!(e.contains("where none is larger than"), "{e}");
    assert!(e.len() < 1024, "{}", e.len());
  }
  let seen = wire.seen();
  assert_eq!(seen.len(), 3);
  assert!(seen[1].1.len() > 1 << 20);
  assert!(seen[2].1.len() < 1024);
}

/// The text which decoding a login error puts in front of it.
const DECODED: &str =
  "Decoded error message over Core-Periphery communication channel: ";

/// What a side reads of a login error with `text`, sent in place of
/// a login message.
async fn read_login_error(text: &str) -> anyhow::Error {
  let (mut sender, mut receiver) = socket_pair();
  sender.send_login_error(&anyhow!("{text}")).await.unwrap();
  receiver.recv_login_success().await.unwrap_err()
}

/// The text of an error from reading a login message is bounded
/// where it is read: the login error the other side sent goes into
/// this side's error, its log and its answer. Control characters
/// are written out, so the text stays on its line of the log.
#[tokio::test]
async fn the_text_of_a_login_error_is_bounded() {
  let (client_keys, server_keys) = (generate(), generate());
  // An error as a login sends it arrives as it is, chain and all.
  let (mut client_socket, mut server_socket) = socket_pair();
  let sent = anyhow!("decrypt error")
    .context("[Client] Failed to read handshake_m2");
  client_socket.send_login_error(&sent).await.unwrap();
  let e = server_socket.recv_login_success().await.unwrap_err();
  assert_eq!(
    format!("{e:#}"),
    format!(
      "{DECODED}[Client] Failed to read handshake_m2: decrypt error"
    )
  );
  assert_eq!(e.chain().len(), 3);
  // Up to the limit, and not a byte further.
  let fits = "e".repeat(MAX_LOGIN_ERROR_TEXT - DECODED.len());
  let e = read_login_error(&fits).await;
  assert_eq!(format!("{e:#}"), format!("{DECODED}{fits}"));
  assert_eq!(e.chain().len(), 2);
  let e = read_login_error(&format!("{fits}e")).await;
  assert_eq!(
    format!("{e:#}"),
    format!(
      "{DECODED}{fits} [cut after {MAX_LOGIN_ERROR_TEXT} of {} bytes]",
      MAX_LOGIN_ERROR_TEXT + 1
    )
  );
  assert_eq!(e.chain().len(), 1);

  // The longest text the limit of a login message lets through, in
  // place of the first handshake message. The server's error, and
  // what it sends back.
  let refused_with = async |text: String| {
    let server = Side::new(&server_keys, client_keys.public.as_str());
    let (mut client_socket, mut server_socket, wire) = relayed();
    let client = async {
      client_socket.recv_login_nonce().await.unwrap();
      client_socket
        .send_login_error(&anyhow!("{text}"))
        .await
        .unwrap();
      client_socket.recv_login_success().await.unwrap_err()
    };
    let (answer, server_res) =
      tokio::join!(client, server.server(&mut server_socket));
    let seen = wire.seen();
    assert_eq!(seen.len(), 3);
    assert!(seen[1].1.len() > 60_000);
    (
      format!("{:#}", server_res.unwrap_err()),
      seen[2].1.len(),
      format!("{answer:#}"),
    )
  };
  const M1: &str = "[Server] Failed to get handshake_m1: ";
  // Line breaks, then letters.
  let long =
    format!("first line\nsecond line\r\n{}", "e".repeat(60_000));
  let (e, sent_back, answer) = refused_with(long.clone()).await;
  assert!(
    e.starts_with(&format!(
      "{M1}{DECODED}first line\\nsecond line\\r\\neee"
    )),
    "{}",
    &e[..200]
  );
  // The three line breaks take two bytes each where they are
  // written out, and the lengths are the ones of the text as read.
  let note = format!(
    "eee [cut after {} of {} bytes]",
    MAX_LOGIN_ERROR_TEXT - 3,
    DECODED.len() + long.len()
  );
  assert!(e.ends_with(&note), "{}", &e[e.len() - 60..]);
  assert!(!e.chars().any(char::is_control));
  assert_eq!(
    e.len(),
    M1.len() + MAX_LOGIN_ERROR_TEXT + note.len() - 3
  );
  assert!(sent_back < MAX_LOGIN_ERROR_TEXT + 200, "{sent_back}");
  assert!(answer.len() < MAX_LOGIN_ERROR_TEXT + 300);
  // Quotes and backslashes stay as they are in the text, and take
  // two bytes each in what is sent back.
  for c in ["\"", "\\"] {
    let (e, sent_back, answer) = refused_with(c.repeat(60_000)).await;
    assert!(e.len() < MAX_LOGIN_ERROR_TEXT + 100, "{}", e.len());
    assert!(
      sent_back < 2 * MAX_LOGIN_ERROR_TEXT + 200,
      "{sent_back}"
    );
    assert!(answer.len() < MAX_LOGIN_ERROR_TEXT + 400);
  }

  // Control characters alone: each written out, cut all the same.
  // A text which fits as it is read is cut by what is written.
  for read in [10_000, 1_000] {
    let e = read_login_error(&"\u{1}".repeat(read)).await;
    let e = format!("{e:#}");
    assert!(e.contains("\\u{1}\\u{1}"), "{}", &e[..120]);
    assert!(!e.chars().any(char::is_control));
    let kept = (MAX_LOGIN_ERROR_TEXT - DECODED.len()) / 5;
    assert!(
      e.ends_with(&format!(
        "\\u{{1}} [cut after {} of {} bytes]",
        DECODED.len() + kept,
        DECODED.len() + read
      )),
      "{}",
      &e[e.len() - 60..]
    );
  }
  // What breaks or turns the line where it is shown, too.
  let e =
    read_login_error("a\u{2028}b\u{202e}c\u{2066}d\u{85}e").await;
  assert_eq!(
    format!("{e:#}"),
    format!(
      "{DECODED}a\\u{{2028}}b\\u{{202e}}c\\u{{2066}}d\\u{{85}}e"
    )
  );
  // Characters of more than one byte: cut between two of them.
  for (c, lead) in [("é", ""), ("é", "x"), ("€", "xx"), ("🦎", "x")]
  {
    let text = format!("{lead}{}", c.repeat(1_000));
    let e = format!("{:#}", read_login_error(&text).await);
    let (kept, note) = e.split_once(" [cut after ").unwrap();
    assert!(kept.len() <= MAX_LOGIN_ERROR_TEXT);
    assert!(kept.len() > MAX_LOGIN_ERROR_TEXT - c.len());
    assert!(format!("{DECODED}{text}").starts_with(kept));
    assert_eq!(
      note,
      format!(
        "{} of {} bytes]",
        kept.len(),
        DECODED.len() + text.len()
      )
    );
  }
}

/// The host the server names in its login error is the one a
/// header of the request holds, of whoever sent it: bounded by the
/// size a host header may have.
#[tokio::test]
async fn the_host_named_in_a_login_error_is_bounded() {
  let (client_keys, server_keys) = (generate(), generate());
  // Quotes take the most room where the host is named.
  let host = "\"".repeat(MAX_HOST_HEADER_LEN);
  let mut headers = HeaderMap::new();
  headers.insert("host", host.parse().unwrap());
  headers.insert("x-forwarded-host", host.parse().unwrap());
  headers.insert(
    "sec-websocket-key",
    "dGhlIHNhbXBsZSBub25jZQ==".parse().unwrap(),
  );
  let identifiers =
    HeaderConnectionIdentifiers::extract(&mut headers, true, false)
      .unwrap();
  assert_eq!(identifiers.host(), host);
  let mut server =
    Side::new(&server_keys, client_keys.public.as_str());
  server.identifiers = identifiers.build(b"server=web-1");
  // A first handshake message the server can't read: its error
  // names the host it bound.
  let (mut client_socket, mut server_socket, wire) = relayed();
  let client = async {
    client_socket.recv_login_nonce().await.unwrap();
    client_socket
      .send_message(LoginMessage::Handshake(vec![0; 33]))
      .await
      .unwrap();
    client_socket.recv_login_success().await.unwrap_err()
  };
  let (answer, server_res) =
    tokio::join!(client, server.server(&mut server_socket));
  let e = server_res.unwrap_err();
  assert!(is_binding_failure(&e));
  let e = format!("{e:#}");
  assert!(
    e.contains("this side bound the host \"\\\"\\\""),
    "{}",
    &e[..200]
  );
  assert!(e.len() < 2 * MAX_HOST_HEADER_LEN + 300, "{}", e.len());
  let seen = wire.seen();
  assert_eq!(seen.len(), 3);
  assert!(
    seen[2].1.len() < 4 * MAX_HOST_HEADER_LEN + 400,
    "{}",
    seen[2].1.len()
  );
  assert!(format!("{answer:#}").len() < MAX_LOGIN_ERROR_TEXT + 100);
  // With the headers it is from, for the log.
  assert!(
    identifiers.binding_hint().len() < 6 * MAX_HOST_HEADER_LEN + 400
  );
}

/// A socket whose peer stops reading: it takes `taken` more
/// messages, then what the socket is given is never taken, and
/// neither is its close. What the peer sent still arrives.
struct StuckSocket {
  rx: mpsc::UnboundedReceiver<Bytes>,
  /// For the peer's end to stay open.
  _tx: mpsc::UnboundedSender<Bytes>,
  /// How many more messages the peer takes.
  taken: usize,
  /// Where these go: the peer, when there is one.
  peer: mpsc::UnboundedSender<Bytes>,
}

impl StuckSocket {
  /// The socket of a peer which reads nothing, with `received` on
  /// it already.
  fn new(received: Vec<Vec<u8>>) -> SessionWebsocket<StuckSocket> {
    Self::taking(0, received)
  }

  /// The socket of a peer which reads `taken` messages and no more,
  /// with `received` on it already.
  fn taking(
    taken: usize,
    received: Vec<Vec<u8>>,
  ) -> SessionWebsocket<StuckSocket> {
    let (socket, peer) = Self::pair(taken);
    let peer = peer.socket();
    for bytes in received {
      peer.tx.send(bytes.into()).unwrap();
    }
    socket
  }

  /// That socket, and the one of its peer: it reads `taken`
  /// messages and no more, and sends as any other.
  fn pair(taken: usize) -> (SessionWebsocket<StuckSocket>, Socket) {
    let (peer, peer_rx) = mpsc::unbounded_channel();
    let (tx, rx) = mpsc::unbounded_channel();
    (
      SessionWebsocket::new(StuckSocket {
        rx,
        _tx: tx.clone(),
        taken,
        peer,
      }),
      SessionWebsocket::new(MemorySocket { tx, rx: peer_rx }),
    )
  }
}

impl Websocket for StuckSocket {
  fn split(self) -> (impl WebsocketSender, impl WebsocketReceiver) {
    (MemorySender(self._tx), MemoryReceiver(self.rx))
  }

  async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
    if self.taken == 0 {
      return std::future::pending().await;
    }
    self.taken -= 1;
    // Nobody may be there to take it.
    let _ = self.peer.send(bytes);
    Ok(())
  }

  async fn close(&mut self) -> anyhow::Result<()> {
    std::future::pending().await
  }

  fn recv_inner(
    &mut self,
  ) -> MaybeWithTimeout<
    impl Future<Output = anyhow::Result<WebsocketMessage>> + Send,
  > {
    MaybeWithTimeout::new(async {
      Ok(received(self.rx.recv().await))
    })
  }
}

const STOPPED_READING: &str =
  "The other side stopped reading: nothing more is sent to it";

/// A peer which stops reading makes one send of a login wait (or
/// its close), and none after it: that send gives up, and nothing
/// is sent or closed after that (the close message would wait behind
/// what the send left in the socket). Nor does the login wait for
/// an answer to what it couldn't send.
#[tokio::test(start_paused = true)]
async fn a_peer_which_stops_reading_makes_one_send_wait() {
  // Time is paused: whatever waits for that peer without a timeout
  // of its own ends here, as a failure.
  tokio::time::timeout(Duration::from_secs(600), one_send_waits())
    .await
    .expect("a peer which stopped reading held the socket");
}

async fn one_send_waits() {
  let (client_keys, server_keys) = (generate(), generate());
  let started = tokio::time::Instant::now;

  // A send gives up, and so does everything after it, at once.
  let mut socket = StuckSocket::new(Vec::new());
  let before = started();
  let e = socket
    .send_message(LoginMessage::Success)
    .await
    .unwrap_err();
  assert_eq!(
    e.to_string(),
    "Timed out sending the message: the other side doesn't read"
  );
  assert_eq!(before.elapsed(), AUTH_TIMEOUT);
  for _ in 0..2 {
    let e = socket
      .send_message(LoginMessage::Success)
      .await
      .unwrap_err();
    assert_eq!(e.to_string(), STOPPED_READING);
    socket.close().await.unwrap_err();
  }
  assert_eq!(before.elapsed(), AUTH_TIMEOUT);

  // A close gives up the same way.
  let mut socket = StuckSocket::new(Vec::new());
  let before = started();
  let e = socket.close().await.unwrap_err();
  assert_eq!(
    e.to_string(),
    "Timed out closing the socket: the other side doesn't read"
  );
  socket.close().await.unwrap_err();
  assert_eq!(before.elapsed(), AUTH_TIMEOUT);

  // The server's login, whether or not it closes the socket: its
  // first message is never taken, and its login error and close
  // don't wait again.
  for keeps_open in [false, true] {
    let mut server =
      Side::new(&server_keys, client_keys.public.as_str());
    server.should_close = !keeps_open;
    let mut socket = StuckSocket::new(Vec::new());
    let before = started();
    let e = server.server(&mut socket).await.unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      "[Server] Failed to send connection nonce: Timed out sending the message: the other side doesn't read"
    );
    assert_eq!(before.elapsed(), AUTH_TIMEOUT, "{keeps_open}");
    assert!(socket.into_connection().is_err());
  }

  // The server's answer to a first handshake message it can't read
  // is never taken (a failure on what the handshake binds, which
  // the client answers when it gets it): the server waits for that
  // send, and not for an answer to what it didn't send. The next
  // login on the socket (Core's onboarding login after the key
  // login) ends at once.
  for keeps_open in [false, true] {
    let mut server =
      Side::new(&server_keys, client_keys.public.as_str());
    server.should_close = !keeps_open;
    let unreadable = plain(LoginMessage::Handshake(vec![0; 33]));
    let mut socket = StuckSocket::taking(1, vec![unreadable]);
    let before = started();
    let e = server.server(&mut socket).await.unwrap_err();
    assert!(is_binding_failure(&e), "{e:#}");
    assert_eq!(before.elapsed(), AUTH_TIMEOUT, "{keeps_open}");
    let e = server.server(&mut socket).await.unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      format!(
        "[Server] Failed to send connection nonce: {STOPPED_READING}"
      )
    );
    assert_eq!(before.elapsed(), AUTH_TIMEOUT, "{keeps_open}");
    assert!(socket.into_connection().is_err());
  }

  // The outcome of a login which went through is never taken: no
  // login succeeded, and the socket carries no connection.
  let server = Side::new(&server_keys, client_keys.public.as_str());
  let client = Side::new(&client_keys, server_keys.public.as_str());
  // The nonce, the second handshake message and the server's proof
  // are.
  let (mut server_socket, mut client_socket) = StuckSocket::pair(3);
  let before = started();
  let (client_res, server_res) = tokio::join!(
    client.client(&mut client_socket),
    server.server(&mut server_socket)
  );
  assert_eq!(
    format!("{:#}", server_res.unwrap_err()),
    "[Server] Failed to send login successful to client: Timed out sending the message: the other side doesn't read"
  );
  let e = format!("{:#}", client_res.unwrap_err());
  assert!(
    e.starts_with(
      "[Client] Failed to receive Login Success message: Timed out"
    ),
    "{e}"
  );
  assert_eq!(before.elapsed(), AUTH_TIMEOUT);
  assert!(server_socket.in_session());
  assert_eq!(
    server_socket
      .into_connection()
      .map(|_| ())
      .unwrap_err()
      .to_string(),
    NO_LOGIN
  );

  // The client's login: the nonce arrived, its first handshake
  // message is never taken.
  let client = Side::new(&client_keys, server_keys.public.as_str());
  let mut socket =
    StuckSocket::new(vec![plain(LoginMessage::Nonce(nonce()))]);
  let before = started();
  let e = client.client(&mut socket).await.unwrap_err();
  assert_eq!(
    format!("{e:#}"),
    "[Client] Failed to send handshake_m1: Timed out sending the message: the other side doesn't read"
  );
  assert_eq!(before.elapsed(), AUTH_TIMEOUT);
  assert!(socket.into_connection().is_err());
}

/// The largest message, as the session sends it, is what both ends
/// receive at most.
#[test]
fn the_largest_message_fits_the_frame_limit() {
  let (mut sender, _) = test_sessions();
  let sealed = sender.seal(&vec![7; MAX_MESSAGE_SIZE]).unwrap();
  assert_eq!(sealed.len(), MAX_FRAME_SIZE);
  assert_eq!(MAX_FRAME_SIZE - MAX_MESSAGE_SIZE, 257 * 16);
}
