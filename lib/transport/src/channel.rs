use std::sync::Arc;

use anyhow::{Context, anyhow};
use encoding::{
  CastBytes as _, Decode as _, Encode, EncodedChannel,
  EncodedJsonMessage, EncodedResponse, JsonMessage, WithChannel,
};
use futures_util::FutureExt;
use periphery_client::transport::{
  EncodedTransportMessage, RequestMessage, ResponseMessage,
  TerminalMessage, TransportMessage,
};
use serde::Serialize;
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{MAX_MESSAGE_SIZE, timeout::MaybeWithTimeout};

const RESPONSE_BUFFER_MAX_LEN: usize = 1_024;

#[derive(Debug)]
pub struct BufferedChannel<T> {
  pub sender: Sender<T>,
  /// Shared, so the receiver can be taken apart from the channel
  /// ([Self::receiver_owned]).
  pub receiver: Arc<Mutex<BufferedReceiver<T>>>,
}

impl<T: Send + Clone> Default for BufferedChannel<T> {
  fn default() -> Self {
    let (sender, receiver) = buffered_channel();
    BufferedChannel {
      sender,
      receiver: Arc::new(receiver.into()),
    }
  }
}

impl<T> BufferedChannel<T> {
  pub fn receiver(
    &self,
  ) -> anyhow::Result<MutexGuard<'_, BufferedReceiver<T>>> {
    self
      .receiver
      .try_lock()
      .context("Receiver is already locked")
  }

  /// The receiver, as [Self::receiver] takes it, held apart from
  /// the channel: whoever takes it can keep it without a reference
  /// to the channel, eg. as the outcome of a step which also looks
  /// the channel up
  /// ([crate::auth::ServerLoginFlow::login_admitting]).
  pub fn receiver_owned(
    &self,
  ) -> anyhow::Result<OwnedMutexGuard<BufferedReceiver<T>>> {
    self
      .receiver
      .clone()
      .try_lock_owned()
      .context("Receiver is already locked")
  }
}

/// Create a channel
pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
  let (sender, receiver) = mpsc::channel(RESPONSE_BUFFER_MAX_LEN);
  (
    Sender(sender),
    Receiver {
      receiver,
      cancel: None,
    },
  )
}

/// Create a buffered channel
pub fn buffered_channel<T: Send + Clone>()
-> (Sender<T>, BufferedReceiver<T>) {
  let (sender, receiver) = channel();
  (sender, BufferedReceiver::new(receiver))
}

#[derive(Debug)]
pub struct Sender<T>(mpsc::Sender<T>);

impl<T> Clone for Sender<T> {
  fn clone(&self) -> Self {
    Self(self.0.clone())
  }
}

impl<T> Sender<T> {
  pub async fn send(&self, data: T) -> anyhow::Result<()> {
    self.0.send(data).await.map_err(|e| anyhow!("{e:?}"))
  }

  /// Sends without waiting for space in the channel. For the loop
  /// draining the channel itself, which waiting would block forever,
  /// and for a loop serving many channels, which waiting on one
  /// would hold up all the others.
  pub fn try_send(&self, data: T) -> Result<(), TrySendError> {
    self.0.try_send(data).map_err(|e| match e {
      mpsc::error::TrySendError::Full(_) => TrySendError::Full,
      mpsc::error::TrySendError::Closed(_) => TrySendError::Closed,
    })
  }
}

/// Why [Sender::try_send] didn't send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrySendError {
  /// The channel is full: its receiver doesn't keep up.
  Full,
  /// The receiver is gone.
  Closed,
}

impl std::fmt::Display for TrySendError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      TrySendError::Full => f.write_str("The channel is full"),
      TrySendError::Closed => f.write_str("The channel is closed"),
    }
  }
}

impl std::error::Error for TrySendError {}

/// A message over [MAX_MESSAGE_SIZE], which the peer refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageTooLarge {
  /// The size of the encoded message, in bytes.
  pub size: usize,
}

impl std::fmt::Display for MessageTooLarge {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "The message ({:.1} MiB) is too large to send over the Core / Periphery connection, the limit is {} MiB",
      self.size as f64 / (1 << 20) as f64,
      MAX_MESSAGE_SIZE >> 20,
    )
  }
}

impl std::error::Error for MessageTooLarge {}

/// Encodes a message, refusing one over [MAX_MESSAGE_SIZE]. The
/// peer drops the connection on such a message, and as a message
/// which failed to send is sent again first after the reconnect,
/// nothing queued behind it would arrive either.
pub fn encode_message(
  message: impl Encode<EncodedTransportMessage>,
) -> Result<EncodedTransportMessage, MessageTooLarge> {
  let bytes = message.encode().into_vec();
  if bytes.len() > MAX_MESSAGE_SIZE {
    return Err(MessageTooLarge { size: bytes.len() });
  }
  Ok(EncodedTransportMessage::from_vec(bytes))
}

