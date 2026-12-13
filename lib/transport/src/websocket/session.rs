//! The socket Core and Periphery log in on and then talk over.
//!
//! A [SessionWebsocket] starts out plain, for the messages of the
//! login up to the end of the handshake ([crate::auth]). The
//! handshake leaves both sides with keys nobody else holds, and from
//! then on every message on the socket is encrypted and
//! authenticated with them (a session of
//! [mogh_pki::mutual::HybridNoiseHandshake]): the outcome of the
//! login, what an onboarding sends after it, and every request,
//! response and terminal message of the connection.
//!
//! So what the handshake proves holds for everything after it.
//! Whoever sits between Core and Periphery (the TLS underneath
//! doesn't keep anybody out by itself: Core skips the certificate
//! check of Periphery by default, and `ws://` has none) can pass the
//! login on, but can neither read what follows nor put anything in:
//! a message which isn't the next one the other side sent fails the
//! connection.
//!
//! Websocket pings stay outside: they carry nothing, and only keep a
//! connection counted as alive.
//!
//! A handshake which finished is not a login which succeeded: the
//! key it proved can still be refused. The session is there either
//! way (the refusal is its first message, and another login on the
//! socket runs inside it), but the socket only carries a connection
//! once a login succeeded on it ([SessionWebsocket::into_connection]).
//!
//! A side before v2.4 knows no session. The login with it
//! ([crate::auth], which also tells why two sides from v2.4 on never
//! end up there) leaves the socket plain, as that side sends and
//! reads it: [SessionWebsocket::legacy].

use std::time::Duration;

use anyhow::{Context, anyhow};
use bytes::Bytes;
use encoding::{CastBytes as _, Decode as _, Encode};
use mogh_pki::mutual::{NoiseSession, SessionOpener, SessionSealer};
use periphery_client::transport::{
  EncodedTransportMessage, TransportMessage,
};
use tokio_util::sync::CancellationToken;

use crate::timeout::MaybeWithTimeout;

use super::{
  Websocket, WebsocketMessage, WebsocketReceiver, WebsocketSender,
};

/// The largest message a socket takes before its connection
/// ([SessionWebsocket::recv_message]): the messages of a login, and
/// what an onboarding sends after it. All of them are small (the
/// largest, the proof of an ML-DSA-65 key in the handshake, about
/// 5.2 KiB, and a login error a few KiB at most), and most come from
/// a side which didn't log in yet: a larger one is neither opened
/// nor read. The
/// websocket has received it by then, up to the limit of the
/// connection ([crate::MAX_FRAME_SIZE]).
pub const MAX_LOGIN_MESSAGE_SIZE: usize = 64 * 1024;

/// How long sending one of these messages may take, or closing the
/// socket ([SessionWebsocket::send_message],
/// [SessionWebsocket::close]): as long as a login waits for a
/// message of the other side. They are small, so only a peer which
/// stopped reading makes one wait.
const LOGIN_SEND_TIMEOUT: Duration = crate::auth::AUTH_TIMEOUT;

/// A websocket between Core and Periphery, see the [module](self).
///
/// The only way to send or receive a message of the connection: the
/// raw socket inside takes bytes alone.
pub struct SessionWebsocket<W> {
  socket: W,
  state: State,
  /// A send or the close timed out: the other side stopped reading,
  /// and what was to be sent is still in the socket, in the way of
  /// everything after it. Nothing more is sent or closed (the
  /// socket closes when it is dropped), so that such a peer makes
  /// one send of a login wait, and none after it.
  stuck: bool,
}

/// What the messages on the socket go through.
enum State {
  /// No handshake finished on the socket: plain.
  Login,
  /// A login with a side before v2.4 succeeded: plain for good.
  Legacy,
  /// The session of the last handshake which finished on the socket.
  Session {
    session: NoiseSession,
    /// Whether the login of that handshake succeeded: each side
    /// accepted the key of the other.
    logged_in: bool,
  },
}

impl<W: Websocket> SessionWebsocket<W> {
  /// The socket before the login: plain until a handshake finishes
  /// on it.
  pub fn new(socket: W) -> SessionWebsocket<W> {
    SessionWebsocket {
      socket,
      state: State::Login,
      stuck: false,
    }
  }

  /// The raw socket, to look at.
  pub fn socket(&self) -> &W {
    &self.socket
  }

  /// Whether a handshake finished on the socket: everything sent and
  /// received from then on goes through its session.
  pub fn in_session(&self) -> bool {
    matches!(self.state, State::Session { .. })
  }

  /// Whether the other side logged in with the handshake of Komodo
  /// before v2.4: the connection has no session, and is only as
  /// private and whole as the TLS underneath, as it was in that
  /// version.
  pub fn legacy(&self) -> bool {
    matches!(self.state, State::Legacy)
  }

