use anyhow::{Context as _, anyhow};
use komodo_client::{
  api::{read::FindUser, write::CreateSigningKeyForServiceUser},
  entities::{
    config::cli::args::create::CreateSigningKey, komodo_timestamp,
    signing_key::SigningKey,
  },
};
use mogh_pki::{EncodedKeyPair, PkiKind, pq::HybridPublicKey};
use serde_json::json;

use crate::config::cli_config;

pub async fn create(
  CreateSigningKey {
    name,
    for_user,
    expires,
    public_key,
    enrolled,
    use_api,
  }: &CreateSigningKey,
) -> anyhow::Result<()> {
  let expires = super::expires_at(*expires)?;

  // The public key of a pair kept elsewhere, read like Core reads a
  // public key: inline (pem or base64 spki, alone or followed by
  // `.<fingerprint>` of its post-quantum key) or `file:/path`. An
  // X25519 key (`km key gen` makes those, for Core / Periphery) is
  // refused: requests are signed with Ed25519 keys.
  let public_key = public_key
    .as_deref()
    .map(|spec| {
      HybridPublicKey::from_spec(PkiKind::Signature, spec).context(
        "Invalid public key: expected an Ed25519 public key (pem or base64 spki, \
        optionally followed by .<post-quantum fingerprint>), \
        or `file:/path/to/key.pub`. Leave it out to generate a pair",
      )
    })
    .transpose()?;

  let created = if *use_api {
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
    // km makes the pair here too, and gives Core the public key: the
    // private key never travels, and whether the key is enrolled
    // doesn't depend on what Core does with a pair it makes itself.
    let created = new_key(public_key, *enrolled)?;
    client
      .write(service_user_request(
        user.id,
        name.clone().unwrap_or_default(),
        expires,
        &created,
      ))
      .await?;
    created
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

    let created = new_key(public_key, *enrolled)?;
    let signing_key = new_signing_key(
      name.clone().unwrap_or_default(),
      user_id,
      expires,
      &created,
    )?;
    db.signing_keys.insert_one(&signing_key).await.context(
      "Failed to create signing key on database (a signing key with this public key may exist already)",
    )?;
    created
  };

  println!(
    "{}",
    serde_json::to_string_pretty(&created_json(&created))
      .context("Failed to serialize signing key to JSON")?
  );

  Ok(())
}

/// A signing key km registers: by its public key, which carries the
/// fingerprint of its post-quantum key when the key is enrolled
/// (`<public key>.<fingerprint>`), and the private key of the pair
/// when km generated it (shown once: Komodo only stores the public
/// key, which verifies and can't sign).
struct NewKey {
  public_key: HybridPublicKey,
  private_key: Option<String>,
}

/// The key to register: the public key given with `--public-key`,
/// whose fingerprint (or none) decides whether it is enrolled, or a
/// new Ed25519 pair, made as Core's auth server makes the keys of
/// its `CreateSigningKey`.
///
/// km holds the private key of a pair it generates, so it can enroll
/// the key with the post-quantum key derived from it: Core then takes
/// its requests signed with both keys (as km and the Rust client
/// sign), not with the Ed25519 key alone. `enrolled = false` leaves
/// the fingerprint out, for a client which signs with the Ed25519
/// key alone: its first request signed with both keys enrolls it.
fn new_key(
  public_key: Option<HybridPublicKey>,
  enrolled: bool,
) -> anyhow::Result<NewKey> {
  if let Some(public_key) = public_key {
    return Ok(NewKey {
      public_key,
      private_key: None,
    });
  }
  let pair = EncodedKeyPair::generate(PkiKind::Signature)
    .context("Failed to generate the signing key pair")?;
  let mut public_key = pair
    .hybrid_public_key(PkiKind::Signature)
    .context("Failed to derive the post-quantum key")?;
  if !enrolled {
    public_key.post_quantum = None;
  } else if public_key.post_quantum.is_none() {
    return Err(anyhow!("Failed to derive the post-quantum key"));
  }
  Ok(NewKey {
    public_key,
    private_key: Some(pair.private.into_inner()),
  })
}

