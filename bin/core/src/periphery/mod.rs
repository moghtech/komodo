use std::{sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use encoding::{Decode as _, Response};
use komodo_client::entities::update::{Log, Update};
use mogh_cache::CloneCache;
use mogh_resolver::HasResponse;
use periphery_client::api;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::mpsc;
use transport::channel::channel;
use uuid::Uuid;

use crate::{
  connection::{PeripheryConnection, PeripheryConnectionArgs},
  helpers::update::update_update_without_send,
  state::periphery_connections,
};

pub mod terminal;

/// Where the logs of a request's commands go while they run
/// ([PeripheryClient::request_with_live_logs]).
pub struct LiveLogs<'a> {
  /// Written with the logs, without sending it to clients: the open
  /// Update polls while it is in progress.
  pub update: &'a Update,
  /// Applied to each log before it is written, like to the final
  /// logs of the request.
  pub mask: &'a (dyn Fn(&mut [Log]) + Send + Sync),
}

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

    loop {
      // Spawn client side connection if one doesn't exist.
      let Some(connection) = connections.get(&id).await else {
        if args.address.is_some() {
          return args.spawn_client_connection(id.clone()).await;
        }
        // Periphery -> Core connection: none while its Periphery logs
        // in again after Core ended the one the Server's keys no
        // longer accept (below). The request waits for that login as
        // long as the one which ended the connection: it found the
        // connection of the login, and waited for it, when a login
        // took the Server's place as it started. No login expected:
        // it fails at once.
        let Some(deadline) = connections.relogin_deadline(&id) else {
          return Err(anyhow!("Server {id} is not connected"));
        };
        connections.wait_connected(&id, deadline).await?;
        return Ok(PeripheryClient { id });
      };

      // Ensure the connection args are unchanged.
      if connection.serves(args) {
        // While its Periphery logs in again (above), the connection
        // can be one a refused try left, which is not connected
        // ([crate::connection::PeripheryConnections::set_login_error]):
        // the login replaces it, so the request waits for that here.
        if args.address.is_none()
          && !connection.connected()
          && let Some(deadline) = connections.relogin_deadline(&id)
        {
          connections.wait_connected(&id, deadline).await?;
        }
        return Ok(PeripheryClient { id });
      }

      // The args have changed.
      if args.address.is_some() {
        // Core -> Periphery connection
        return args.spawn_client_connection(id.clone()).await;
      }
      // Periphery -> Core connection: ended, for its Periphery to log
      // in again against the args saved now (eg. the key a rotation
      // switched it to). The request waits for that login.
      if let Some(deadline) =
        connections.remove_stale(&connection).await
      {
        connections.wait_connected(&id, deadline).await?;
        return Ok(PeripheryClient { id });
      }
      // Not the Server's connection anymore: a login which took its
      // place since it was read stays, and the request looks again.
      // It comes back here only for a login which went through (a
      // Periphery with a key the Server accepted) and is stale too.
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
    self.request_inner(channel_id, request, None).await
  }

  /// Like [Self::request], and adds the logs of commands
  /// Periphery sends while they run to the update.
  pub async fn request_with_live_logs<T>(
    &self,
    request: T,
    live: Option<LiveLogs<'_>>,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    self
      .request_on_with_live_logs(Uuid::new_v4(), request, live)
      .await
  }

  /// [Self::request_with_live_logs], on the response channel
  /// `channel_id`, see [Self::request_on].
  pub async fn request_on_with_live_logs<T>(
    &self,
    channel_id: Uuid,
    request: T,
    live: Option<LiveLogs<'_>>,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    // The requests (eg. a Stack with its files) are boxed: the futures
    // of the executions awaiting them are large enough already, and
    // nest deep (eg. in a Procedure).
    // Only an Update stored in the database can show them.
    let Some(LiveLogs { update, mask }) =
      live.filter(|live| !live.update.id.is_empty())
    else {
      return Box::pin(self.request_on(channel_id, request)).await;
    };
    let (live_log, mut live_logs) = mpsc::channel(10);
    let mut res = Box::pin(self.request_inner(
      channel_id,
      request,
      Some(live_log),
    ));
    let mut update = update.clone();
    let prev_len = update.logs.len();
    loop {
      tokio::select! {
        res = &mut res => {
          // The logs so far may be incomplete. Remove them, as on error
          // the Update may be finished from the one in the database.
          if res.is_err() && update.logs.len() > prev_len {
            update.logs.truncate(prev_len);
            let _ = update_update_without_send(update.clone()).await;
          }
          return res;
        }
        Some(mut log) = live_logs.recv() => {
          mask(std::slice::from_mut(&mut log));
          // A command sends its log again as it grows, replace it.
          match update.logs[prev_len..].iter_mut().find(|prev| {
            prev.stage == log.stage && prev.start_ts == log.start_ts
          }) {
            Some(prev) => *prev = log,
            None => update.logs.push(log),
          }
          // Not sent to clients, the open Update polls while in progress.
          let _ = update_update_without_send(update.clone()).await;
        }
      }
    }
  }

  async fn request_inner<T>(
    &self,
    channel_id: Uuid,
    request: T,
    live_log: Option<mpsc::Sender<Log>>,
  ) -> anyhow::Result<T::Response>
  where
    T: std::fmt::Debug + Serialize + HasResponse,
    T::Response: DeserializeOwned,
  {
    // Connected, or once it is (a Periphery which connects again
    // within a moment is in time).
    let connection =
      periphery_connections().connected(&self.id).await?;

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
          "params": request,
          // Periphery sends the logs of the request's commands while
          // they run only when asked, as Core v2.4.0 fails on them.
          "live_log": live_log.is_some(),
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

        match message.decode_response()? {
          Response::Ok(message) => return message.decode(),
          Response::Err(e) => return Err(e),
          // Just a ping from periphery request handler
          Response::Pending => continue,
          Response::Progress(log) => {
            if let Some(live_log) = &live_log
              && let Ok(log) = log.decode()
            {
              // Only for display, so dropped when the update is behind.
              let _ = live_log.try_send(log);
            }
          }
        }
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
  use komodo_client::entities::server::Server;

  use crate::{
    connection::RELOGIN_BUDGET, state::own_periphery_connections,
  };

  use super::*;

  /// An enabled Server `id` without an address (its Periphery
  /// connects to Core) whose Periphery has the public key `key`.
  fn inbound_server(id: &str, key: &str) -> Server {
    let mut server = Server {
      id: id.to_string(),
      ..Default::default()
    };
    server.config.enabled = true;
    server.info.public_key = key.to_string();
    server
  }

  /// What the Periphery of `rotated` does once a request ended its
  /// connection: after `refused_at`, if given, a try of it is refused
  /// ([crate::connection::PeripheryConnections::set_login_error]),
  /// and after `login_after` its login goes through and takes the
  /// Server's place. The connection of the login.
  fn periphery_logs_in_again(
    rotated: &Server,
    refused_at: Option<Duration>,
    login_after: Duration,
  ) -> tokio::task::JoinHandle<(
    Arc<PeripheryConnection>,
    transport::channel::BufferedReceiver<
      periphery_client::transport::EncodedTransportMessage,
    >,
  )> {
    let rotated = rotated.clone();
    let started = tokio::time::Instant::now();
    tokio::spawn(async move {
      let connections = periphery_connections();
      let args = PeripheryConnectionArgs::from_server(&rotated);
      if let Some(refused_at) = refused_at {
        tokio::time::sleep_until(started + refused_at).await;
        connections.set_login_error(args, anyhow!("refused")).await;
      }
      tokio::time::sleep_until(started + login_after).await;
      let (connection, receiver) =
        connections.insert(rotated.id.clone(), args).await;
      connection.set_connected(true);
      (connection, receiver)
    })
  }

  /// Answers the request which goes out on `connection` (read from
  /// its `receiver`) with `{}`, as Periphery does: the channel of the
  /// request.
  async fn answer_request(
    connection: &PeripheryConnection,
    receiver: &mut transport::channel::BufferedReceiver<
      periphery_client::transport::EncodedTransportMessage,
    >,
  ) -> Uuid {
    answer_request_with(connection, receiver, b"{}").await
  }

  /// [answer_request], with the JSON `body`.
  async fn answer_request_with(
    connection: &PeripheryConnection,
    receiver: &mut transport::channel::BufferedReceiver<
      periphery_client::transport::EncodedTransportMessage,
    >,
    body: &[u8],
  ) -> Uuid {
    use encoding::{
      CastBytes as _, Encode as _, EncodedChannel,
      EncodedJsonMessage, Response, WithChannel,
    };
    use periphery_client::transport::{
      ResponseMessage, TransportMessage,
    };

    let message =
      tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    // Sent: the next recv gives the next message.
    receiver.clear_buffer();
    let TransportMessage::Request(message) =
      message.decode().unwrap()
    else {
      panic!("expected a request");
    };
    let WithChannel { channel, .. } =
      EncodedChannel::<Vec<u8>>::from_vec(message.into_vec())
        .decode()
        .unwrap();
    let response = ResponseMessage::new(
      channel,
      Response::Ok(EncodedJsonMessage::from_vec(body.to_vec()))
        .encode(),
    )
    .encode()
    .decode()
    .unwrap();
    connection.handle_incoming_message(response).await;
    channel
  }

  /// A request which finds the inbound connection of its Server stale
  /// (its Periphery logged in with the key a rotation replaced) ends
  /// it, and waits for the Periphery to log in again: [RELOGIN_BUDGET]
  /// in all, what it had when a login took the Server's place as it
  /// started. A login which goes through after 500 ms, inside the
  /// budget, serves the request, also after a refused try which left
  /// a connection that is not connected. A slower one fails it, as
  /// before, with the error the Server keeps, if any.
  #[tokio::test(start_paused = true)]
  async fn a_request_waits_for_the_login_after_a_stale_connection() {
    let _own = own_periphery_connections::take();
    let connections = periphery_connections();
    let ms = Duration::from_millis;
    // When a refused try comes, when the login goes through, and what
    // the request fails with, if it fails.
    for (refused_at, login_after, fails_with) in [
      (None, ms(1200), None),
      (Some(ms(300)), ms(1200), None),
      (None, ms(2000), Some("is not connected")),
      (Some(ms(300)), ms(2000), Some("refused")),
    ] {
      let id = format!("server-{}", Uuid::new_v4());
      let rotated = inbound_server(&id, "next");
      // The connection its Periphery logged in on with the key
      // before the rotation.
      let (stale, _stale_receiver) = connections
        .insert(
          id.clone(),
          PeripheryConnectionArgs::from_server(&inbound_server(
            &id, "previous",
          )),
        )
        .await;
      stale.set_connected(true);

      let periphery =
        periphery_logs_in_again(&rotated, refused_at, login_after);

      let started = tokio::time::Instant::now();
      let client = PeripheryClient::new(
        PeripheryConnectionArgs::from_server(&rotated),
      )
      .await;
      let waited = started.elapsed();
      match fails_with {
        None => {
          let client = client.unwrap_or_else(|e| {
            panic!("refused after {waited:?}, the login came after {login_after:?} | {e:#}")
          });
          // The first request goes out at once, on the connection of
          // the login.
          let request = tokio::spawn(async move {
            client.request(api::GetHealth {}).await
          });
          let (connection, mut receiver) = periphery.await.unwrap();
          answer_request(&connection, &mut receiver).await;
          request.await.unwrap().unwrap();
        }
        Some(fails_with) => {
          let Err(e) = client else {
            panic!("served, the login came after {login_after:?}")
          };
          assert!(format!("{e:#}").contains(fails_with), "{e:#}");
          assert!(
            waited >= RELOGIN_BUDGET
              && waited < RELOGIN_BUDGET + ms(100),
            "{waited:?}"
          );
          periphery.await.unwrap();
        }
      }
      connections.remove(&id).await;
    }
  }

  /// O-K-1c: other requests which come while the Periphery logs in
  /// again, after a request ended the stale connection of its Server,
  /// wait for that login until the deadline of that request: they
  /// found the connection of the login, and waited for it, when a
  /// login took the Server's place as it started. They find no
  /// connection, or the one a refused try left, which is not
  /// connected. A login after the deadline fails them at it, and from
  /// then on a request waits no more, as one to a Server whose
  /// Periphery is not expected to log in.
  #[tokio::test(start_paused = true)]
  async fn requests_during_the_login_wait_as_long_as_the_first() {
    let _own = own_periphery_connections::take();
    let connections = periphery_connections();
    let ms = Duration::from_millis;
    // A request at `at` from `started`: what it gets, and when.
    let request = |server: &Server,
                   started: tokio::time::Instant,
                   at: Duration| {
      let server = server.clone();
      tokio::spawn(async move {
        tokio::time::sleep_until(started + at).await;
        let client = PeripheryClient::new(
          PeripheryConnectionArgs::from_server(&server),
        )
        .await;
        (client, started.elapsed())
      })
    };

    // No login expected: a request to a Server without a connection
    // fails at once.
    let alone =
      inbound_server(&format!("server-{}", Uuid::new_v4()), "key");
    let (client, at) =
      request(&alone, tokio::time::Instant::now(), ms(0))
        .await
        .unwrap();
    let Err(e) = client else {
      panic!("served without a connection");
    };
    assert!(format!("{e:#}").contains("is not connected"), "{e:#}");
    assert!(at < ms(10), "{at:?}");

    // When a refused try comes, when the login goes through, and when
    // the other request comes.
    for (refused_at, login_after, other_at) in [
      (None, ms(1200), ms(200)),
      (Some(ms(300)), ms(1200), ms(600)),
      (None, ms(2000), ms(200)),
      (Some(ms(300)), ms(2000), ms(600)),
    ] {
      let id = format!("server-{}", Uuid::new_v4());
      let rotated = inbound_server(&id, "next");
      let (stale, _stale_receiver) = connections
        .insert(
          id.clone(),
          PeripheryConnectionArgs::from_server(&inbound_server(
            &id, "previous",
          )),
        )
        .await;
      stale.set_connected(true);

      let started = tokio::time::Instant::now();
      let periphery =
        periphery_logs_in_again(&rotated, refused_at, login_after);
      // The first request ends the stale connection.
      let first = request(&rotated, started, ms(0));
      let other = request(&rotated, started, other_at);
      let requests = [first.await.unwrap(), other.await.unwrap()];

      if login_after < RELOGIN_BUDGET {
        // Both are served, on the connection of the login.
        let requests = requests.map(|(client, at)| {
          let client = client.unwrap_or_else(|e| {
            panic!("refused at {at:?}, the login came after {login_after:?} | {e:#}")
          });
          tokio::spawn(async move {
            client.request(api::GetHealth {}).await
          })
        });
        let (connection, mut receiver) = periphery.await.unwrap();
        for _ in &requests {
          answer_request(&connection, &mut receiver).await;
        }
        for request in requests {
          request.await.unwrap().unwrap();
        }
      } else {
        // Both fail at the deadline of the first.
        for (client, at) in requests {
          let Err(e) = client else {
            panic!("served, the login came after {login_after:?}")
          };
          assert!(
            at >= RELOGIN_BUDGET && at < RELOGIN_BUDGET + ms(100),
            "failed at {at:?} | {e:#}"
          );
        }
        // From then on a request waits no more: it fails at once
        // without a connection, or goes out at once on the one a
        // refused try left, as before.
        let later = RELOGIN_BUDGET + ms(100);
        let (client, at) =
          request(&rotated, started, later).await.unwrap();
        assert!(at >= later && at < later + ms(10), "{at:?}");
        assert_eq!(client.is_ok(), refused_at.is_some());
        periphery.await.unwrap();
      }
      connections.remove(&id).await;
    }
  }

  /// O-K-21: a request to a Server which is not connected waits up to
  /// 1 s for it, and looks the Server's connection up again meanwhile:
  /// its Periphery connects again on a connection of its own, which
  /// takes the Server's place, while the one the request found never
  /// connects again. A Periphery back within the second serves the
  /// request, one which takes longer fails it at 1 s, with the error
  /// the Server's connection keeps. A Server without a connection
  /// fails it at once, as before.
  #[tokio::test(start_paused = true)]
  async fn a_request_waits_for_the_periphery_to_connect_again() {
    let _own = own_periphery_connections::take();
    let connections = periphery_connections();
    let ms = Duration::from_millis;
    for login_after in [ms(300), ms(1500)] {
      let id = format!("server-{}", Uuid::new_v4());
      let server = inbound_server(&id, "key");
      // The connection of the Periphery, which ended (eg. Periphery
      // restarted).
      let (ended, _ended_receiver) = connections
        .insert(
          id.clone(),
          PeripheryConnectionArgs::from_server(&server),
        )
        .await;
      ended.set_error(anyhow!("the connection ended")).await;

      let periphery =
        periphery_logs_in_again(&server, None, login_after);
      let started = tokio::time::Instant::now();
      let client = PeripheryClient { id: id.clone() };
      let request = tokio::spawn(async move {
        let res = client.request(api::GetHealth {}).await;
        (res, started.elapsed())
      });
      if login_after < Duration::from_secs(1) {
        let (connection, mut receiver) = periphery.await.unwrap();
        answer_request(&connection, &mut receiver).await;
        let (res, took) = request.await.unwrap();
        res.unwrap_or_else(|e| {
          panic!("refused after {took:?} | {e:#}")
        });
        assert!(
          took >= login_after && took <= login_after + ms(50),
          "{took:?}"
        );
      } else {
        let (res, took) = request.await.unwrap();
        let Err(e) = res else {
          panic!("served, the login came after {login_after:?}")
        };
        assert!(
          format!("{e:#}").contains("the connection ended"),
          "{e:#}"
        );
        assert_eq!(took, Duration::from_secs(1));
        periphery.await.unwrap();
      }
      connections.remove(&id).await;
    }

    let client = PeripheryClient {
      id: format!("server-{}", Uuid::new_v4()),
    };
    let started = tokio::time::Instant::now();
    let e = client.request(api::GetHealth {}).await.unwrap_err();
    assert!(
      format!("{e:#}").contains("No connection found"),
      "{e:#}"
    );
    assert_eq!(started.elapsed(), Duration::ZERO);
  }

  /// O-K-21: a terminal goes over the connection its request went out
  /// on: that of a Periphery which connected again while the request
  /// waited for it, not the one the Server had when the request came,
  /// which never connects again.
  #[tokio::test(start_paused = true)]
  async fn a_terminal_goes_over_the_connection_of_its_request() {
    use komodo_client::entities::terminal::{
      TerminalStdinMessageVariant, TerminalTarget,
    };
    use periphery_client::transport::TransportMessage;

    let _own = own_periphery_connections::take();
    let connections = periphery_connections();
    let id = format!("server-{}", Uuid::new_v4());
    let server = inbound_server(&id, "key");
    let (_ended, _ended_receiver) = connections
      .insert(
        id.clone(),
        PeripheryConnectionArgs::from_server(&server),
      )
      .await;
    let periphery = periphery_logs_in_again(
      &server,
      None,
      Duration::from_millis(300),
    );
    let client = PeripheryClient { id: id.clone() };
    let terminal = tokio::spawn(async move {
      client
        .connect_terminal(
          String::from("terminal"),
          TerminalTarget::Server { server: None },
        )
        .await
    });

    let (connection, mut receiver) = periphery.await.unwrap();
    let channel = Uuid::new_v4();
    answer_request_with(
      &connection,
      &mut receiver,
      format!("\"{channel}\"").as_bytes(),
    )
    .await;
    let terminal = terminal.await.unwrap().unwrap();
    assert_eq!(terminal.channel, channel);
    // Its first message, on the connection of the login.
    let message =
      tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .expect("the terminal began on another connection")
        .unwrap();
    let TransportMessage::Terminal(message) =
      message.decode().unwrap()
    else {
      panic!("expected a terminal message");
    };
    let begin = message.decode().unwrap();
    assert_eq!(begin.channel, channel);
    assert_eq!(
      begin.data.unwrap(),
      vec![TerminalStdinMessageVariant::Begin.as_byte()]
    );
    assert!(connection.terminals.get(&channel).await.is_some());

    connections.remove(&id).await;
  }

  #[tokio::test]
  async fn requests_register_on_the_connection_they_send_on() {
    use komodo_client::entities::builder::UrlBuilderConfig;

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

    // The request goes out on the new connection, and its response,
    // back on it, reaches the request.
    let channel = answer_request(&new, &mut new_receiver).await;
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
