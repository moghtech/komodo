use std::str::FromStr;

use anyhow::{Context, anyhow};
use komodo_client::entities::{
  action::Action,
  alert::Alert,
  alerter::Alerter,
  api_key::ApiKey,
  build::Build,
  builder::Builder,
  config::DatabaseConfig,
  deployment::Deployment,
  onboarding_key::OnboardingKey,
  permission::Permission,
  procedure::Procedure,
  provider::{GitProviderAccount, ImageRegistryAccount},
  repo::Repo,
  server::Server,
  stack::Stack,
  stats::SystemStatsRecord,
  swarm::Swarm,
  sync::ResourceSync,
  tag::Tag,
  update::Update,
  user::{User, UserConfig},
  user_group::UserGroup,
  variable::Variable,
};
use mongo_indexed::{Document, Indexed};
use mungos::{
  by_id::update_one_by_id,
  init::MongoBuilder,
  mongodb::{
    Collection, Database, IndexModel,
    bson::{doc, oid::ObjectId, to_bson},
    options::IndexOptions,
  },
};

pub use mongo_indexed;
pub use mungos;
pub use mungos::mongodb::bson;

pub mod utils;

#[derive(Debug)]
pub struct Client {
  pub users: Collection<User>,
  pub user_groups: Collection<UserGroup>,
  pub permissions: Collection<Permission>,
  pub api_keys: Collection<ApiKey>,
  pub onboarding_keys: Collection<OnboardingKey>,
  pub tags: Collection<Tag>,
  pub variables: Collection<Variable>,
  pub git_accounts: Collection<GitProviderAccount>,
  pub registry_accounts: Collection<ImageRegistryAccount>,
  pub updates: Collection<Update>,
  pub alerts: Collection<Alert>,
  pub stats: Collection<SystemStatsRecord>,
  // RESOURCES
  pub swarms: Collection<Swarm>,
  pub servers: Collection<Server>,
  pub deployments: Collection<Deployment>,
  pub builds: Collection<Build>,
  pub builders: Collection<Builder>,
  pub repos: Collection<Repo>,
  pub procedures: Collection<Procedure>,
  pub actions: Collection<Action>,
  pub alerters: Collection<Alerter>,
  pub resource_syncs: Collection<ResourceSync>,
  pub stacks: Collection<Stack>,
  //
  pub db: Database,
}

impl Client {
  pub async fn new(
    config: &DatabaseConfig,
  ) -> anyhow::Result<Client> {
    let db = init(config).await?;
    Self::from_database(db).await
  }

  pub async fn from_database(db: Database) -> anyhow::Result<Client> {
    // Initialize all collections concurrently.
    // Some backends (eg. the DocumentDB gateway) only process
    // index builds on a periodic background tick, so awaiting
    // each collection in sequence would make first startup
    // take minutes instead of seconds.
    let (
      users,
      user_groups,
      permissions,
      api_keys,
      onboarding_keys,
      tags,
      variables,
      git_accounts,
      registry_accounts,
      updates,
      alerts,
      stats,
      swarms,
      servers,
      deployments,
      builds,
      builders,
      repos,
      alerters,
      procedures,
      actions,
      resource_syncs,
      stacks,
    ) = tokio::try_join!(
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      registry_accounts_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      indexed_collection(&db),
      resource_collection(&db, "Swarm"),
      resource_collection(&db, "Server"),
      resource_collection(&db, "Deployment"),
      resource_collection(&db, "Build"),
      resource_collection(&db, "Builder"),
      resource_collection(&db, "Repo"),
      resource_collection(&db, "Alerter"),
      resource_collection(&db, "Procedure"),
      resource_collection(&db, "Action"),
      resource_collection(&db, "ResourceSync"),
      resource_collection(&db, "Stack"),
    )?;
    Ok(Client {
      users,
      user_groups,
      permissions,
      api_keys,
      onboarding_keys,
      tags,
      variables,
      git_accounts,
      registry_accounts,
      updates,
      alerts,
      stats,
      swarms,
      servers,
      deployments,
      builds,
      builders,
      repos,
      alerters,
      procedures,
      actions,
      resource_syncs,
      stacks,
      db,
    })
  }

