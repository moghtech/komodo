use std::time::Duration;

use anyhow::{Context, anyhow};
use axum::http::{HeaderValue, StatusCode};
use mogh_pki::SpkiPublicKey;
use periphery_client::{
  CONNECTION_RETRY_SECONDS, transport::LoginMessage,
};
use tracing::Instrument;
use transport::{
  auth::{
    AddressConnectionIdentifiers, ClientLoginFlow,
    ConnectionIdentifiers, LoginFlow, LoginFlowArgs,
  },
  fix_ws_address,
  websocket::tungstenite::{Connected, TungsteniteWebsocket},
};

use crate::{
  config::periphery_config, connection::core_public_keys,
  keys::periphery_keys, state::core_connections,
};

#[instrument("StartCoreConnection")]
pub async fn handler(
  address: &str,
) -> anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>> {
  let config = periphery_config();
  let address = fix_ws_address(address);
  let identifiers = AddressConnectionIdentifiers::extract(&address)?;
  let query =
    format!("server={}", urlencoding::encode(&config.connect_as));
  let endpoint = format!("{address}/ws/periphery?{query}");

  info!("Initiating outbound connection to {endpoint}");

  let mut already_logged_connection_error = false;
  let mut already_logged_login_error = false;
  let mut already_logged_onboarding_error = false;
  // Whether this Periphery was onboarded since it was last connected.
  let mut onboarded = false;

  let core = identifiers.host().to_string();

  let channel = core_connections().get_or_insert_default(&core).await;

  let handle = tokio::spawn(async move {
    let mut receiver = channel.receiver()?;
    loop {
      let (mut socket, accept) =
        match connect_websocket(&endpoint).await {
          Ok(res) => res,
          Err(e) => {
            if !already_logged_connection_error {
              warn!("{e:#}");
              already_logged_connection_error = true;
              // If error transitions from login to connection,
              // set to false to see login error after reconnect.
              already_logged_login_error = false;
              already_logged_onboarding_error = false;
            }
            tokio::time::sleep(Duration::from_secs(
              CONNECTION_RETRY_SECONDS,
            ))
            .await;
            continue;
          }
        };

      // Receive whether to use Server connection flow vs Server onboarding flow.
      let onboarding_flow = match socket
        .recv_login_onboarding_flow()
        .await
        .context("Failed to receive Login OnboardingFlow message")
      {
        Ok(onboarding_flow) => onboarding_flow,
        Err(e) => {
          if !already_logged_connection_error {
            warn!("{e:#}");
            already_logged_connection_error = true;
            // If error transitions from login to connection,
            // set to false to see login error after reconnect.
            already_logged_login_error = false;
            already_logged_onboarding_error = false;
          }
          tokio::time::sleep(Duration::from_secs(
            CONNECTION_RETRY_SECONDS,
          ))
          .await;
          continue;
        }
      };

      already_logged_connection_error = false;

      debug!(
        host = identifiers.host(),
        query,
        sec_websocket_accept = accept.to_str().unwrap_or_default(),
        "[CORE AUTH] Zero trust identifiers"
      );

      let identifiers =
        identifiers.build(accept.as_bytes(), query.as_bytes());

      if onboarding_flow {
        let onboarding = handle_onboarding(socket, identifiers).await;
        if let Err(e) =
          after_offer(onboarding, onboarded, &config.connect_as)
        {
          if !already_logged_onboarding_error {
            error!("{e:#}");
            already_logged_onboarding_error = true;
            // A login refused after this is another error.
            already_logged_login_error = false;
          }
          tokio::time::sleep(Duration::from_secs(
            CONNECTION_RETRY_SECONDS,
          ))
          .await;
          continue;
        };
        onboarded = true;
      } else {
        let span = info_span!(
          "CoreLogin",
          address,
          direction = "PeripheryToCore",
        );
        let login = async {
          super::handle_login::<_, ClientLoginFlow>(
            &mut socket,
            identifiers,
            false,
          )
          .await
        }
        .instrument(span)
        .await;
        if let Err(refused) = login {
          // Try using onboarding key to fix public key issue.
          let onboarding =
            handle_onboarding(socket, identifiers).await;
          let Err(e) =
            after_refused_login(refused, onboarding, onboarded)
          else {
            // Should work on next reconnect
            onboarded = true;
            continue;
          };
          if !already_logged_login_error {
            warn!("Failed to login | {e:#}");
            already_logged_login_error = true;
            already_logged_onboarding_error = false;
          }
          tokio::time::sleep(Duration::from_secs(
            CONNECTION_RETRY_SECONDS,
          ))
          .await;
          continue;
        }

        already_logged_login_error = false;
        already_logged_onboarding_error = false;
        onboarded = false;

        super::handle_socket(
          socket,
          &core,
          &channel.sender,
          &mut receiver,
        )
        .await
      }
    }
  });

  Ok(handle)
}