impl Sender<EncodedTransportMessage> {
  /// Errors without sending a message over [MAX_MESSAGE_SIZE].
  pub async fn send_message(
    &self,
    message: impl Encode<EncodedTransportMessage>,
  ) -> anyhow::Result<()> {
    self.send(encode_message(message)?).await
  }

  pub async fn send_request<'a, T: Serialize + Send>(
    &self,
    channel: Uuid,
    request: &'a T,
  ) -> anyhow::Result<()>
  where
    &'a T: Send,
  {
    let json = JsonMessage(request).encode()?;
    self.send_message(RequestMessage::new(channel, json)).await
  }

  pub async fn send_in_progress(
    &self,
    channel: Uuid,
  ) -> anyhow::Result<()> {
    self
      .send_message(ResponseMessage::new(
        channel,
        encoding::Response::Pending.encode(),
      ))
      .await
  }

  /// Sent while the request is pending, see [encoding::Response::Progress].
  pub async fn send_progress<'a, T: Serialize + Send>(
    &self,
    channel: Uuid,
    progress: &'a T,
  ) -> anyhow::Result<()>
  where
    &'a T: Send,
  {
    let json = JsonMessage(progress).encode()?;
    self
      .send_message(ResponseMessage::new(
        channel,
        encoding::Response::Progress(json).encode(),
      ))
      .await
  }

  /// A response over [MAX_MESSAGE_SIZE] is answered with an error
  /// instead, as the requester waits on the channel for it, and the
  /// call errors with why.
  pub async fn send_response(
    &self,
    channel: Uuid,
    response: EncodedResponse<EncodedJsonMessage>,
  ) -> anyhow::Result<()> {
    match encode_message(ResponseMessage::new(channel, response)) {
      Ok(message) => self.send(message).await,
      Err(too_large) => {
        let e = anyhow::Error::from(too_large)
          .context("Failed to send the response");
        // Only fails when the connection is gone,
        // which the caller learns from its next send.
        let _ = self
          .send_message(ResponseMessage::new(channel, (&e).encode()))
          .await;
        Err(e)
      }
    }
  }

  /// Terminal data over [MAX_MESSAGE_SIZE] is answered with an error
  /// on the channel instead, and the call errors with why.
  pub async fn send_terminal(
    &self,
    channel: Uuid,
    data: anyhow::Result<Vec<u8>>,
  ) -> anyhow::Result<()> {
    match encode_message(TerminalMessage::new(channel, data)) {
      Ok(message) => self.send(message).await,
      Err(too_large) => {
        let e = anyhow::Error::from(too_large)
          .context("Failed to send the terminal data");
        // Only fails when the connection is gone,
        // which the caller learns from its next send.
        let _ = self
          .send_message(TerminalMessage::new(
            channel,
            Err(anyhow!("{e:#}")),
          ))
          .await;
        Err(e)
      }
    }
  }

  pub async fn send_terminal_exited(
    &self,
    channel: Uuid,
  ) -> anyhow::Result<()> {
    self
      .send_message(TerminalMessage::new(
        channel,
        Err(anyhow!("pty exited")),
      ))
      .await
  }
}

#[derive(Debug)]
pub struct Receiver<T> {
  receiver: mpsc::Receiver<T>,
  cancel: Option<CancellationToken>,
}

impl<T: Send> Receiver<T> {
  pub fn set_cancel(&mut self, cancel: CancellationToken) {
    self.cancel = Some(cancel);
  }

  pub fn poll_recv(
    &mut self,
    cx: &mut std::task::Context<'_>,
  ) -> std::task::Poll<Option<T>> {
    if let Some(cancel) = &self.cancel
      && cancel.is_cancelled()
    {
      return std::task::Poll::Ready(None);
    }
    self.receiver.poll_recv(cx)
  }

  pub fn recv(
    &mut self,
  ) -> MaybeWithTimeout<impl Future<Output = anyhow::Result<T>> + Send>
  {
    MaybeWithTimeout::new(async {
      let recv = self
        .receiver
        .recv()
        .map(|res| res.context("Channel is permanently closed"));
      if let Some(cancel) = &self.cancel {
        tokio::select! {
          message = recv => message,
          _ = cancel.cancelled() => Err(anyhow!("Stream cancelled"))
        }
      } else {
        recv.await
      }
    })
  }
}