/// `CreateSigningKeyForServiceUser` with the public key of `key`,
/// with its fingerprint when it is enrolled: Core stores what it is
/// given (and refuses a public key without a fingerprint where it
/// only takes enrolled keys).
fn service_user_request(
  user_id: String,
  name: String,
  expires: i64,
  key: &NewKey,
) -> CreateSigningKeyForServiceUser {
  CreateSigningKeyForServiceUser {
    user_id,
    name,
    expires,
    cidr_whitelist: Default::default(),
    public_key: key.public_key.to_string(),
  }
}

/// What km prints for a new signing key, the same in both modes: the
/// public key as it is registered (with the fingerprint of its
/// post-quantum key when it is enrolled, which the update and delete
/// requests also take), and the private key when km generated the
/// pair (`null` otherwise).
fn created_json(key: &NewKey) -> serde_json::Value {
  json!({
    "public_key": key.public_key.to_string(),
    "private_key": key.private_key,
  })
}

/// The signing key of `user_id` to write to the database for `key`:
/// the public key stored as base64 spki der (the form a signed
/// request names its signer by) with the fingerprint of its
/// post-quantum key when it is enrolled, and a name the auth
/// server's rules allow ([super::api_key::validate_api_key_name]).
fn new_signing_key(
  name: String,
  user_id: String,
  expires: i64,
  key: &NewKey,
) -> anyhow::Result<SigningKey> {
  super::api_key::validate_api_key_name(&name)?;
  let created_at = komodo_timestamp();
  Ok(SigningKey {
    public_key: key.public_key.public_key.as_str().to_string(),
    user_id,
    name,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires,
    cidr_whitelist: Default::default(),
    post_quantum: key
      .public_key
      .post_quantum
      .as_ref()
      .map(|fingerprint| fingerprint.as_str().to_string()),
  })
}

#[cfg(test)]
mod tests {
  use clap::Parser as _;
  use komodo_client::entities::config::cli::args::{
    CliArgs, Command, create::CreateCommand,
  };
  use mogh_pki::SpkiPublicKey;

  use super::*;

  /// The public key of `signing_key` as it is registered:
  /// `<public key>.<fingerprint>` when it is stored enrolled.
  fn registered(signing_key: &SigningKey) -> String {
    match &signing_key.post_quantum {
      Some(fingerprint) => {
        format!("{}.{fingerprint}", signing_key.public_key)
      }
      None => signing_key.public_key.clone(),
    }
  }

  /// What km stores (database mode), sends to Core (`--use-api`) and
  /// prints for `key`.
  fn stored_sent_printed(
    key: &NewKey,
  ) -> (
    SigningKey,
    CreateSigningKeyForServiceUser,
    serde_json::Value,
  ) {
    (
      new_signing_key(
        String::from("ci"),
        String::from("user-id"),
        0,
        key,
      )
      .unwrap(),
      service_user_request(
        String::from("service-user-id"),
        String::from("ci"),
        0,
        key,
      ),
      created_json(key),
    )
  }

  /// A generated key is an Ed25519 pair whose private key signs what
  /// the stored public key verifies (as Core verifies a request
  /// signature), the public key in the form Core stores. km holds its
  /// private key, so by default it is stored enrolled with the
  /// post-quantum key derived from it, sent to Core and printed with
  /// its fingerprint.
  #[test]
  fn generated_keys_sign_for_the_stored_public_key() {
    let key = new_key(None, true).unwrap();
    let (signing_key, request, printed) = stored_sent_printed(&key);
    assert_eq!(signing_key.name, "ci");
    assert_eq!(signing_key.user_id, "user-id");
    assert_eq!(signing_key.expires, 0);
    // Base64 spki der of an Ed25519 key.
    assert!(signing_key.public_key.starts_with("MCowBQYDK2VwAyEA"));
    let private_key = key.private_key.clone().unwrap();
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
    let hybrid = pair.hybrid_public_key(PkiKind::Signature).unwrap();
    let fingerprint = hybrid.post_quantum.clone().unwrap();
    assert_eq!(
      signing_key.post_quantum.as_deref(),
      Some(fingerprint.as_str())
    );
    assert_eq!(fingerprint.as_str().len(), 44);
    assert_eq!(registered(&signing_key), hybrid.to_string());
    assert_eq!(
      registered(&signing_key),
      format!("{}.{fingerprint}", signing_key.public_key)
    );
    // Core is given the same: it stores the key enrolled, and makes
    // no pair of its own.
    assert_eq!(request.public_key, hybrid.to_string());
    assert_eq!(request.user_id, "service-user-id");
    assert_eq!(
      printed,
      json!({
        "public_key": hybrid.to_string(),
        "private_key": private_key,
      })
    );
  }

