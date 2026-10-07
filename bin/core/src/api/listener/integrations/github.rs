use anyhow::{Context, anyhow};
use axum::http::HeaderMap;
use hex::ToHex;
use hmac::{Hmac, KeyInit as _, Mac};
use mogh_auth_server::validations::constant_time_eq;
use serde::Deserialize;
use sha2::Sha256;

use crate::config::core_config;

use super::{ExtractBranch, VerifySecret};

type HmacSha256 = Hmac<Sha256>;

/// Listener implementation for Github type API, including Gitea
pub struct Github;

impl VerifySecret for Github {
  #[instrument("VerifyGithubSecret", skip_all)]
  fn verify_secret(
    headers: &HeaderMap,
    body: &str,
    custom_secret: &str,
  ) -> anyhow::Result<()> {
    let signature = headers
      .get("x-hub-signature-256")
      .context("No github signature in headers")?;
    let signature = signature
      .to_str()
      .context("Failed to get signature as string")?;
    let signature =
      signature.strip_prefix("sha256=").unwrap_or(signature);
    let secret_bytes = if custom_secret.is_empty() {
      core_config().webhook_secret.as_bytes()
    } else {
      custom_secret.as_bytes()
    };
    if secret_bytes.is_empty() {
      return Err(anyhow!(
        "Webhook secret is not configured. Set 'webhook_secret' in the Core config, or a custom webhook secret on the resource."
      ));
    }
    let mut mac = HmacSha256::new_from_slice(secret_bytes)
      .context("Failed to create hmac sha256 from secret")?;
    mac.update(body.as_bytes());
    let expected = mac.finalize().into_bytes().encode_hex::<String>();
    // Constant time, so the response timing doesn't
    // reveal how much of a guessed signature matched.
    if constant_time_eq(signature, &expected) {
      Ok(())
    } else {
      Err(anyhow!("Signature does not equal expected"))
    }
  }
}

#[derive(Deserialize)]
struct GithubWebhookBody {
  #[serde(rename = "ref")]
  branch: String,
}

impl ExtractBranch for Github {
  fn extract_branch(body: &str) -> anyhow::Result<String> {
    let branch = serde_json::from_str::<GithubWebhookBody>(body)
      .context("Failed to parse github request body")?
      .branch
      .replace("refs/heads/", "");
    Ok(branch)
  }
}
