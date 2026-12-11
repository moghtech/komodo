//! Core's signing keys on a real MongoDB (a throwaway one at
//! `KOMODO_TEST_MONGO_URI`), through the request api's middleware and
//! the websockets' signed upgrade, as served: the enrollment with the
//! post-quantum key and the three policies, and what the startup log
//! says about the keys which are not enrolled.

use std::{
  net::{IpAddr, SocketAddr},
  sync::{Arc, Mutex},
};

use axum::{
  Extension, Router,
  extract::Request,
  middleware::{Next, from_fn},
  response::Response,
  routing::post,
};
use database::bson::{Document, oid::ObjectId};
use komodo_client::entities::user::{User, UserConfig};
use mogh_auth_client::{
  api::manage::CreateSigningKey,
  signature::{
    POST_QUANTUM_SIGNATURE_REQUIRED, SignatureScheme, SignedRequest,
    random_nonce, sign_request_hybrid, signed_request_headers_as,
    url_host, verify_request_signature,
  },
};
use mogh_auth_server::{
  api::manage::api_key::create_signing_key as create,
  middleware::POST_QUANTUM_KEY_NOT_REGISTERED,
};
use mogh_pki::{EncodedKeyPair, PkiKind};
use reqwest::StatusCode;
use tokio_tungstenite::tungstenite::{
  self, client::IntoClientRequest as _,
};

use super::{
  tests::{FINGERPRINT, OTHER_FINGERPRINT, POLICY},
  *,
};
use crate::auth::{
  Credential, KomodoAuthImpl, authenticated, check_credential,
};

use PostQuantumSignatures::*;

type Headers = Vec<(&'static str, String)>;

/// The header a test names the policy of its request with
/// ([with_policy]).
const POLICY_HEADER: &str = "x-test-policy";

/// Runs the request under the policy it names ([POLICY_HEADER]).
async fn with_policy(req: Request, next: Next) -> Response {
  let policy = req
    .headers()
    .get(POLICY_HEADER)
    .and_then(|value| value.to_str().ok())
    .and_then(|value| value.parse::<PostQuantumSignatures>().ok())
    .expect("A test request names its policy");
  POLICY.scope(policy, next.run(req)).await
}

/// Serves `app` on a loopback port, with the client ip.
async fn serve(app: Router) -> SocketAddr {
  let listener =
    tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = listener.local_addr().unwrap();
  tokio::spawn(async move {
    axum::serve(
      listener,
      app
        .layer(from_fn(with_policy))
        .into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
  });
  addr
}

/// The host requests are signed for: Core's `host`.
fn host() -> String {
  url_host(KomodoAuthImpl.host()).unwrap()
}

fn new_pair() -> EncodedKeyPair {
  EncodedKeyPair::generate(PkiKind::Signature).unwrap()
}

fn pair_of(private_key: &str) -> EncodedKeyPair {
  EncodedKeyPair::from_private_key(PkiKind::Signature, private_key)
    .unwrap()
}

/// `<public key>.<fingerprint>`, as the holder of the private key
/// registers it.
fn registration(keys: &EncodedKeyPair) -> String {
  keys
    .hybrid_public_key(PkiKind::Signature)
    .unwrap()
    .to_string()
}

fn fingerprint(keys: &EncodedKeyPair) -> String {
  keys
    .hybrid_public_key(PkiKind::Signature)
    .unwrap()
    .post_quantum
    .unwrap()
    .into_inner()
}

/// The headers of `method path` with `body`, signed now as
/// `scheme`.
fn signed(
  keys: &EncodedKeyPair,
  scheme: SignatureScheme,
  method: &str,
  path: &str,
  body: &[u8],
) -> Headers {
  signed_request_headers_as(scheme, keys, &host(), method, path, body)
    .unwrap()
}

/// `headers` with the value of `name` replaced.
fn with_header(
  mut headers: Headers,
  name: &str,
  value: String,
) -> Headers {
  for header in &mut headers {
    if header.0 == name {
      header.1 = value.clone();
    }
  }
  headers
}

fn header<'a>(headers: &'a Headers, name: &str) -> &'a str {
  &headers
    .iter()
    .find(|(header, _)| *header == name)
    .unwrap()
    .1
}

