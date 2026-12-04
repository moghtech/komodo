//! The init admin's signing key: `init_admin_signing_key` (a public
//! key, with the key's name, expiry and source ip whitelist) has Core
//! create a signing key with the init admin user
//! ([super::ensure_init_user_and_resources]), so an automation holds
//! a credential before anyone logs in: `km` (`KOMODO_CLI_SIGNING_KEY`)
//! or a script signs with the private key it generated itself.
//!
//! The key is validated as `CreateSigningKey` validates one, before
//! the user is created: a key setting Core refuses creates neither,
//! so a fixed config and a restart give both, where a user without
//! its key would never be retried (nothing is created once a user
//! exists). Given as `<public key>.<fingerprint>` (the fingerprint of
//! its post-quantum key), the key is enrolled from the start, and
//! under `signed_request_post_quantum_signatures = "required"` it has
//! to be.

use anyhow::Context as _;
use komodo_client::entities::{
  config::core::{CoreConfig, parse_expiry},
  komodo_timestamp,
  signing_key::SigningKey,
};
use mogh_auth_client::config::PostQuantumSignatures;
use mogh_auth_server::{
  AuthImpl as _, validations::normalize_cidr_whitelist,
};

use crate::auth::{KomodoAuthImpl, signing_key::insert_signing_key};

/// The init admin's signing key as the config gives it
/// (`init_admin_signing_key` with `init_admin_signing_key_name`,
/// `init_admin_signing_key_expires` and
/// `init_admin_signing_key_cidr_whitelist`), before validation.
#[derive(Debug, Clone)]
pub struct InitAdminSigningKey {
  /// The key's name (`init_admin_signing_key_name`).
  pub name: String,
  /// The public key, an Ed25519 key as PEM or base64 SPKI, alone or
  /// followed by `.` and the fingerprint of its post-quantum key
  /// (`init_admin_signing_key`).
  pub public_key: String,
  /// The expiry (`init_admin_signing_key_expires`), see
  /// [parse_expiry].
  pub expires: String,
  /// The source ip whitelist
  /// (`init_admin_signing_key_cidr_whitelist`).
  pub cidr_whitelist: Vec<String>,
  /// Which keys Core takes
  /// (`signed_request_post_quantum_signatures`): under `required`,
  /// only one given with its fingerprint.
  pub post_quantum_signatures: PostQuantumSignatures,
}

/// The key as [InitAdminSigningKey::validated] checked it, ready to
/// be stored for the user.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedSigningKey {
  pub name: String,
  /// The public key as signed requests name their signer (base64
  /// spki der), the form Core stores.
  pub public_key: String,
  /// When the key expires, unix ms, `0` for never.
  pub expires: i64,
  pub cidr_whitelist: Vec<String>,
  /// The fingerprint of its post-quantum key, when it was given with
  /// it: the key is enrolled.
  pub post_quantum: Option<String>,
}

impl InitAdminSigningKey {
  /// The key the config describes: `None` without
  /// `init_admin_signing_key` (the loader drops an empty one).
  pub fn from_config(
    config: &CoreConfig,
  ) -> Option<InitAdminSigningKey> {
    let public_key = config.init_admin_signing_key.as_deref()?;
    Some(InitAdminSigningKey {
      name: config.init_admin_signing_key_name.clone(),
      public_key: public_key.to_string(),
      expires: config.init_admin_signing_key_expires.clone(),
      cidr_whitelist: config
        .init_admin_signing_key_cidr_whitelist
        .clone(),
      post_quantum_signatures: config
        .signed_request_post_quantum_signatures,
    })
  }

  /// The key validated as `CreateSigningKey` validates one, the
  /// error naming the setting: the name as a key name, the public
  /// key an Ed25519 key, stored as a signed request names its signer
  /// (base64 spki der) with the fingerprint given with it (required
  /// under `required`), the expiry counted from now, and the
  /// whitelist trimmed with each entry a CIDR range or ip.
  pub fn validated(self) -> anyhow::Result<ValidatedSigningKey> {
    setting(
      KomodoAuthImpl.validate_api_key_name(&self.name),
      "init_admin_signing_key_name",
    )?;
    let (public_key, post_quantum) =
      normalize_public_key(&self.public_key)?;
    if post_quantum.is_none()
      && self.post_quantum_signatures
        == PostQuantumSignatures::Required
    {
      return Err(anyhow::anyhow!(
        "Invalid 'init_admin_signing_key': \
        'signed_request_post_quantum_signatures' is 'required', \
        which only takes keys registered with their post-quantum \
        key: give the public key with its fingerprint \
        (<public key>.<fingerprint>)"
      ));
    }
    let expires = expires_at(&self.expires)?;
    let cidr_whitelist = setting(
      normalize_cidr_whitelist(&KomodoAuthImpl, self.cidr_whitelist),
      "init_admin_signing_key_cidr_whitelist",
    )?;
    Ok(ValidatedSigningKey {
      name: self.name,
      public_key,
      expires,
      cidr_whitelist,
      post_quantum,
    })
  }
}

