use anyhow::{Context, anyhow};
use database::mongo_indexed::{Document, doc};
use database::mungos::{
  by_id::find_one_by_id, find::find_collect,
  mongodb::options::FindOptions,
};
use komodo_client::{
  api::read::*,
  entities::provider::{GitProviderAccount, ImageRegistryAccount},
};
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    open_git_account, open_registry_account,
    status::{NotFoundContext as _, request_object_id},
  },
  state::db_client,
};

use super::ReadArgs;

impl Resolve<ReadArgs> for GetGitProviderAccount {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetGitProviderAccountResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only admins can read git provider accounts")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    request_object_id(&self.id)?;
    let mut res = find_one_by_id(&db_client().git_accounts, &self.id)
      .await
      .context("failed to query db for git provider accounts")?
      .not_found_context(
        "did not find git provider account with the given id",
      )?;
    open_git_account(&mut res)?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListGitProviderAccounts {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListGitProviderAccountsResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only admins can read git provider accounts")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let mut filter = Document::new();
    if let Some(domain) = self.domain {
      filter.insert("domain", domain);
    }
    if let Some(username) = self.username {
      filter.insert("username", username);
    }
    let mut res = find_collect(
      &db_client().git_accounts,
      filter,
      FindOptions::builder()
        .sort(doc! { "domain": 1, "username": 1 })
        .build(),
    )
    .await
    .context("failed to query db for git provider accounts")?;
    for account in &mut res {
      open_git_account(account)?;
    }
    Ok(res)
  }
}

impl Resolve<ReadArgs> for GetImageRegistryAccount {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetImageRegistryAccountResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only admins can read docker registry accounts")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    request_object_id(&self.id)?;
    let mut res =
      find_one_by_id(&db_client().registry_accounts, &self.id)
        .await
        .context("failed to query db for docker registry accounts")?
        .not_found_context(
          "did not find docker registry account with the given id",
        )?;
    open_registry_account(&mut res)?;
    Ok(res)
  }
}

impl Resolve<ReadArgs> for ListImageRegistryAccounts {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListImageRegistryAccountsResponse> {
    if !user.admin {
      return Err(
        anyhow!("Only admins can read docker registry accounts")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let mut filter = Document::new();
    if let Some(domain) = self.domain {
      filter.insert("domain", domain);
    }
    if let Some(username) = self.username {
      filter.insert("username", username);
    }
    let mut res = find_collect(
      &db_client().registry_accounts,
      filter,
      FindOptions::builder()
        .sort(doc! { "domain": 1, "username": 1 })
        .build(),
    )
    .await
    .context("failed to query db for docker registry accounts")?;
    for account in &mut res {
      open_registry_account(account)?;
    }
    Ok(res)
  }
}

/// What a stored account is listed by for the account selectors
/// (`ListGitProvidersFromConfig`, open to every user): its domain,
/// `https` and username. A projection, so the token is never read
/// from the database here (it stays sealed and out of memory).
fn account_name_projection() -> FindOptions {
  FindOptions::builder()
    .projection(doc! { "domain": 1, "https": 1, "username": 1 })
    .sort(doc! { "domain": 1, "username": 1 })
    .build()
}

/// The stored git provider accounts, names only
/// ([account_name_projection]).
pub(super) async fn stored_git_account_names()
-> anyhow::Result<Vec<GitProviderAccount>> {
  find_collect(
    &db_client().git_accounts,
    Document::new(),
    account_name_projection(),
  )
  .await
  .context("Failed to query database for git provider accounts")
}

/// The stored image registry accounts, names only
/// ([account_name_projection], `ListImageRegistriesFromConfig`).
pub(super) async fn stored_registry_account_names()
-> anyhow::Result<Vec<ImageRegistryAccount>> {
  find_collect(
    &db_client().registry_accounts,
    Document::new(),
    account_name_projection(),
  )
  .await
  .context("Failed to query database for image registry accounts")
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The stored accounts are read for the account selectors without
  /// their token (D-K17, K7-7).
  #[test]
  fn account_names_are_read_without_the_token() {
    let projection = account_name_projection().projection.unwrap();
    assert_eq!(
      projection,
      doc! { "domain": 1, "https": 1, "username": 1 }
    );
    assert!(!projection.contains_key("token"));
  }
}
