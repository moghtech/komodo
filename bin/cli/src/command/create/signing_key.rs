use anyhow::{Context as _, anyhow};
use komodo_client::{
  api::read::FindUser,
  entities::{
    config::cli::args::create::CreateSigningKey, komodo_timestamp,
    signing_key::SigningKey,
  },
};
use mogh_pki::{EncodedKeyPair, PkiKind, SpkiPublicKey};
use serde_json::json;

use crate::config::cli_config;

pub async fn create(
  CreateSigningKey {
    name,
    for_user,
    expires,
    public_key,
    use_api,
  }: &CreateSigningKey,
) -> anyhow::Result<()> {
  let expires = super::expires_at(*expires)?;

  // The public key of a pair kept elsewhere, read like Core reads a
  // public key: inline (pem or base64 spki) or `file:/path`. An
  // X25519 key (`km key gen` makes those, for Core / Periphery) is
  // refused: requests are signed with Ed25519 keys.
  let public_key = public_key
    .as_deref()
    .map(|spec| {
      SpkiPublicKey::from_spec(PkiKind::Signature, spec).context(
        "Invalid public key: expected an Ed25519 public key (pem or base64 spki), \
        or `file:/path/to/key.pub`. Leave it out to generate a pair",
      )
    })
    .transpose()?;

  if *use_api {
    // USE API
    // km authenticates with an api key or signing key, which are
    // refused every account request, including creating a signing
    // key for their own user.
    let username = for_user.as_deref().context(
      "`--use-api` needs `--for <service user>`: km authenticates with an api key or signing key, \
      and Komodo refuses those creating signing keys for their own user. \
      Pass `--for` with the username of a service user (requires an admin api key or signing key), \
      or leave out `--use-api` to create the key for any user through the database connection.",
    )?;
    let client = crate::command::komodo_client().await?;
    let user = client
      .read(FindUser {
        user: username.to_string(),
      })
      .await?;
    let created = client
      .write(
        komodo_client::api::write::CreateSigningKeyForServiceUser {
          user_id: user.id,
          name: name.clone().unwrap_or_default(),
          expires,
          cidr_whitelist: Default::default(),
          public_key: public_key
            .map(SpkiPublicKey::into_inner)
            .unwrap_or_default(),
        },
      )
      .await?;

    println!(
      "{}",
      serde_json::to_string_pretty(&created)
        .context("Failed to serialize signing key to JSON")?
    );
  } else {
    // USE DATABASE
    let db = database::Client::new(&cli_config().database).await?;

    let for_user = for_user.as_deref().context(
      "Pass `--for <username>` with the user to create the signing key for \
      (the positional argument is the signing key's name)",
    )?;
    let (user_id, config_type) = db.find_user_raw(for_user).await?;
    if config_type == "Workload" {
      return Err(anyhow!(
        "Workload users only act through token exchange, they can't have signing keys"
      ));
    }

    let (signing_key, private_key) = new_signing_key(
      name.clone().unwrap_or_default(),
      user_id,
      expires,
      public_key,
    )?;
    db.signing_keys.insert_one(&signing_key).await.context(
      "Failed to create signing key on database (a signing key with this public key may exist already)",
    )?;

    println!(
      "{}",
      serde_json::to_string_pretty(&json!({
        "public_key": signing_key.public_key,
        "private_key": private_key,
      }))
      .context("Failed to serialize signing key to JSON")?
    );
  }

  Ok(())
}