/// What follows when Core only offered to onboard this Periphery,
/// by what came of it ([handle_onboarding]). `Ok`: onboarded, so it
/// connects again at once, to log in. An error is logged, and
/// Periphery waits before it tries again.
///
/// Having no onboarding key is such an error: Core offers the same
/// at every try until somebody changes the Server, so trying again
/// at once would never end. So is being onboarded a second time
/// without a connection in between (`onboarded`).
fn after_offer(
  onboarding: anyhow::Result<bool>,
  onboarded: bool,
  connect_as: &str,
) -> anyhow::Result<()> {
  match onboarding? {
    true if onboarded => Err(anyhow!(
      "Core onboarded Server '{connect_as}', and only offers to onboard it again"
    )),
    true => Ok(()),
    false => Err(anyhow!(
      "Server '{connect_as}' can't connect to Core: no Server has this name (deleted or renamed), it is disabled, or it has an address, which Core connects to. Check the Server in Komodo and 'connect_as' (PERIPHERY_CONNECT_AS). For Periphery to create the Server, set 'onboarding_key' (PERIPHERY_ONBOARDING_KEY)."
    )),
  }
}

/// What follows when Core refused the login of this Periphery
/// (`refused`), by what came of the onboarding key, which can fix it
/// ([handle_onboarding]). `Ok` and errors as for [after_offer].
///
/// The error is the one of the login, also when the onboarding key
/// was refused too: only the login's says what is wrong with the key
/// of this Periphery, and what to do about it. Most onboarding keys
/// can't fix an existing Server, so theirs says no more than that.
///
/// A login refused again after Core took the key of this Periphery
/// (`onboarded`) is refused for something an onboarding key doesn't
/// fix.
fn after_refused_login(
  refused: anyhow::Error,
  onboarding: anyhow::Result<bool>,
  onboarded: bool,
) -> anyhow::Result<()> {
  match onboarding {
    Ok(true) if !onboarded => Ok(()),
    Ok(_) => Err(refused),
    Err(e) => Err(anyhow!(
      "{refused:#} | The onboarding key doesn't fix this: {e:#}"
    )),
  }
}

/// Logs in with the onboarding key, and has Core take the public key
/// of this Periphery for the Server. `false` without an onboarding
/// key.
#[instrument("OnboardingFlow", skip_all)]
async fn handle_onboarding(
  mut socket: Connected,
  identifiers: ConnectionIdentifiers<'_>,
) -> anyhow::Result<bool> {
  let config = periphery_config();
  let Some(onboarding_key) = config.onboarding_key.as_deref() else {
    return Ok(false);
  };

  ClientLoginFlow::login(LoginFlowArgs {
    private_key: onboarding_key,
    identifiers,
    public_key_validator: core_public_keys(),
    socket: &mut socket,
    should_close: true,
  })
  .await
  .context("Onboarding failed")?;

  // A Core before v2.4 knows no session: the public key crosses as
  // it is, and whoever sits between the two can put its own in its
  // place, as in every version before v2.4.
  if socket.legacy() {
    warn!(
      "Komodo Core {} runs a version before v2.4, which doesn't encrypt the connection with the keys of the login: the public key this Periphery sends to onboard is protected by TLS alone. Update Core to v2.4 or newer.",
      String::from_utf8_lossy(identifiers.host)
    );
  }

  // Post onboarding login 1: Send public key, in the session of the
  // login like its outcome, so it arrives as sent.
  socket
    .send_message(LoginMessage::PublicKey(onboarding_public_key(
      &periphery_keys().load(),
      socket.legacy(),
    )?))
    .await
    .context("Failed to send public key bytes")?;

  socket
    .recv_login_success()
    .await
    .context("Failed to receive Server onboarding result")?;

  info!(
    "Server onboarding flow for '{}' successful ✅",
    config.connect_as
  );

  Ok(true)
}

/// The public key Periphery onboards with. To a Core from v2.4 on
/// it comes with the fingerprint of its post-quantum key
/// (`<public key>.<fingerprint>`), which Core pins with it: the
/// logins of the Server have to prove both from the first one. A
/// Core before v2.4 (`legacy`) takes the public key alone.
fn onboarding_public_key(
  keys: &mogh_pki::EncodedKeyPair,
  legacy: bool,
) -> anyhow::Result<SpkiPublicKey> {
  if legacy {
    return Ok(keys.public.clone());
  }
  let public_key = crate::keys::hybrid_public_key(keys)?;
  // The message carries the string as it is.
  Ok(SpkiPublicKey::from(public_key.to_string()))
}