/// Control when the latest message is dropped, in case it must be re-transmitted.
#[derive(Debug)]
pub struct BufferedReceiver<T> {
  receiver: Receiver<T>,
  buffer: Option<T>,
  /// How often the buffered message was handed out to send.
  sends: u8,
}

impl<T: Send + Clone> BufferedReceiver<T> {
  pub fn new(receiver: Receiver<T>) -> BufferedReceiver<T> {
    BufferedReceiver {
      receiver,
      buffer: None,
      sends: 0,
    }
  }

  pub fn set_cancel(&mut self, cancel: CancellationToken) {
    self.receiver.set_cancel(cancel);
  }

  /// - If 'buffer: Some(bytes)':
  ///   - Immediately returns borrow of buffer.
  /// - Else:
  ///   - Wait for next item.
  ///   - store in buffer.
  ///   - return borrow of buffer.
  pub fn recv(
    &mut self,
  ) -> MaybeWithTimeout<impl Future<Output = anyhow::Result<T>> + Send>
  {
    MaybeWithTimeout::new(async {
      if let Some(buffer) = self.buffer.clone() {
        self.sends = self.sends.saturating_add(1);
        Ok(buffer)
      } else {
        let message = self.receiver.recv().await?;
        self.buffer = Some(message.clone());
        self.sends = 1;
        Ok(message)
      }
    })
  }

  /// Clears buffer.
  /// Should be called after transmission confirmed.
  pub fn clear_buffer(&mut self) {
    self.buffer = None;
    self.sends = 0;
  }

  /// Takes the buffered message once it was handed out to send twice
  /// without arriving: sent, the send failed, and its resend after
  /// the reconnect failed too. Its channel is to be answered with an
  /// error ([UndeliveredMessage]). Resending it forever would hold
  /// back every message queued behind it, eg. when it takes longer
  /// to arrive over a slow link than the peer waits for a message.
  ///
  /// Call after a send fails, and before sending on a new connection:
  /// a send cut off by the connection closing fails without an error.
  pub fn take_undelivered(&mut self) -> Option<T> {
    if self.sends < 2 {
      return None;
    }
    self.sends = 0;
    self.buffer.take()
  }
}

/// The channel of a message which [BufferedReceiver::take_undelivered]
/// gave up on. Whoever waits on the channel is answered with
/// [UndeliveredMessage::error], rather than left waiting until it
/// times out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndeliveredMessage {
  /// A request: the requester waits on the channel for the response.
  Request(Uuid),
  /// A response: the requester waits on the channel for it.
  Response(Uuid),
  /// Terminal data.
  Terminal(Uuid),
}

impl UndeliveredMessage {
  /// None for the messages which need no answer: login messages,
  /// in progress pings (the response follows them), and errors,
  /// which an answer would only repeat.
  pub fn of(
    message: EncodedTransportMessage,
  ) -> Option<UndeliveredMessage> {
    match message.decode().ok()? {
      TransportMessage::Request(message) => {
        let WithChannel { channel, .. } =
          EncodedChannel::<Vec<u8>>::from_vec(message.into_vec())
            .decode()
            .ok()?;
        Some(UndeliveredMessage::Request(channel))
      }
      TransportMessage::Response(message) => {
        let WithChannel { channel, data } =
          message.decode().ok()?.into_inner();
        // Ok(None) is an in progress ping.
        matches!(data.decode(), Ok(Some(_)))
          .then_some(UndeliveredMessage::Response(channel))
      }
      TransportMessage::Terminal(message) => {
        let WithChannel { channel, data } = message.decode().ok()?;
        data
          .is_ok()
          .then_some(UndeliveredMessage::Terminal(channel))
      }
      TransportMessage::Login(_) => None,
    }
  }

  /// The error the channel is answered with.
  pub fn error(&self) -> anyhow::Error {
    let message = match self {
      UndeliveredMessage::Request(_) => "The request",
      UndeliveredMessage::Response(_) => "The response",
      UndeliveredMessage::Terminal(_) => "The terminal data",
    };
    anyhow!(
      "{message} failed to send over the Core / Periphery connection, also after reconnecting, and was dropped. A large message can take longer to arrive over a slow connection than the other side waits."
    )
  }

  /// The message answering the channel with [Self::error], to send
  /// to the peer waiting on it. None for a request, whose requester
  /// waits on this side of the connection.
  pub fn answer(&self) -> Option<EncodedTransportMessage> {
    match self {
      UndeliveredMessage::Request(_) => None,
      UndeliveredMessage::Response(channel) => Some(
        ResponseMessage::new(*channel, (&self.error()).encode())
          .encode(),
      ),
      UndeliveredMessage::Terminal(channel) => Some(
        TerminalMessage::new(*channel, Err(self.error())).encode(),
      ),
    }
  }
}

