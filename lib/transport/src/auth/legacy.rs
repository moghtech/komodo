//! The login with a side before v2.4: the handshake as those
//! versions do it, which proves each side's X25519 key and ends
//! there. Nothing after it is tied to it, so the connection is as
//! private and whole as the TLS underneath, and no more
//! ([SessionWebsocket::legacy]). It proves no ML-DSA-65 key: a side
//! pinned with one doesn't log in this way.
//!
//! Kept so that Core and Periphery can be updated one after the
//! other. To be removed together with the support for a side before
//! v2.4: see [super] for when a login gets here.

// The handshake those versions do is the one mogh_pki deprecates.
#![allow(deprecated)]

use anyhow::Context;
use mogh_pki::{
  PkiKind, SpkiPublicKey, mutual::MutualNoiseHandshake,
  pq::HybridPublicKey,
};
use periphery_client::transport::LoginMessage;

use crate::websocket::{Websocket, session::SessionWebsocket};

use super::{ConnectionIdentifiers, PublicKeyValidator};

/// The start of the error of a client which couldn't read the
/// server's `m2`: the first message of this handshake authenticated
/// with the prologue, so the one a connection bound to other
/// identifiers (a host, mostly) fails on. Sent to the server as the
/// login error, see [super::is_binding_failure].
pub(super) const READ_M2_FAILED: &str =
  "[Client] Failed to read handshake_m2";

/// The server side, from the first handshake message of a client
/// before v2.4 on.
pub(super) async fn server_login<
  V: PublicKeyValidator,
  W: Websocket,
>(
  socket: &mut SessionWebsocket<W>,
  prologue: &[u8],
  private_key: &str,
  public_key_validator: &V,
  handshake_m1: &[u8],
  client_waits: &mut bool,
) -> anyhow::Result<V::ValidationResult> {
  let mut handshake =
    MutualNoiseHandshake::new_responder(private_key, prologue)
      .context("[Server] Failed to initialize handshake")?;

  handshake
    .read_message(handshake_m1)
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
  *client_waits = false;
  let handshake_m3 = socket
    .recv_login_handshake_bytes()
    .await
    .context("[Server] Failed to get handshake_m3")?;
  *client_waits = true;
  handshake
    .read_message(&handshake_m3)
    .context("[Server] Failed to read handshake_m3")?;

  // Server now has client public key: all this handshake proves
  // (a pin which names an ML-DSA-65 key refuses it).
  let public_key = SpkiPublicKey::from_raw_bytes(
    PkiKind::Mutual,
    handshake.remote_public_key()?,
  )
  .context("[Server] Invalid public key")?;

  public_key_validator
    .validate(HybridPublicKey::classical(public_key))
    .await
}

/// The client side, from the nonce of a server before v2.4 on.
pub(super) async fn client_login<
  V: PublicKeyValidator,
  W: Websocket,
>(
  socket: &mut SessionWebsocket<W>,
  identifiers: ConnectionIdentifiers<'_>,
  prologue: &[u8],
  private_key: &str,
  public_key_validator: &V,
) -> anyhow::Result<V::ValidationResult> {
  let mut handshake =
    MutualNoiseHandshake::new_initiator(private_key, prologue)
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

  // Client now has server public key: all this handshake proves
  // (a pin which names an ML-DSA-65 key refuses it).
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

  socket.logged_in_legacy();
  Ok(validation_result)
}
