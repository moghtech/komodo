//! The external login providers behind [KomodoAuthImpl](super::KomodoAuthImpl).
//!
//! Two sources, merged by the auth server (static first):
//!
//! - **static**: the `oidc` / `github_oauth` / `google_oauth`
//!   tables of the Core config (the flat `oidc_*` keys), under the reserved id of their
//!   kind, so the callback urls registered at the provider
//!   (`/auth/oidc/callback`) keep working. Read only over the api.
//! - **stored**: the `LoginProvider` collection, managed by super
//!   admins over the auth api. The client secret is stored encrypted.
//!
//! The auth server asks for the stored providers on every
//! (unauthenticated) `GetLoginOptions`, so the decrypted list is
//! served from a short lived cache, dropped on every write.

use std::{sync::LazyLock, time::Duration};

use anyhow::Context as _;
use database::{bson::doc, mungos::find::find_collect};
use komodo_client::entities::{
  Operation, komodo_timestamp, login_provider::LoginProvider,
};
use mogh_auth_client::config::{
  ExternalLoginProvider, ExternalLoginProviderConfig, OidcConfig,
  TokenExchangeConfig,
};
use mogh_auth_server::validations::validate_http_url_without_userinfo;
use mogh_cache::LoadCache;
use mogh_error::{
  AddStatusCodeError as _, StatusCode, anyhow::anyhow,
};
use zeroize::{Zeroize as _, Zeroizing};

use crate::{
  auth::{audit, external},
  config::core_config,
  encryption::{self, LOGIN_PROVIDER_CLIENT_SECRET},
  helpers::user::lock_user,
  state::db_client,
};

/// Writes through this module drop the cache right away,
/// so this only bounds how long a change made directly
/// on the database goes unnoticed.
const CACHE_TTL: Duration = Duration::from_secs(30);

/// The enabled login providers of the Core config,
/// under the reserved id of their kind.
pub fn static_providers() -> Vec<ExternalLoginProvider> {
  static STATIC_PROVIDERS: LazyLock<Vec<ExternalLoginProvider>> =
    LazyLock::new(|| {
      let config = core_config();
      [
        (
          "OIDC",
          ExternalLoginProviderConfig::Oidc(config.oidc.clone()),
          config.oidc_token_exchange.clone(),
        ),
        (
          "Github",
          ExternalLoginProviderConfig::Github(
            config.github_oauth.clone(),
          ),
          // Github issues no signed tokens to exchange.
          TokenExchangeConfig::default(),
        ),
        (
          "Google",
          ExternalLoginProviderConfig::Google(
            config.google_oauth.clone(),
          ),
          config.google_oauth_token_exchange.clone(),
        ),
      ]
      .into_iter()
      .filter(|(_, config, _)| config.enabled())
      .map(|(name, config, token_exchange)| ExternalLoginProvider {
        id: config.kind().reserved_id().to_string(),
        name: name.to_string(),
        // Empty: the urls use the reserved id (`/auth/oidc/callback`).
        slug: String::new(),
        // Covered by the 'disable_*_registration' config.
        registration_disabled: false,
        token_exchange,
        config,
      })
      .collect()
    });
  STATIC_PROVIDERS.clone()
}

/// Refuses a Core config whose OIDC urls (`oidc_provider`,
/// `oidc_redirect_host`) carry credentials
/// (`https://user:password@host`), as the auth api refuses them for
/// a stored provider (mogh_auth_server's
/// `validate_http_url_without_userinfo`): they would be sent along
/// with every request to the provider, the redirect host put into
/// every user's browser, and both shown wherever the url is. Run at
/// startup before the config is logged, whether or not the provider
/// is enabled. The error names the setting, never the url.
///
/// Only credentials are refused: a url which isn't an http(s) url at
/// all is left to fail the OIDC login as it did, so a config which
/// started Core before still does.
pub fn check_static_provider_urls(
  oidc: &OidcConfig,
) -> anyhow::Result<()> {
  for (field, url) in [
    ("oidc_provider", &oidc.provider),
    ("oidc_redirect_host", &oidc.redirect_host),
  ] {
    let http_url = url::Url::parse(url)
      .is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    if http_url {
      validate_http_url_without_userinfo(field, url)?;
    }
  }
  Ok(())
}

/// Whether the id is one of the reserved ids of the static
/// providers. These are never stored, and users links to them
/// are kept while the provider is disabled in the config.
pub fn is_reserved_id(provider_id: &str) -> bool {
  matches!(provider_id, "oidc" | "github" | "google")
}

/// The decrypted stored providers. Holds client secrets,
/// wiped when the cache entry is replaced or dropped.
struct DecryptedProviders(Vec<ExternalLoginProvider>);

impl Drop for DecryptedProviders {
  fn drop(&mut self) {
    for provider in &mut self.0 {
      provider.config.zeroize();
    }
  }
}

static CACHE: LoadCache<DecryptedProviders> =
  LoadCache::new(CACHE_TTL);

