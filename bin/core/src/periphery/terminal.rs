use std::{
  pin::Pin,
  task::{self, Poll},
};

use anyhow::Context;
use futures_util::Stream;
use komodo_client::entities::terminal::{
  TerminalStdinMessageVariant, TerminalTarget,
};
use periphery_client::{
  api::terminal::{ConnectTerminal, END_OF_OUTPUT, ExecuteTerminal},
  transport::EncodedTransportMessage,
};
use transport::channel::{Receiver, Sender};
use uuid::Uuid;

use crate::{
  periphery::{PeripheryClient, RegisteredChannel},
  state::periphery_connections,
};

pub struct ConnectTerminalResponse {
  pub channel: Uuid,
  pub sender: Sender<EncodedTransportMessage>,
  pub receiver: Receiver<anyhow::Result<Vec<u8>>>,
}

impl PeripheryClient {
  #[instrument("ConnectTerminal", skip(self), fields(server_id = self.id))]
  pub async fn connect_terminal(
    &self,
    terminal: String,
    target: TerminalTarget,
  ) -> anyhow::Result<ConnectTerminalResponse> {
    tracing::trace!(
      "request | type: ConnectTerminal | Terminal: {terminal} | Target: {target:?}",
    );

    let channel = self
      .request(ConnectTerminal { terminal, target })
      .await
      .context("Failed to create terminal connection")?;

    // Looked up once the request went through: a Periphery which
    // connected again while the request waited for it did so on a new
    // connection, the one the terminal goes over.
    let connection =
      periphery_connections().get(&self.id).await.with_context(
        || format!("No connection found for server {}", self.id),
      )?;

    let (sender, receiver) = transport::channel::channel();
    connection.terminals.insert(channel, sender).await;

    // From here, the terminal's forwarder removes its channel.
    if let Err(e) = connection
      .sender
      .send_terminal(
        channel,
        Ok(vec![TerminalStdinMessageVariant::Begin.as_byte()]),
      )
      .await
    {
      connection.terminals.remove(&channel).await;
      return Err(e.context(
        "Failed to send TerminalMessage Begin byte to begin forwarding.",
      ));
    }

    Ok(ConnectTerminalResponse {
      channel,
      sender: connection.sender.clone(),
      receiver,
    })
  }

  /// Executes command on specified terminal,
  /// and streams the response ending in [KOMODO_EXIT_CODE][komodo_client::entities::KOMODO_EXIT_CODE]
  /// sentinal value as the expected final line of the stream.
  ///
  /// Example final line:
  /// ```text
  /// __KOMODO_EXIT_CODE:0
  /// ```
  ///
  /// This means the command exited with code 0 (success).
  ///
  /// If this value is NOT the final item before stream closes, it means
  /// the terminal exited mid command, before giving status. Example: running `exit`.
  #[instrument("ExecuteTerminal", skip(self), fields(server_id = self.id))]
  pub async fn execute_terminal(
    &self,
    target: TerminalTarget,
    terminal: String,
    command: String,
  ) -> anyhow::Result<
    impl Stream<Item = anyhow::Result<Vec<u8>>> + 'static,
  > {
    trace!(
      "sending request | type: ExecuteTerminal | {target:?} | terminal name: {terminal} | command: {command}",
    );

    let channel = self
      .request(ExecuteTerminal {
        terminal,
        target,
        command,
      })
      .await
      .context("Failed to create execute terminal connection")?;

    // Looked up once the request went through, as for
    // [Self::connect_terminal].
    let connection =
      periphery_connections().get(&self.id).await.with_context(
        || format!("No connection found for server {}", self.id),
      )?;

    let (terminal_sender, terminal_receiver) =
      transport::channel::channel();
    let registered = RegisteredChannel::register(
      connection.terminals.clone(),
      channel,
      terminal_sender,
    )
    .await;

    connection
      .sender
      .send_terminal(
        channel,
        Ok(vec![TerminalStdinMessageVariant::Begin.as_byte()]),
      )
      .await
      .context(
        "Failed to send TerminalTrigger to begin forwarding.",
      )?;

    Ok(ReceiverStream {
      receiver: terminal_receiver,
      _registered: registered,
    })
  }
}

/// The output of an execute terminal. Its channel is taken out of
/// the connection's terminal map when the stream is dropped: at the
/// end of the output, or when its client goes away mid-stream.
pub struct ReceiverStream {
  receiver: Receiver<anyhow::Result<Vec<u8>>>,
  _registered: RegisteredChannel<Sender<anyhow::Result<Vec<u8>>>>,
}

impl Stream for ReceiverStream {
  type Item = anyhow::Result<Vec<u8>>;
  fn poll_next(
    mut self: Pin<&mut Self>,
    cx: &mut task::Context<'_>,
  ) -> Poll<Option<Self::Item>> {
    match self.receiver.poll_recv(cx) {
      Poll::Ready(Some(Ok(bytes)))
        if bytes == END_OF_OUTPUT.as_bytes() =>
      {
        Poll::Ready(None)
      }
      Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(bytes))),
      Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(e))),
      Poll::Ready(None) => Poll::Ready(None),
      Poll::Pending => Poll::Pending,
    }
  }
}
