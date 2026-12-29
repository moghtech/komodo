//! The login messages of a [SessionWebsocket].

use anyhow::anyhow;
use encoding::{Decode as _, Encode as _};
use mogh_pki::SpkiPublicKey;
use periphery_client::transport::{
  EncodedLoginMessage, LoginMessage, TransportMessage,
};

use crate::{
  auth::AUTH_TIMEOUT,
  websocket::{Websocket, session::SessionWebsocket},
};

/// The most text which is kept of an error from reading a login
/// message (a note that it was cut comes behind it): several times
/// the longest a login gives (some hundred bytes). It is mostly the
/// text of the login error the other side sent, which nobody logged
/// in wrote: it goes into this side's error, from there into its log
/// and the error of the Server, and back to the other side in this
/// side's own login error.
pub const MAX_LOGIN_ERROR_TEXT: usize = 2048;

/// The login message, or the error it holds or fails to decode with,
/// bounded ([bounded]).
fn decode(
  message: EncodedLoginMessage,
) -> anyhow::Result<LoginMessage> {
  message.decode().map_err(bounded)
}

/// An error from reading a login message as it is, unless its text
/// is longer than [MAX_LOGIN_ERROR_TEXT] or holds characters which
/// are written out ([written_out]). Then it is one message: the
/// text with these characters written out, cut to that length.
fn bounded(e: anyhow::Error) -> anyhow::Error {
  let text = format!("{e:#}");
  if text.len() <= MAX_LOGIN_ERROR_TEXT
    && !text.chars().any(written_out)
  {
    return e;
  }
  let mut kept = String::new();
  // How much of the text as it was read is in `kept`.
  let mut read = 0;
  for c in text.chars() {
    let before = kept.len();
    if written_out(c) {
      kept.extend(c.escape_default());
    } else {
      kept.push(c);
    }
    if kept.len() > MAX_LOGIN_ERROR_TEXT {
      kept.truncate(before);
      break;
    }
    read += c.len_utf8();
  }
  if read < text.len() {
    anyhow!("{kept} [cut after {read} of {} bytes]", text.len())
  } else {
    anyhow!(kept)
  }
}

/// Whether a character of such a text is written out (`\n`,
/// `\u{202e}`) where the text is kept: one which moves what is shown
/// after it. A control character (a line break starts a line of its
/// own in the log), a line or paragraph separator, or a mark which
/// changes the direction of the text.
fn written_out(c: char) -> bool {
  c.is_control()
    || matches!(
      c,
      '\u{061C}'
        | '\u{200E}'
        | '\u{200F}'
        | '\u{2028}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}'
    )
}

impl<W: Websocket> SessionWebsocket<W> {
  pub async fn send_login_error(
    &mut self,
    e: &anyhow::Error,
  ) -> anyhow::Result<()> {
    let message =
      TransportMessage::Login(EncodedLoginMessage::from(e.encode()));
    self.send_message(message).await
  }

  pub async fn recv_login_message(
    &mut self,
  ) -> anyhow::Result<LoginMessage> {
    let TransportMessage::Login(message) =
      self.recv_message().with_timeout(AUTH_TIMEOUT).await?
    else {
      return Err(anyhow!(
        "Expected Login message, got other message type"
      ));
    };
    decode(message)
  }

  /// The login error the other side sends next: its answer to a
  /// login this side refused while it was waiting for a message.
  /// None when nothing arrives in time, or something else does
  /// (which is taken off the socket all the same).
  pub async fn recv_login_error(&mut self) -> Option<anyhow::Error> {
    let Ok(TransportMessage::Login(message)) =
      self.recv_message().with_timeout(AUTH_TIMEOUT).await
    else {
      return None;
    };
    decode(message).err()
  }

  pub async fn recv_login_success(&mut self) -> anyhow::Result<()> {
    let LoginMessage::Success = self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login Success message, got other message type"
      ));
    };
    Ok(())
  }

  pub async fn recv_login_nonce(
    &mut self,
  ) -> anyhow::Result<[u8; 32]> {
    let LoginMessage::Nonce(nonce) =
      self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login Nonce message, got other message type"
      ));
    };
    Ok(nonce)
  }

  pub async fn recv_login_handshake_bytes(
    &mut self,
  ) -> anyhow::Result<Vec<u8>> {
    let LoginMessage::Handshake(bytes) =
      self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login Handshake message, got other message type"
      ));
    };
    Ok(bytes)
  }

  pub async fn recv_login_onboarding_flow(
    &mut self,
  ) -> anyhow::Result<bool> {
    let LoginMessage::OnboardingFlow(onboarding_flow) =
      self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login OnboardingFlow message, got other message type"
      ));
    };
    Ok(onboarding_flow)
  }

  pub async fn recv_login_public_key(
    &mut self,
  ) -> anyhow::Result<SpkiPublicKey> {
    let LoginMessage::PublicKey(public_key) =
      self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login PublicKey message, got other message type"
      ));
    };
    Ok(public_key)
  }

  pub async fn recv_login_v1_passkey_flow(
    &mut self,
  ) -> anyhow::Result<bool> {
    let LoginMessage::V1PasskeyFlow(v1_passkey_flow) =
      self.recv_login_message().await?
    else {
      return Err(anyhow!(
        "Expected Login V1PasskeyFlow message, got other message type"
      ));
    };
    Ok(v1_passkey_flow)
  }
}
