use std::fmt::Write;

use anyhow::{Context, anyhow};
use database::mongo_indexed::Document;
use database::mungos::mongodb::bson::{Bson, doc};
use indexmap::IndexSet;
use komodo_client::entities::SwarmOrServer;
use komodo_client::entities::{
  ResourceTarget,
  permission::{
    Permission, PermissionLevel, SpecificPermission, UserTarget,
  },
  provider::{GitProviderAccount, ImageRegistryAccount},
  repo::Repo,
  server::{Server, ServerState},
  user::User,
};
use mogh_resolver::HasResponse;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::helpers::swarm::{SwarmRequest, swarm_request};
use crate::{
  config::core_config,
  connection::PeripheryConnectionArgs,
  encryption::{self, GIT_ACCOUNT_TOKEN, REGISTRY_ACCOUNT_TOKEN},
  periphery::PeripheryClient,
  state::db_client,
};

pub mod action_state;
pub mod all_resources;
pub mod builder;
pub mod cancel;
pub mod channel;
pub mod contents;
pub mod core_key_rotation;
pub mod docker_secrets;
pub mod image_digest;
#[cfg(test)]
pub mod index_use;
pub mod log_search;
pub mod maintenance;
pub mod mask;
pub mod matcher;
pub mod prune;
pub mod query;
pub mod refusal;
pub mod source_file;
pub mod status;
pub mod swarm;
pub mod terminal;
pub mod timezone;
pub mod update;
pub mod user;
pub mod validations;

pub fn empty_or_only_spaces(word: &str) -> bool {
  if word.is_empty() {
    return true;
  }
  for char in word.chars() {
    if char != ' ' {
      return false;
    }
  }
  true
}

/// Decrypts the token of a git provider account read from the database.
pub fn open_git_account(
  account: &mut GitProviderAccount,
) -> anyhow::Result<()> {
  account.token =
    encryption::open(&account.token, GIT_ACCOUNT_TOKEN, &account.id)?
      .to_string();
  Ok(())
}

/// Decrypts the token of an image registry account read from the database.
pub fn open_registry_account(
  account: &mut ImageRegistryAccount,
) -> anyhow::Result<()> {
  account.token = encryption::open(
    &account.token,
    REGISTRY_ACCOUNT_TOKEN,
    &account.id,
  )?
  .to_string();
  Ok(())
}

/// First checks db for token, then checks core config.
/// Only errors if db call errors.
/// Returns (token, use_https)
pub async fn git_token(
  provider_domain: &str,
  account_username: &str,
  mut on_https_found: impl FnMut(bool),
) -> anyhow::Result<Option<String>> {
  if provider_domain.is_empty() || account_username.is_empty() {
    return Ok(None);
  }
  let db_provider = db_client()
    .git_accounts
    .find_one(doc! { "domain": provider_domain, "username": account_username })
    .await
    .context("failed to query db for git provider accounts")?;
  if let Some(mut provider) = db_provider {
    on_https_found(provider.https);
    open_git_account(&mut provider)?;
    return Ok(Some(provider.token));
  }
  Ok(
    core_config()
      .git_providers
      .iter()
      .find(|provider| provider.domain == provider_domain)
      .and_then(|provider| {
        on_https_found(provider.https);
        provider
          .accounts
          .iter()
          .find(|account| account.username == account_username)
          .map(|account| account.token.clone())
      }),
  )
}

/// [git_token] for a Stack, Build or Repo source: the linked Repo's
/// provider and account when there is one (`repo`), else the
/// resource's own (`provider`, `account`; a Repo's own executions
/// pass `repo: None`). Sets the `git_https` of the source used
/// (`https`, or the Repo's) to the provider's setting.
pub async fn git_token_for(
  provider: &str,
  account: &str,
  https: &mut bool,
  repo: Option<&mut Repo>,
) -> anyhow::Result<Option<String>> {
  let (provider, account, https) =
    git_token_source(provider, account, https, repo);
  git_token(&provider, account, |found| *https = found)
    .await
    .with_context(|| {
      format!(
        "Failed to get git token. Stopping run. | {provider} | {account}"
      )
    })
}

