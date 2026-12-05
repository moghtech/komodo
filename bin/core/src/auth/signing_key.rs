//! Users' signing keys (mogh_auth's `CreateSigningKey`): key pairs
//! whose private key signs each request, recognized by the public
//! key Core stores (the `SigningKey` collection). The auth server
//! finds them by their public key ([KomodoAuthImpl]'s
//! `find_signing_key`), refuses a disabled or expired one (its
//! `verify_signing_key`) and checks, like an api key's, the key's
//! source ip whitelist, then Core loads the user.
//!
//! A request is signed with the Ed25519 key, and by default also with
//! the ML-DSA-65 (post-quantum) key derived from the same private
//! key. A key is enrolled once Core stores the fingerprint of that
//! key ([SigningKey::post_quantum]): from `CreateSigningKey` given
//! `<public key>.<fingerprint>`, or from the first request signed with
//! both which Core accepts ([pin_post_quantum]: the key and the user
//! authenticated, and the request is no replay, so a request which is
//! refused enrolls nothing). The auth server compares the
//! post-quantum key of every request with it, by
//! `signed_request_post_quantum_signatures` (its
//! `check_post_quantum_pin`, which [usable] applies to the open
//! websockets too).
//!
//! [KomodoAuthImpl]: super::KomodoAuthImpl

use std::{collections::HashMap, net::IpAddr, str::FromStr as _};

use anyhow::Context as _;
use database::{
  bson::{doc, oid::ObjectId},
  mungos::find::find_collect,
};
use komodo_client::entities::{
  komodo_timestamp, signing_key::SigningKey, user::User,
};
use mogh_auth_client::api::manage::CreateApiKey;
use mogh_auth_client::config::PostQuantumSignatures;
use mogh_auth_server::{
  AuthImpl as _,
  api_key::StoredSigningKey,
  middleware::{check_cidr_whitelist, check_post_quantum_pin},
};
use mogh_pki::{PkiKind, SpkiPublicKey};

use crate::{
  auth::{
    KomodoAuthImpl,
    api_key::{
      deletion_description, expiry_description, stored_expires,
      whitelist_description,
    },
  },
  helpers::status::conflict_on_duplicate,
  state::db_client,
};

/// Stores a new signing key of the user, as the auth server's
/// `CreateSigningKey` validated it (the name and whitelist, and the
/// public key normalized to base64 spki der), enrolled with
/// `post_quantum` when it was given with the fingerprint of its
/// post-quantum key (or generated under `required`).
pub async fn create_signing_key(
  user_id: String,
  CreateApiKey {
    name,
    expires,
    cidr_whitelist,
  }: CreateApiKey,
  public_key: String,
  post_quantum: Option<String>,
) -> anyhow::Result<SigningKey> {
  let created_at = komodo_timestamp();
  let signing_key = SigningKey {
    public_key,
    user_id,
    name,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires: stored_expires(expires)?,
    cidr_whitelist,
    post_quantum,
  };
  insert_signing_key(&signing_key).await?;
  info!(
    "Created signing key '{}' ({}) for user {}: {}, {}, {}",
    signing_key.name,
    signing_key.public_key,
    signing_key.user_id,
    expiry_description(signing_key.expires),
    whitelist_description(&signing_key.cidr_whitelist),
    enrollment_description(signing_key.post_quantum.as_deref()),
  );
  Ok(signing_key)
}

/// How a key's enrollment reads in the log.
pub fn enrollment_description(post_quantum: Option<&str>) -> String {
  match post_quantum {
    Some(fingerprint) => {
      format!("enrolled with post-quantum key {fingerprint}")
    }
    None => String::from("not enrolled with a post-quantum key"),
  }
}

/// Enrolls the signing key `public_key` with the post-quantum key of
/// `fingerprint`, which a request signed with both keys proved and
/// Core accepted (the auth server's `accept_signed_request`), unless
/// it is enrolled already, and returns the fingerprint the key has
/// after that: one conditional update (where `post_quantum` is
/// unset), so of two first requests arriving together one wins, and
/// a stored fingerprint is never replaced. The other request gets
/// the winner's fingerprint, which the auth server compares with
/// its own (another one: refused). `None` for a key deleted
/// meanwhile, which is left alone.
pub async fn pin_post_quantum(
  public_key: &str,
  fingerprint: &str,
) -> anyhow::Result<Option<String>> {
  let enrolled = db_client()
    .signing_keys
    .find_one_and_update(
      doc! { "public_key": public_key, "post_quantum": null },
      doc! { "$set": { "post_quantum": fingerprint } },
    )
    .await
    .context("Failed to enroll signing key on database")?;
  if let Some(signing_key) = enrolled {
    info!(
      "Signing key '{}' ({}) of user {} signed with both of its keys: {}",
      signing_key.name,
      signing_key.public_key,
      signing_key.user_id,
      enrollment_description(Some(fingerprint)),
    );
    return Ok(Some(fingerprint.to_string()));
  }
  // Nothing to enroll: the key has a fingerprint already, or is gone.
  let Some(signing_key) = find_signing_key(public_key).await? else {
    return Ok(None);
  };
  signing_key
    .post_quantum
    .with_context(|| {
      format!(
        "Signing key {public_key} was not enrolled, and has no post-quantum key"
      )
    })
    .map(Some)
}