async fn connect_websocket(
  url: &str,
) -> anyhow::Result<(Connected, HeaderValue)> {
  let config = periphery_config();
  TungsteniteWebsocket::connect_maybe_tls_insecure(url, config.core_tls_insecure_skip_verify)
    .await
    .map_err(|e| match e.status {
      StatusCode::UNAUTHORIZED => anyhow!("401 Unauthorized: Only one Server connected as '{}' is allowed. Or it is the id of a Server which was deleted. Or the Core reverse proxy needs to forward host and websocket headers.", config.connect_as),
      _ => e.error,
    })
}

#[cfg(test)]
mod tests {
  use axum::{Router, extract::WebSocketUpgrade, routing::get};
  use tokio::{net::TcpListener, sync::mpsc};
  use transport::websocket::{
    axum::AxumWebsocket, session::SessionWebsocket,
  };

  use super::*;

  /// K-A-1: a Periphery without an onboarding key, whose Server is
  /// missing, disabled or has an address, is only offered to
  /// onboard. It waits before it tries again. It didn't: it connected
  /// again at once, for as long as the Server stayed that way, and
  /// used up the login budget Core gives its address.
  #[tokio::test]
  async fn a_periphery_core_only_offers_to_onboard_waits() {
    let (tried, mut tries) = mpsc::unbounded_channel();
    // What Core does for such a Server: the offer, then the login it
    // is offered for.
    let core = Router::new().route(
      "/ws/periphery",
      get(move |ws: WebSocketUpgrade| async move {
        let _ = tried.send(());
        ws.on_upgrade(|socket| async move {
          let mut socket =
            SessionWebsocket::new(AxumWebsocket(socket));
          let _ = socket
            .send_message(LoginMessage::OnboardingFlow(true))
            .await;
          let _ = socket.recv_login_message().await;
        })
      }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("ws://{}", listener.local_addr().unwrap());
    let core =
      tokio::spawn(async { axum::serve(listener, core).await });

    let periphery = handler(&address).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), tries.recv())
      .await
      .expect("Periphery never connected")
      .unwrap();
    let again =
      tokio::time::timeout(Duration::from_secs(1), tries.recv())
        .await;
    periphery.abort();
    core.abort();
    assert!(again.is_err(), "Periphery tried again without a wait");
  }

  /// What comes of the offer decides how Periphery goes on: onboarded,
  /// it connects at once. Without an onboarding key, the error names
  /// what the Server can be.
  #[test]
  fn an_offer_to_onboard_is_taken_or_logged() {
    after_offer(Ok(true), false, "web-1").unwrap();

    let e = after_offer(Ok(false), false, "web-1")
      .unwrap_err()
      .to_string();
    for part in [
      "Server 'web-1'",
      "no Server has this name",
      "disabled",
      "has an address",
      "PERIPHERY_ONBOARDING_KEY",
    ] {
      assert!(e.contains(part), "{part}: {e}");
    }

    let e =
      after_offer(Err(anyhow!("Onboarding failed")), false, "web-1")
        .unwrap_err();
    assert_eq!(e.to_string(), "Onboarding failed");
  }

  /// K-A-4: a refused login is logged with its own error, which says
  /// what to do. It was replaced by the one of the onboarding key,
  /// which is there as a note.
  #[test]
  fn a_refused_login_is_logged_with_its_own_error() {
    let refused =
      || anyhow!("another post-quantum key").context("Login failed");
    after_refused_login(refused(), Ok(true), false).unwrap();

    let e =
      after_refused_login(refused(), Ok(false), false).unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      "Login failed: another post-quantum key"
    );

    let e = after_refused_login(
      refused(),
      Err(
        anyhow!("Onboarding key not able to fix existing servers")
          .context("Onboarding failed"),
      ),
      false,
    )
    .unwrap_err();
    assert_eq!(
      format!("{e:#}"),
      "Login failed: another post-quantum key | The onboarding key doesn't fix this: Onboarding failed: Onboarding key not able to fix existing servers"
    );
  }

  /// K-A-2: being onboarded leads to a login at once, the first time.
  /// When that login is refused and Core takes the onboarding key
  /// again, the same would follow without an end: the refusal is
  /// logged, and Periphery waits.
  #[test]
  fn being_onboarded_again_is_no_way_in() {
    let refused = || anyhow!("The config gives another key");
    after_refused_login(refused(), Ok(true), false).unwrap();
    let e =
      after_refused_login(refused(), Ok(true), true).unwrap_err();
    assert_eq!(e.to_string(), "The config gives another key");

    after_offer(Ok(true), false, "web-1").unwrap();
    let e = after_offer(Ok(true), true, "web-1").unwrap_err();
    assert_eq!(
      e.to_string(),
      "Core onboarded Server 'web-1', and only offers to onboard it again"
    );
  }
}