  /// Updates a user's password using a DB call.
  pub async fn set_user_password(
    &self,
    user: &User,
    password: &str,
  ) -> anyhow::Result<()> {
    if password.is_empty() {
      return Err(anyhow!("Password cannot be empty."));
    }
    let hashed_password =
      hash_password(password).context("Failed to hash password")?;
    self.set_user_hashed_password(user, hashed_password).await
  }

  /// Updates a user's password using a DB call.
  pub async fn set_user_hashed_password(
    &self,
    user: &User,
    hashed_password: String,
  ) -> anyhow::Result<()> {
    let update = match user.config {
      UserConfig::Service { .. } => {
        return Err(anyhow!(
          "Service Users cannot add additional login methods"
        ));
      }
      // Update a primary 'Local' user's password directly.
      UserConfig::Local { .. } => {
        doc! {
          "$set": {
            "config.data.password": hashed_password
          }
        }
      }
      // Update User with Local password as an entry in 'additional_logins'
      _ => {
        let bson = to_bson(&UserConfig::Local {
          password: hashed_password,
        })
        .context("Failed to serialize login method to bson")?;
        doc! {
          "$set": {
            "linked_logins.Local": bson
          }
        }
      }
    };

    update_one_by_id(&self.users, &user.id, update, None)
      .await
      .context("Failed to update user password on database.")?;

    Ok(())
  }

  /// Clears users configured passkey / totp 2FA methods.
  /// Useful if user gets locked out after losing access to their second factor.
  pub async fn clear_user_2fa_methods(
    &self,
    // Username or id
    id_or_username: &str,
  ) -> anyhow::Result<()> {
    let query = match ObjectId::from_str(id_or_username) {
      Ok(id) => doc! { "_id": id },
      Err(_) => doc! { "username": id_or_username },
    };
    self
      .users
      .update_one(
        query,
        doc! {
          "$unset": {
            "passkey": "",
            "totp": "",
          }
        },
      )
      .await
      .context("Failed to clear user 2FA methods on database.")?;
    Ok(())
  }
}

/// Initializes unindexed database handle.
pub async fn init(
  DatabaseConfig {
    uri,
    address,
    username,
    password,
    app_name,
    db_name,
  }: &DatabaseConfig,
) -> anyhow::Result<Database> {
  let mut client = MongoBuilder::default().app_name(app_name);

  match (
    !uri.is_empty(),
    !address.is_empty(),
    !username.is_empty(),
    !password.is_empty(),
  ) {
    (true, _, _, _) => {
      client = client.uri(uri);
    }
    (_, true, true, true) => {
      client = client
        .address(address)
        .username(username)
        .password(password);
    }
    (_, true, _, _) => {
      client = client.address(address);
    }
    _ => {
      return Err(anyhow!(
        "'config.database' not configured correctly. must pass either 'config.database.uri', or 'config.database.address' + 'config.database.username' + 'config.database.password'"
      ));
    }
  }

  let client = client
    .build()
    .await
    .context("Failed to initialize database connection.")?;

  Ok(client.database(db_name))
}

/// Creates the collection along with all indexes declared
/// on the type using `#[derive(MongoIndexed)]`.
async fn indexed_collection<T: Indexed>(
  db: &Database,
) -> anyhow::Result<Collection<T>> {
  indexed_collection_with_name(db, T::default_collection_name()).await
}