/// How many keys [log_keys_without_post_quantum] names.
const NAMED_KEYS: usize = 10;

/// Logs at startup which signing keys have no post-quantum key.
///
/// With `required` Core refuses every request they sign, and tells
/// only the client why. With `enrolled` the line says which keys a
/// change to `required` would lock out. An admin finds them nowhere
/// else: a user's keys are listed to that user alone, and only a
/// service user's to admins.
pub async fn log_keys_without_post_quantum() {
  let required =
    match KomodoAuthImpl.signing_key_post_quantum_signatures() {
      PostQuantumSignatures::Optional => return,
      PostQuantumSignatures::Enrolled => false,
      PostQuantumSignatures::Required => true,
    };
  let mut names = match keys_without_post_quantum().await {
    Ok(names) => names,
    Err(e) => {
      warn!(
        "Failed to check the post-quantum keys of the signing keys | {e:#}"
      );
      return;
    }
  };
  let count = names.len();
  if count == 0 {
    return;
  }
  names.truncate(NAMED_KEYS);
  let more = match count - names.len() {
    0 => String::new(),
    more => format!(" and {more} more"),
  };
  // `{:?}`: users choose the names, and can't add a line to the log.
  if required {
    warn!(
      "{count} signing key(s) have no post-quantum key, and can not authenticate: 'signed_request_post_quantum_signatures' is \"required\". Delete them and create them again, as a new key pair or with their fingerprint (<public key>.<fingerprint>): each user on the profile page, an admin for a service user. Or set \"enrolled\" until each of them signed a request with both keys | {names:?}{more}"
    );
  } else {
    info!(
      "{count} signing key(s) have no post-quantum key yet: their first request signed with both keys adds it. Until then, 'signed_request_post_quantum_signatures' = \"required\" would lock them out | {names:?}{more}"
    );
  }
}

/// The signing keys without a post-quantum key, each as `<username>:
/// <key name>`, in this order. Only those which could authenticate
/// otherwise: enabled and not expired ([active]), of an enabled user,
/// and an Ed25519 key.
async fn keys_without_post_quantum() -> anyhow::Result<Vec<String>> {
  let mut keys = find_collect(
    &db_client().signing_keys,
    doc! { "post_quantum": null },
    None,
  )
  .await
  .context("Failed to query database for signing keys")?;
  keys.retain(|key| {
    active(key)
      && SpkiPublicKey::from_maybe_pem(
        PkiKind::Signature,
        &key.public_key,
      )
      .is_ok()
  });
  let user_ids = keys
    .iter()
    .filter_map(|key| ObjectId::from_str(&key.user_id).ok())
    .collect::<Vec<_>>();
  let usernames = find_collect(
    &db_client().users,
    doc! { "_id": { "$in": user_ids }, "enabled": true },
    None,
  )
  .await
  .context("Failed to query database for the users of signing keys")?
  .into_iter()
  .map(|user| (user.id, user.username))
  .collect::<HashMap<_, _>>();
  let mut names = keys
    .iter()
    .filter_map(|key| {
      let username = usernames.get(&key.user_id)?;
      // The name is optional, the public key tells the key apart too.
      let name = if key.name.is_empty() {
        &key.public_key
      } else {
        &key.name
      };
      Some(format!("{username}: {name}"))
    })
    .collect::<Vec<_>>();
  names.sort();
  Ok(names)
}

/// Inserts the key. Requests are recognized by the public key
/// alone, so one stored already (for any user) is refused with a
/// `409`: the unique index on it keeps two creates racing each other
/// from storing it twice.
pub async fn insert_signing_key(
  signing_key: &SigningKey,
) -> anyhow::Result<()> {
  db_client()
    .signing_keys
    .insert_one(signing_key)
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        String::from("This public key is already in use")
      })
    })
    .context("Failed to create signing key on database")?;
  Ok(())
}