/// A refusal named after the config setting it is about.
fn setting<T>(
  result: mogh_error::Result<T>,
  setting: &str,
) -> anyhow::Result<T> {
  result.map_err(|e| e.error.context(format!("Invalid '{setting}'")))
}

/// The public key as signed requests are matched with (base64 spki
/// der), so a key given as PEM is stored in the form the middleware
/// returns, as the auth server's `CreateSigningKey` stores one, and
/// the fingerprint of its post-quantum key when it is given with it
/// (`<public key>.<fingerprint>`). An error if it isn't an Ed25519
/// public key: signatures only verify with one. The value is never
/// repeated: it is public, but an operator may have pasted the wrong
/// thing.
fn normalize_public_key(
  public_key: &str,
) -> anyhow::Result<(String, Option<String>)> {
  mogh_pki::pq::HybridPublicKey::parse(
    mogh_pki::PkiKind::Signature,
    public_key,
  )
  .map(|key| {
    (
      key.public_key.into_inner(),
      key
        .post_quantum
        .map(mogh_pki::pq::PqFingerprint::into_inner),
    )
  })
  .map_err(|e| {
    if e.is::<mogh_pki::WrongKeyAlgorithm>() {
      e.context(
        "Invalid 'init_admin_signing_key': signing keys are Ed25519 \
        keys",
      )
    } else {
      e.context(
        "Invalid 'init_admin_signing_key': not an Ed25519 public key \
        (PEM or base64 SPKI, optionally followed by \
        .<post-quantum fingerprint>)",
      )
    }
  })
}

/// When a key created now expires, from the config's expiry (see
/// [parse_expiry]): `0` for never. An error for an expiry which
/// doesn't parse, or lies past what a timestamp holds.
fn expires_at(expires: &str) -> anyhow::Result<i64> {
  let Some(duration) = parse_expiry(expires)
    .context("Invalid 'init_admin_signing_key_expires'")?
  else {
    return Ok(0);
  };
  i64::try_from(duration.as_millis())
    .ok()
    .and_then(|ms| komodo_timestamp().checked_add(ms))
    .context(
      "Invalid 'init_admin_signing_key_expires': too far in the future",
    )
}

/// Stores the init admin's signing key for the user it was created
/// with (`username`, `user_id`), logging what was created. Failing
/// to store it is logged: the user exists, and a key can be created
/// for it after the login.
pub async fn create_init_admin_signing_key(
  username: &str,
  user_id: String,
  key: ValidatedSigningKey,
) {
  let created_at = komodo_timestamp();
  let signing_key = SigningKey {
    public_key: key.public_key,
    user_id,
    name: key.name,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires: key.expires,
    cidr_whitelist: key.cidr_whitelist,
    post_quantum: key.post_quantum,
  };
  if let Err(e) = insert_signing_key(&signing_key).await {
    error!(
      "Failed to create the signing key '{}' of the init admin user \
      '{username}': create one after logging in instead | {e:#}",
      signing_key.name
    );
    return;
  }
  info!(
    "Created the signing key '{}' of the init admin user '{username}' \
    from the config: {}, {}, {}",
    signing_key.name,
    if signing_key.expires == 0 {
      String::from("never expires")
    } else {
      format!(
        "expires at {}",
        jiff::Timestamp::from_millisecond(signing_key.expires)
          .map(|at| at.to_string())
          .unwrap_or_else(|_| signing_key.expires.to_string())
      )
    },
    if signing_key.cidr_whitelist.is_empty() {
      String::from("accepted from every ip")
    } else {
      format!(
        "accepted from {}",
        signing_key.cidr_whitelist.join(", ")
      )
    },
    crate::auth::signing_key::enrollment_description(
      signing_key.post_quantum.as_deref()
    ),
  );
}

#[cfg(test)]
mod tests {
  use mogh_pki::{EncodedKeyPair, PkiKind};

  use super::*;