  /// From here on, every message goes through `session`. Called by
  /// the login flows at the end of a handshake, on both sides at the
  /// same point of the exchange: the client once it sent the last
  /// handshake message, the server once it read it.
  ///
  /// A second handshake on the socket (the onboarding login after a
  /// refused key) runs inside the session of the first, and replaces
  /// it when it finishes.
  ///
  /// The login the handshake belongs to isn't over then: the key
  /// the handshake proved is still to be accepted, on the server by
  /// its validator, on the client by the server
  /// ([Self::logged_in]).
  pub(crate) fn start_session(&mut self, session: NoiseSession) {
    self.state = State::Session {
      session,
      logged_in: false,
    };
  }

  /// The login of the handshake the session is of succeeded: the
  /// socket carries a connection ([Self::into_connection]).
  pub(crate) fn logged_in(&mut self) {
    if let State::Session { logged_in, .. } = &mut self.state {
      *logged_in = true;
    }
  }

  /// A login with a side before v2.4 succeeded on the socket: the
  /// connection runs without a session. Only on a socket no
  /// handshake with a session finished on: it never takes a session
  /// away, and [crate::auth] refuses the login of a version before
  /// v2.4 inside one.
  pub(crate) fn logged_in_legacy(&mut self) {
    if let State::Login = self.state {
      self.state = State::Legacy;
    }
  }

  /// Sends a message of a login, or of what an onboarding sends
  /// after it: sealed with the session once there is one. The
  /// messages of the connection go through its halves
  /// ([Self::into_connection]).
  ///
  /// Gives up on a peer which doesn't read, and sends nothing after
  /// that.
  pub async fn send_message(
    &mut self,
    message: impl Encode<EncodedTransportMessage>,
  ) -> anyhow::Result<()> {
    if self.stuck {
      return Err(anyhow!(STOPPED_READING));
    }
    let bytes = message.encode().into_vec();
    let bytes = match &mut self.state {
      State::Session { session, .. } => session.seal(&bytes)?,
      State::Login | State::Legacy => bytes,
    };
    match tokio::time::timeout(
      LOGIN_SEND_TIMEOUT,
      self.socket.send(bytes.into()),
    )
    .await
    {
      Ok(res) => res,
      Err(_) => {
        self.stuck = true;
        Err(anyhow!(
          "Timed out sending the message: the other side doesn't read"
        ))
      }
    }
  }

  /// Send close message. Gives up on a peer which doesn't read like
  /// a send does ([Self::send_message]): the close message waits
  /// behind what was sent before.
  pub async fn close(&mut self) -> anyhow::Result<()> {
    if self.stuck {
      return Err(anyhow!(STOPPED_READING));
    }
    match tokio::time::timeout(
      LOGIN_SEND_TIMEOUT,
      self.socket.close(),
    )
    .await
    {
      Ok(res) => res,
      Err(_) => {
        self.stuck = true;
        Err(anyhow!(
          "Timed out closing the socket: the other side doesn't read"
        ))
      }
    }
  }

  /// Looping receiver for websocket messages which only returns on
  /// TransportMessage: opened with the session once there is one,
  /// and never taken as it arrived then. Also ensures either Messages
  /// or Pings are received at least every 10s.
  ///
  /// For the messages of a login, and of what an onboarding sends
  /// after it: one above [MAX_LOGIN_MESSAGE_SIZE] is refused. The
  /// messages of the connection go through its halves
  /// ([Self::into_connection]).
  pub fn recv_message(
    &mut self,
  ) -> MaybeWithTimeout<
    impl Future<Output = anyhow::Result<TransportMessage>> + Send,
  > {
    MaybeWithTimeout::new(async {
      loop {
        match tokio::time::timeout(
          Duration::from_secs(10),
          self.socket.recv_inner(),
        )
        .await
        .context("Timed out waiting for Ping")??
        {
          WebsocketMessage::Message(message) => {
            let bytes = message.into_vec();
            if bytes.len() > MAX_LOGIN_MESSAGE_SIZE {
              return Err(anyhow!(
                "Received a message of {} bytes before the connection, where none is larger than {MAX_LOGIN_MESSAGE_SIZE} bytes",
                bytes.len()
              ));
            }
            let bytes = match &mut self.state {
              State::Session { session, .. } => {
                session.open(&bytes).context(NOT_OF_THE_SESSION)?
              }
              State::Login | State::Legacy => bytes,
            };
            return EncodedTransportMessage::from_vec(bytes).decode();
          }
          WebsocketMessage::Ping => continue,
          WebsocketMessage::Close => {
            return Err(anyhow!("Connection closed"));
          }
          WebsocketMessage::Closed => {
            return Err(anyhow!("Connection already closed"));
          }
        }
      }
    })
  }