#[cfg(test)]
mod tests {
  use encoding::Response;
  use periphery_client::transport::LoginMessage;

  use super::*;

  #[tokio::test]
  async fn try_send_tells_full_from_closed() {
    let (sender, receiver) = channel::<u8>();
    for _ in 0..RESPONSE_BUFFER_MAX_LEN {
      sender.try_send(1).unwrap();
    }
    assert_eq!(sender.try_send(1), Err(TrySendError::Full));
    drop(receiver);
    assert_eq!(sender.try_send(1), Err(TrySendError::Closed));
  }

  #[test]
  fn messages_over_the_limit_are_not_encoded() {
    let channel = Uuid::new_v4();
    let response = |len: usize| {
      ResponseMessage::new(
        channel,
        Response::Ok(EncodedJsonMessage::from_vec(vec![b'a'; len]))
          .encode(),
      )
    };
    // Response tag + channel + transport tag.
    let overhead = 1 + 16 + 1;
    let at_limit =
      encode_message(response(MAX_MESSAGE_SIZE - overhead))
        .expect("a message at the limit is sent");
    assert_eq!(at_limit.into_vec().len(), MAX_MESSAGE_SIZE);
    let e = encode_message(response(MAX_MESSAGE_SIZE - overhead + 1))
      .expect_err("a message over the limit is refused");
    assert_eq!(e.size, MAX_MESSAGE_SIZE + 1);
    assert!(e.to_string().contains("the limit is 16 MiB"), "{e}");
  }

  #[tokio::test]
  async fn a_response_over_the_limit_is_answered_with_an_error() {
    let (sender, mut receiver) = channel::<EncodedTransportMessage>();
    let channel = Uuid::new_v4();
    let too_large =
      EncodedJsonMessage::from_vec(vec![b'a'; MAX_MESSAGE_SIZE]);
    let e = sender
      .send_response(channel, Response::Ok(too_large).encode())
      .await
      .expect_err("the caller learns the response wasn't sent");
    assert!(format!("{e:#}").contains("too large"), "{e:#}");

    // The requester gets the error on its channel instead.
    let TransportMessage::Response(answer) =
      receiver.recv().await.unwrap().decode().unwrap()
    else {
      panic!("expected a response");
    };
    let WithChannel {
      channel: answered,
      data,
    } = answer.decode().unwrap().into_inner();
    assert_eq!(answered, channel);
    let e = data.decode().expect_err("the answer is an error");
    assert!(format!("{e:#}").contains("too large"), "{e:#}");
  }

  #[tokio::test]
  async fn terminal_data_over_the_limit_is_answered_with_an_error() {
    let (sender, mut receiver) = channel::<EncodedTransportMessage>();
    let channel = Uuid::new_v4();
    sender
      .send_terminal(channel, Ok(vec![b'a'; MAX_MESSAGE_SIZE]))
      .await
      .expect_err("the caller learns the data wasn't sent");
    let TransportMessage::Terminal(answer) =
      receiver.recv().await.unwrap().decode().unwrap()
    else {
      panic!("expected terminal data");
    };
    let WithChannel {
      channel: answered,
      data,
    } = answer.decode().unwrap();
    assert_eq!(answered, channel);
    assert!(data.is_err());
  }

  #[tokio::test]
  async fn a_request_over_the_limit_is_not_sent() {
    let (sender, mut receiver) = channel::<EncodedTransportMessage>();
    let request = std::collections::HashMap::from([(
      "contents",
      "a".repeat(MAX_MESSAGE_SIZE),
    )]);
    sender
      .send_request(Uuid::new_v4(), &request)
      .await
      .expect_err("the requester gets the error");
    drop(sender);
    assert!(receiver.recv().await.is_err(), "nothing was queued");
  }

  #[tokio::test]
  async fn a_message_is_resent_once_then_dropped() {
    let (sender, receiver) = buffered_channel::<u8>();
    let mut receiver = receiver;
    sender.send(1).await.unwrap();
    sender.send(2).await.unwrap();

    assert_eq!(receiver.recv().await.unwrap(), 1);
    // The first failure keeps it for the resend after the reconnect.
    assert_eq!(receiver.take_undelivered(), None);
    assert_eq!(receiver.recv().await.unwrap(), 1);
    // The resend failing drops it, so the next message goes out.
    assert_eq!(receiver.take_undelivered(), Some(1));
    assert_eq!(receiver.take_undelivered(), None);
    assert_eq!(receiver.recv().await.unwrap(), 2);
    // The next message gets its own resend.
    assert_eq!(receiver.take_undelivered(), None);
    assert_eq!(receiver.recv().await.unwrap(), 2);
    receiver.clear_buffer();
    // Nothing buffered, nothing to give up on.
    assert_eq!(receiver.take_undelivered(), None);
  }

