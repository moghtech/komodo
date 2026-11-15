use std::time::Duration;

use anyhow::{Context, anyhow};
use komodo_client::entities::server::Server;
use periphery_client::CONNECTION_RETRY_SECONDS;
use transport::{
  auth::{
    AddressConnectionIdentifiers, ClientLoginFlow,
    ConnectionIdentifiers,
  },
  fix_ws_address,
  websocket::{
    Websocket, login::LoginWebsocketExt,
    tungstenite::TungsteniteWebsocket,
  },
};

use crate::{
  config::core_connection_query, monitor::refresh_server_cache,
  periphery::PeripheryClient, state::periphery_connections,
};

use super::{PeripheryConnection, PeripheryConnectionArgs};

impl PeripheryConnectionArgs<'_> {
  pub async fn spawn_client_connection(
    self,
    id: String,
  ) -> anyhow::Result<PeripheryClient> {
    let Some(address) = self.address else {
      return Err(anyhow!(
        "Cannot spawn client connection with empty address"
      ));
    };

    let address = fix_ws_address(address);
    let identifiers =
      AddressConnectionIdentifiers::extract(&address)?;
    let query = core_connection_query()?;
    let endpoint = format!("{address}/?{query}");
    let insecure = self.insecure_tls();

    let (connection, mut receiver) =
      periphery_connections().insert(id.clone(), self).await;

    let _id = id.clone();
    tokio::spawn(async move {
      loop {
        let ws = tokio::select! {
          ws = TungsteniteWebsocket::connect_maybe_tls_insecure(
            &endpoint,
            insecure && endpoint.starts_with("wss"),
          ) => ws,
          _ = connection.cancel.cancelled() => {
            break
          }
        };

        let (mut socket, accept) = match ws {
          Ok(res) => res,
          Err(e) => {
            connection.set_error(e.error).await;
            tokio::time::sleep(Duration::from_secs(
              CONNECTION_RETRY_SECONDS,
            ))
            .await;
            continue;
          }
        };

        debug!(
          host = identifiers.host(),
          query = query,
          sec_websocket_accept = accept.to_str().unwrap_or_default(),
          resource_id = connection.args.id,
          "[PERIPHERY AUTH] Zero trust identifiers"
        );

        let identifiers =
          identifiers.build(accept.as_bytes(), query.as_bytes());

        if let Err(e) =
          connection.client_login(&mut socket, identifiers).await
        {
          connection.set_error(e).await;
          tokio::time::sleep(Duration::from_secs(
            CONNECTION_RETRY_SECONDS,
          ))
          .await;
          continue;
        };

        // Waits until after connection is handled then
        // force refreshes the server cache.
        let id = _id.clone();
        tokio::spawn(async move {
          tokio::time::sleep(Duration::from_millis(100)).await;
          let Ok(server) = crate::resource::get::<Server>(&id).await
          else {
            return;
          };
          refresh_server_cache(&server, true).await;
        });

        connection.handle_socket(socket, &mut receiver).await
      }
    });

    Ok(PeripheryClient { id })
  }
}

impl PeripheryConnection {
  /// The Core -> Periphery side only login wrapper.
  ///
  /// Periphery first sends the `V1PasskeyFlow` message, which used to
  /// pick the legacy passkey login, removed in v2.4. A Periphery from
  /// v2.4 on always sends `false`. One before v2.4 with `passkeys`
  /// but no `core_public_keys` configured sends `true`, and is
  /// refused.
  #[instrument(
    "PeripheryLogin",
    skip(self, socket, identifiers),
    fields(
      server_id = self.args.id,
      address = self.args.address,
      direction = "CoreToPeriphery"
    )
  )]
  async fn client_login(
    &self,
    socket: &mut TungsteniteWebsocket,
    identifiers: ConnectionIdentifiers<'_>,
  ) -> anyhow::Result<()> {
    // Get the required auth type
    let v1_passkey_flow =
      socket
        .recv_login_v1_passkey_flow()
        .await
        .context("Failed to receive Login V1PasskeyFlow message")?;

    if v1_passkey_flow {
      let e = anyhow!(
        "Periphery is still configured for legacy passkey login, which Komodo v2.4 \
        removed. Set 'core_public_keys' (PERIPHERY_CORE_PUBLIC_KEYS) instead."
      );
      // Periphery is waiting for the passkey: tell it why none comes.
      if let Err(e) = socket
        .send_login_error(&e)
        .await
        .context("Failed to send login failed to Periphery")
      {
        // Log additional error
        warn!("{e:#}");
      }
      // Close socket
      let _ = socket.close().await;
      return Err(e);
    }

    self
      .handle_login::<_, ClientLoginFlow>(socket, identifiers, true)
      .await
  }
}
