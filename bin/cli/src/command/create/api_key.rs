use anyhow::{Context as _, anyhow};
use komodo_client::{
  api::read::FindUser,
  entities::{
    api_key::ApiKey, config::cli::args::create::CreateApiKey,
    komodo_timestamp, random_string,
  },
};
use serde_json::json;

use crate::config::cli_config;

pub async fn create(
  CreateApiKey {
    name,
    for_user,
    expires,
    use_api,
  }: &CreateApiKey,
) -> anyhow::Result<()> {
  let expires = super::expires_at(*expires)?;

  if *use_api {
    // USE API
    // km authenticates with an api key, and api keys are refused every
    // account request, including creating an api key for their own user.
    let username = for_user.as_deref().context(
      "`--use-api` needs `--for <service user>`: km authenticates with an api key, \
      and Komodo refuses api keys creating api keys for their own user. \
      Pass `--for` with the username of a service user (requires an admin api key), \
      or leave out `--use-api` to create the key for any user through the database connection.",
    )?;
    let client = crate::command::komodo_client().await?;
    let user = client
      .read(FindUser {
        user: username.to_string(),
      })
      .await?;
    let keys = client
      .write(komodo_client::api::write::CreateApiKeyForServiceUser {
        user_id: user.id,
        name: name.clone().unwrap_or_default(),
        expires,
        cidr_whitelist: Default::default(),
      })
      .await?;

    println!(
      "{}",
      serde_json::to_string_pretty(&keys)
        .context("Failed to serialize api keys to JSON")?
    );
  } else {
    // USE DATABASE
    let db = database::Client::new(&cli_config().database).await?;

    let for_user = for_user.as_deref().context(
      "Pass `--for <username>` with the user to create the api key for \
      (the positional argument is the api key's name)",
    )?;
    let (user_id, config_type) = db.find_user_raw(for_user).await?;
    if config_type == "Workload" {
      return Err(anyhow!(
        "Workload users only act through token exchange, they can't have api keys"
      ));
    }

    let (api_key, secret) = new_api_key(
      name.clone().unwrap_or_default(),
      user_id,
      expires,
    )?;
    let key = api_key.key.clone();
    db.api_keys.insert_one(&api_key).await?;

    println!(
      "{}",
      serde_json::to_string_pretty(
        &json!({ "key": key, "secret": secret })
      )
      .context("Failed to serialize api keys to JSON")?
    );
  }

  Ok(())
}

/// A new api key of `user_id` to write to the database, and its
/// secret (shown once: only its hash is stored), made as Core's auth
/// server makes the keys of its api ([generate_api_key_parts]), with a
/// name its rules allow ([validate_api_key_name]).
fn new_api_key(
  name: String,
  user_id: String,
  expires: i64,
) -> anyhow::Result<(ApiKey, String)> {
  validate_api_key_name(&name)?;
  let ApiKeyParts {
    key,
    secret,
    hashed_secret,
  } = generate_api_key_parts()?;
  let created_at = komodo_timestamp();
  let api_key = ApiKey {
    name,
    user_id,
    key,
    secret: hashed_secret,
    enabled: true,
    created_at,
    updated_at: created_at,
    expires,
    cidr_whitelist: Default::default(),
  };
  Ok((api_key, secret))
}

/// The most characters of an api key's name: mogh_auth_server's
/// `MAX_API_KEY_NAME_LENGTH`, which its `CreateApiKey` enforces.
const MAX_API_KEY_NAME_LENGTH: usize = 200;

/// mogh_auth_server's `validate_api_key_name`, which `CreateApiKey`
/// and `CreateSigningKey` run, with the same validator (the tests
/// compare them): at most [MAX_API_KEY_NAME_LENGTH] characters, and
/// no control characters (a line break or an escape sequence would
/// reach Core's key audit logs and the key tables). The error names
/// what is wrong, never the name.
pub(super) fn validate_api_key_name(
  name: &str,
) -> anyhow::Result<()> {
  mogh_validations::StringValidator::default()
    .max_length(MAX_API_KEY_NAME_LENGTH)
    .validate(name)
    .context("Failed to validate api key name")
}

struct ApiKeyParts {
  key: String,
  secret: String,
  hashed_secret: String,
}