  /// `--enrolled false`: a generated key without the fingerprint of
  /// its post-quantum key, for a client which signs with the Ed25519
  /// key alone. Stored, sent to Core and printed as the public key
  /// alone; the private key is still km's, printed once.
  #[test]
  fn keys_which_are_not_enrolled_go_without_their_fingerprint() {
    let key = new_key(None, false).unwrap();
    let (signing_key, request, printed) = stored_sent_printed(&key);
    let private_key = key.private_key.clone().unwrap();
    let pair = EncodedKeyPair::from_private_key(
      PkiKind::Signature,
      &private_key,
    )
    .unwrap();
    assert_eq!(signing_key.public_key, pair.public.as_str());
    assert_eq!(signing_key.post_quantum, None);
    assert_eq!(registered(&signing_key), pair.public.as_str());
    assert_eq!(request.public_key, pair.public.as_str());
    assert!(!request.public_key.contains('.'));
    assert_eq!(
      printed,
      json!({
        "public_key": pair.public.as_str(),
        "private_key": private_key,
      })
    );
    // A new pair each time.
    assert_ne!(
      new_key(None, false).unwrap().private_key,
      Some(private_key)
    );
  }

  /// A public key brought along is stored as given (normalized to
  /// base64 spki), and no private key comes back: it never left its
  /// owner. A pem is read, an X25519 key refused. Given with the
  /// fingerprint of its post-quantum key, it is stored enrolled;
  /// without, it is not (its first request signed with both keys
  /// enrolls it). The value decides, not `enrolled` (which clap
  /// refuses beside `--public-key`). Core is sent the same, and the
  /// same is printed.
  #[test]
  fn given_public_keys_are_stored_without_a_private_key() {
    let pair = EncodedKeyPair::generate(PkiKind::Signature).unwrap();
    let hybrid = pair.hybrid_public_key(PkiKind::Signature).unwrap();
    for enrolled in [true, false] {
      let given = HybridPublicKey::from_spec(
        PkiKind::Signature,
        &pair.public.as_pem(),
      )
      .unwrap();
      let key = new_key(Some(given), enrolled).unwrap();
      let (signing_key, request, printed) = stored_sent_printed(&key);
      assert_eq!(signing_key.public_key, pair.public.as_str());
      assert_eq!(signing_key.post_quantum, None);
      assert_eq!(registered(&signing_key), pair.public.as_str());
      assert_eq!(request.public_key, pair.public.as_str());
      assert_eq!(
        printed,
        json!({ "public_key": pair.public.as_str(), "private_key": null })
      );
      assert!(key.private_key.is_none());

      let given = HybridPublicKey::from_spec(
        PkiKind::Signature,
        &hybrid.to_string(),
      )
      .unwrap();
      let key = new_key(Some(given), enrolled).unwrap();
      let (signing_key, request, printed) = stored_sent_printed(&key);
      assert_eq!(signing_key.public_key, pair.public.as_str());
      assert_eq!(
        signing_key.post_quantum.as_deref(),
        hybrid.post_quantum.as_ref().map(|f| f.as_str())
      );
      assert_eq!(registered(&signing_key), hybrid.to_string());
      assert_eq!(request.public_key, hybrid.to_string());
      assert_eq!(
        printed,
        json!({ "public_key": hybrid.to_string(), "private_key": null })
      );
      assert!(key.private_key.is_none());
    }

    let signing_key = new_signing_key(
      String::from("terraform"),
      String::from("user-id"),
      1_700_000_000_000,
      &new_key(None, true).unwrap(),
    )
    .unwrap();
    assert_eq!(signing_key.expires, 1_700_000_000_000);
    let request = service_user_request(
      String::from("service-user-id"),
      String::from("terraform"),
      1_700_000_000_000,
      &new_key(None, true).unwrap(),
    );
    assert_eq!(request.name, "terraform");
    assert_eq!(request.expires, 1_700_000_000_000);

    let x25519 = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    assert!(
      HybridPublicKey::from_spec(
        PkiKind::Signature,
        x25519.public.as_str()
      )
      .is_err()
    );
    // A fingerprint which isn't one is refused.
    assert!(
      HybridPublicKey::from_spec(
        PkiKind::Signature,
        &format!("{}.nope", pair.public.as_str())
      )
      .is_err()
    );
  }

