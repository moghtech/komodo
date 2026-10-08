use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[cfg(feature = "cli")]
pub mod cli;
#[cfg(feature = "core")]
pub mod core;
#[cfg(any(feature = "core", feature = "periphery"))]
pub mod files;
#[cfg(feature = "periphery")]
pub mod periphery;

#[cfg(any(feature = "core", feature = "periphery"))]
fn default_config_keywords() -> Vec<String> {
  vec![String::from("*config.*")]
}

#[cfg(any(feature = "cli", feature = "core", feature = "periphery"))]
fn default_merge_nested_config() -> bool {
  true
}

#[cfg(any(feature = "cli", feature = "core", feature = "periphery"))]
fn default_extend_config_arrays() -> bool {
  true
}

/// Deserializes a list from the environment (`A,B,C`) with the
/// entries trimmed, and empty ones dropped. envy splits the value
/// on commas and takes the entries as written: with
/// `KOMODO_LOCK_LOGIN_CREDENTIALS_FOR=demo, admin`, the second entry
/// would be " admin", which locks no user.
#[cfg(any(feature = "core", feature = "periphery"))]
fn env_list<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
  D: serde::Deserializer<'de>,
  T: std::str::FromStr,
  T::Err: std::fmt::Display,
{
  parse_env_list(Vec::<String>::deserialize(deserializer)?)
}

/// [env_list] for an optional list.
#[cfg(any(feature = "core", feature = "periphery"))]
fn option_env_list<'de, D, T>(
  deserializer: D,
) -> Result<Option<Vec<T>>, D::Error>
where
  D: serde::Deserializer<'de>,
  T: std::str::FromStr,
  T::Err: std::fmt::Display,
{
  Option::<Vec<String>>::deserialize(deserializer)?
    .map(parse_env_list)
    .transpose()
}

#[cfg(any(feature = "core", feature = "periphery"))]
fn parse_env_list<T, E>(list: Vec<String>) -> Result<Vec<T>, E>
where
  T: std::str::FromStr,
  T::Err: std::fmt::Display,
  E: serde::de::Error,
{
  list
    .iter()
    .map(|entry| entry.trim())
    .filter(|entry| !entry.is_empty())
    .map(|entry| entry.parse().map_err(E::custom))
    .collect()
}

/// The environment variables, as `(name, value)`.
#[cfg(any(feature = "core", feature = "periphery"))]
pub type EnvVars = Vec<(String, String)>;

/// An old variable name dropped by [drop_shadowed_env_aliases].
#[cfg(any(feature = "core", feature = "periphery"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowedEnvAlias {
  /// The current name, which is set too.
  pub current: String,
  /// The old name, as set.
  pub old: String,
}

/// The environment variables, without the old names (aliases) of
/// variables which are set by their current name as well. serde
/// can't take a field given twice ("duplicate field"), so setting
/// both would keep Core / Periphery from starting: the current name
/// wins. `aliases`: `(current, old)` names, lowercase.
///
/// Returns the variables, and the dropped ones to warn about.
#[cfg(any(feature = "core", feature = "periphery"))]
pub fn drop_shadowed_env_aliases(
  vars: impl IntoIterator<Item = (String, String)>,
  aliases: &[(&str, &str)],
) -> (EnvVars, Vec<ShadowedEnvAlias>) {
  let vars = vars.into_iter().collect::<Vec<_>>();
  // envy matches the names case insensitively.
  let is_set = |name: &str| {
    vars.iter().any(|(var, _)| var.eq_ignore_ascii_case(name))
  };
  let shadowed = aliases
    .iter()
    .filter(|(current, old)| is_set(current) && is_set(old))
    .collect::<Vec<_>>();
  let mut dropped = Vec::new();
  let vars = vars
    .into_iter()
    .filter(|(var, _)| {
      let Some((current, _)) = shadowed
        .iter()
        .find(|(_, old)| var.eq_ignore_ascii_case(old))
      else {
        return true;
      };
      dropped.push(ShadowedEnvAlias {
        current: current.to_uppercase(),
        old: var.clone(),
      });
      false
    })
    .collect();
  (vars, dropped)
}

/// Provide database connection information.
/// Komodo uses the MongoDB api driver for database communication,
/// and DocumentDB or FerretDB to support Postgres-backed storage.
///
/// Provide ONE of:
/// 1. `uri`
/// 2. `address` + `username` + `password`
/// 3. `address` alone, for a database without authentication.
///
/// With `address`, the credentials are only used when both `username`
/// and `password` are set: with one of them missing, the connection
/// is made without authentication, and fails with authorization errors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatabaseConfig {
  /// Full mongo uri string, eg. `mongodb://username:password@your.mongo.int:27017`
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub uri: String,
  /// Just the address part of the mongo uri, eg `your.mongo.int:27017`
  #[serde(
    default = "default_database_address",
    skip_serializing_if = "String::is_empty"
  )]
  pub address: String,
  /// Mongo user username
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub username: String,
  /// Mongo user password
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub password: String,
  /// Mongo app name. default: `komodo_core`
  #[serde(default = "default_database_app_name")]
  pub app_name: String,
  /// Mongo db name. Which mongo database to create the collections in.
  /// Default: `komodo`.
  #[serde(default = "default_database_db_name")]
  pub db_name: String,
}