/// The stored providers with their client secrets decrypted.
pub async fn list_providers()
-> mogh_error::Result<Vec<ExternalLoginProvider>> {
  CACHE
    .read_or_load(load_providers, |providers| providers.0.clone())
    .await
}

/// The stored provider with the id, its client secret decrypted.
pub async fn get_provider(
  provider_id: String,
) -> mogh_error::Result<Option<ExternalLoginProvider>> {
  // Through the cache, misses included: the login urls are
  // unauthenticated. Only the match is cloned: every clone
  // is another copy of a client secret.
  CACHE
    .read_or_load(load_providers, |providers| {
      providers
        .0
        .iter()
        .find(|provider| provider.id == provider_id)
        .cloned()
    })
    .await
}

async fn load_providers() -> mogh_error::Result<DecryptedProviders> {
  let stored = find_collect(&db_client().login_providers, None, None)
    .await
    .context("Failed to query database for login providers")?;
  Ok(DecryptedProviders(
    stored.into_iter().map(load_provider).collect(),
  ))
}

/// The auth server's provider for a stored one, with the
/// decrypted client secret put back in. A provider whose
/// secret can't be decrypted (wrong / lost encryption key)
/// is handed out disabled rather than left out, so super
/// admins can still see and delete it, or enter the client
/// secret again.
fn load_provider(stored: LoginProvider) -> ExternalLoginProvider {
  let mut provider = stored.into_external();
  let sealed = std::mem::take(provider.config.client_secret_mut());
  match encryption::open(
    &sealed,
    LOGIN_PROVIDER_CLIENT_SECRET,
    &provider.id,
  ) {
    Ok(secret) => {
      *provider.config.client_secret_mut() = secret.to_string()
    }
    Err(e) => {
      warn!(
        "Login provider '{}' ({}) is not usable | {e:#}",
        provider.name, provider.id
      );
      disable(&mut provider.config);
    }
  }
  provider
}

fn disable(config: &mut ExternalLoginProviderConfig) {
  match config {
    ExternalLoginProviderConfig::Oidc(config) => {
      config.enabled = false
    }
    ExternalLoginProviderConfig::Github(config)
    | ExternalLoginProviderConfig::Google(config) => {
      config.enabled = false
    }
  }
}

/// The provider as stored: the client secret encrypted.
fn stored_provider(
  mut provider: ExternalLoginProvider,
  sealed_secret: String,
) -> LoginProvider {
  *provider.config.client_secret_mut() = sealed_secret;
  LoginProvider {
    id: Default::default(),
    provider_id: provider.id,
    slug: provider.slug,
    name: provider.name,
    registration_disabled: provider.registration_disabled,
    token_exchange: provider.token_exchange,
    config: provider.config,
    created_at: 0,
    updated_at: 0,
  }
}

fn seal_secret(
  provider: &mut ExternalLoginProvider,
) -> anyhow::Result<String> {
  let secret = Zeroizing::new(std::mem::take(
    provider.config.client_secret_mut(),
  ));
  encryption::seal(
    &secret,
    LOGIN_PROVIDER_CLIENT_SECRET,
    &provider.id,
  )
}

pub async fn create_provider(
  mut provider: ExternalLoginProvider,
) -> mogh_error::Result<()> {
  let sealed = seal_secret(&mut provider)?;
  let name = provider.name.clone();
  let mut stored = stored_provider(provider, sealed);
  stored.created_at = komodo_timestamp();
  stored.updated_at = stored.created_at;
  let res = db_client()
    .login_providers
    .insert_one(&stored)
    .await
    .context("Failed to create login provider on database");
  CACHE.invalidate();
  res?;
  audit::record_update(
    Operation::CreateLoginProvider,
    "Create Login Provider",
    format!(
      "Created login provider '{name}' ({})",
      stored.provider_id
    ),
  )
  .await;
  Ok(())
}

