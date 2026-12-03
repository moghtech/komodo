use std::{sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use encoding::Decode as _;
use mogh_cache::CloneCache;
use mogh_resolver::HasResponse;
use periphery_client::api;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use transport::channel::channel;
use uuid::Uuid;

use crate::{
  connection::{PeripheryConnection, PeripheryConnectionArgs},
  state::periphery_connections,
};

pub mod terminal;

/// Sends requests over the current connection of a Server (or
/// Builder). It holds only the id: each request looks the connection
/// up and registers its response channel on that same connection,
/// which may have been replaced since the client was created.
#[derive(Debug)]
pub struct PeripheryClient {
  /// Usually the server id
  pub id: String,
}

impl PeripheryClient {
  pub async fn new(
    args: PeripheryConnectionArgs<'_>,
  ) -> anyhow::Result<PeripheryClient> {
    let connections = periphery_connections();

    let id = args.id.to_string();

    // Spawn client side connection if one doesn't exist.
    let Some(connection) = connections.get(&id).await else {
      if args.address.is_none() {
        return Err(anyhow!("Server {id} is not connected"));
      }
      return args.spawn_client_connection(id.clone()).await;
    };

    // Ensure the connection args are unchanged.
    if args.matches(&connection.args)
      || connection.logged_in_key_still_accepted(args)
    {
      return Ok(PeripheryClient { id });
    }

    // The args have changed.
    if args.address.is_none() {
      // Periphery -> Core connection
      // Remove this connection, wait and see if client reconnects
      connections.remove(&id).await;
      tokio::time::sleep(Duration::from_millis(500)).await;
      if connections.get(&id).await.is_none() {
        return Err(anyhow!("Server {id} is not connected"));
      }
      Ok(PeripheryClient { id })
    } else {
      // Core -> Periphery connection
      args.spawn_client_connection(id.clone()).await
    }
  }

  pub async fn cleanup(self) -> Option<Arc<PeripheryConnection>> {
    periphery_connections().remove(&self.id).await
  }

  pub async fn health_check(&self) -> anyhow::Result<()> {
    self.request(api::GetHealth {}).await?;
    Ok(())
  }

  pub async fn request<T>(
    &self,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    self.request_on(Uuid::new_v4(), request).await
  }

  /// [Self::request], on the response channel `channel_id` chosen by
  /// the caller, which must be unique (a fresh [Uuid::new_v4]).
  /// Periphery handles the request by that id: a deploy is
  /// registered by it there, so a cancel can name the deploy it is
  /// for ([api::CancelDeploy::request]).
  pub async fn request_on<T>(
    &self,
    channel_id: Uuid,
    request: T,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    let connection =
      periphery_connections().get(&self.id).await.with_context(
        || format!("No connection found for server {}", self.id),
      )?;

    // Polls connected 3 times before bailing
    connection.bail_if_not_connected().await?;

    let (response_sender, mut response_receiever) = channel();
    // On the connection the request goes out on, where Periphery's
    // response comes back.
    let registered = RegisteredChannel::register(
      connection.responses.clone(),
      channel_id,
      response_sender,
    )
    .await;

    if let Err(e) = connection
      .sender
      .send_request(
        channel_id,
        &json!({
          "type": T::req_type(),
          "params": request
        }),
      )
      .await
      .context("Failed to send request over channel")
    {
      registered.remove().await;
      return Err(e);
    }

    let res = async {
      // Poll for the associated response
      loop {
        let message = response_receiever
          .recv()
          // Periphery request handler sends pings every 4s
          // *on this channel specifically* so Core knows
          // request is being processed. Hardcoded 11s
          // allows for missed 5s ping due to network reconnect.
          .with_timeout(Duration::from_secs(10))
          .await?;

        let Some(message) = message.decode()? else {
          // Just a ping from periphery request handler
          continue;
        };

        return message.decode();
      }
    }
    .await;

    registered.remove().await;

    res
  }
}

/// A channel registered in a connection's channel map ([ResponseChannels],
/// [TerminalChannels](crate::connection::TerminalChannels)), which
/// takes it out again when dropped: also when the future waiting on
/// it is dropped mid-request (a cancelled Build, a timeout around the
/// request, an api handler whose client went away), which would
/// otherwise leave it in the map for the life of the connection.
pub struct RegisteredChannel<T: Clone + Send + Sync + 'static> {
  channels: Arc<CloneCache<Uuid, T>>,
  channel: Uuid,
  removed: bool,
}

