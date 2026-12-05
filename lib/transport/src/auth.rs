//! The login of a connection between Core and Periphery: both sides
//! of a Noise handshake using asymmetric private-public key
//! authentication, bound to the identifiers of the connection
//! ([ConnectionIdentifiers]).
//!
//! ## From v2.4 on
//!
//! The handshake ([HybridNoiseHandshake]) proves each side's key to
//! the other, and leaves the two with keys nobody else holds. Every
//! message after it goes through the session of these keys
//! ([SessionWebsocket]), starting with the outcome of the login: who
//! sits between the two sides can pass the login on, and then neither
//! read nor change what follows. An ML-KEM-768 exchange is mixed into
//! the keys, so a connection recorded today stays private when X25519
//! is broken later.
//!
//! Each side also proves the ML-DSA-65 key its private key carries
//! (the two messages after the three of Noise), so the key a side
//! is known by ([HybridPublicKey]) names both: whoever computes the
//! X25519 private key from its public key some day still can't log
//! in as a side pinned with both. A key from before v2.4 carries no
//! ML-DSA-65 key, and proves the X25519 key alone, as before.
//!
//! ## With a side before v2.4
//!
//! Those versions do a handshake without a session (`legacy`), and a
//! side from v2.4 on still logs in with them that way, so Core and
//! Periphery can be updated one after the other. Such a connection is
//! what it was before v2.4 ([SessionWebsocket::legacy]).
//!
//! Two sides from v2.4 on can't be made to log in that way. The
//! server tells which handshake it does with the nonce it sends
//! first (`nonce`), which both handshakes bind (the prologue), and
//! the client tells with its first handshake message:
//!
//! - A client from v2.4 on does the old handshake only for a nonce
//!   without the mark. Its server sent a nonce with the mark, so the
//!   two bind different nonces, and that handshake fails.
//! - A server from v2.4 on does the old handshake only for the first
//!   message of one, which its client never sends for a nonce with
//!   the mark.
//! - Neither does the old handshake on a socket with a session: the
//!   other side did the handshake of v2.4 on it before (a login
//!   which was refused, and left the socket open for the next), so
//!   it is no version before v2.4. Otherwise whoever did that first
//!   handshake could pass the old one of somebody else on inside its
//!   own session, and stay in a connection which counts as one with
//!   a session.
//!
//! So an old handshake which completes has a side before v2.4 in it,
//! or someone holding a private key the other side accepts.
//!
//! What that leaves, for as long as the old handshake is supported:
//! where a holder of a private key the other side accepts runs a
//! version before v2.4, whoever sits in between can pass the old
//! handshake on to it, and is in the connection from there on, as
//! before v2.4. That holder need not be the side meant: any instance
//! with the same key will do. Once every holder of an accepted key
//! runs v2.4, nobody is left to pass an old handshake on to.

use std::time::Duration;

use anyhow::{Context, anyhow};
use axum::http::HeaderMap;
use data_encoding::BASE64;
use mogh_pki::{
  PkiKind, SpkiPublicKey,
  mutual::{HybridNoiseHandshake, LegacyHandshake},
  pq::HybridPublicKey,
};
use periphery_client::transport::LoginMessage;
use rand::Rng as _;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tracing::debug;

use crate::websocket::{Websocket, session::SessionWebsocket};

mod legacy;

/// Decides whether the key the other side of a login proved to hold
/// is one this side accepts.
pub trait PublicKeyValidator {
  type ValidationResult;

  /// The first look of the client of a login at the server's key:
  /// its X25519 key alone, which is all the server proved when the
  /// client is about to send its own key. An error ends the login
  /// there, so a server nobody knows never learns the client's key.
  /// Accepting is no verdict yet: [Self::validate] follows with all
  /// the server proved. A client whose key is no secret can accept
  /// every key here, and refuse in [Self::validate]: it then knows
  /// the ML-DSA-65 key of the server it refuses too. Never called
  /// by the server of a login, nor with a side before v2.4 (whose
  /// handshake proves no more than this key: it goes to
  /// [Self::validate] at once).
  fn validate_classical(
    &self,
    public_key: &SpkiPublicKey,
  ) -> impl Future<Output = anyhow::Result<()>>;

