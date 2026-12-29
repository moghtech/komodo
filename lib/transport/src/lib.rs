use std::{
  net::{IpAddr, SocketAddr},
  str::FromStr,
};

pub mod auth;
pub mod channel;
pub mod timeout;
pub mod websocket;

/// The largest message Core and Periphery send each other, in bytes.
///
/// Both ends refuse to receive a larger websocket message
/// ([MAX_FRAME_SIZE]), so [channel::Sender] refuses to send one: it
/// would never arrive, and the connection drops each time it is sent.
///
/// 16 MiB, the frame limit websocket libraries default to,
/// so a peer on an older version accepts every message too.
pub const MAX_MESSAGE_SIZE: usize = 16 << 20;

/// The largest websocket message both ends receive: a message of
/// [MAX_MESSAGE_SIZE] as the session of the login sends it
/// ([websocket::session]), which adds a tag to each part of it. A
/// peer on an older version sends without a session, so nothing
/// above [MAX_MESSAGE_SIZE].
pub const MAX_FRAME_SIZE: usize =
  mogh_pki::mutual::sealed_len(MAX_MESSAGE_SIZE);

/// - Fixes ws addresses:
///   - `11.11.11.11:9120` => `ws://11.11.11.11:9120`
///   - `server.domain` => `wss://server.domain`
///   - `http://server.domain` => `ws://server.domain`
///   - `https://server.domain` => `wss://server.domain`
pub fn fix_ws_address(address: &str) -> String {
  if address.starts_with("ws://") || address.starts_with("wss://") {
    return address.to_string();
  }
  if let Some(rest) = address.strip_prefix("http://") {
    return format!("ws://{rest}");
  }
  if let Some(rest) = address.strip_prefix("https://") {
    return format!("wss://{rest}");
  }
  // When using direct IPs, always use ws://
  if SocketAddr::from_str(address).is_ok()
    || IpAddr::from_str(address).is_ok()
  {
    return format!("ws://{address}");
  }
  format!("wss://{address}")
}