/// Replaces a stored provider with the one the auth server merged,
/// which always carries the final client secret (a new one, or the
/// existing one carried over).
///
/// While the stored secret can't be decrypted the provider was
/// handed out disabled and without a secret, and what comes back
/// may just echo that. Saving it would disable the provider for
/// good, so the update is refused unless the client secret is
/// entered again.
pub async fn update_provider(
  mut provider: ExternalLoginProvider,
) -> mogh_error::Result<()> {
  let db = db_client();
  let existing = db
    .login_providers
    .find_one(doc! { "provider_id": &provider.id })
    .await
    .context("Failed to query database for login provider")?
    .context("No login provider found with given id")
    .map_err(|e| {
      mogh_error::Error::from(e).status_code(StatusCode::NOT_FOUND)
    })?;
  let stored_secret = existing.config.client_secret().to_string();
  let current = encryption::open(
    &stored_secret,
    LOGIN_PROVIDER_CLIENT_SECRET,
    &provider.id,
  );
  let sealed = match current {
    // Unchanged: keep the stored value, don't churn it.
    Ok(current)
      if current.as_str() == provider.config.client_secret() =>
    {
      provider.config.client_secret_mut().zeroize();
      stored_secret
    }
    Err(e) if provider.config.client_secret().is_empty() => {
      warn!("Refusing login provider update | {e:#}");
      return Err(
        anyhow!(
          "The client secret of '{}' can't be decrypted (the encryption key \
          changed), so the provider shows as disabled. \
          Enter the client secret again.",
          existing.name
        )
        .status_code(StatusCode::CONFLICT),
      );
    }
    _ => seal_secret(&mut provider)?,
  };
  let name = provider.name.clone();
  let mut stored = stored_provider(provider, sealed);
  stored.created_at = existing.created_at;
  stored.updated_at = komodo_timestamp();
  let res = db
    .login_providers
    .replace_one(doc! { "provider_id": &stored.provider_id }, &stored)
    .await
    .context("Failed to update login provider on database");
  CACHE.invalidate();
  res?;
  audit::record_update(
    Operation::UpdateLoginProvider,
    "Update Login Provider",
    format!(
      "Updated login provider '{name}' ({})",
      stored.provider_id
    ),
  )
  .await;
  Ok(())
}

/// Deletes a stored provider, and every users link to it
/// along with the groups and admin status the link granted.
pub async fn delete_provider(
  provider_id: String,
) -> mogh_error::Result<()> {
  let db = db_client();
  let Some(existing) = db
    .login_providers
    .find_one(doc! { "provider_id": &provider_id })
    .await
    .context("Failed to query database for login provider")?
  else {
    return Err(
      anyhow!("No login provider found with given id")
        .status_code(StatusCode::NOT_FOUND),
    );
  };
  // Disable first, so no logins happen during the clean up.
  let res = db
    .login_providers
    .update_one(
      doc! { "provider_id": &provider_id },
      doc! { "$set": {
        "config.params.enabled": false,
        "updated_at": komodo_timestamp(),
      } },
    )
    .await
    .context("Failed to disable login provider");
  CACHE.invalidate();
  res?;

  remove_provider_links(&provider_id).await?;

  let res = db
    .login_providers
    .delete_one(doc! { "provider_id": &provider_id })
    .await
    .context("Failed to delete login provider from database");
  CACHE.invalidate();
  res?;

  audit::record_update(
    Operation::DeleteLoginProvider,
    "Delete Login Provider",
    format!(
      "Deleted login provider '{}' ({provider_id})",
      existing.name
    ),
  )
  .await;
  Ok(())
}

/// Removes every users link to the provider,
/// along with what the link granted.
pub async fn remove_provider_links(
  provider_id: &str,
) -> anyhow::Result<usize> {
  let users = find_collect(
    &db_client().users,
    doc! { "external_logins.provider_id": provider_id },
    None,
  )
  .await
  .context("Failed to query database for linked users")?;
  let count = users.len();
  for user in users {
    let _lock = lock_user(&user.id).await;
    if let Err(e) =
      external::remove_link(&user.id, provider_id, false).await
    {
      warn!(
        "Failed to remove user {} ({}) link to login provider {provider_id} | {:#}",
        user.username, user.id, e.error
      );
    }
  }
  Ok(count)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The config's OIDC urls with credentials in their userinfo stop
  /// Core, with an error naming the setting and nothing of the url.
  /// Empty urls, urls without credentials and urls which are no
  /// http(s) url at all pass, as they did.
  #[test]
  fn static_provider_urls_with_credentials_are_refused() {
    let oidc = |provider: &str, redirect_host: &str| OidcConfig {
      provider: provider.to_string(),
      redirect_host: redirect_host.to_string(),
      ..Default::default()
    };
    for (config, field) in [
      (
        oidc(
          "https://svc:hunter2@idp.internal/application/o/komodo",
          "",
        ),
        "oidc_provider",
      ),
      (
        oidc("http:svc:hunter2@idp.internal/app", ""),
        "oidc_provider",
      ),
      (
        oidc(
          "https://idp.internal/application/o/komodo",
          "https://user@idp.example.com",
        ),
        "oidc_redirect_host",
      ),
    ] {
      let e = check_static_provider_urls(&config).unwrap_err();
      let e = format!("{e:#}");
      assert!(e.contains(&format!("'{field}'")), "{e}");
      assert!(e.contains("credentials"), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
      assert!(!e.contains("idp."), "{e}");
    }
    for config in [
      oidc("", ""),
      oidc(
        "https://idp.internal/application/o/komodo",
        "https://idp.example.com",
      ),
      // The path and query may hold an `@`.
      oidc("https://idp.internal/users/@me?login=a@b", ""),
      // No http(s) url: left for the OIDC login to report.
      oidc("idp.internal", "not a url"),
    ] {
      check_static_provider_urls(&config).unwrap();
    }
  }
}
