//! The git provider and image registry accounts: one Create / Update
//! / Delete flow ([Account]), which differs only in the collection,
//! the encrypted field, the operations and the wording.

use anyhow::{Context, anyhow};
use database::{
  encryption::FieldId,
  mungos::{
    by_id::{delete_one_by_id, find_one_by_id, update_one_by_id},
    mongodb::{
      Collection,
      bson::{doc, oid::ObjectId, to_document},
    },
  },
};
use komodo_client::{
  api::write::*,
  entities::{
    Operation, ResourceTarget,
    provider::{
      GitProviderAccount, ImageRegistryAccount,
      PartialGitProviderAccount, PartialImageRegistryAccount,
    },
    user::User,
  },
};
use mogh_error::AddStatusCodeError;
use mogh_resolver::Resolve;
use reqwest::StatusCode;
use serde::{Serialize, de::DeserializeOwned};

use crate::{
  encryption::{self, GIT_ACCOUNT_TOKEN, REGISTRY_ACCOUNT_TOKEN},
  helpers::{
    open_git_account, open_registry_account,
    status::{conflict_on_duplicate, not_found, request_object_id},
    update::{add_update, make_update},
  },
  state::db_client,
};

use super::WriteArgs;

/// A kind of account (git provider, image registry): what its Create /
/// Update / Delete handlers need to know of it.
trait Account:
  Serialize + DeserializeOwned + Send + Sync + Unpin + 'static
{
  type Partial: Serialize + Into<Self>;

  /// Eg. "git provider account", for the messages and logs.
  const KIND: &'static str;
  /// The field the token is encrypted as.
  const TOKEN: FieldId;
  /// The operations the Updates record.
  const CREATE: Operation;
  const UPDATE: Operation;
  const DELETE: Operation;

  fn collection() -> &'static Collection<Self>;

  fn id_mut(&mut self) -> &mut String;
  fn token_mut(&mut self) -> &mut String;
  fn domain(&self) -> &str;
  fn username(&self) -> &str;
  /// Decrypts the token of an account read from the database.
  fn open(&mut self) -> anyhow::Result<()>;

  /// The id, domain, username and token of a partial account.
  fn partial_parts(partial: &mut Self::Partial) -> PartialParts<'_>;
}

/// The fields of a partial account the handlers check or change.
struct PartialParts<'a> {
  id: &'a mut Option<String>,
  domain: Option<&'a str>,
  username: Option<&'a str>,
  token: Option<&'a mut String>,
}

impl Account for GitProviderAccount {
  type Partial = PartialGitProviderAccount;
  const KIND: &'static str = "git provider account";
  const TOKEN: FieldId = GIT_ACCOUNT_TOKEN;
  const CREATE: Operation = Operation::CreateGitProviderAccount;
  const UPDATE: Operation = Operation::UpdateGitProviderAccount;
  const DELETE: Operation = Operation::DeleteGitProviderAccount;

  fn collection() -> &'static Collection<Self> {
    &db_client().git_accounts
  }
  fn id_mut(&mut self) -> &mut String {
    &mut self.id
  }
  fn token_mut(&mut self) -> &mut String {
    &mut self.token
  }
  fn domain(&self) -> &str {
    &self.domain
  }
  fn username(&self) -> &str {
    &self.username
  }
  fn open(&mut self) -> anyhow::Result<()> {
    open_git_account(self)
  }
  fn partial_parts(partial: &mut Self::Partial) -> PartialParts<'_> {
    PartialParts {
      id: &mut partial.id,
      domain: partial.domain.as_deref(),
      username: partial.username.as_deref(),
      token: partial.token.as_mut(),
    }
  }
}

impl Account for ImageRegistryAccount {
  type Partial = PartialImageRegistryAccount;
  const KIND: &'static str = "image registry account";
  const TOKEN: FieldId = REGISTRY_ACCOUNT_TOKEN;
  const CREATE: Operation = Operation::CreateDockerRegistryAccount;
  const UPDATE: Operation = Operation::UpdateDockerRegistryAccount;
  const DELETE: Operation = Operation::DeleteDockerRegistryAccount;