  /// The verdict on the key the other side proved to hold: its
  /// X25519 key, with the fingerprint of its ML-DSA-65 key when it
  /// proved one (a side from v2.4 on whose key carries one). Compare
  /// it with the pinned key ([HybridPublicKey::check]): a pin which
  /// names an ML-DSA-65 key refuses a side which proved none.
  fn validate(
    &self,
    public_key: HybridPublicKey,
  ) -> impl Future<Output = anyhow::Result<Self::ValidationResult>>;
}

pub struct LoginFlowArgs<'a, 's, V, W> {
  pub identifiers: ConnectionIdentifiers<'a>,
  pub private_key: &'a str,
  pub public_key_validator: V,
  /// Whether a failed login closes the socket. Otherwise the server
  /// leaves it ready for another login: it takes the client's answer
  /// to the refused login off the socket.
  pub should_close: bool,
  pub socket: &'s mut SessionWebsocket<W>,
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
    args: LoginFlowArgs<'a, 's, V, W>,
  ) -> anyhow::Result<V::ValidationResult> {
    let (res, ()) =
      ServerLoginFlow::login_admitting(args, |_| async {
        anyhow::Ok(())
      })
      .await?;
    Ok(res)
  }
}

impl ServerLoginFlow {
  /// The login, with a last check on a client whose key was
  /// accepted (`admit`), before the outcome is sent. An error of
  /// `admit` refuses the login as a refused key does: the client
  /// gets it as the login error, the socket is closed (unless
  /// `should_close` is false), and it is returned as it is. What
  /// `admit` gives is returned with the validation result, or
  /// dropped when the outcome can't be sent.
  ///
  /// For a refusal which only the holder of an accepted key may
  /// see: a client which proves no such key gets the refusal of its
  /// key, and `admit` doesn't run. Eg. Periphery refuses a Core
  /// which has a connection already this way, so that whoever lacks
  /// the key of a Core can't tell whether it is connected. Where a
  /// refusal depends on what a client holds, `admit` takes it (eg.
  /// that connection) in the same step: two logins of one client at
  /// the same time can't both get it.
  ///
  /// The client waits [AUTH_TIMEOUT] at most for the outcome, from
  /// its last handshake message on: the verdict on its key and
  /// `admit` together must take less.
  pub async fn login_admitting<'a, 's, V, W, T, F>(
    LoginFlowArgs {
      identifiers,
      private_key,
      public_key_validator,
      should_close,
      socket,
    }: LoginFlowArgs<'a, 's, V, W>,
    admit: impl FnOnce(&V::ValidationResult) -> F,
  ) -> anyhow::Result<(V::ValidationResult, T)>
  where
    V: PublicKeyValidator,
    W: Websocket,
    F: Future<Output = anyhow::Result<T>>,
  {
    // Whether the client waits for a message of this side: it
    // answers a login error sent then with its own.
    let mut client_waits = false;

    let res = match server_login(
      socket,
      identifiers,
      private_key,
      &public_key_validator,
      &mut client_waits,
    )
    .await
    {
      Ok((res, handshake)) => {
        admit(&res).await.map(|admitted| (res, admitted, handshake))
      }
      Err(e) => Err(e),
    };

    match res {
      Ok((res, admitted, handshake)) => {
        socket.send_message(LoginMessage::Success).await.context(
          "[Server] Failed to send login successful to client",
        )?;
        // The login succeeded once its outcome is sent: an error up
        // to here leaves a socket which carries no connection.
        match handshake {
          Handshake::Session => socket.logged_in(),
          Handshake::Legacy => socket.logged_in_legacy(),
        }
        Ok((res, admitted))
      }
      Err(e) => {
        let sent = socket
          .send_login_error(&e)
          .await
          .context("[Server] Failed to send login failed to client")
          // Log additional error
          .inspect_err(|e| debug!("{e:#}"))
          .is_ok();
        // The client's answer: read off a socket which stays open
        // for another login, and for the host the client bound.
        // There is none to an error which wasn't sent.
        let bound_differently = is_binding_failure(&e);
        let answer = if sent
          && client_waits
          && (bound_differently || !should_close)
        {
          socket.recv_login_error().await
        } else {
          None
        };
        if should_close {
          // Close socket
          let _ = socket.close().await;
        }
        match answer {
          Some(answer) if bound_differently => Err(anyhow!(
            "{e:#} | The other side answered: {}",
            as_sent(&answer)
          )),
          // Return the original error
          _ => Err(e),
        }
      }
    }
  }
}