/// What [git_token_for] looks the token up by: the provider, account
/// and `git_https` of the linked Repo when there is one, else the
/// given ones. The provider is the one the source is cloned from
/// (RepoExecutionArgs), like for the remote refresh and the file
/// writes: with an empty one it is github.com, and the clone needs
/// that account's token.
fn git_token_source<'a>(
  provider: &'a str,
  account: &'a str,
  https: &'a mut bool,
  repo: Option<&'a mut Repo>,
) -> (String, &'a str, &'a mut bool) {
  let (provider, account, https) = match repo {
    Some(repo) => (
      repo.config.git_provider.as_str(),
      repo.config.git_account.as_str(),
      &mut repo.config.git_https,
    ),
    None => (provider, account, https),
  };
  (
    komodo_client::entities::git_clone_provider(provider),
    account,
    https,
  )
}

/// First checks db for token, then checks core config.
/// Only errors if db call errors.
pub async fn registry_token(
  provider_domain: &str,
  account_username: &str,
) -> anyhow::Result<Option<String>> {
  let provider = db_client()
    .registry_accounts
    .find_one(doc! { "domain": provider_domain, "username": account_username })
    .await
    .context("failed to query db for docker registry accounts")?;
  if let Some(mut provider) = provider {
    open_registry_account(&mut provider)?;
    return Ok(Some(provider.token));
  }
  Ok(
    core_config()
      .image_registries
      .iter()
      .find(|provider| provider.domain == provider_domain)
      .and_then(|provider| {
        provider
          .accounts
          .iter()
          .find(|account| account.username == account_username)
          .map(|account| account.token.clone())
      }),
  )
}

//

pub async fn periphery_client(
  server: &Server,
) -> anyhow::Result<PeripheryClient> {
  if !server.config.enabled {
    return Err(query::server_unavailable(
      "reach Periphery",
      &server.name,
      ServerState::Disabled,
    ));
  }
  PeripheryClient::new(PeripheryConnectionArgs::from_server(server))
    .await
}

/// [periphery_client] for a request a user makes of a Server:
/// refused with the `409` of [query::server_unavailable] (`what` names
/// the request, eg. "get container log") unless the Server is Ok in
/// the status cache, as the Server list shows it, before any
/// connection is tried (D-K15). A NotOk Server's connection error was
/// a `500`, which a client can't tell from a failure of Core. Core's
/// own polling (the monitor, which turns a Server Ok again) uses
/// [periphery_client], which refuses only a disabled Server.
pub async fn reachable_periphery_client(
  server: &Server,
  what: &str,
) -> anyhow::Result<PeripheryClient> {
  query::check_server_reachable(server, what).await?;
  periphery_client(server).await
}

#[instrument(
  "CreatePermission",
  skip(user),
  fields(
    operator = user.id,
    username = user.username
  )
)]
pub async fn create_permission<T>(
  user: &User,
  target: T,
  level: PermissionLevel,
  specific: IndexSet<SpecificPermission>,
) where
  T: Into<ResourceTarget> + std::fmt::Debug,
{
  // No need to actually create permissions for admins
  if user.admin {
    return;
  }
  let target: ResourceTarget = target.into();
  if let Err(e) = db_client()
    .permissions
    .insert_one(Permission {
      id: Default::default(),
      user_target: UserTarget::User(user.id.clone()),
      resource_target: target.clone(),
      level,
      specific,
    })
    .await
  {
    error!("failed to create permission for {target:?} | {e:#}");
  };
}

/// Flattens a document only one level deep
///
/// eg `{ config: { label: "yes", thing: { field1: "ok", field2: "ok" } } }` ->
/// `{ "config.label": "yes", "config.thing": { field1: "ok", field2: "ok" } }`
pub fn flatten_document(doc: Document) -> Document {
  let mut target = Document::new();

  for (outer_field, bson) in doc {
    if let Bson::Document(doc) = bson {
      for (inner_field, bson) in doc {
        target.insert(format!("{outer_field}.{inner_field}"), bson);
      }
    } else {
      target.insert(outer_field, bson);
    }
  }

  target
}

