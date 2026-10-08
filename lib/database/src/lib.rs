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
  login_provider::LoginProvider,
  login_record::LoginRecord,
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
  trusted_issuer::TrustedIssuerRecord,
  update::Update,
  user::{User, UserConfig, UserConfigVariant},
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

pub mod encryption;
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
  pub login_providers: Collection<LoginProvider>,
  pub trusted_issuers: Collection<TrustedIssuerRecord>,
  pub login_records: Collection<LoginRecord>,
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
      login_providers,
      trusted_issuers,
      login_records,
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
      login_providers,
      trusted_issuers,
      login_records,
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

  /// Updates a user's password using a DB call,
  /// ending all of the user's login sessions.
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
    self
      .set_user_hashed_password(
        user,
        hashed_password,
        Some(end_sessions_set(None)),
      )
      .await
  }

  /// Updates a user's password using a DB call. `end_sessions`
  /// ([end_sessions_set]) ends the user's login sessions with it.
  pub async fn set_user_hashed_password(
    &self,
    user: &User,
    hashed_password: String,
    end_sessions: Option<Document>,
  ) -> anyhow::Result<()> {
    self
      .set_hashed_password_for(
        &user.id,
        UserConfigVariant::from(&user.config).as_ref(),
        hashed_password,
        end_sessions,
      )
      .await
  }

  /// Updates the password of the user with the username,
  /// ending all of the user's login sessions.
  /// Reads the user untyped, so it works on
  /// databases Core hasn't migrated yet.
  pub async fn set_user_password_by_username(
    &self,
    username: &str,
    password: &str,
  ) -> anyhow::Result<()> {
    if password.is_empty() {
      return Err(anyhow!("Password cannot be empty."));
    }
    let (id, config_type) = self.find_user_raw(username).await?;
    let hashed_password =
      hash_password(password).context("Failed to hash password")?;
    self
      .set_hashed_password_for(
        &id,
        &config_type,
        hashed_password,
        Some(end_sessions_set(None)),
      )
      .await
  }

  /// The id and `config.type` of the user with the username,
  /// read untyped so it works on databases Core hasn't migrated yet.
  pub async fn find_user_raw(
    &self,
    username: &str,
  ) -> anyhow::Result<(String, String)> {
    let user = self
      .users
      .clone_with_type::<Document>()
      .find_one(doc! { "username": username })
      .projection(doc! { "_id": 1, "config.type": 1 })
      .await
      .context("Failed to query database for user")?
      .context("No user found with given username")?;
    let id = user
      .get_object_id("_id")
      .context("User id is not ObjectId")?
      .to_hex();
    let config_type = user
      .get_document("config")
      .ok()
      .and_then(|config| config.get_str("type").ok())
      .unwrap_or_default()
      .to_string();
    Ok((id, config_type))
  }

  async fn set_hashed_password_for(
    &self,
    user_id: &str,
    config_type: &str,
    hashed_password: String,
    end_sessions: Option<Document>,
  ) -> anyhow::Result<()> {
    let mut update = match config_type {
      "Service" => {
        return Err(anyhow!(
          "Service Users cannot add additional login methods"
        ));
      }
      "Workload" => {
        return Err(anyhow!(
          "Workload Users cannot add additional login methods"
        ));
      }
      // Update a primary 'Local' user's password directly.
      "Local" => {
        doc! {
          "$set": {
            "config.data.password": hashed_password
          }
        }
      }
      // Update User with Local password as an entry in 'linked_logins'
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

    if let Some(end_sessions) = end_sessions
      && let Ok(set) = update.get_document_mut("$set")
    {
      set.extend(end_sessions);
    }

    update_one_by_id(&self.users, user_id, update, None)
      .await
      .context("Failed to update user password on database.")?;

    Ok(())
  }

  /// Clears users configured passkey / totp 2FA methods,
  /// ending all of the user's login sessions.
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
    let res = self
      .users
      .update_one(
        query,
        doc! {
          "$unset": {
            "passkey": "",
            "totp": "",
          },
          "$set": end_sessions_set(None),
        },
      )
      .await
      .context("Failed to clear user 2FA methods on database.")?;
    // Matching no user is not a success: the caller is
    // likely locked out, and mistyped the username.
    if res.matched_count == 0 {
      return Err(anyhow!("No user found with given username or id"));
    }
    Ok(())
  }
}

/// The `$set` fields which end a user's login sessions issued until
/// now (see [UserSessions][komodo_client::entities::user::UserSessions]),
/// except the one whose login token has the SHA-256 (hex) `keep`:
/// the session which changed the password or 2FA.
///
/// Login tokens carry their issue time in whole seconds, so this
/// also ends the ones issued later in the current second: a token
/// issued in the same second as the change can't be told apart from
/// one issued just before it.
pub fn end_sessions_set(keep: Option<&str>) -> Document {
  let now = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|since| since.as_secs())
    .unwrap_or_default();
  doc! {
    "sessions.valid_after": (now + 1) as i64,
    "sessions.kept": keep.unwrap_or_default(),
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
  // A zero timeout (the builder default) means none: connecting to an
  // address which drops the packets would hang instead of failing.
  // 10s is the driver's own default.
  let mut client = MongoBuilder::default()
    .app_name(app_name)
    .timeout(std::time::Duration::from_secs(10));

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