/// A new signing key of `user_id` to write to the database, and the
/// private key of its pair when km generated it (shown once: only
/// the public key is stored, which verifies and can't sign), made as
/// Core's auth server makes the keys of its `CreateSigningKey`: an
/// Ed25519 pair, the public key stored as base64 spki der (the form
/// a signed request names its signer by), with a name its rules
/// allow ([super::api_key::validate_api_key_name]).
fn new_signing_key(
  name: String,
  user_id: String,
  expires: i64,
  public_key: Option<SpkiPublicKey>,
) -> anyhow::Result<(SigningKey, Option<String>)> {
  super::api_key::validate_api_key_name(&name)?;
  let (public_key, private_key) = match public_key {
    Some(public_key) => (public_key.into_inner(), None),
    None => {
      let pair = EncodedKeyPair::generate(PkiKind::Signature)
        .context("Failed to generate the signing key pair")?;
      (pair.public.into_inner(), Some(pair.private.into_inner()))
    }
  };
  let created_at = komodo_timestamp();
  let signing_key = SigningKey {
    public_key,
    user_id,
    name,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires,
    cidr_whitelist: Default::default(),
  };
  Ok((signing_key, private_key))
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A generated key is an Ed25519 pair whose private key signs what
  /// the stored public key verifies (as Core verifies a request
  /// signature), the public key in the form Core stores.
  #[test]
  fn generated_keys_sign_for_the_stored_public_key() {
    let (signing_key, private_key) = new_signing_key(
      String::from("ci"),
      String::from("user-id"),
      0,
      None,
    )
    .unwrap();
    assert_eq!(signing_key.name, "ci");
    assert_eq!(signing_key.user_id, "user-id");
    assert_eq!(signing_key.expires, 0);
    // Base64 spki der of an Ed25519 key.
    assert!(signing_key.public_key.starts_with("MCowBQYDK2VwAyEA"));
    let private_key = private_key.unwrap();
    let pair = EncodedKeyPair::from_private_key(
      PkiKind::Signature,
      &private_key,
    )
    .unwrap();
    assert_eq!(pair.public.as_str(), signing_key.public_key);
    let signature =
      mogh_pki::signature::sign(&pair.private, b"message").unwrap();
    mogh_pki::signature::verify(
      &SpkiPublicKey::from(signing_key.public_key.clone()),
      b"message",
      &signature,
    )
    .unwrap();
  }

  /// A public key brought along is stored as given (normalized to
  /// base64 spki), and no private key comes back: it never left its
  /// owner. A pem is read, an X25519 key refused.
  #[test]
  fn given_public_keys_are_stored_without_a_private_key() {
    let pair = EncodedKeyPair::generate(PkiKind::Signature).unwrap();
    let public_key = SpkiPublicKey::from_spec(
      PkiKind::Signature,
      &pair.public.as_pem(),
    )
    .unwrap();
    let (signing_key, private_key) = new_signing_key(
      String::from("terraform"),
      String::from("user-id"),
      1_700_000_000_000,
      Some(public_key),
    )
    .unwrap();
    assert_eq!(signing_key.public_key, pair.public.as_str());
    assert_eq!(signing_key.expires, 1_700_000_000_000);
    assert!(private_key.is_none());
    let x25519 = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    assert!(
      SpkiPublicKey::from_spec(
        PkiKind::Signature,
        x25519.public.as_str()
      )
      .is_err()
    );
  }

  /// Names are refused like the auth server's `CreateSigningKey`
  /// refuses them (over 200 characters, control characters).
  #[test]
  fn names_are_validated_like_the_auth_servers() {
    let max = mogh_auth_server::validations::MAX_API_KEY_NAME_LENGTH;
    for name in [
      "x".repeat(max),
      "x".repeat(max + 1),
      String::from("ci\n"),
      String::from("\u{1b}[2J"),
      String::from("ci\r\nkey"),
      String::from("ci key ✓"),
    ] {
      assert_eq!(
        new_signing_key(
          name.clone(),
          String::from("user-id"),
          0,
          None
        )
        .is_ok(),
        mogh_auth_server::validations::validate_api_key_name(&name)
          .is_ok(),
        "{name:?}"
      );
    }
    assert!(
      new_signing_key(
        String::from("ci\n"),
        String::from("user-id"),
        0,
        None
      )
      .is_err()
    );
  }
}