  /// A send cut off by the connection closing never reaches the
  /// error handling: the check before the next connection's sends
  /// gives up on it all the same.
  #[tokio::test]
  async fn a_resend_cut_off_by_the_connection_closing_is_dropped() {
    let (sender, mut receiver) = buffered_channel::<u8>();
    sender.send(1).await.unwrap();
    // First connection: handed out, then the connection closes.
    assert_eq!(receiver.recv().await.unwrap(), 1);
    // Second connection: resent, and cut off again.
    assert_eq!(receiver.take_undelivered(), None);
    assert_eq!(receiver.recv().await.unwrap(), 1);
    // Third connection.
    assert_eq!(receiver.take_undelivered(), Some(1));
  }

  #[tokio::test]
  async fn a_resent_message_which_arrives_is_kept_until_sent() {
    let (sender, mut receiver) = buffered_channel::<u8>();
    sender.send(1).await.unwrap();
    sender.send(2).await.unwrap();
    assert_eq!(receiver.recv().await.unwrap(), 1);
    assert_eq!(receiver.take_undelivered(), None);
    // The resend arrives.
    assert_eq!(receiver.recv().await.unwrap(), 1);
    receiver.clear_buffer();
    assert_eq!(receiver.take_undelivered(), None);
    // A later failure of the next message starts over.
    assert_eq!(receiver.recv().await.unwrap(), 2);
    assert_eq!(receiver.take_undelivered(), None);
    assert_eq!(receiver.recv().await.unwrap(), 2);
  }

  #[test]
  fn undelivered_messages_are_answered_by_kind() {
    let channel = Uuid::new_v4();

    let request = RequestMessage::new(
      channel,
      JsonMessage(&std::collections::HashMap::from([(
        "type",
        "GetHealth",
      )]))
      .encode()
      .unwrap(),
    )
    .encode();
    let undelivered = UndeliveredMessage::of(request).unwrap();
    assert_eq!(undelivered, UndeliveredMessage::Request(channel));
    // The requester is on this side of the connection.
    assert!(undelivered.answer().is_none());

    let response = ResponseMessage::new(
      channel,
      Response::Ok(EncodedJsonMessage::from_vec(b"{}".to_vec()))
        .encode(),
    )
    .encode();
    let undelivered = UndeliveredMessage::of(response).unwrap();
    assert_eq!(undelivered, UndeliveredMessage::Response(channel));
    let TransportMessage::Response(answer) =
      undelivered.answer().unwrap().decode().unwrap()
    else {
      panic!("expected a response");
    };
    let WithChannel {
      channel: answered,
      data,
    } = answer.decode().unwrap().into_inner();
    assert_eq!(answered, channel);
    assert!(data.decode().is_err());

    let terminal =
      TerminalMessage::new(channel, Ok(vec![1])).encode();
    let undelivered = UndeliveredMessage::of(terminal).unwrap();
    assert_eq!(undelivered, UndeliveredMessage::Terminal(channel));
    let TransportMessage::Terminal(answer) =
      undelivered.answer().unwrap().decode().unwrap()
    else {
      panic!("expected terminal data");
    };
    let WithChannel {
      channel: answered,
      data,
    } = answer.decode().unwrap();
    assert_eq!(answered, channel);
    assert!(data.is_err());
  }

  #[test]
  fn pings_errors_and_logins_need_no_answer() {
    let channel = Uuid::new_v4();
    let ping = ResponseMessage::new(
      channel,
      Response::<EncodedJsonMessage>::Pending.encode(),
    )
    .encode();
    assert_eq!(UndeliveredMessage::of(ping), None);

    let error =
      ResponseMessage::new(channel, (&anyhow!("failed")).encode())
        .encode();
    assert_eq!(UndeliveredMessage::of(error), None);
    // So an answer which fails to send in turn ends there.
    let answer =
      UndeliveredMessage::Response(channel).answer().unwrap();
    assert_eq!(UndeliveredMessage::of(answer), None);
    let answer =
      UndeliveredMessage::Terminal(channel).answer().unwrap();
    assert_eq!(UndeliveredMessage::of(answer), None);

    let login = LoginMessage::Success.encode();
    assert_eq!(UndeliveredMessage::of(login), None);
  }
}