  /// Names are refused like the auth server's `CreateSigningKey`
  /// refuses them (over 200 characters, control characters).
  #[test]
  fn names_are_validated_like_the_auth_servers() {
    let max = mogh_auth_server::validations::MAX_API_KEY_NAME_LENGTH;
    let key = new_key(None, true).unwrap();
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
          &key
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
        &key
      )
      .is_err()
    );
  }

  /// `km create <args>` as clap parses it, for a signing key.
  fn parse(args: &[&str]) -> Result<CreateSigningKey, clap::Error> {
    let parsed = CliArgs::try_parse_from(
      ["km", "create"].iter().chain(args).copied(),
    )?;
    let Command::Create {
      command: CreateCommand::SigningKey(key),
    } = parsed.command
    else {
      panic!("not a create signing-key: {:?}", parsed.command);
    };
    Ok(key)
  }

  /// `--enrolled <true|false>`, `true` when it is left out, in both
  /// modes. `--enrolled false` makes the key which is not enrolled.
  /// Beside `--public-key` it is refused (in either form): the value
  /// given decides. Anything but `true` / `false` is refused.
  #[test]
  fn enrolled_is_true_unless_false_is_given() {
    for command in ["signing-key", "sk"] {
      for mode in [&[][..], &["--use-api"][..], &["-a"][..]] {
        let with = |args: &[&str]| {
          parse(
            &[command, "ci", "--for", "ci-bot"]
              .iter()
              .chain(mode)
              .chain(args)
              .copied()
              .collect::<Vec<_>>(),
          )
        };
        let key = with(&[]).unwrap();
        assert!(key.enrolled, "{command} {mode:?}");
        assert_eq!(key.use_api, !mode.is_empty());
        for (args, enrolled) in [
          (&["--enrolled", "true"][..], true),
          (&["--enrolled", "false"][..], false),
          (&["--enrolled=false"][..], false),
          (&["--enrolled=true"][..], true),
        ] {
          assert_eq!(
            with(args).unwrap().enrolled,
            enrolled,
            "{command} {mode:?} {args:?}"
          );
        }
        // A public key alone: the default, no conflict.
        let key =
          with(&["--public-key", "MCowBQYDK2VwAyEA"]).unwrap();
        assert!(key.enrolled);
        assert_eq!(
          key.public_key.as_deref(),
          Some("MCowBQYDK2VwAyEA")
        );
        for args in [
          &[
            "--public-key",
            "MCowBQYDK2VwAyEA",
            "--enrolled",
            "false",
          ][..],
          &["--enrolled", "true", "-k", "MCowBQYDK2VwAyEA"][..],
          &["--pub", "MCowBQYDK2VwAyEA", "--enrolled=false"][..],
        ] {
          assert_eq!(
            with(args).unwrap_err().kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{command} {mode:?} {args:?}"
          );
        }
        for args in [
          &["--enrolled", "no"][..],
          &["--enrolled", "maybe"][..],
          &["--enrolled", ""][..],
        ] {
          assert_eq!(
            with(args).unwrap_err().kind(),
            clap::error::ErrorKind::InvalidValue,
            "{command} {mode:?} {args:?}"
          );
        }
        assert!(with(&["--enrolled"]).is_err());
      }
    }
  }
}