async fn indexed_collection_with_name<T: Indexed>(
  db: &Database,
  collection_name: &str,
) -> anyhow::Result<Collection<T>> {
  let coll = db.collection::<T>(collection_name);
  let field_indexes = [
    (T::indexes(), false, false),
    (T::unique_indexes(), true, false),
    (T::sparse_indexes(), false, true),
    (T::sparse_unique_indexes(), true, true),
  ]
  .into_iter()
  .flat_map(|(fields, unique, sparse)| {
    fields.iter().map(move |field| {
      index_model(doc! { *field: 1 }, unique, sparse)
    })
  });
  let doc_indexes = [
    (T::doc_indexes(), false, false),
    (T::unique_doc_indexes(), true, false),
    (T::sparse_doc_indexes(), false, true),
    (T::sparse_unique_doc_indexes(), true, true),
  ]
  .into_iter()
  .flat_map(|(keys, unique, sparse)| {
    keys
      .into_iter()
      .map(move |keys| index_model(keys, unique, sparse))
  });
  create_indexes(&coll, field_indexes.chain(doc_indexes).collect())
    .await?;
  Ok(coll)
}

async fn resource_collection<T: Send + Sync>(
  db: &Database,
  collection_name: &str,
) -> anyhow::Result<Collection<T>> {
  let coll = db.collection::<T>(collection_name);
  create_indexes(
    &coll,
    vec![
      index_model(doc! { "name": 1 }, true, false),
      index_model(doc! { "tags": 1 }, false, false),
      // The monitor queries Stacks / Deployments / Repos by server
      // (and swarm) on every tick, index adds efficiency.
      // Harmless for resource types without these fields.
      index_model(doc! { "config.server_id": 1 }, false, false),
      index_model(doc! { "config.swarm_id": 1 }, false, false),
    ],
  )
  .await?;
  Ok(coll)
}

/// Creates all the indexes in a single `createIndexes` command,
/// so backends which build indexes on a background tick
/// (eg. the DocumentDB gateway) only pay for one round trip
/// per collection rather than one per index.
async fn create_indexes<T: Send + Sync>(
  coll: &Collection<T>,
  indexes: Vec<IndexModel>,
) -> anyhow::Result<()> {
  if indexes.is_empty() {
    return Ok(());
  }
  coll.create_indexes(indexes).await.with_context(|| {
    format!("Failed to create indexes on collection {}", coll.name())
  })?;
  Ok(())
}

/// Options are only set when enabled, so the index specs are
/// byte-for-byte identical to the ones created by earlier versions
/// and existing indexes are recognized instead of conflicting.
fn index_model(
  keys: Document,
  unique: bool,
  sparse: bool,
) -> IndexModel {
  let mut options = IndexOptions::default();
  options.unique = unique.then_some(true);
  options.sparse = sparse.then_some(true);
  IndexModel::builder().keys(keys).options(options).build()
}

const BCRYPT_COST: u32 = 10;
pub fn hash_password<P>(password: P) -> anyhow::Result<String>
where
  P: AsRef<[u8]>,
{
  bcrypt::hash(password, BCRYPT_COST)
    .context("failed to hash password")
}

/// Prior to v2.3.0, the image registry accounts were stored in
/// DockerRegistryAccount collection instead of default ImageRegistryAccount.
/// This method selects the correct name to use for any Komodo database,
/// including legacy installations, where the old name continues
/// to be used.
async fn registry_accounts_collection(
  db: &Database,
) -> anyhow::Result<Collection<ImageRegistryAccount>> {
  let name = if db
    .collection::<Document>("ImageRegistryAccount")
    .count_documents(Document::new())
    .await
    .unwrap_or_default()
    > 0
  {
    // If ImageRegistryAccount collection is non-empty in any case, prefer it.
    "ImageRegistryAccount"
  } else if db
    .collection::<Document>("DockerRegistryAccount")
    .count_documents(Document::new())
    .await
    .unwrap_or_default()
    > 0
  {
    // If already using DockerRegistryAccount collection, prefer it instead.
    "DockerRegistryAccount"
  } else {
    // If using neither, prefer the new convention
    "ImageRegistryAccount"
  };

  indexed_collection_with_name(db, name).await
}