pub fn repo_link(
  provider: &str,
  repo: &str,
  branch: &str,
  https: bool,
) -> String {
  let provider =
    komodo_client::entities::strip_git_provider_scheme(provider);
  let mut res = format!(
    "http{}://{provider}/{repo}",
    if https { "s" } else { "" }
  );
  // Each provider uses a different link format to get to branches.
  // At least can support github for branch aware link.
  if provider == "github.com" {
    let _ = write!(&mut res, "/tree/{branch}");
  }
  res
}

pub async fn swarm_or_server_request<T>(
  swarm_or_server: &SwarmOrServer,
  request: T,
) -> anyhow::Result<T::Response>
where
  T: std::fmt::Debug + Clone + Serialize + HasResponse + SwarmRequest,
  T::Response: DeserializeOwned,
{
  match swarm_or_server {
    SwarmOrServer::Swarm(swarm) => {
      swarm_request(&swarm.config.server_ids, request).await
    }
    SwarmOrServer::Server(server) => {
      periphery_client(server).await?.request(request).await
    }
    SwarmOrServer::None => {
      Err(anyhow!("Resource has neither swarm nor server attached."))
    }
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::RepoExecutionArgs;

  use super::*;

  /// The git token is looked up by the provider the source is cloned
  /// from: an emptied provider is cloned from github.com, so its
  /// account's token is that provider's. A Repo's own executions
  /// (CloneRepo / PullRepo / BuildRepo) look it up by the Repo's
  /// fields, a Stack / Build by its linked Repo's when it has one.
  #[test]
  fn git_tokens_are_looked_up_by_the_clone_provider() {
    for (stored, expected) in
      [("", "github.com"), ("git.example.com", "git.example.com")]
    {
      // A Repo's own clone / pull / build: `repo: None`.
      let mut repo = Repo::default();
      repo.config.git_provider = stored.to_string();
      repo.config.git_account = String::from("ci");
      repo.config.git_https = true;
      let cloned_from = RepoExecutionArgs::from(&repo).provider;
      let (provider, account, https) = git_token_source(
        &repo.config.git_provider,
        &repo.config.git_account,
        &mut repo.config.git_https,
        None,
      );
      assert_eq!(provider, expected);
      assert_eq!(provider, cloned_from);
      assert_eq!(account, "ci");
      // The provider's https setting lands on the Repo cloned.
      *https = false;
      assert!(!repo.config.git_https);

      // A Stack / Build with a linked Repo: the Repo's source.
      let mut own_https = true;
      let mut linked = Repo::default();
      linked.config.git_provider = stored.to_string();
      linked.config.git_account = String::from("bot");
      linked.config.git_https = true;
      let cloned_from = RepoExecutionArgs::from(&linked).provider;
      let (provider, account, https) = git_token_source(
        "other.example.com",
        "ci",
        &mut own_https,
        Some(&mut linked),
      );
      assert_eq!(provider, expected);
      assert_eq!(provider, cloned_from);
      assert_eq!(account, "bot");
      *https = false;
      assert!(!linked.config.git_https);
      assert!(own_https);
    }
  }

  #[test]
  fn repo_link_avoids_duplicate_scheme_prefix() {
    assert_eq!(
      repo_link(
        "https://git.example.com",
        "owner/repo",
        "main",
        true
      ),
      "https://git.example.com/owner/repo"
    );
    assert_eq!(
      repo_link("https://github.com/", "owner/repo", "dev", true),
      "https://github.com/owner/repo/tree/dev"
    );
    assert_eq!(
      repo_link(
        "http://git.example.com",
        "owner/repo",
        "main",
        false
      ),
      "http://git.example.com/owner/repo"
    );
  }
}