/// A request signed by whoever holds the Ed25519 private key of
/// `keys` (found from the public key, by a quantum computer) and
/// an ML-DSA-65 key of their own: a hybrid signature which
/// verifies, of another post-quantum key than the owner's.
fn signed_with_another_post_quantum_key(
  keys: &EncodedKeyPair,
  path: &str,
  body: &[u8],
) -> Headers {
  use data_encoding::BASE64;
  let own = mogh_pki::pq::PqSigningKey::from_seed(&[42; 32]).unwrap();
  let timestamp = komodo_timestamp();
  let nonce = random_nonce().unwrap();
  let host = host();
  let message = SignedRequest {
    host: &host,
    method: "POST",
    path_and_query: path,
    timestamp,
    nonce: &nonce,
    body,
  }
  .hybrid_message(
    keys.public(),
    own.public_key().fingerprint().as_str(),
  );
  let mut signature = BASE64
    .decode(
      mogh_pki::signature::sign(&keys.private, message.as_bytes())
        .unwrap()
        .as_bytes(),
    )
    .unwrap();
  signature.extend(own.sign(message.as_bytes()).unwrap());
  vec![
    ("x-api-public-key", keys.public().to_string()),
    ("x-api-pq-public-key", own.public_key().as_str().to_string()),
    ("x-api-host", host),
    ("x-api-timestamp", timestamp.to_string()),
    ("x-api-nonce", nonce),
    ("x-api-signature", BASE64.encode(&signature)),
  ]
}

/// The request api as Core serves it: the auth server's
/// middleware with [KomodoAuthImpl], answering with the id of the
/// user the request authenticated as.
struct Api {
  url: String,
  reqwest: reqwest::Client,
}

impl Api {
  async fn spawn() -> Api {
    Api::spawn_requiring::<true>().await
  }

  /// With `false`: a route which answers a disabled user too, as
  /// `/user` does.
  async fn spawn_requiring<const USER_ENABLED: bool>() -> Api {
    let app = authenticated::<USER_ENABLED>(Router::new().route(
      "/read",
      post(|Extension(user): Extension<User>| async move { user.id }),
    ));
    let addr = serve(app).await;
    Api {
      url: format!("http://{addr}/read"),
      // An ip of its own for the auth rate limit: the replays
      // refused here count against it.
      reqwest: reqwest::Client::builder()
        .local_address(IpAddr::from([127, 0, 0, 83]))
        .build()
        .unwrap(),
    }
  }

  /// Sends `{}` signed with `headers` under `policy`: the status
  /// and the answer.
  async fn send(
    &self,
    policy: PostQuantumSignatures,
    headers: &Headers,
  ) -> (StatusCode, String) {
    let mut req = self
      .reqwest
      .post(&self.url)
      .header("content-type", "application/json")
      .header(POLICY_HEADER, policy.to_string())
      .body("{}");
    for (name, value) in headers {
      req = req.header(*name, value);
    }
    let res = req.send().await.unwrap();
    (res.status(), res.text().await.unwrap())
  }

  /// A request signed now with `keys` as `scheme`, under `policy`.
  async fn request(
    &self,
    policy: PostQuantumSignatures,
    keys: &EncodedKeyPair,
    scheme: SignatureScheme,
  ) -> (StatusCode, String) {
    self
      .send(policy, &signed(keys, scheme, "POST", "/read", b"{}"))
      .await
  }
}

/// A signed websocket upgrade to `/update` (as `user_router`
/// serves it) under `policy`: the first message of the socket, or
/// the status and answer of a refused upgrade.
async fn upgrade(
  addr: SocketAddr,
  policy: PostQuantumSignatures,
  headers: &Headers,
) -> Result<String, (u16, String)> {
  use futures_util::StreamExt as _;
  let mut request =
    format!("ws://{addr}/update").into_client_request().unwrap();
  for (name, value) in headers {
    request.headers_mut().insert(*name, value.parse().unwrap());
  }
  request
    .headers_mut()
    .insert(POLICY_HEADER, policy.to_string().parse().unwrap());
  match tokio_tungstenite::connect_async(request).await {
    Ok((mut socket, _)) => loop {
      match socket.next().await.unwrap().unwrap() {
        tungstenite::Message::Text(text) => {
          break Ok(text.to_string());
        }
        _ => continue,
      }
    },
    Err(tungstenite::Error::Http(response)) => Err((
      response.status().as_u16(),
      String::from_utf8_lossy(
        response.body().as_deref().unwrap_or_default(),
      )
      .to_string(),
    )),
    Err(e) => panic!("Failed to connect: {e:?}"),
  }
}