impl<T: Clone + Send + Sync + 'static> RegisteredChannel<T> {
  pub async fn register(
    channels: Arc<CloneCache<Uuid, T>>,
    channel: Uuid,
    sender: T,
  ) -> Self {
    channels.insert(channel, sender).await;
    RegisteredChannel {
      channels,
      channel,
      removed: false,
    }
  }

  /// Takes the channel out of the map now.
  pub async fn remove(mut self) {
    self.channels.remove(&self.channel).await;
    self.removed = true;
  }
}

impl<T: Clone + Send + Sync + 'static> Drop for RegisteredChannel<T> {
  fn drop(&mut self) {
    if self.removed {
      return;
    }
    // Dropping needs no runtime: then there is no map left to clean.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
      return;
    };
    let channels = self.channels.clone();
    let channel = self.channel;
    runtime.spawn(async move {
      channels.remove(&channel).await;
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn requests_register_on_the_connection_they_send_on() {
    use encoding::{
      CastBytes as _, Encode as _, EncodedChannel,
      EncodedJsonMessage, Response, WithChannel,
    };
    use komodo_client::entities::builder::UrlBuilderConfig;
    use periphery_client::transport::{
      ResponseMessage, TransportMessage,
    };

    let id = format!("server-{}", Uuid::new_v4());
    let config = UrlBuilderConfig::default();
    let args =
      PeripheryConnectionArgs::from_url_builder(&id, &config);
    let connections = periphery_connections();
    let (_old, _old_receiver) =
      connections.insert(id.clone(), args).await;
    // Created while the first connection is current.
    let client = PeripheryClient { id: id.clone() };

    // Replaced by a fresh connection, without carrying its channel
    // maps over (eg. removed first, as for changed inbound args).
    connections.remove(&id).await;
    let (new, mut new_receiver) =
      connections.insert(id.clone(), args).await;
    new.set_connected(true);

    let request =
      tokio::spawn(
        async move { client.request(api::GetHealth {}).await },
      );

    // The request goes out on the new connection...
    let message = tokio::time::timeout(
      Duration::from_secs(5),
      new_receiver.recv(),
    )
    .await
    .unwrap()
    .unwrap();
    let TransportMessage::Request(message) =
      message.decode().unwrap()
    else {
      panic!("expected a request");
    };
    let WithChannel { channel, .. } =
      EncodedChannel::<Vec<u8>>::from_vec(message.into_vec())
        .decode()
        .unwrap();

    // ...and its response, back on it, reaches the request.
    let response = ResponseMessage::new(
      channel,
      Response::Ok(EncodedJsonMessage::from_vec(b"{}".to_vec()))
        .encode(),
    )
    .encode()
    .decode()
    .unwrap();
    new.handle_incoming_message(response).await;
    tokio::time::timeout(Duration::from_secs(5), request)
      .await
      .expect("the response didn't reach the request")
      .unwrap()
      .unwrap();
    assert!(new.responses.get(&channel).await.is_none());

    connections.remove(&id).await;
  }

  #[tokio::test]
  async fn a_dropped_registration_takes_its_channel_out() {
    let channels = Arc::new(CloneCache::<Uuid, u8>::default());

    let channel = Uuid::new_v4();
    let registered =
      RegisteredChannel::register(channels.clone(), channel, 1).await;
    assert_eq!(channels.get(&channel).await, Some(1));
    registered.remove().await;
    assert_eq!(channels.get(&channel).await, None);

    // Eg. the future of a request dropped while it waits.
    let channel = Uuid::new_v4();
    let request = async {
      let _registered =
        RegisteredChannel::register(channels.clone(), channel, 1)
          .await;
      std::future::pending::<()>().await;
    };
    let _ =
      tokio::time::timeout(Duration::from_millis(10), request).await;
    // Removed by a spawned task.
    for _ in 0..100 {
      if channels.get(&channel).await.is_none() {
        return;
      }
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the dropped registration left its channel");
  }
}
