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
  let expires = if let Some(expires_days) = expires {
    // now + expires in ms
    komodo_timestamp() + expires_days * 24 * 60 * 60 * 1000
  } else {
    0
  };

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

    let key = format!("K_{}_K", random_string(40));
    let secret = format!("S_{}_S", random_string(40));
    let hashed_secret = bcrypt::hash(&secret, 10)
      .context("Failed at hashing secret string")?;

    db.api_keys
      .insert_one(&ApiKey {
        name: name.clone().unwrap_or_default(),
        user_id,
        key: key.clone(),
        secret: hashed_secret.clone(),
        created_at: komodo_timestamp(),
        expires,
        cidr_whitelist: Default::default(),
      })
      .await?;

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