/// A signing key of `user_id` created through the auth server's
/// `CreateSigningKey` under `policy`: from `public_key`, or
/// generated for an empty one (its private key returned).
async fn create_key(
  user_id: &str,
  policy: PostQuantumSignatures,
  public_key: &str,
) -> mogh_error::Result<Option<String>> {
  POLICY
    .scope(
      policy,
      create(
        &KomodoAuthImpl,
        user_id.to_string(),
        CreateSigningKey {
          name: String::from("pq"),
          expires: 0,
          cidr_whitelist: Vec::new(),
          public_key: public_key.to_string(),
        },
      ),
    )
    .await
    .map(|created| created.private_key)
}

/// The fingerprint the key of `keys` is enrolled with, as stored.
async fn enrolled_with(keys: &EncodedKeyPair) -> Option<String> {
  find_signing_key(keys.public())
    .await
    .unwrap()
    .expect("The signing key is stored")
    .post_quantum
}

fn assert_refused(
  (status, answer): (StatusCode, String),
  says: &str,
) {
  assert_eq!(status, StatusCode::UNAUTHORIZED, "{answer}");
  assert!(answer.contains(says), "{answer}");
}

/// Every path of a signed request (the request apis and the
/// websockets' signed upgrade) compares the post-quantum key it was
/// signed with to the key's enrollment, and enrolls a key with its
/// first request signed with both keys, by the policy:
///
/// - `enrolled` (the default): a key pair Core generates is enrolled
///   from the start, under every policy (Core knows the post-quantum
///   key of the private key it made). A key registered by its public
///   key alone is taken with the Ed25519 signature alone until the
///   first request signed with both enrolls it, then refused with it
///   (the auth server's message). A key registered as
///   `<public key>.<fingerprint>` is enrolled from the start. Another
///   post-quantum key is refused.
/// - `optional`: the Ed25519 signature alone is taken, also from an
///   enrolled key; another post-quantum key is still refused, and
///   both signatures still enroll.
/// - `required`: a public key without its fingerprint is refused
///   at creation, a generated one is stored enrolled, and a key
///   which is not enrolled is refused (no first-use enrollment).
///
/// A hybrid request is refused a second time also with another
/// signature, and an open socket ends when its key's enrollment no
/// longer takes its signature. The enrollment is one conditional
/// update: of two first requests at once one wins and the other is
/// refused, and a stored fingerprint is never replaced. The request
/// of a disabled user enrolls nothing.
#[tokio::test]
#[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
async fn signing_keys_are_enrolled_on_mongodb() {
  let db = crate::state::init_test_db_client("signing_keys").await;
  let user_id = db
    .users
    .insert_one(User {
      username: String::from("pq-signing-keys"),
      enabled: true,
      config: UserConfig::Service {
        description: String::new(),
      },
      ..Default::default()
    })
    .await
    .unwrap()
    .inserted_id
    .as_object_id()
    .unwrap()
    .to_hex();
  let api = Api::spawn().await;
  let ws = serve(crate::api::ws::user_router()).await;
  let user_id_answer = (StatusCode::OK, user_id.clone());

  // == enrolled (the default) ==

  // A key pair Core generates is enrolled from the start, also one
  // made under `optional`: the Ed25519 key alone is refused, and the
  // first request signed with both keys taken.
  for policy in [Optional, Enrolled] {
    let private_key =
      create_key(&user_id, policy, "").await.unwrap().unwrap();
    let generated = pair_of(&private_key);
    assert_eq!(
      enrolled_with(&generated).await,
      Some(fingerprint(&generated))
    );
    assert_refused(
      api
        .request(Enrolled, &generated, SignatureScheme::Ed25519)
        .await,
      POST_QUANTUM_SIGNATURE_REQUIRED,
    );
    assert_eq!(
      api
        .request(Enrolled, &generated, SignatureScheme::Hybrid)
        .await,
      user_id_answer
    );
  }

  // A key registered by its public key alone is not enrolled.
  let first_use = new_pair();
  assert_eq!(
    create_key(&user_id, Enrolled, first_use.public())
      .await
      .unwrap(),
    None
  );
  assert_eq!(enrolled_with(&first_use).await, None);
  // The Ed25519 key alone is taken, as often as it signs.
  for _ in 0..2 {
    assert_eq!(
      api
        .request(Enrolled, &first_use, SignatureScheme::Ed25519)
        .await,
      user_id_answer
    );
  }
  assert_eq!(enrolled_with(&first_use).await, None);
  // Its first request signed with both keys enrolls it.
  assert_eq!(
    api
      .request(Enrolled, &first_use, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  assert_eq!(
    enrolled_with(&first_use).await,
    Some(fingerprint(&first_use))
  );
  // From then on the Ed25519 key alone is refused, and told why.
  assert_refused(
    api
      .request(Enrolled, &first_use, SignatureScheme::Ed25519)
      .await,
    POST_QUANTUM_SIGNATURE_REQUIRED,
  );
  // So is another post-quantum key, whatever the policy, and the
  // enrollment stays.
  for policy in [Optional, Enrolled, Required] {
    assert_refused(
      api
        .send(
          policy,
          &signed_with_another_post_quantum_key(
            &first_use, "/read", b"{}",
          ),
        )
        .await,
      "Signed with another post-quantum key",
    );
  }
  assert_eq!(
    enrolled_with(&first_use).await,
    Some(fingerprint(&first_use))
  );
  assert_eq!(
    api
      .request(Enrolled, &first_use, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );

  // A hybrid request is taken once: also with another signature
  // (its ML-DSA-65 half is new for every signing, as it is for
  // whoever broke one of the two algorithms), or the first one's.
  let headers = signed(
    &first_use,
    SignatureScheme::Hybrid,
    "POST",
    "/read",
    b"{}",
  );
  assert_eq!(api.send(Enrolled, &headers).await, user_id_answer);
  let host = host();
  let resigned = sign_request_hybrid(
    &first_use,
    &SignedRequest {
      host: &host,
      method: "POST",
      path_and_query: "/read",
      timestamp: header(&headers, "x-api-timestamp").parse().unwrap(),
      nonce: header(&headers, "x-api-nonce"),
      body: b"{}",
    },
  )
  .unwrap();
  assert_ne!(resigned.signature, header(&headers, "x-api-signature"));
  // It verifies: the replay check refuses it, not the signature.
  verify_request_signature(
    &SignedRequest {
      host: &host,
      method: "POST",
      path_and_query: "/read",
      timestamp: header(&headers, "x-api-timestamp").parse().unwrap(),
      nonce: header(&headers, "x-api-nonce"),
      body: b"{}",
    },
    first_use.public(),
    Some(header(&headers, "x-api-pq-public-key")),
    &resigned.signature,
  )
  .unwrap();
  for replay in [
    headers.clone(),
    with_header(
      headers.clone(),
      "x-api-signature",
      resigned.signature,
    ),
  ] {
    assert_refused(
      api.send(Enrolled, &replay).await,
      "Invalid client credentials",
    );
  }

  // A key registered with its fingerprint is enrolled from the
  // start: the Ed25519 key alone is never taken.
  let registered = new_pair();
  assert_eq!(
    create_key(&user_id, Enrolled, &registration(&registered))
      .await
      .unwrap(),
    None
  );
  assert_eq!(
    enrolled_with(&registered).await,
    Some(fingerprint(&registered))
  );
  assert_refused(
    api
      .request(Enrolled, &registered, SignatureScheme::Ed25519)
      .await,
    POST_QUANTUM_SIGNATURE_REQUIRED,
  );
  assert_eq!(
    api
      .request(Enrolled, &registered, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  // It is stored once, with or without the fingerprint.
  for public_key in
    [registration(&registered), registered.public().to_string()]
  {
    let e = create_key(&user_id, Enrolled, &public_key)
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT);
  }

  // The websockets' signed upgrade: the same rules.
  let socket_key = new_pair();
  create_key(&user_id, Enrolled, socket_key.public())
    .await
    .unwrap();
  let upgrade_signed =
    |scheme| signed(&socket_key, scheme, "GET", "/update", b"");
  // About 7 KB of signature headers over http/1.
  let hybrid = upgrade_signed(SignatureScheme::Hybrid);
  let size = hybrid
    .iter()
    .map(|(name, value)| name.len() + value.len())
    .sum::<usize>();
  assert!(size > 7_000, "{size}");
  assert_eq!(
    upgrade(ws, Enrolled, &upgrade_signed(SignatureScheme::Ed25519))
      .await
      .unwrap(),
    "LOGGED_IN"
  );
  assert_eq!(enrolled_with(&socket_key).await, None);
  // A socket opened with the Ed25519 key alone.
  let opened_classical = Credential::SigningKey {
    id: user_id.clone(),
    public_key: socket_key.public().to_string(),
    post_quantum: None,
    ip: IpAddr::from([127, 0, 0, 1]),
  };
  POLICY
    .scope(Enrolled, check_credential(&opened_classical))
    .await
    .unwrap();
  assert_eq!(
    upgrade(ws, Enrolled, &hybrid).await.unwrap(),
    "LOGGED_IN"
  );
  assert_eq!(
    enrolled_with(&socket_key).await,
    Some(fingerprint(&socket_key))
  );
  let (status, answer) =
    upgrade(ws, Enrolled, &upgrade_signed(SignatureScheme::Ed25519))
      .await
      .unwrap_err();
  assert_eq!(status, 401, "{answer}");
  assert!(
    answer.contains(POST_QUANTUM_SIGNATURE_REQUIRED),
    "{answer}"
  );
  // The socket opened with the Ed25519 key alone ends now, unless
  // that is still taken; one opened with both keys goes on.
  let e = POLICY
    .scope(Enrolled, check_credential(&opened_classical))
    .await
    .unwrap_err();
  assert!(e.to_string().contains("post-quantum"), "{e:#}");
  POLICY
    .scope(Optional, check_credential(&opened_classical))
    .await
    .unwrap();
  let opened_hybrid = Credential::SigningKey {
    id: user_id.clone(),
    public_key: socket_key.public().to_string(),
    post_quantum: Some(fingerprint(&socket_key)),
    ip: IpAddr::from([127, 0, 0, 1]),
  };
  POLICY
    .scope(Enrolled, check_credential(&opened_hybrid))
    .await
    .unwrap();

  // == optional ==

  // The Ed25519 key alone is taken from an enrolled key.
  assert_eq!(
    api
      .request(Optional, &registered, SignatureScheme::Ed25519)
      .await,
    user_id_answer
  );
  // Both keys still enroll a key which is not enrolled.
  let optional = new_pair();
  create_key(&user_id, Optional, optional.public())
    .await
    .unwrap();
  assert_eq!(
    api
      .request(Optional, &optional, SignatureScheme::Ed25519)
      .await,
    user_id_answer
  );
  assert_eq!(enrolled_with(&optional).await, None);
  assert_eq!(
    api
      .request(Optional, &optional, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  assert_eq!(
    enrolled_with(&optional).await,
    Some(fingerprint(&optional))
  );
  assert_eq!(
    api
      .request(Optional, &optional, SignatureScheme::Ed25519)
      .await,
    user_id_answer
  );

  // == required ==

  // A public key without its fingerprint is refused.
  let unregistered = new_pair();
  let e = create_key(&user_id, Required, unregistered.public())
    .await
    .unwrap_err();
  assert_eq!(e.status, StatusCode::BAD_REQUEST);
  assert!(
    format!("{:#}", e.error).contains("<public key>.<fingerprint>"),
    "{:#}",
    e.error
  );
  assert!(
    find_signing_key(unregistered.public())
      .await
      .unwrap()
      .is_none()
  );
  // A generated one is stored enrolled.
  let private_key =
    create_key(&user_id, Required, "").await.unwrap().unwrap();
  let generated_required = pair_of(&private_key);
  assert_eq!(
    enrolled_with(&generated_required).await,
    Some(fingerprint(&generated_required))
  );
  assert_eq!(
    api
      .request(Required, &generated_required, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  assert_refused(
    api
      .request(
        Required,
        &generated_required,
        SignatureScheme::Ed25519,
      )
      .await,
    POST_QUANTUM_SIGNATURE_REQUIRED,
  );
  // A key which is not enrolled is refused, also signing with both
  // keys, which don't enroll it.
  let not_enrolled = new_pair();
  create_key(&user_id, Enrolled, not_enrolled.public())
    .await
    .unwrap();
  assert_refused(
    api
      .request(Required, &not_enrolled, SignatureScheme::Hybrid)
      .await,
    POST_QUANTUM_KEY_NOT_REGISTERED,
  );
  assert_refused(
    api
      .request(Required, &not_enrolled, SignatureScheme::Ed25519)
      .await,
    POST_QUANTUM_SIGNATURE_REQUIRED,
  );
  assert_eq!(enrolled_with(&not_enrolled).await, None);
  // So is its socket.
  let (status, answer) = upgrade(
    ws,
    Required,
    &signed(
      &not_enrolled,
      SignatureScheme::Hybrid,
      "GET",
      "/update",
      b"",
    ),
  )
  .await
  .unwrap_err();
  assert_eq!(status, 401, "{answer}");
  assert!(
    answer.contains(POST_QUANTUM_KEY_NOT_REGISTERED),
    "{answer}"
  );
  // Registered with its fingerprint, it is taken.
  assert_eq!(
    api
      .request(Required, &registered, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );

  // == the enrollment write ==

  // Two first requests at once: one fingerprint wins, the other
  // never replaces it, and each is told the one which is stored.
  let racing = new_pair();
  create_key(&user_id, Enrolled, racing.public())
    .await
    .unwrap();
  let (first, second) = tokio::join!(
    pin_post_quantum(racing.public(), FINGERPRINT),
    pin_post_quantum(racing.public(), OTHER_FINGERPRINT),
  );
  let won = enrolled_with(&racing).await.unwrap();
  assert!(won == FINGERPRINT || won == OTHER_FINGERPRINT, "{won}");
  assert_eq!(first.unwrap().as_deref(), Some(&*won));
  assert_eq!(second.unwrap().as_deref(), Some(&*won));
  for fingerprint in [FINGERPRINT, OTHER_FINGERPRINT] {
    assert_eq!(
      pin_post_quantum(racing.public(), fingerprint)
        .await
        .unwrap()
        .as_deref(),
      Some(&*won)
    );
    assert_eq!(enrolled_with(&racing).await.as_deref(), Some(&*won));
  }
  // Through the api: of two first requests arriving together with
  // different post-quantum keys one is taken and enrolls the key,
  // the other is refused as it is from then on.
  let contested = new_pair();
  create_key(&user_id, Enrolled, contested.public())
    .await
    .unwrap();
  let own = signed(
    &contested,
    SignatureScheme::Hybrid,
    "POST",
    "/read",
    b"{}",
  );
  let theirs =
    signed_with_another_post_quantum_key(&contested, "/read", b"{}");
  let (own, theirs) = tokio::join!(
    api.send(Enrolled, &own),
    api.send(Enrolled, &theirs)
  );
  let stored = enrolled_with(&contested).await.unwrap();
  let (taken, refused) = if stored == fingerprint(&contested) {
    (own, theirs)
  } else {
    (theirs, own)
  };
  assert_eq!(taken, user_id_answer);
  assert_refused(refused, "Signed with another post-quantum key");
  // A key stored without the field at all reads as not enrolled,
  // and is enrolled.
  let without_field = new_pair();
  db.signing_keys
    .clone_with_type::<Document>()
    .insert_one(doc! {
      "public_key": without_field.public(),
      "user_id": &user_id,
      "name": "without the field",
      "enabled": true,
      "created_at": 1_i64,
      "updated_at": 1_i64,
      "expires": 0_i64,
    })
    .await
    .unwrap();
  assert_eq!(enrolled_with(&without_field).await, None);
  assert_eq!(
    api
      .request(Enrolled, &without_field, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  assert_eq!(
    enrolled_with(&without_field).await,
    Some(fingerprint(&without_field))
  );
  // A key deleted before its first request was enrolled is left
  // deleted.
  let deleted = new_pair();
  assert_eq!(
    pin_post_quantum(deleted.public(), FINGERPRINT)
      .await
      .unwrap(),
    None
  );
  assert!(
    find_signing_key(deleted.public()).await.unwrap().is_none()
  );

  // == a disabled user ==

  // A route which answers a disabled user (`/user`) answers their
  // signed request, which enrolls nothing: whoever holds the Ed25519
  // key alone doesn't get a post-quantum key of their own in before
  // the user is enabled again.
  let disabled_key = new_pair();
  create_key(&user_id, Enrolled, disabled_key.public())
    .await
    .unwrap();
  let set_enabled = async |enabled: bool| {
    db.users
      .update_one(
        doc! { "_id": ObjectId::parse_str(&user_id).unwrap() },
        doc! { "$set": { "enabled": enabled } },
      )
      .await
      .unwrap();
  };
  set_enabled(false).await;
  let answers_disabled = Api::spawn_requiring::<false>().await;
  for headers in [
    signed(
      &disabled_key,
      SignatureScheme::Hybrid,
      "POST",
      "/read",
      b"{}",
    ),
    signed_with_another_post_quantum_key(
      &disabled_key,
      "/read",
      b"{}",
    ),
  ] {
    assert_eq!(
      answers_disabled.send(Enrolled, &headers).await,
      user_id_answer
    );
    assert_eq!(enrolled_with(&disabled_key).await, None);
  }
  // Where the user has to be enabled the request is refused, and
  // enrolls nothing either.
  let (status, answer) = api
    .request(Enrolled, &disabled_key, SignatureScheme::Hybrid)
    .await;
  assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
  assert_eq!(enrolled_with(&disabled_key).await, None);
  // Enabled again: the next request signed with both keys enrolls it.
  set_enabled(true).await;
  assert_eq!(
    answers_disabled
      .request(Enrolled, &disabled_key, SignatureScheme::Hybrid)
      .await,
    user_id_answer
  );
  assert_eq!(
    enrolled_with(&disabled_key).await,
    Some(fingerprint(&disabled_key))
  );

  // The listing carries the enrollment.
  use mogh_resolver::Resolve as _;
  let user = db
    .users
    .find_one(doc! { "username": "pq-signing-keys" })
    .await
    .unwrap()
    .unwrap();
  let listed = komodo_client::api::read::ListSigningKeys {}
    .resolve(&crate::api::read::ReadArgs { user })
    .await
    .unwrap();
  let listed = serde_json::to_value(&listed).unwrap();
  let listed = listed.as_array().unwrap();
  let listed_with = |keys: &EncodedKeyPair| {
    listed
      .iter()
      .find(|key| key["public_key"] == keys.public())
      .map(|key| key["post_quantum"].clone())
      .unwrap()
  };
  assert_eq!(listed_with(&first_use), fingerprint(&first_use));
  assert_eq!(listed_with(&not_enrolled), serde_json::Value::Null);
}

/// Keeps the lines Core logs on the thread it is set for, each as
/// `<LEVEL> <message>`.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for Logged {
  fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
    metadata.is_event()
      && metadata.target().starts_with(env!("CARGO_CRATE_NAME"))
  }

  fn event(&self, event: &tracing::Event<'_>) {
    struct Message(String);
    impl tracing::field::Visit for Message {
      fn record_debug(
        &mut self,
        field: &tracing::field::Field,
        value: &dyn std::fmt::Debug,
      ) {
        if field.name() == "message" {
          self.0 = format!("{value:?}");
        }
      }
    }
    let mut message = Message(String::new());
    event.record(&mut message);
    self.0.lock().unwrap().push(format!(
      "{} {}",
      event.metadata().level(),
      message.0
    ));
  }

  // No span is enabled.
  fn new_span(
    &self,
    _: &tracing::span::Attributes<'_>,
  ) -> tracing::span::Id {
    tracing::span::Id::from_u64(1)
  }
  fn record(
    &self,
    _: &tracing::span::Id,
    _: &tracing::span::Record<'_>,
  ) {
  }
  fn record_follows_from(
    &self,
    _: &tracing::span::Id,
    _: &tracing::span::Id,
  ) {
  }
  fn enter(&self, _: &tracing::span::Id) {}
  fn exit(&self, _: &tracing::span::Id) {}
}

/// What Core logs at startup under `policy` about the keys without a
/// post-quantum key.
async fn startup_log(policy: PostQuantumSignatures) -> Vec<String> {
  let logged = Logged::default();
  let set = tracing::subscriber::set_default(logged.clone());
  POLICY.scope(policy, log_keys_without_post_quantum()).await;
  drop(set);
  let lines = logged.0.lock().unwrap();
  lines.clone()
}

/// C-A-4: at startup, Core logs which signing keys have no
/// post-quantum key. `required` refuses them, and only their clients
/// were told: a warning. `enrolled` takes them, and `required` would
/// not: an info line. `optional` never refuses them: none.
///
/// Keys which don't authenticate for another reason are not counted,
/// and each way out the warning names lets its user in again.
#[tokio::test]
#[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
async fn keys_without_post_quantum_are_logged_on_mongodb() {
  let db =
    crate::state::init_test_db_client("signing_keys_log").await;
  let user = async |username: &str, enabled: bool| {
    db.users
      .insert_one(User {
        username: username.to_string(),
        enabled,
        config: UserConfig::Service {
          description: String::new(),
        },
        ..Default::default()
      })
      .await
      .unwrap()
      .inserted_id
      .as_object_id()
      .unwrap()
      .to_hex()
  };
  let alice = user("alice", true).await;
  let disabled = user("disabled", false).await;
  let deleted = ObjectId::new().to_hex();

  for policy in [Optional, Enrolled, Required] {
    assert_eq!(startup_log(policy).await, Vec::<String>::new());
  }

  // As stored by `CreateSigningKey`.
  let key = |user_id: &str, name: &str| SigningKey {
    public_key: new_pair().public().to_string(),
    user_id: user_id.to_string(),
    name: name.to_string(),
    enabled: true,
    ..Default::default()
  };
  // Enrolled, or refused whatever they sign with.
  for not_counted in [
    SigningKey {
      post_quantum: Some(FINGERPRINT.to_string()),
      ..key(&alice, "enrolled")
    },
    SigningKey {
      enabled: false,
      ..key(&alice, "disabled")
    },
    SigningKey {
      expires: komodo_timestamp() - 1,
      ..key(&alice, "expired")
    },
    SigningKey {
      expires: -1,
      ..key(&alice, "long expired")
    },
    SigningKey {
      public_key: EncodedKeyPair::generate(PkiKind::Mutual)
        .unwrap()
        .public
        .into_inner(),
      ..key(&alice, "x25519")
    },
    key(&disabled, "of a disabled user"),
    key(&deleted, "of a deleted user"),
  ] {
    db.signing_keys.insert_one(not_counted).await.unwrap();
  }
  for policy in [Optional, Enrolled, Required] {
    assert_eq!(startup_log(policy).await, Vec::<String>::new());
  }

  // Two keys which authenticate.
  let (recreated, enrolled_later) = (new_pair(), new_pair());
  for (name, pair) in [
    ("recreated", &recreated),
    ("enrolled later", &enrolled_later),
  ] {
    let stored = SigningKey {
      public_key: pair.public().to_string(),
      // Not expired yet.
      expires: komodo_timestamp() + 60 * 60 * 1000,
      ..key(&alice, name)
    };
    db.signing_keys.insert_one(stored).await.unwrap();
  }
  let names = r#"| ["alice: enrolled later", "alice: recreated"]"#;
  for (policy, starts, says) in [
    (
      Enrolled,
      "INFO 2 signing key(s) have no post-quantum key yet:",
      "\"required\" would lock them out",
    ),
    (
      Required,
      "WARN 2 signing key(s) have no post-quantum key, and can not authenticate:",
      "as a new key pair or with their fingerprint (<public key>.<fingerprint>)",
    ),
  ] {
    let lines = startup_log(policy).await;
    let [line] = lines.as_slice() else {
      panic!("{policy}: {lines:?}");
    };
    assert!(line.starts_with(starts), "{line}");
    assert!(line.contains(says), "{line}");
    assert!(line.ends_with(names), "{line}");
  }
  assert_eq!(startup_log(Optional).await, Vec::<String>::new());

  // The ways out: refused under `required` with both keys too, until
  // the key is created again with its fingerprint (deleted first, as
  // it is stored once) or as a new pair ..
  let api = Api::spawn().await;
  let alice_answer = (StatusCode::OK, alice.clone());
  for pair in [&recreated, &enrolled_later] {
    assert_refused(
      api.request(Required, pair, SignatureScheme::Hybrid).await,
      POST_QUANTUM_KEY_NOT_REGISTERED,
    );
  }
  let e = create_key(&alice, Required, &registration(&recreated))
    .await
    .unwrap_err();
  assert_eq!(e.status, StatusCode::CONFLICT);
  delete_signing_key(recreated.public(), None).await.unwrap();
  create_key(&alice, Required, &registration(&recreated))
    .await
    .unwrap();
  let new_key =
    create_key(&alice, Required, "").await.unwrap().unwrap();
  assert_eq!(
    api
      .request(Required, &pair_of(&new_key), SignatureScheme::Hybrid)
      .await,
    alice_answer
  );
  // .. or signed a request with both keys under `enrolled`.
  assert_eq!(
    api
      .request(Enrolled, &enrolled_later, SignatureScheme::Hybrid)
      .await,
    alice_answer
  );
  for pair in [&recreated, &enrolled_later] {
    assert_eq!(
      api.request(Required, pair, SignatureScheme::Hybrid).await,
      alice_answer
    );
  }
  for policy in [Enrolled, Required] {
    assert_eq!(startup_log(policy).await, Vec::<String>::new());
  }

  // The first ten by name. A key without a name is named by its
  // public key, and a name can't add a line to the log.
  let unnamed = key(&alice, "");
  let unnamed_key = unnamed.public_key.clone();
  db.signing_keys.insert_one(unnamed).await.unwrap();
  db.signing_keys
    .insert_one(key(&alice, "0\nWARN forged"))
    .await
    .unwrap();
  for n in 0..10 {
    db.signing_keys
      .insert_one(key(&alice, &format!("z{n}")))
      .await
      .unwrap();
  }
  let lines = startup_log(Required).await;
  let [line] = lines.as_slice() else {
    panic!("{lines:?}");
  };
  assert!(line.starts_with("WARN 12 signing key(s)"), "{line}");
  assert!(!line.contains('\n'), "{line}");
  assert!(line.contains(r#""alice: 0\nWARN forged""#), "{line}");
  assert!(
    line.contains(&format!("\"alice: {unnamed_key}\"")),
    "{line}"
  );
  assert!(line.ends_with(r#""alice: z7"] and 2 more"#), "{line}");
  db.db.drop().await.unwrap();
}