  fn collection() -> &'static Collection<Self> {
    &db_client().registry_accounts
  }
  fn id_mut(&mut self) -> &mut String {
    &mut self.id
  }
  fn token_mut(&mut self) -> &mut String {
    &mut self.token
  }
  fn domain(&self) -> &str {
    &self.domain
  }
  fn username(&self) -> &str {
    &self.username
  }
  fn open(&mut self) -> anyhow::Result<()> {
    open_registry_account(self)
  }
  fn partial_parts(partial: &mut Self::Partial) -> PartialParts<'_> {
    PartialParts {
      id: &mut partial.id,
      domain: partial.domain.as_deref(),
      username: partial.username.as_deref(),
      token: partial.token.as_mut(),
    }
  }
}

fn admin_only<A: Account>(user: &User) -> mogh_error::Result<()> {
  if user.admin {
    Ok(())
  } else {
    Err(
      anyhow!("Only admins can manage {}s", A::KIND)
        .status_code(StatusCode::FORBIDDEN),
    )
  }
}

/// Records the change as a System Update. Logged when that fails:
/// the change is made.
async fn record<A: Account>(
  user: &User,
  operation: Operation,
  stage: &str,
  account: &A,
) {
  let mut update =
    make_update(ResourceTarget::system(), operation, user);
  update.push_simple_log(
    stage,
    format!(
      "{stage} for {} with username {}",
      account.domain(),
      account.username()
    ),
  );
  update.finalize();
  if let Err(e) = add_update(update).await {
    error!("Failed to add update for {operation} | {e:#}");
  }
}

async fn create_account<A: Account>(
  user: &User,
  account: A::Partial,
) -> mogh_error::Result<A> {
  admin_only::<A>(user)?;
  let mut account: A = account.into();
  if account.domain().is_empty() {
    return Err(
      anyhow!("Domain cannot be empty string.")
        .status_code(StatusCode::BAD_REQUEST),
    );
  }
  if account.username().is_empty() {
    return Err(
      anyhow!("Username cannot be empty string.")
        .status_code(StatusCode::BAD_REQUEST),
    );
  }

  // The id is generated up front, the token
  // is encrypted with it as associated data.
  *account.id_mut() = ObjectId::new().to_hex();
  let id = account.id_mut().clone();
  let token = std::mem::take(account.token_mut());
  *account.token_mut() = encryption::seal(&token, A::TOKEN, &id)?;

  A::collection()
    .insert_one(&account)
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!(
          "A {} for {} with username {} already exists",
          A::KIND,
          account.domain(),
          account.username()
        )
      })
    })
    .with_context(|| format!("Failed to create {} on db", A::KIND))?;

  *account.token_mut() = token;

  record(user, A::CREATE, &format!("Created {}", A::KIND), &account)
    .await;

  Ok(account)
}

async fn update_account<A: Account>(
  user: &User,
  id: &str,
  mut partial: A::Partial,
) -> mogh_error::Result<A> {
  admin_only::<A>(user)?;

  // The token is sealed for the stored (lowercase hex) id.
  let id = request_object_id(id)?.to_hex();

  let parts = A::partial_parts(&mut partial);
  if parts.domain.is_some_and(str::is_empty) {
    return Err(
      anyhow!("Cannot update {} with empty domain", A::KIND)
        .status_code(StatusCode::BAD_REQUEST),
    );
  }
  if parts.username.is_some_and(str::is_empty) {
    return Err(
      anyhow!("Cannot update {} with empty username", A::KIND)
        .status_code(StatusCode::BAD_REQUEST),
    );
  }
  // Ensure update does not change id
  *parts.id = None;
  if let Some(token) = parts.token {
    *token = encryption::seal(token, A::TOKEN, &id)?;
  }

  let set = to_document(&partial).with_context(|| {
    format!("Failed to serialize partial {} to bson", A::KIND)
  })?;
  update_one_by_id(A::collection(), &id, doc! { "$set": set }, None)
    .await
    .map_err(|e| {
      conflict_on_duplicate(e, || {
        format!(
          "Another {} with this domain and username already exists",
          A::KIND
        )
      })
    })
    .with_context(|| format!("Failed to update {} on db", A::KIND))?;

  let Some(mut account) =
    find_one_by_id(A::collection(), &id).await.with_context(
      || format!("Failed to query db for {}s", A::KIND),
    )?
  else {
    return Err(not_found("No account found with given id").into());
  };

  record(user, A::UPDATE, &format!("Updated {}", A::KIND), &account)
    .await;

  account.open()?;
  Ok(account)
}

