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
  signing_key::SigningKey,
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
    error::ErrorKind,
    options::IndexOptions,
  },
};
use tracing::{info, warn};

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
  pub signing_keys: Collection<SigningKey>,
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
      signing_keys,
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
      signing_keys,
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
    .context("Failed to initialize database connection.")
    .map_err(|e| redact_uri_parse_error(e, !uri.is_empty()))?;

  Ok(client.database(db_name))
}

/// km prints and Core logs the whole chain of an error, and the
/// mongodb driver's message for a connection string which doesn't
/// parse quotes parts of it: a password with an unencoded `?` ends up
/// in the "invalid server address" or "invalid option" it makes of
/// the rest, and the options may hold secrets too (eg.
/// `tlsCertificateKeyFilePassword`). For a configured `uri`
/// (`from_uri`), that message is replaced by one which names the
/// problem only. The address / username / password form can't leak:
/// the driver gets them url encoded.
fn redact_uri_parse_error(
  e: anyhow::Error,
  from_uri: bool,
) -> anyhow::Error {
  use mungos::mongodb::error::Error as MongoError;
  let is_driver_error =
    |cause: &&(dyn std::error::Error + 'static)| {
      cause.downcast_ref::<MongoError>().is_some()
    };
  let parse_error = e
    .chain()
    .find(is_driver_error)
    .and_then(|cause| cause.downcast_ref::<MongoError>())
    .is_some_and(|e| {
      matches!(*e.kind, ErrorKind::InvalidArgument { .. })
    });
  if !from_uri || !parse_error {
    return e;
  }
  // The contexts above the driver's error are this lib's / mungos'
  // own words.
  let contexts = e
    .chain()
    .take_while(|cause| !is_driver_error(cause))
    .map(|cause| cause.to_string())
    .collect::<Vec<_>>();
  contexts.into_iter().rev().fold(
    anyhow!(
      "The database uri doesn't parse. The driver's reason is left out, as it can quote \
      parts of the uri, credentials included: check that a username or password in it \
      is url encoded (eg. '%3F' for '?', '%40' for '@')"
    ),
    |e, context| e.context(context),
  )
}

/// Creates the collection along with all indexes declared
/// on the type using `#[derive(MongoIndexed)]`.
async fn indexed_collection<T: Indexed>(
  db: &Database,
) -> anyhow::Result<Collection<T>> {
  indexed_collection_with_name(db, T::default_collection_name()).await
}

/// Creates the collection with the indexes declared on `T`
/// ([declared_indexes]), and drops the ones it no longer declares
/// ([dropped_indexes]).
async fn indexed_collection_with_name<T: Indexed>(
  db: &Database,
  collection_name: &str,
) -> anyhow::Result<Collection<T>> {
  let coll = db.collection::<T>(collection_name);
  create_indexes(&coll, declared_indexes::<T>()).await?;
  drop_indexes(&coll, dropped_indexes(collection_name)).await;
  Ok(coll)
}

/// The indexes `T` declares with `#[derive(MongoIndexed)]`.
///
/// Each one is paid on every write: an insert or update of a
/// document writes its entry in every index, and on FerretDB /
/// DocumentDB (Postgres) every update of a document writes a new
/// row version with an entry in every index. So only indexes which
/// a query uses are declared.
fn declared_indexes<T: Indexed>() -> Vec<IndexModel> {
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
  field_indexes.chain(doc_indexes).collect()
}

/// The indexes earlier versions declared on the collection which no
/// query uses (each one only costs writes, see [declared_indexes]),
/// by name. Removing a declaration leaves the index on existing
/// databases, so they are dropped on startup.
/// - Update: `target.type` and `target.id` alone are served by the
///   prefix of the `{target.type, target.id, ..}` compounds, and no
///   query filters by `success` or `operator` first.
/// - Stats `sid`, Permission `{user_target.type, user_target.id}` and
///   the accounts' `domain`: prefixes of a compound index.
/// - Alert `level`, LoginRecord `kind.type`, User `enabled`,
///   OnboardingKey `enabled` / `expires` and Tag `owner`: queried by
///   nothing.
fn dropped_indexes(collection: &str) -> &'static [&'static str] {
  match collection {
    "Update" => {
      &["target.type_1", "target.id_1", "success_1", "operator_1"]
    }
    "Stats" => &["sid_1"],
    "Permission" => &["user_target.type_1_user_target.id_1"],
    "GitProviderAccount"
    | "ImageRegistryAccount"
    | "DockerRegistryAccount" => &["domain_1"],
    "Alert" => &["level_1"],
    "LoginRecord" => &["kind.type_1"],
    "User" => &["enabled_1"],
    "OnboardingKey" => &["enabled_1", "expires_1"],
    "Tag" => &["owner_1"],
    _ => &[],
  }
}