/// A login error the other side sent, as it sent it: without the
/// note that it was received, which decoding it puts in front.
fn as_sent(e: &anyhow::Error) -> String {
  let skip = if e.chain().len() > 1 { 1 } else { 0 };
  e.chain()
    .skip(skip)
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join(": ")
}

/// The handshake a login was done with.
#[derive(Clone, Copy)]
enum Handshake {
  /// The one from v2.4 on, which ends in a session.
  Session,
  /// The one of a version before v2.4, without ([legacy]).
  Legacy,
}

/// The server side up to the outcome, which [ServerLoginFlow] sends.
async fn server_login<V: PublicKeyValidator, W: Websocket>(
  socket: &mut SessionWebsocket<W>,
  identifiers: ConnectionIdentifiers<'_>,
  private_key: &str,
  public_key_validator: &V,
  client_waits: &mut bool,
) -> anyhow::Result<(V::ValidationResult, Handshake)> {
  // Server generates random nonce and sends to client
  let nonce = nonce();
  socket
    .send_message(LoginMessage::Nonce(nonce))
    .await
    .context(NoKeyTried(
      "[Server] Failed to send connection nonce",
    ))?;

  // Builds the handshake using the connection-unique prologue hash.
  // The prologue must be the same on both sides of connection.
  let prologue = identifiers.hash(&nonce);
  let mut handshake =
    HybridNoiseHandshake::new_responder(private_key, &prologue)
      .context("[Server] Failed to initialize handshake")?;

  // Receive and read handshake_m1
  let handshake_m1 = socket
    .recv_login_handshake_bytes()
    .await
    .context(NoKeyTried("[Server] Failed to get handshake_m1"))?;
  *client_waits = true;
  if let Err(e) = handshake.read_message(&handshake_m1) {
    // A client before v2.4, which knows no other handshake.
    if e.is::<LegacyHandshake>() {
      // It knows no session either: whoever sends its handshake
      // inside one did the handshake of v2.4 on this socket before.
      if socket.in_session() {
        return Err(anyhow!(
          "[Server] Got the first handshake message of a version before v2.4 {INSIDE_A_SESSION}"
        ));
      }
      return legacy::server_login(
        socket,
        &prologue,
        private_key,
        public_key_validator,
        &handshake_m1,
        client_waits,
      )
      .await
      .map(|res| (res, Handshake::Legacy));
    }
    // The first message the prologue (the connection identifiers)
    // authenticates: one the other side bound differently fails
    // here. The host is named, for the other side's log too.
    return Err(e.context(format!(
      "{READ_M1_FAILED}: this side bound the host {:?}",
      String::from_utf8_lossy(identifiers.host)
    )));
  }

  // Send handshake_m2
  let handshake_m2 = handshake
    .next_message()
    .context("[Server] Failed to write handshake_m2")?;
  socket
    .send_message(LoginMessage::Handshake(handshake_m2))
    .await
    .context("[Server] Failed to send handshake_m2")?;

  // Receive and read handshake_m3
  *client_waits = false;
  let handshake_m3 = socket
    .recv_login_handshake_bytes()
    .await
    .context("[Server] Failed to get handshake_m3")?;
  *client_waits = true;
  handshake
    .read_message(&handshake_m3)
    .context("[Server] Failed to read the third handshake message")?;

  // Send handshake_m4: the proof of this side's ML-DSA-65 key.
  let handshake_m4 = handshake
    .next_message()
    .context("[Server] Failed to write handshake_m4")?;
  socket
    .send_message(LoginMessage::Handshake(handshake_m4))
    .await
    .context("[Server] Failed to send handshake_m4")?;

  // Receive and read handshake_m5: the client's proof. A client
  // which refuses this side's key sends its login error instead.
  *client_waits = false;
  let handshake_m5 = socket
    .recv_login_handshake_bytes()
    .await
    .context("[Server] Failed to get handshake_m5")?;
  *client_waits = true;
  handshake
    .read_message(&handshake_m5)
    .context("[Server] Failed to read the fifth handshake message")?;

  // Server now has the key the client proved: its X25519 key, with
  // its ML-DSA-65 key when its private key carries one.
  let public_key = handshake
    .remote_hybrid_public_key()
    .context("[Server] Invalid public key")?;

  // The handshake is over, and the client started the session when
  // it sent the last message: the outcome of the login is the first
  // message in it, whichever it is.
  socket.start_session(
    handshake
      .into_session()
      .context("[Server] Failed to start the session")?,
  );

  let validation_result =
    public_key_validator.validate(public_key).await?;
  Ok((validation_result, Handshake::Session))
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
    // What to answer a server which refused the login with, when it
    // isn't the error itself.
    let mut answer = None;

    let res = client_login(
      socket,
      identifiers,
      private_key,
      &public_key_validator,
      &mut answer,
    )
    .await;

    match res {
      Ok(res) => Ok(res),
      Err(e) => {
        if let Err(e) = socket
          .send_login_error(answer.as_ref().unwrap_or(&e))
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

/// The client side up to the outcome the server sends.
async fn client_login<V: PublicKeyValidator, W: Websocket>(
  socket: &mut SessionWebsocket<W>,
  identifiers: ConnectionIdentifiers<'_>,
  private_key: &str,
  public_key_validator: &V,
  answer: &mut Option<anyhow::Error>,
) -> anyhow::Result<V::ValidationResult> {
  // Receive nonce and channel from server
  let nonce = socket
    .recv_login_nonce()
    .await
    .context("[Client] Failed to receive connection nonce")?;

  // Builds the handshake using the connection-unique prologue hash.
  // The prologue must be the same on both sides of connection.
  let prologue = identifiers.hash(&nonce);

  // A server before v2.4, which knows no other handshake.
  if !has_session_mark(&nonce) {
    // It knows no session either: whoever sends its nonce inside
    // one did the handshake of v2.4 on this socket before.
    if socket.in_session() {
      return Err(anyhow!(
        "[Client] Got the nonce of a version before v2.4 {INSIDE_A_SESSION}"
      ));
    }
    return legacy::client_login(
      socket,
      identifiers,
      &prologue,
      private_key,
      public_key_validator,
    )
    .await;
  }

  let mut handshake =
    HybridNoiseHandshake::new_initiator(private_key, &prologue)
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
  let handshake_m2 = match socket.recv_login_handshake_bytes().await {
    Ok(handshake_m2) => handshake_m2,
    // The server couldn't read the first message, bound to other
    // connection identifiers. The host is named, for its log too.
    Err(e) if is_binding_failure(&e) => {
      let bound = format!(
        "this side bound the host {:?}",
        String::from_utf8_lossy(identifiers.host)
      );
      *answer = Some(anyhow!(
        "[Client] The handshake is bound to another connection: {bound}"
      ));
      return Err(e.context(format!(
        "[Client] Failed to get handshake_m2: {bound}"
      )));
    }
    Err(e) => {
      return Err(e.context("[Client] Failed to get handshake_m2"));
    }
  };
  handshake.read_message(&handshake_m2).context(
    "[Client] Failed to read the second handshake message",
  )?;

  // Client now has the server's X25519 public key. A first look
  // before this side sends its own key: where the validator refuses
  // here, a server nobody knows gets no further.
  let public_key = SpkiPublicKey::from_raw_bytes(
    PkiKind::Mutual,
    handshake.remote_public_key()?,
  )
  .context("[Client] Invalid public key")?;
  public_key_validator.validate_classical(&public_key).await?;

  // Send handshake_m3
  let handshake_m3 = handshake
    .next_message()
    .context("[Client] Failed to write handshake_m3")?;
  socket
    .send_message(LoginMessage::Handshake(handshake_m3))
    .await
    .context("[Client] Failed to send handshake_m3")?;

  // Receive and read handshake_m4: the proof of the server's
  // ML-DSA-65 key.
  let handshake_m4 = socket
    .recv_login_handshake_bytes()
    .await
    .context("[Client] Failed to get handshake_m4")?;
  handshake.read_message(&handshake_m4).context(
    "[Client] Failed to read the fourth handshake message",
  )?;

  // Client now has the key the server proved: its X25519 key, with
  // its ML-DSA-65 key when its private key carries one.
  // Perform validation before proceeding.
  let public_key = handshake
    .remote_hybrid_public_key()
    .context("[Client] Invalid public key")?;
  let validating = Instant::now();
  let validation_result =
    public_key_validator.validate(public_key).await?;
  // Longer than the server waits for the next message: it gave up.
  // Without that message it has no session to send its error in, so
  // this side only finds that what it got is none of the session's.
  let too_late = validating.elapsed() >= AUTH_TIMEOUT;

  // Send handshake_m5: the proof of this side's ML-DSA-65 key.
  let handshake_m5 = handshake
    .next_message()
    .context("[Client] Failed to write handshake_m5")?;
  let session = handshake
    .into_session()
    .context("[Client] Failed to start the session")?;
  socket
    .send_message(LoginMessage::Handshake(handshake_m5))
    .await
    .context("[Client] Failed to send handshake_m5")?;

  // The handshake is over, and the server starts the session when
  // it reads the last message: its answer is the first message in
  // it.
  socket.start_session(session);

  // Receive login sucessful
  socket.recv_login_success().await.context(if too_late {
    "[Client] Failed to receive Login Success message: checking the other side's key took longer than it waits for the next message"
  } else {
    "[Client] Failed to receive Login Success message"
  })?;
  // The server accepted this side's key, as this side did the
  // server's: the login succeeded, and the socket carries a
  // connection.
  socket.logged_in();

  Ok(validation_result)
}

/// The end of the error of a side which got the handshake of a
/// version before v2.4 on a socket with a session, see the
/// [module](self).
const INSIDE_A_SESSION: &str =
  "inside the session of a handshake from v2.4 on";

/// The start of the error of a server from v2.4 on which couldn't
/// read the client's first handshake message: the first message of
/// its handshake authenticated with the prologue, so the one a
/// connection bound to other identifiers (a host, mostly) fails on.
/// Sent to the client as the login error, see [is_binding_failure].
const READ_M1_FAILED: &str =
  "[Server] Failed to read the first handshake message";

/// Whether a failed login failed on the connection identifiers the
/// handshake binds (the prologue: host, query, `Sec-WebSocket-Accept`,
/// nonce), rather than on a key: the server couldn't read the
/// client's first handshake message (with a side before v2.4, the
/// client couldn't read the server's `m2`). The other side's login
/// error says so too. In practice the host: the client binds the
/// host it connected to, the server the one the request names
/// ([HeaderConnectionIdentifiers]), and a proxy between them which
/// rewrites the `Host` header makes them differ.
pub fn is_binding_failure(e: &anyhow::Error) -> bool {
  e.chain().any(|e| {
    let e = e.to_string();
    e.contains(READ_M1_FAILED) || e.contains(legacy::READ_M2_FAILED)
  })
}

/// The error of a server whose client sent no handshake message,
/// by what it failed on, see [tried_no_key].
#[derive(Debug)]
struct NoKeyTried(&'static str);

impl std::fmt::Display for NoKeyTried {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(self.0)
  }
}

/// Whether the client of a login this side refused as the server
/// tried no key: it was gone, or sent something else (or nothing in
/// time) where its first handshake message was due.
pub fn tried_no_key(e: &anyhow::Error) -> bool {
  e.is::<NoKeyTried>()
}

/// The last bytes of the nonce of a server from v2.4 on, see
/// [nonce].
const SESSION_MARK: [u8; 8] = *b"KMD-HS-2";

/// The nonce the server sends before the handshake, which both
/// sides bind the handshake to (the prologue): random, to identify
/// the connection.
///
/// A server from v2.4 on ends it with a fixed mark, which says it
/// does the handshake with a session. A client from v2.4 on then
/// does that handshake and no other, see the [module](self). To a
/// client before v2.4 these are 32 bytes like any other, and a
/// server before v2.4 sends the mark once in 2^64 nonces (its client
/// then fails that one login).
fn nonce() -> [u8; 32] {
  let mut out = [0u8; 32];
  rand::rng().fill_bytes(&mut out);
  out[32 - SESSION_MARK.len()..].copy_from_slice(&SESSION_MARK);
  out
}

/// Whether the server which sent `nonce` does the handshake with a
/// session ([nonce]).
fn has_session_mark(nonce: &[u8; 32]) -> bool {
  nonce.ends_with(&SESSION_MARK)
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

/// The most bytes of a `Host` or `X-Forwarded-Host` header a login
/// request comes with: several times the longest host and port (a
/// proxy chain's `X-Forwarded-Host` lists more than one). Whoever
/// sends the request didn't log in, and the host is bound, named in
/// the login error of this side, in its log and the other side's,
/// and kept as the error of the Server: a request with a longer
/// header is refused ([HeaderConnectionIdentifiers::extract]).
pub const MAX_HOST_HEADER_LEN: usize = 1024;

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
  ///
  /// An error for a `Host` or `X-Forwarded-Host` header above
  /// [MAX_HOST_HEADER_LEN], used or not.
  pub fn extract(
    headers: &mut HeaderMap,
    tls: bool,
    trust_forwarded: bool,
  ) -> anyhow::Result<HeaderConnectionIdentifiers> {
    let header = |value: Option<axum::http::HeaderValue>| {
      value
        .map(|value| {
          if value.len() > MAX_HOST_HEADER_LEN {
            return Err(anyhow!(
              "Got a host header of {} bytes, where none is longer than {MAX_HOST_HEADER_LEN}",
              value.len()
            ));
          }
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
mod login_tests;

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

  /// The host headers of a login request have a largest size: who
  /// sends them didn't log in, and they are named in the login
  /// errors and the logs.
  #[test]
  fn a_host_header_above_the_limit_is_refused() {
    let extract = |name: &'static str, len: usize, trusted: bool| {
      let mut headers = header_map(&[("host", "komodo.example.com")]);
      headers.insert(name, "h".repeat(len).parse().unwrap());
      HeaderConnectionIdentifiers::extract(
        &mut headers,
        true,
        trusted,
      )
    };
    for name in ["host", "x-forwarded-host"] {
      for trusted in [false, true] {
        // The longest is taken, and bound where it is the host.
        let identifiers =
          extract(name, MAX_HOST_HEADER_LEN, trusted).unwrap();
        let bound = name == "host" || trusted;
        assert_eq!(
          identifiers.host().len(),
          if bound {
            MAX_HOST_HEADER_LEN
          } else {
            "komodo.example.com".len()
          },
          "{name} {trusted}"
        );
        // A longer one is refused, also where nothing would use
        // it: the log names it all the same. The error doesn't.
        let e = extract(name, MAX_HOST_HEADER_LEN + 1, trusted)
          .err()
          .unwrap();
        assert_eq!(
          format!("{e:#}"),
          "Got a host header of 1025 bytes, where none is longer than 1024",
          "{name} {trusted}"
        );
      }
    }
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
}