/// The public key a signing key is stored under (base64 spki der),
/// from the one a request names it by: as listed, or pem, alone or
/// followed by the fingerprint of its post-quantum key
/// (`<public key>.<fingerprint>`, as `km create signing-key` prints
/// it), as the auth server's `DeleteSigningKey` takes it. The
/// fingerprint isn't compared: the key is found by its Ed25519 public
/// key. One which doesn't read as an Ed25519 key is looked up as
/// given.
pub fn stored_public_key(public_key: &str) -> String {
  mogh_pki::pq::HybridPublicKey::parse(
    mogh_pki::PkiKind::Signature,
    public_key,
  )
  .map(|key| key.public_key.into_inner())
  .unwrap_or_else(|_| public_key.to_string())
}

/// Find the signing key by public key (base64 spki der, as a
/// signed request names its signer), or None if it does not exist.
pub async fn find_signing_key(
  public_key: &str,
) -> anyhow::Result<Option<SigningKey>> {
  db_client()
    .signing_keys
    .find_one(doc! { "public_key": public_key })
    .await
    .context("Failed to query database for signing key")
}

/// Whether the signing key authenticates at all: enabled, and not
/// expired by the auth server's rule (`expires` unix ms, `0` never, a
/// negative one long expired).
fn active(signing_key: &SigningKey) -> bool {
  let expires = stored_signing_key(signing_key.clone()).expires;
  signing_key.enabled
    && (expires == 0 || expires > komodo_timestamp() as u64)
}

/// Whether the signing key still authenticates a connection opened
/// with it from `ip` ([super::check_credential]): [active], and its
/// cidr whitelist still accepting `ip`, as for an api key
/// ([super::api_key::usable]). And its enrollment taking the
/// signature the connection was opened with (`post_quantum`: the
/// fingerprint of the post-quantum key which signed it too, `None`
/// for the Ed25519 key alone), by `policy`, as the auth server judges
/// a request: a socket opened with the Ed25519 key alone closes once
/// the key is enrolled (by another client signing with both), unless
/// the policy is `optional`, and one opened with another post-quantum
/// key than the enrolled one closes.
pub fn usable(
  signing_key: &SigningKey,
  ip: IpAddr,
  post_quantum: Option<&str>,
  policy: PostQuantumSignatures,
) -> bool {
  active(signing_key)
    && check_cidr_whitelist(ip, &signing_key.cidr_whitelist).is_ok()
    && check_post_quantum_pin(
      policy,
      signing_key.post_quantum.as_deref(),
      post_quantum,
    )
    .is_ok()
}

/// The signing key as the auth server authenticates it: it refuses
/// a disabled one (`UpdateSigningKey` disables and enables keys) as it
/// does an expired one, once the signature verified. `expires` is
/// unix ms, `0` for never: a negative one (never written by
/// `CreateSigningKey`) counts as long expired, never as `0`.
pub fn stored_signing_key(
  signing_key: SigningKey,
) -> StoredSigningKey {
  StoredSigningKey {
    user_id: signing_key.user_id,
    enabled: signing_key.enabled,
    expires: u64::try_from(signing_key.expires).unwrap_or(1),
    cidr_whitelist: signing_key.cidr_whitelist,
    post_quantum: signing_key.post_quantum,
  }
}