/// Drops those of the indexes (by name) the collection has. An
/// unused index costs writes but breaks nothing, so a failure is
/// logged rather than stopping the startup.
async fn drop_indexes<T: Send + Sync>(
  coll: &Collection<T>,
  indexes: &[&str],
) {
  if indexes.is_empty() {
    return;
  }
  let existing = match coll.list_index_names().await {
    Ok(existing) => existing,
    Err(e) => {
      warn!(
        "Failed to list the indexes of collection {} to drop the unused ones | {e:#}",
        coll.name()
      );
      return;
    }
  };
  for index in indexes {
    if !existing.iter().any(|existing| existing == index) {
      continue;
    }
    match coll.drop_index(*index).await {
      Ok(()) => info!(
        "Dropped the unused index {index} of collection {}",
        coll.name()
      ),
      // Dropped meanwhile, eg. by another Core starting up.
      Err(e) if is_index_not_found(&e) => {}
      Err(e) => warn!(
        "Failed to drop the unused index {index} of collection {} | {e:#}",
        coll.name()
      ),
    }
  }
}

/// IndexNotFound (27), or NamespaceNotFound (26).
fn is_index_not_found(e: &mungos::mongodb::error::Error) -> bool {
  matches!(
    e.kind.as_ref(),
    ErrorKind::Command(e) if e.code == 27 || e.code == 26
  )
}

async fn resource_collection<T: Send + Sync>(
  db: &Database,
  collection_name: &str,
) -> anyhow::Result<Collection<T>> {
  let coll = db.collection::<T>(collection_name);
  create_indexes(&coll, resource_indexes()).await?;
  Ok(coll)
}