fn default_database_address() -> String {
  String::from("localhost:27017")
}

fn default_database_app_name() -> String {
  "komodo_core".to_string()
}

fn default_database_db_name() -> String {
  "komodo".to_string()
}

impl Default for DatabaseConfig {
  fn default() -> Self {
    Self {
      uri: Default::default(),
      address: default_database_address(),
      username: Default::default(),
      password: Default::default(),
      app_name: default_database_app_name(),
      db_name: default_database_db_name(),
    }
  }
}

fn default_database_config() -> &'static DatabaseConfig {
  static DEFAULT_DATABASE_CONFIG: OnceLock<DatabaseConfig> =
    OnceLock::new();
  DEFAULT_DATABASE_CONFIG.get_or_init(Default::default)
}

impl DatabaseConfig {
  pub fn sanitized(&self) -> DatabaseConfig {
    DatabaseConfig {
      uri: empty_or_redacted(&self.uri),
      address: self.address.clone(),
      username: empty_or_redacted(&self.username),
      password: empty_or_redacted(&self.password),
      app_name: self.app_name.clone(),
      db_name: self.db_name.clone(),
    }
  }

  pub fn is_default(&self) -> bool {
    self == default_database_config()
  }
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  PartialEq,
  Eq,
  Hash,
  PartialOrd,
  Ord,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct GitProvider {
  /// The git provider domain. Default: `github.com`.
  #[serde(default = "default_git_provider")]
  pub domain: String,
  /// Whether to use https. Default: true.
  #[serde(default = "default_git_https")]
  pub https: bool,
  /// The accounts on the git provider. Required.
  #[serde(alias = "account")]
  pub accounts: Vec<ProviderAccount>,
}

fn default_git_provider() -> String {
  String::from("github.com")
}

fn default_git_https() -> bool {
  true
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  PartialEq,
  Eq,
  Hash,
  PartialOrd,
  Ord,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ImageRegistry {
  /// The image provider domain. Default: `docker.io`.
  #[serde(default = "default_image_provider")]
  pub domain: String,
  /// The accounts on the registry. Required.
  #[serde(alias = "account")]
  pub accounts: Vec<ProviderAccount>,
  /// Available organizations on the registry provider.
  /// Used to push an image under an organization's repo rather than an account's repo.
  #[serde(default, alias = "organization")]
  pub organizations: Vec<String>,
}

fn default_image_provider() -> String {
  String::from("docker.io")
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  PartialEq,
  Eq,
  Hash,
  PartialOrd,
  Ord,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ProviderAccount {
  /// The account username. Required.
  #[serde(alias = "account")]
  pub username: String,
  /// The account access token. Required.
  #[serde(default, skip_serializing)]
  pub token: String,
}

pub fn empty_or_redacted(src: &str) -> String {
  if src.is_empty() {
    String::new()
  } else {
    String::from("##############")
  }
}

#[cfg(all(test, any(feature = "core", feature = "periphery")))]
mod tests {
  use super::*;

  #[test]
  fn shadowed_env_aliases_are_dropped() {
    let aliases =
      [("app_paths", "app_path"), ("app_db_uri", "app_mongo_uri")];
    let vars = |vars: &[(&str, &str)]| {
      vars
        .iter()
        .map(|(var, value)| (var.to_string(), value.to_string()))
        .collect::<Vec<_>>()
    };
    // Only the old name: kept.
    let (kept, dropped) = drop_shadowed_env_aliases(
      vars(&[("APP_PATH", "/a")]),
      &aliases,
    );
    assert_eq!(kept, vars(&[("APP_PATH", "/a")]));
    assert!(dropped.is_empty());
    // Both, in any case: the current name wins.
    let (kept, dropped) = drop_shadowed_env_aliases(
      vars(&[
        ("APP_PATH", "/a"),
        ("app_paths", "/b"),
        ("APP_MONGO_URI", "mongodb://a"),
        ("OTHER", "x"),
      ]),
      &aliases,
    );
    assert_eq!(
      kept,
      vars(&[
        ("app_paths", "/b"),
        ("APP_MONGO_URI", "mongodb://a"),
        ("OTHER", "x")
      ])
    );
    assert_eq!(
      dropped,
      [ShadowedEnvAlias {
        current: String::from("APP_PATHS"),
        old: String::from("APP_PATH")
      }]
    );
  }
}