async fn delete_account<A: Account>(
  user: &User,
  id: &str,
) -> mogh_error::Result<A> {
  admin_only::<A>(user)?;
  request_object_id(id)?;

  let Some(mut account) =
    find_one_by_id(A::collection(), id).await.with_context(|| {
      format!("Failed to query db for {}s", A::KIND)
    })?
  else {
    return Err(
      anyhow!("No account found with given id")
        .status_code(StatusCode::NOT_FOUND),
    );
  };
  delete_one_by_id(A::collection(), id, None)
    .await
    .with_context(|| format!("Failed to delete {} on db", A::KIND))?;

  record(user, A::DELETE, &format!("Deleted {}", A::KIND), &account)
    .await;

  account.open()?;
  Ok(account)
}

impl Resolve<WriteArgs> for CreateGitProviderAccount {
  #[instrument(
    "CreateGitProviderAccount",
    skip_all,
    fields(
      operator = user.id,
      domain = self.account.domain,
      username = self.account.username,
      https = self.account.https.unwrap_or(true),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateGitProviderAccountResponse> {
    create_account::<GitProviderAccount>(user, self.account).await
  }
}

impl Resolve<WriteArgs> for UpdateGitProviderAccount {
  #[instrument(
    "UpdateGitProviderAccount",
    skip_all,
    fields(
      operator = user.id,
      id = self.id,
      domain = self.account.domain,
      username = self.account.username,
      https = self.account.https.unwrap_or(true),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateGitProviderAccountResponse> {
    update_account::<GitProviderAccount>(user, &self.id, self.account)
      .await
  }
}

impl Resolve<WriteArgs> for DeleteGitProviderAccount {
  #[instrument(
    "DeleteGitProviderAccount",
    skip_all,
    fields(
      operator = user.id,
      id = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteGitProviderAccountResponse> {
    delete_account::<GitProviderAccount>(user, &self.id).await
  }
}

impl Resolve<WriteArgs> for CreateImageRegistryAccount {
  #[instrument(
    "CreateDockerRegistryAccount",
    skip_all,
    fields(
      operator = user.id,
      domain = self.account.domain,
      username = self.account.username,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateImageRegistryAccountResponse> {
    create_account::<ImageRegistryAccount>(user, self.account).await
  }
}

impl Resolve<WriteArgs> for UpdateImageRegistryAccount {
  #[instrument(
    "UpdateDockerRegistryAccount",
    skip_all,
    fields(
      operator = user.id,
      id = self.id,
      domain = self.account.domain,
      username = self.account.username,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateImageRegistryAccountResponse> {
    update_account::<ImageRegistryAccount>(
      user,
      &self.id,
      self.account,
    )
    .await
  }
}

impl Resolve<WriteArgs> for DeleteImageRegistryAccount {
  #[instrument(
    "DeleteDockerRegistryAccount",
    skip_all,
    fields(
      operator = user.id,
      id = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteImageRegistryAccountResponse> {
    delete_account::<ImageRegistryAccount>(user, &self.id).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A deletion is recorded as one (it was recorded as an update), for
  /// both kinds.
  #[test]
  fn each_change_is_recorded_as_its_own_operation() {
    assert_eq!(
      [
        GitProviderAccount::CREATE,
        GitProviderAccount::UPDATE,
        GitProviderAccount::DELETE,
      ],
      [
        Operation::CreateGitProviderAccount,
        Operation::UpdateGitProviderAccount,
        Operation::DeleteGitProviderAccount,
      ]
    );
    assert_eq!(
      [
        ImageRegistryAccount::CREATE,
        ImageRegistryAccount::UPDATE,
        ImageRegistryAccount::DELETE,
      ],
      [
        Operation::CreateDockerRegistryAccount,
        Operation::UpdateDockerRegistryAccount,
        Operation::DeleteDockerRegistryAccount,
      ]
    );
  }

  /// Non admins are refused before anything is read.
  #[tokio::test]
  async fn accounts_are_admin_only() {
    let user = User::default();
    let e = delete_account::<ImageRegistryAccount>(&user, "x")
      .await
      .err()
      .unwrap();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let e = update_account::<GitProviderAccount>(
      &user,
      "x",
      Default::default(),
    )
    .await
    .err()
    .unwrap();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
  }
}