/// mogh_auth_server's `api_key::generate_api_key_parts` with Core's
/// parameters ([database::API_KEY_SECRET_LENGTH],
/// [database::API_KEY_BCRYPT_COST]), as Core's `CreateApiKey` runs it:
/// a key and a secret of random alphanumeric characters, and the
/// bcrypt hash of the secret, which is stored. A copy rather than the
/// export, so km doesn't depend on the auth server (axum, tower, the
/// login providers): the tests compare the two.
fn generate_api_key_parts() -> anyhow::Result<ApiKeyParts> {
  let key =
    format!("K_{}_K", random_string(database::API_KEY_SECRET_LENGTH));
  let secret =
    format!("S_{}_S", random_string(database::API_KEY_SECRET_LENGTH));
  let hashed_secret =
    bcrypt::hash(&secret, database::API_KEY_BCRYPT_COST)
      .context("Failed at hashing secret string")?;
  Ok(ApiKeyParts {
    key,
    secret,
    hashed_secret,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The bcrypt cost a hash was made with (`$2b$10$...`).
  fn bcrypt_cost(hash: &str) -> &str {
    hash.split('$').nth(2).unwrap()
  }

  /// km's keys are made like the auth server's (mogh_auth_server's
  /// `generate_api_key_parts` with Core's parameters, as Core's
  /// `CreateApiKey` makes them): the key and the secret have the same
  /// shape, and the stored hash verifies the secret (Core
  /// authenticates the key with bcrypt against it) at the same cost.
  /// Fails as soon as either drifts.
  #[test]
  fn keys_are_made_like_the_auth_servers() {
    let km = generate_api_key_parts().unwrap();
    let lib = mogh_auth_server::api_key::generate_api_key_parts(
      database::API_KEY_SECRET_LENGTH,
      database::API_KEY_BCRYPT_COST,
    )
    .unwrap();
    for (km, lib) in [(&km.key, &lib.key), (&km.secret, &lib.secret)]
    {
      assert_eq!(km.len(), lib.len(), "{km}");
      assert_eq!(km[..2], lib[..2]);
      assert_eq!(km[km.len() - 2..], lib[lib.len() - 2..]);
      let random = &km[2..km.len() - 2];
      assert!(random.chars().all(|c| c.is_ascii_alphanumeric()));
    }
    assert!(bcrypt::verify(&km.secret, &km.hashed_secret).unwrap());
    assert!(!bcrypt::verify(&lib.secret, &km.hashed_secret).unwrap());
    assert_eq!(
      bcrypt_cost(&km.hashed_secret),
      bcrypt_cost(&lib.hashed_secret)
    );
  }

  /// The api key record km writes: the hash, never the secret.
  #[test]
  fn new_keys_store_the_hash() {
    let (api_key, secret) =
      new_api_key(String::from("ci"), String::from("user-id"), 0)
        .unwrap();
    assert_eq!(api_key.name, "ci");
    assert_eq!(api_key.user_id, "user-id");
    assert_ne!(api_key.secret, secret);
    assert!(bcrypt::verify(&secret, &api_key.secret).unwrap());
  }

  /// Names are refused like the auth server's `CreateApiKey` refuses
  /// them (over 200 characters, control characters).
  #[test]
  fn names_are_validated_like_the_auth_servers() {
    let max = mogh_auth_server::validations::MAX_API_KEY_NAME_LENGTH;
    assert_eq!(MAX_API_KEY_NAME_LENGTH, max);
    for name in [
      String::new(),
      String::from("ci"),
      "x".repeat(max),
      "x".repeat(max + 1),
      "é".repeat(max),
      "é".repeat(max + 1),
      String::from("ci\n"),
      String::from("\u{1b}[2J"),
      String::from("ci\tkey"),
      String::from("ci\u{7f}"),
      String::from("ci key ✓"),
    ] {
      assert_eq!(
        new_api_key(name.clone(), String::from("user-id"), 0).is_ok(),
        mogh_auth_server::validations::validate_api_key_name(&name)
          .is_ok(),
        "{name:?}"
      );
    }
    // Refused, without repeating the name.
    let e = format!(
      "{:#}",
      new_api_key(
        String::from("ci\u{1b}[2J"),
        String::from("user-id"),
        0
      )
      .unwrap_err()
    );
    assert!(e.contains("Control character"), "{e}");
    assert!(!e.contains("[2J"), "{e}");
  }
}