  /// The two halves of the socket for the connection after the
  /// login, each with its direction of the session.
  ///
  /// An error unless a login succeeded on the socket: there is no
  /// connection without one, also not over the session of a
  /// handshake whose key was refused. And none without a session,
  /// other than the one with a side before v2.4 ([Self::legacy]).
  pub fn into_connection(
    self,
  ) -> anyhow::Result<(
    SessionSender<impl WebsocketSender>,
    SessionReceiver<impl WebsocketReceiver>,
  )> {
    let (sealer, opener) = match self.state {
      State::Login
      | State::Session {
        logged_in: false, ..
      } => {
        return Err(anyhow!(NO_LOGIN));
      }
      State::Legacy => (None, None),
      State::Session {
        session,
        logged_in: true,
      } => {
        let (sealer, opener) = session.split();
        (Some(sealer), Some(opener))
      }
    };
    let (sender, receiver) = self.socket.split();
    Ok((
      SessionSender { sender, sealer },
      SessionReceiver { receiver, opener },
    ))
  }
}

const NOT_OF_THE_SESSION: &str = "Received a message which is not the next one of the session with the other side";

const NO_LOGIN: &str =
  "No login succeeded on the socket: it carries no connection";

const STOPPED_READING: &str =
  "The other side stopped reading: nothing more is sent to it";

/// The sending half of a [SessionWebsocket] after the login: seals
/// every message it sends with the session (None: a side before
/// v2.4, see [SessionWebsocket::legacy]).
pub struct SessionSender<S> {
  sender: S,
  sealer: Option<SessionSealer>,
}

impl<S: WebsocketSender> WebsocketSender for SessionSender<S> {
  async fn ping(&mut self) -> anyhow::Result<()> {
    self.sender.ping().await
  }

  async fn send(&mut self, bytes: Bytes) -> anyhow::Result<()> {
    let bytes = match &mut self.sealer {
      Some(sealer) => sealer.seal(&bytes)?.into(),
      None => bytes,
    };
    self.sender.send(bytes).await
  }

  async fn close(&mut self) -> anyhow::Result<()> {
    self.sender.close().await
  }
}

/// The receiving half of a [SessionWebsocket] after the login: opens
/// every message it receives with the session, and fails on one
/// which isn't the next one the other side sent (None: a side before
/// v2.4, see [SessionWebsocket::legacy]).
pub struct SessionReceiver<R> {
  receiver: R,
  opener: Option<SessionOpener>,
}

impl<R: WebsocketReceiver> WebsocketReceiver for SessionReceiver<R> {
  type CloseFrame = R::CloseFrame;

  fn set_cancel(&mut self, cancel: CancellationToken) {
    self.receiver.set_cancel(cancel);
  }

  async fn recv(&mut self) -> anyhow::Result<WebsocketMessage> {
    match (self.receiver.recv().await?, &mut self.opener) {
      (WebsocketMessage::Message(message), Some(opener)) => opener
        .open(&message.into_vec())
        .map(|message| {
          WebsocketMessage::Message(
            EncodedTransportMessage::from_vec(message),
          )
        })
        .context(NOT_OF_THE_SESSION),
      (other, _) => Ok(other),
    }
  }
}

/// A socket a login succeeded on, in a session nobody is on the
/// other side of, for tests which run a connection over a socket of
/// their own.
#[cfg(any(test, feature = "test-util"))]
pub fn test_session<W: Websocket>(socket: W) -> SessionWebsocket<W> {
  let (session, _) = test_sessions();
  SessionWebsocket {
    socket,
    state: State::Session {
      session,
      logged_in: true,
    },
    stuck: false,
  }
}

/// A socket a side before v2.4 logged in on, for tests.
#[cfg(any(test, feature = "test-util"))]
pub fn test_legacy<W: Websocket>(socket: W) -> SessionWebsocket<W> {
  SessionWebsocket {
    socket,
    state: State::Legacy,
    stuck: false,
  }
}

/// The two sessions of a handshake between two new keys: what one
/// seals, the other opens.
#[cfg(any(test, feature = "test-util"))]
pub fn test_sessions() -> (NoiseSession, NoiseSession) {
  use mogh_pki::{
    EncodedKeyPair, PkiKind, mutual::HybridNoiseHandshake,
  };
  let keys = || EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
  let mut initiator = HybridNoiseHandshake::new_initiator(
    keys().private.as_str(),
    b"test",
  )
  .unwrap();
  let mut responder = HybridNoiseHandshake::new_responder(
    keys().private.as_str(),
    b"test",
  )
  .unwrap();
  // Five messages, the initiator's first.
  for _ in 0..2 {
    responder
      .read_message(&initiator.next_message().unwrap())
      .unwrap();
    initiator
      .read_message(&responder.next_message().unwrap())
      .unwrap();
  }
  responder
    .read_message(&initiator.next_message().unwrap())
    .unwrap();
  (
    initiator.into_session().unwrap(),
    responder.into_session().unwrap(),
  )
}