/// Deletes the signing key, logging whose it was and who deleted it,
/// as [delete_api_key][super::api_key::delete_api_key] does.
pub async fn delete_signing_key(
  public_key: &str,
  operator: Option<&User>,
) -> anyhow::Result<()> {
  let deleted = db_client()
    .signing_keys
    .find_one_and_delete(doc! { "public_key": public_key })
    .await
    .context("Failed to delete signing key from database")?;
  if let Some(signing_key) = deleted {
    info!(
      "{}",
      deletion_description(
        "signing key",
        &signing_key.name,
        &signing_key.public_key,
        &signing_key.user_id,
        operator,
      )
    );
  }
  Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
  use super::*;

  tokio::task_local! {
    /// The `signed_request_post_quantum_signatures` of
    /// [KomodoAuthImpl](crate::auth::KomodoAuthImpl) within a test,
    /// over the config's.
    pub(crate) static POLICY: PostQuantumSignatures;
  }

  pub(super) const FINGERPRINT: &str =
    "LGZTg0UHCkNViPgfYef7dxuKnwTCAN2hye+H65uG+LM=";
  pub(super) const OTHER_FINGERPRINT: &str =
    "AAAAg0UHCkNViPgfYef7dxuKnwTCAN2hye+H65uG+LM=";

  fn signing_key(expires: i64) -> SigningKey {
    SigningKey {
      public_key: String::from("MCowBQYDK2VwAyEApublic"),
      user_id: String::from("user"),
      name: String::from("terraform"),
      enabled: true,
      created_at: 1,
      updated_at: 1,
      expires,
      cidr_whitelist: vec![String::from("10.0.0.0/8")],
      post_quantum: None,
    }
  }

  /// The stored key keeps its owner, enabled state, expiry,
  /// whitelist and enrollment; a negative expiry is long expired,
  /// not "never" (`0`).
  #[test]
  fn signing_keys_are_stored_keys_of_the_auth_server() {
    let stored = stored_signing_key(signing_key(1_700_000_000_000));
    assert_eq!(stored.user_id, "user");
    assert!(stored.enabled);
    assert_eq!(stored.expires, 1_700_000_000_000);
    assert_eq!(stored.cidr_whitelist, ["10.0.0.0/8"]);
    assert_eq!(stored.post_quantum, None);
    assert_eq!(stored_signing_key(signing_key(0)).expires, 0);
    assert_eq!(stored_signing_key(signing_key(-5)).expires, 1);
    let enrolled = SigningKey {
      post_quantum: Some(String::from(FINGERPRINT)),
      ..signing_key(0)
    };
    assert_eq!(
      stored_signing_key(enrolled).post_quantum.as_deref(),
      Some(FINGERPRINT)
    );
    // A connection opened with one stops with it.
    let ip = IpAddr::from([10, 1, 2, 3]);
    let usable = |key: &SigningKey, ip| {
      usable(key, ip, None, PostQuantumSignatures::Enrolled)
    };
    assert!(usable(&signing_key(0), ip));
    assert!(usable(&signing_key(komodo_timestamp() + 60_000), ip));
    assert!(!usable(&signing_key(komodo_timestamp() - 1), ip));
    assert!(!usable(&signing_key(-5), ip));
    // A disabled key stops its connections too, whatever its expiry,
    // and is disabled for the auth server.
    let mut disabled = signing_key(0);
    disabled.enabled = false;
    assert!(!usable(&disabled, ip));
    assert!(!stored_signing_key(disabled).enabled);
    // So does one whose whitelist no longer accepts the ip.
    assert!(!usable(&signing_key(0), IpAddr::from([203, 0, 113, 9])));
  }

  #[test]
  fn update_and_delete_find_keys_by_any_form_of_their_public_key() {
    let pair = mogh_pki::EncodedKeyPair::generate(
      mogh_pki::PkiKind::Signature,
    )
    .unwrap();
    let hybrid = pair
      .hybrid_public_key(mogh_pki::PkiKind::Signature)
      .unwrap();
    for given in [
      pair.public.as_str().to_string(),
      pair.public.as_pem(),
      hybrid.to_string(),
      format!(" {hybrid}\n"),
    ] {
      assert_eq!(stored_public_key(&given), pair.public.as_str());
    }
    // Anything else (eg. a key stored before keys were normalized)
    // is looked up as given.
    assert_eq!(
      stored_public_key("MCowBQYDK2VwAyEApublic"),
      "MCowBQYDK2VwAyEApublic"
    );
  }

  /// A connection keeps being taken as a request signed like its
  /// upgrade would be: once the key is enrolled, one opened with the
  /// Ed25519 key alone closes (unless the policy is `optional`), one
  /// opened with another post-quantum key closes whatever the policy,
  /// and under `required` one of a key which is not enrolled closes.
  #[test]
  fn open_connections_follow_the_enrollment() {
    use PostQuantumSignatures::*;
    let ip = IpAddr::from([10, 1, 2, 3]);
    let enrolled = SigningKey {
      post_quantum: Some(String::from(FINGERPRINT)),
      ..signing_key(0)
    };
    let not_enrolled = signing_key(0);
    for (key, signed_with, policy, taken) in [
      (&enrolled, Some(FINGERPRINT), Optional, true),
      (&enrolled, Some(FINGERPRINT), Enrolled, true),
      (&enrolled, Some(FINGERPRINT), Required, true),
      (&enrolled, Some(OTHER_FINGERPRINT), Optional, false),
      (&enrolled, Some(OTHER_FINGERPRINT), Enrolled, false),
      (&enrolled, Some(OTHER_FINGERPRINT), Required, false),
      (&enrolled, None, Optional, true),
      (&enrolled, None, Enrolled, false),
      (&enrolled, None, Required, false),
      (&not_enrolled, Some(FINGERPRINT), Optional, true),
      (&not_enrolled, Some(FINGERPRINT), Enrolled, true),
      (&not_enrolled, Some(FINGERPRINT), Required, false),
      (&not_enrolled, None, Optional, true),
      (&not_enrolled, None, Enrolled, true),
      (&not_enrolled, None, Required, false),
    ] {
      assert_eq!(
        usable(key, ip, signed_with, policy),
        taken,
        "{:?} {signed_with:?} {policy:?}",
        key.post_quantum
      );
    }
  }
}

#[cfg(test)]
mod live_tests;