/// The indexes of every resource collection.
fn resource_indexes() -> Vec<IndexModel> {
  vec![
    index_model(doc! { "name": 1 }, true, false),
    index_model(doc! { "tags": 1 }, false, false),
    // The status refresh of one Server / Swarm (eg. forced after a
    // deploy) reads its Stacks / Deployments / Repos by these.
    // Harmless for resource types without these fields.
    index_model(doc! { "config.server_id": 1 }, false, false),
    index_model(doc! { "config.swarm_id": 1 }, false, false),
  ]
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

/// The random characters of an api key and of its secret
/// (`K_<random>_K`, `S_<random>_S`). Core's auth server makes the keys
/// of its api with this length (KomodoAuthImpl's
/// `api_key_secret_length`), and `km create api-key` the ones it
/// writes to the database directly.
pub const API_KEY_SECRET_LENGTH: usize = 40;

/// The bcrypt cost of the stored hash of an api key's secret, see
/// [API_KEY_SECRET_LENGTH] (KomodoAuthImpl's `api_secret_bcrypt_cost`).
pub const API_KEY_BCRYPT_COST: u32 = 10;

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

#[cfg(test)]
mod tests {
  use super::*;

  /// The index as created: its name (the driver names it by its
  /// keys, like MongoDB) and the options set.
  fn spec(index: &IndexModel) -> String {
    let name = index
      .keys
      .iter()
      .map(|(key, direction)| format!("{key}_{direction}"))
      .collect::<Vec<_>>()
      .join("_");
    let options = index.options.as_ref();
    let unique = options.and_then(|o| o.unique).unwrap_or_default();
    let sparse = options.and_then(|o| o.sparse).unwrap_or_default();
    match (unique, sparse) {
      (false, false) => name,
      (true, false) => format!("{name} unique"),
      (false, true) => format!("{name} sparse"),
      (true, true) => format!("{name} unique sparse"),
    }
  }

  fn specs(indexes: Vec<IndexModel>) -> Vec<String> {
    indexes.iter().map(spec).collect()
  }

  /// Every collection's indexes, as `Client::from_database` creates
  /// them on startup. FerretDB / DocumentDB build indexes on a
  /// background tick and pay each one on every write: an index added
  /// or changed here (keys, order, options) is a deliberate change of
  /// what every installation builds, and its query must use it (see
  /// the Core tests on index use).
  #[test]
  fn declared_indexes_are_stable() {
    let expected: [(&str, Vec<String>, &[&str]); 17] = [
      (
        "User",
        specs(declared_indexes::<User>()),
        &[
          "username_1 unique",
          "config.type_1",
          "external_logins.provider_id_1_external_logins.external_id_1",
          "config.data.issuer_id_1_config.data.rule_id_1 sparse",
        ],
      ),
      (
        "UserGroup",
        specs(declared_indexes::<UserGroup>()),
        &["everyone_1", "users_1", "name_1 unique"],
      ),
      (
        "Permission",
        specs(declared_indexes::<Permission>()),
        &[
          "resource_target.type_1_resource_target.id_1",
          "user_target.type_1_user_target.id_1_resource_target.type_1_resource_target.id_1 unique",
        ],
      ),
      (
        "ApiKey",
        specs(declared_indexes::<ApiKey>()),
        &["user_id_1", "key_1 unique"],
      ),
      (
        "SigningKey",
        specs(declared_indexes::<SigningKey>()),
        &["user_id_1", "public_key_1 unique"],
      ),
      (
        "OnboardingKey",
        specs(declared_indexes::<OnboardingKey>()),
        &["public_key_1 unique"],
      ),
      ("Tag", specs(declared_indexes::<Tag>()), &["name_1 unique"]),
      (
        "Variable",
        specs(declared_indexes::<Variable>()),
        &["name_1 unique"],
      ),
      (
        "GitProviderAccount",
        specs(declared_indexes::<GitProviderAccount>()),
        &["username_1", "domain_1_username_1 unique"],
      ),
      (
        "ImageRegistryAccount",
        specs(declared_indexes::<ImageRegistryAccount>()),
        &["username_1", "domain_1_username_1 unique"],
      ),
      (
        "Update",
        specs(declared_indexes::<Update>()),
        &[
          "operation_1",
          "start_ts_1",
          "status_1",
          "target.type_1_target.id_1_operation_1_start_ts_-1",
          "target.type_1_target.id_1_start_ts_-1",
          "no_op_1_start_ts_-1",
        ],
      ),
      (
        "Alert",
        specs(declared_indexes::<Alert>()),
        &[
          "ts_1",
          "resolved_1",
          "data.type_1",
          "target.type_1",
          "target.id_1",
        ],
      ),
      (
        "Stats",
        specs(declared_indexes::<SystemStatsRecord>()),
        &["ts_1", "sid_1_ts_-1"],
      ),
      (
        "LoginProvider",
        specs(declared_indexes::<LoginProvider>()),
        &["provider_id_1 unique", "slug_1 unique"],
      ),
      (
        "TrustedIssuerRecord",
        specs(declared_indexes::<TrustedIssuerRecord>()),
        &["issuer_id_1 unique"],
      ),
      (
        "LoginRecord",
        specs(declared_indexes::<LoginRecord>()),
        &[
          "user_id_1",
          "ts_1",
          "kind.data.provider_id_1 sparse",
          "kind.data.issuer_id_1 sparse",
        ],
      ),
      (
        "Swarm, Server, Stack, ... (every resource)",
        specs(resource_indexes()),
        &[
          "name_1 unique",
          "tags_1",
          "config.server_id_1",
          "config.swarm_id_1",
        ],
      ),
    ];
    for (collection, declared, expected) in expected {
      assert_eq!(declared, expected, "{collection}");
    }
  }

  /// An index dropped on startup can't be one declared: it would be
  /// built again by the next startup, and dropped again.
  #[test]
  fn dropped_indexes_are_not_declared() {
    let declared = [
      ("User", specs(declared_indexes::<User>())),
      ("Permission", specs(declared_indexes::<Permission>())),
      ("OnboardingKey", specs(declared_indexes::<OnboardingKey>())),
      ("Tag", specs(declared_indexes::<Tag>())),
      (
        "GitProviderAccount",
        specs(declared_indexes::<GitProviderAccount>()),
      ),
      (
        "ImageRegistryAccount",
        specs(declared_indexes::<ImageRegistryAccount>()),
      ),
      (
        "DockerRegistryAccount",
        specs(declared_indexes::<ImageRegistryAccount>()),
      ),
      ("Update", specs(declared_indexes::<Update>())),
      ("Alert", specs(declared_indexes::<Alert>())),
      ("Stats", specs(declared_indexes::<SystemStatsRecord>())),
      ("LoginRecord", specs(declared_indexes::<LoginRecord>())),
    ];
    let mut dropping = 0;
    for (collection, declared) in declared {
      for dropped in dropped_indexes(collection) {
        dropping += 1;
        assert!(
          !declared.iter().any(|declared| {
            declared.split(' ').next() == Some(*dropped)
          }),
          "{collection} drops its declared index {dropped}"
        );
      }
    }
    // Each collection named in dropped_indexes is checked above.
    assert_eq!(dropping, 15);
    assert!(dropped_indexes("Build").is_empty());
  }

  /// On a real MongoDB (a throwaway one at `KOMODO_TEST_MONGO_URI`):
  /// the startup drops the indexes an older Komodo created and no
  /// longer declares, keeps the declared ones, and starts again with
  /// nothing left to drop.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn startup_drops_the_removed_indexes_on_mongodb() {
    let uri = std::env::var("KOMODO_TEST_MONGO_URI").expect(
      "KOMODO_TEST_MONGO_URI: the throwaway MongoDB the ignored tests run against",
    );
    let db = mungos::mongodb::Client::with_uri_str(&uri)
      .await
      .unwrap()
      .database("komodo_test_startup_indexes");
    db.drop().await.unwrap();
    // As an older Komodo left them.
    for (collection, keys, sparse) in [
      ("Update", doc! { "target.type": 1 }, false),
      ("Update", doc! { "target.id": 1 }, true),
      ("Update", doc! { "success": 1 }, false),
      ("Update", doc! { "operator": 1 }, false),
      ("Stats", doc! { "sid": 1 }, false),
      (
        "Permission",
        doc! { "user_target.type": 1, "user_target.id": 1 },
        false,
      ),
      ("GitProviderAccount", doc! { "domain": 1 }, false),
      ("ImageRegistryAccount", doc! { "domain": 1 }, false),
      ("Alert", doc! { "level": 1 }, false),
      ("LoginRecord", doc! { "kind.type": 1 }, false),
      ("User", doc! { "enabled": 1 }, false),
      ("OnboardingKey", doc! { "enabled": 1 }, false),
      ("OnboardingKey", doc! { "expires": 1 }, false),
      ("Tag", doc! { "owner": 1 }, false),
    ] {
      db.collection::<Document>(collection)
        .create_index(index_model(keys, false, sparse))
        .await
        .unwrap();
    }
    for _ in 0..2 {
      Client::from_database(db.clone()).await.unwrap();
      for (collection, declared) in [
        ("Update", specs(declared_indexes::<Update>())),
        ("Stats", specs(declared_indexes::<SystemStatsRecord>())),
        ("Permission", specs(declared_indexes::<Permission>())),
        (
          "GitProviderAccount",
          specs(declared_indexes::<GitProviderAccount>()),
        ),
        (
          "ImageRegistryAccount",
          specs(declared_indexes::<ImageRegistryAccount>()),
        ),
        ("Alert", specs(declared_indexes::<Alert>())),
        ("LoginRecord", specs(declared_indexes::<LoginRecord>())),
        ("User", specs(declared_indexes::<User>())),
        ("OnboardingKey", specs(declared_indexes::<OnboardingKey>())),
        ("Tag", specs(declared_indexes::<Tag>())),
      ] {
        let mut names = db
          .collection::<Document>(collection)
          .list_index_names()
          .await
          .unwrap();
        names.retain(|name| name != "_id_");
        names.sort();
        let mut expected = declared
          .iter()
          .map(|spec| spec.split(' ').next().unwrap().to_string())
          .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(names, expected, "{collection}");
      }
    }
    db.drop().await.unwrap();
  }

  #[test]
  fn missing_indexes_are_no_failure() {
    use mungos::mongodb::error::{CommandError, Error};
    let command = |code| {
      Error::from(ErrorKind::Command(
        serde_json::from_value::<CommandError>(serde_json::json!({
          "code": code,
          "codeName": "",
          "errmsg": "",
        }))
        .unwrap(),
      ))
    };
    assert!(is_index_not_found(&command(27)));
    assert!(is_index_not_found(&command(26)));
    assert!(!is_index_not_found(&command(13)));
  }

  /// A uri which doesn't parse (a password with an unencoded `?`)
  /// fails without any part of it in the error km prints and Core
  /// logs. The driver's own message quoted them up to mongodb
  /// 3.10.1; 3.10.2 follows the driver spec on credential
  /// disclosure and leaves them out, so this holds whatever the
  /// driver version.
  #[tokio::test]
  async fn database_uri_errors_leave_out_the_uri() {
    let uri = "mongodb://admin:hunter?2secret@mongo:27017";
    let config = DatabaseConfig {
      uri: String::from(uri),
      ..Default::default()
    };
    let e = format!("{:#}", init(&config).await.err().unwrap());
    assert!(!e.contains("hunter"), "{e}");
    assert!(!e.contains("2secret"), "{e}");
    assert!(e.contains("url encoded"), "{e}");
    // The contexts above the driver's error stay, and so do the
    // ones a caller adds (Core's).
    assert!(
      e.starts_with("Failed to initialize database connection."),
      "{e}"
    );
    let e = format!(
      "{:#}",
      Client::new(&config)
        .await
        .context("failed to initialize database client")
        .err()
        .unwrap()
    );
    assert!(
      e.starts_with("failed to initialize database client: "),
      "{e}"
    );
    assert!(!e.contains("hunter"), "{e}");
    // The address form gets the password url encoded: nothing to
    // hide, the driver's message stays. (It names the problem, and
    // since mongodb 3.10.2 not the address it found it in.)
    let config = DatabaseConfig {
      address: String::from("mongo:27x17"),
      username: String::from("admin"),
      password: String::from("hunter?2secret"),
      ..Default::default()
    };
    let e = format!("{:#}", init(&config).await.err().unwrap());
    assert!(e.contains("the port must be"), "{e}");
    assert!(!e.contains("hunter"), "{e}");
  }

  /// A connection to MongoDB over TLS offers the post-quantum key
  /// exchange first, like the other TLS connections of Core and km:
  /// traffic recorded today stays closed to a quantum computer.
  /// The driver picks its TLS provider by its own crate features,
  /// whatever the process installs as the default one, so this reads
  /// the first message it sends.
  #[tokio::test]
  async fn a_tls_connection_offers_the_post_quantum_key_exchange() {
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // The driver starts to watch the server when the client exists.
    let _db = init(&DatabaseConfig {
      uri: format!("mongodb://{address}/?tls=true"),
      ..Default::default()
    })
    .await
    .unwrap();
    let hello = async {
      let (mut stream, _) = listener.accept().await.unwrap();
      let mut acceptor = rustls::server::Acceptor::default();
      let mut buf = [0; 4096];
      loop {
        let read = stream.read(&mut buf).await.unwrap();
        assert_ne!(read, 0, "closed before its first message");
        let mut received = &buf[..read];
        while !received.is_empty() {
          acceptor.read_tls(&mut received).unwrap();
        }
        match acceptor.accept() {
          Ok(Some(hello)) => break hello,
          Ok(None) => {}
          Err((e, _)) => panic!("not a TLS connection: {e}"),
        }
      }
    };
    let hello = timeout(Duration::from_secs(30), hello)
      .await
      .expect("the driver didn't connect");
    assert_eq!(
      hello.client_hello().named_groups().unwrap().first(),
      Some(&rustls::NamedGroup::X25519MLKEM768)
    );
  }
}