  /// The key settings are validated as `CreateSigningKey` validates
  /// a key, naming the setting: a PEM key is stored as base64 spki,
  /// the whitelist trimmed, the expiry counted from now.
  #[test]
  fn the_signing_key_settings_are_validated() {
    let pair = EncodedKeyPair::generate(PkiKind::Signature).unwrap();
    let key =
      |public_key: &str, expires: &str, whitelist: &[&str]| {
        InitAdminSigningKey {
          name: String::from("terraform"),
          public_key: public_key.to_string(),
          expires: expires.to_string(),
          cidr_whitelist: whitelist
            .iter()
            .map(|s| s.to_string())
            .collect(),
          post_quantum_signatures: PostQuantumSignatures::Enrolled,
        }
      };
    let before = komodo_timestamp();
    let valid = key(
      &pair.public.as_pem(),
      "90d",
      &[" 10.0.0.0/8 ", "", "192.168.1.1"],
    )
    .validated()
    .unwrap();
    assert_eq!(valid.name, "terraform");
    assert_eq!(valid.public_key, pair.public.as_str());
    assert_eq!(valid.cidr_whitelist, ["10.0.0.0/8", "192.168.1.1"]);
    let ninety_days = 90 * 24 * 60 * 60 * 1000;
    assert!(valid.expires >= before + ninety_days);
    assert!(valid.expires <= komodo_timestamp() + ninety_days);
    // Base64 spki as given, never expiring, no whitelist.
    let valid =
      key(pair.public.as_str(), "0", &[]).validated().unwrap();
    assert_eq!(valid.public_key, pair.public.as_str());
    assert_eq!(valid.expires, 0);
    assert!(valid.cidr_whitelist.is_empty());
    assert_eq!(valid.post_quantum, None);
    // With the fingerprint of its post-quantum key: stored enrolled,
    // also where only enrolled keys are taken.
    let hybrid = pair.hybrid_public_key(PkiKind::Signature).unwrap();
    let fingerprint =
      hybrid.post_quantum.clone().unwrap().into_inner();
    for policy in [
      PostQuantumSignatures::Enrolled,
      PostQuantumSignatures::Required,
    ] {
      let valid = InitAdminSigningKey {
        post_quantum_signatures: policy,
        ..key(&format!(" {hybrid}\n"), "0", &[])
      }
      .validated()
      .unwrap();
      assert_eq!(valid.public_key, pair.public.as_str());
      assert_eq!(
        valid.post_quantum.as_deref(),
        Some(fingerprint.as_str())
      );
    }
    // Without, refused where only enrolled keys are taken.
    let message = format!(
      "{:#}",
      InitAdminSigningKey {
        post_quantum_signatures: PostQuantumSignatures::Required,
        ..key(pair.public.as_str(), "0", &[])
      }
      .validated()
      .unwrap_err()
    );
    assert!(message.contains("init_admin_signing_key"), "{message}");
    assert!(
      message.contains("<public key>.<fingerprint>"),
      "{message}"
    );

    let x25519 = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    for (key, setting) in [
      (key("not a key", "0", &[]), "init_admin_signing_key"),
      (
        key(&format!("{}.not a key", pair.public.as_str()), "0", &[]),
        "init_admin_signing_key",
      ),
      (
        key(x25519.public.as_str(), "0", &[]),
        "init_admin_signing_key",
      ),
      (
        key(pair.public.as_str(), "90", &[]),
        "init_admin_signing_key_expires",
      ),
      (
        key(pair.public.as_str(), "soon", &[]),
        "init_admin_signing_key_expires",
      ),
      (
        key(pair.public.as_str(), "0", &["10.0.0.0/8", "nope"]),
        "init_admin_signing_key_cidr_whitelist",
      ),
      (
        InitAdminSigningKey {
          name: "n".repeat(201),
          ..key(pair.public.as_str(), "0", &[])
        },
        "init_admin_signing_key_name",
      ),
    ] {
      let message = format!("{:#}", key.validated().unwrap_err());
      assert!(message.contains(setting), "{setting}: {message}");
      // The value is never repeated.
      assert!(!message.contains("not a key"), "{message}");
    }
  }

  /// Nothing without the public key; with it, the other settings
  /// come along, defaults included.
  #[test]
  fn the_key_is_read_from_the_config() {
    let mut config = CoreConfig::default();
    assert!(InitAdminSigningKey::from_config(&config).is_none());
    config.init_admin_signing_key =
      Some(String::from("MCowBQYDK2VwAyEAx"));
    let key = InitAdminSigningKey::from_config(&config).unwrap();
    assert_eq!(key.public_key, "MCowBQYDK2VwAyEAx");
    assert_eq!(key.name, "init-admin");
    assert_eq!(key.expires, "0");
    assert!(key.cidr_whitelist.is_empty());
    assert_eq!(
      key.post_quantum_signatures,
      PostQuantumSignatures::Enrolled
    );
    config.signed_request_post_quantum_signatures =
      PostQuantumSignatures::Required;
    assert_eq!(
      InitAdminSigningKey::from_config(&config)
        .unwrap()
        .post_quantum_signatures,
      PostQuantumSignatures::Required
    );
  }
}
