use std::{
  path::{Path, PathBuf},
  str::FromStr,
};

use anyhow::{Context, anyhow};
use async_timing_util::unix_timestamp_ms;
use clap::{Parser, ValueEnum};
use mogh_error::{AddStatusCodeError, Serror};
use rand::RngExt as _;
use reqwest::StatusCode;
use serde::{
  Deserialize, Serialize,
  de::{Visitor, value::MapAccessDeserializer},
};
use strum::{AsRefStr, Display, EnumDiscriminants, EnumString};
use typeshare::typeshare;

use crate::{
  deserializers::file_contents_deserializer, entities::update::Log,
  parsers::parse_key_value_list,
};

/// Subtypes of [Action][action::Action].
pub mod action;
/// Subtypes of [Alert][alert::Alert].
pub mod alert;
/// Subtypes of [Alerter][alerter::Alerter].
pub mod alerter;
/// Subtypes of [ApiKey][api_key::ApiKey].
pub mod api_key;
/// Subtypes of [Build][build::Build].
pub mod build;
/// Subtypes of [Builder][builder::Builder].
pub mod builder;
/// [core config][config::core] and [periphery config][config::periphery]
pub mod config;
/// Subtypes of [Deployment][deployment::Deployment].
pub mod deployment;
/// Networks, Images, Containers.
pub mod docker;
/// The logging config ([LogConfig][logger::LogConfig], mogh_logger's)
/// and what Komodo logs ([LOG_APP][logger::LOG_APP]).
pub mod logger;
/// Subtypes of [LoginProvider][login_provider::LoginProvider].
pub mod login_provider;
/// Subtypes of [LoginRecord][login_record::LoginRecord].
pub mod login_record;
/// Subtypes of [CreationKey][creation_key::CreationKey]
pub mod onboarding_key;
/// Subtypes of [Permission][permission::Permission].
pub mod permission;
/// Subtypes of [Procedure][procedure::Procedure].
pub mod procedure;
/// Subtypes of [GitProviderAccount][provider::GitProviderAccount] and [DockerRegistryAccount][provider::DockerRegistryAccount]
pub mod provider;
/// Subtypes of [Repo][repo::Repo].
pub mod repo;
/// Subtypes of [Resource][resource::Resource].
pub mod resource;
/// Subtypes of [Schedule][schedule::Schedule]
pub mod schedule;
/// Subtypes of [Server][server::Server].
pub mod server;
/// Subtypes of [SigningKey][signing_key::SigningKey].
pub mod signing_key;
/// Subtypes of [Stack][stack::Stack]
pub mod stack;
/// Subtypes for server stats reporting.
pub mod stats;
/// Subtypes of [Swarm][swarm::Swarm].
pub mod swarm;
/// Subtypes of [ResourceSync][sync::ResourceSync]
pub mod sync;
/// Subtypes of [Tag][tag::Tag].
pub mod tag;
/// Subtypes of [Terminal][terminal::Terminal].
pub mod terminal;
/// Subtypes of [ResourcesToml][toml::ResourcesToml].
pub mod toml;
/// Subtypes of [TrustedIssuerRecord][trusted_issuer::TrustedIssuerRecord].
pub mod trusted_issuer;
/// Subtypes of [Update][update::Update].
pub mod update;
/// Subtypes of [User][user::User].
pub mod user;
/// Subtypes of [UserGroup][user_group::UserGroup].
pub mod user_group;
/// Subtypes of [Variable][variable::Variable]
pub mod variable;

#[typeshare(serialized_as = "number")]
pub type I64 = i64;
#[typeshare(serialized_as = "number")]
pub type U64 = u64;
#[typeshare(serialized_as = "number")]
pub type Usize = usize;
#[typeshare(serialized_as = "any")]
pub type MongoDocument = bson::Document;
#[typeshare(serialized_as = "any")]
pub type JsonValue = serde_json::Value;
#[typeshare(serialized_as = "any")]
pub type JsonObject = serde_json::Map<String, serde_json::Value>;
#[typeshare(serialized_as = "MongoIdObj")]
pub type MongoId = String;
#[typeshare(serialized_as = "__Serror")]
pub type _Serror = Serror;

/// Represents an empty json object: `{}`
#[typeshare]
#[derive(
  Debug, Clone, Default, PartialEq, Serialize, Deserialize, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct NoData {}

pub trait MergePartial: Sized {
  type Partial;
  fn merge_partial(self, partial: Self::Partial) -> Self;
}

pub fn random_string(length: usize) -> String {
  rand::rng()
    .sample_iter(&rand::distr::Alphanumeric)
    .take(length)
    .map(char::from)
    .collect()
}

pub fn all_logs_success(logs: &[update::Log]) -> bool {
  for log in logs {
    if !log.success {
      return false;
    }
  }
  true
}

/// The default git provider of the Stack, Build, Repo and
/// ResourceSync configs (and the Core / Periphery git providers), one
/// place for all of them, with [default_git_https], [default_branch]
/// and [default_webhook_enabled], so they can't drift apart.
pub(crate) fn default_git_provider() -> String {
  String::from("github.com")
}

/// The git provider a source configured with `provider` is cloned
/// from ([RepoExecutionArgs::new]): [default_git_provider] for an
/// empty one. The token of the source's git account is looked up by
/// it, so the clone gets the token of the provider it goes to.
pub fn git_clone_provider(provider: &str) -> String {
  optional_string(provider).unwrap_or_else(default_git_provider)
}

/// Strips an optional `http://` or `https://` scheme prefix
/// (case-insensitive) and trailing slashes from a git provider domain
/// so callers prepending a protocol do not produce duplicate schemes.
pub fn strip_git_provider_scheme(provider: &str) -> &str {
  let provider = provider.trim();
  let provider = if provider
    .get(..8)
    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
  {
    &provider[8..]
  } else if provider
    .get(..7)
    .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
  {
    &provider[7..]
  } else {
    provider
  };
  provider.trim_end_matches('/')
}

pub(crate) fn default_git_https() -> bool {
  true
}

pub(crate) fn default_branch() -> String {
  String::from("main")
}

pub(crate) fn default_webhook_enabled() -> bool {
  true
}

/// The default of a flag a record from before the field existed is
/// read with (eg. an api key's `enabled`).
pub(crate) fn default_true() -> bool {
  true
}

pub fn optional_string(string: impl Into<String>) -> Option<String> {
  let string = string.into();
  if string.is_empty() {
    None
  } else {
    Some(string)
  }
}

pub fn optional_str(str: &str) -> Option<&str> {
  if str.is_empty() { None } else { Some(str) }
}

pub fn to_general_name(name: &str) -> String {
  name.trim().replace('\n', "_").to_string()
}

/// Produces a safe relative path from a resource name,
/// for joining onto a Komodo managed directory.
///
/// Spaces, newlines and backslashes are replaced with `_`.
/// Forward slashes are kept, so a name like `team/project`
/// is cloned into a nested folder. Any empty, `.` or `..`
/// components are dropped, so the result is always relative
/// and can never escape the managed directory.
/// A name which would resolve to nothing becomes `_`.
pub fn to_path_compatible_name(name: &str) -> String {
  let name = name
    .trim()
    .replace([' ', '\n', '\\'], "_")
    .split('/')
    .filter(|component| !matches!(*component, "" | "." | ".."))
    .collect::<Vec<_>>()
    .join("/");
  if name.is_empty() {
    String::from("_")
  } else {
    name
  }
}

/// Validate a user provided path is safe to join onto a Komodo
/// managed directory: it must not contain `..` components, and
/// unless `allow_absolute`, must be relative.
pub fn validate_safe_path(
  path: &str,
  allow_absolute: bool,
) -> anyhow::Result<()> {
  use std::path::Component;
  for component in Path::new(path).components() {
    match component {
      Component::ParentDir => {
        return Err(anyhow!("Path {path:?} cannot contain '..'"));
      }
      Component::RootDir | Component::Prefix(_)
        if !allow_absolute =>
      {
        return Err(anyhow!("Path {path:?} must be relative"));
      }
      _ => {}
    }
  }
  Ok(())
}

/// Enforce docker container / service naming rules:
/// [a-zA-Z0-9][a-zA-Z0-9_.-]*
/// Any other characters are replaced with '_',
/// and leading non-alphanumeric characters are stripped.
/// This also guards against shell injection through the name,
/// as it is passed to shell commands like 'docker stop {name}'.
pub fn to_container_compatible_name(name: &str) -> String {
  name
    .trim()
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
        c
      } else {
        '_'
      }
    })
    .collect::<String>()
    .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
    .to_string()
}

/// Enforce common docker naming rules, such as only lowercase, and no '.':
/// [a-z0-9][a-z0-9_-]*
/// Any other characters are replaced with '_',
/// and leading non-alphanumeric characters are stripped.
/// This also guards against shell injection through the name,
/// as it is passed to shell commands like 'docker compose -p {name}'.
/// These apply to:
///   - Stacks (docker project name)
///   - Builds (docker image name)
///   - Networks
///   - Volumes
pub fn to_docker_compatible_name(name: &str) -> String {
  name
    .trim()
    .to_lowercase()
    .chars()
    .map(|c| {
      if c.is_ascii_lowercase()
        || c.is_ascii_digit()
        || matches!(c, '_' | '-')
      {
        c
      } else {
        '_'
      }
    })
    .collect::<String>()
    .trim_start_matches(|c: char| !c.is_ascii_alphanumeric())
    .to_string()
}

/// Unix timestamp in milliseconds as i64
pub fn komodo_timestamp() -> i64 {
  unix_timestamp_ms() as i64
}

/// ⚠️ DO NOT USE DIRECTLY
/// This is a copy of [mogh_auth_client::api::manage::CreateApiKeyResponse] for local typeshare.
/// Use the one from mogh auth instead.
#[typeshare]
pub struct CreateApiKeyResponse {
  pub key: String,
  pub secret: String,
}

/// ⚠️ DO NOT USE DIRECTLY
/// This is a copy of [mogh_auth_client::api::manage::CreateSigningKeyResponse] for local typeshare.
/// Use the one from mogh auth instead.
#[typeshare]
pub struct CreateSigningKeyResponse {
  pub private_key: Option<String>,
}

#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct MongoIdObj {
  #[serde(rename = "$oid")]
  pub oid: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct __Serror {
  pub error: String,
  pub trace: Vec<String>,
}

#[typeshare]
#[derive(
  Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct SystemCommand {
  #[serde(default)]
  pub path: String,
  #[serde(default, deserialize_with = "file_contents_deserializer")]
  pub command: String,
  #[serde(default)]
  pub shell_mode: bool,
}

impl SystemCommand {
  pub fn is_none(&self) -> bool {
    self.command.is_empty()
  }
}

#[typeshare]
#[derive(Serialize, Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Version {
  pub major: i32,
  pub minor: i32,
  pub patch: i32,
}

impl<'de> Deserialize<'de> for Version {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: serde::Deserializer<'de>,
  {
    #[derive(Deserialize)]
    struct VersionInner {
      major: i32,
      minor: i32,
      patch: i32,
    }

    impl From<VersionInner> for Version {
      fn from(
        VersionInner {
          major,
          minor,
          patch,
        }: VersionInner,
      ) -> Self {
        Version {
          major,
          minor,
          patch,
        }
      }
    }

    struct VersionVisitor;

    impl<'de> Visitor<'de> for VersionVisitor {
      type Value = Version;
      fn expecting(
        &self,
        formatter: &mut std::fmt::Formatter,
      ) -> std::fmt::Result {
        write!(
          formatter,
          "version string or object | example: '0.2.4' or {{ \"major\": 0, \"minor\": 2, \"patch\": 4, }}"
        )
      }

      fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
      where
        E: serde::de::Error,
      {
        v.try_into()
          .map_err(|e| serde::de::Error::custom(format!("{e:#}")))
      }

      fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
      where
        A: serde::de::MapAccess<'de>,
      {
        Ok(
          VersionInner::deserialize(MapAccessDeserializer::new(map))?
            .into(),
        )
      }
    }

    deserializer.deserialize_any(VersionVisitor)
  }
}

impl std::fmt::Display for Version {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_fmt(format_args!(
      "{}.{}.{}",
      self.major, self.minor, self.patch
    ))
  }
}

impl TryFrom<&str> for Version {
  type Error = anyhow::Error;

  fn try_from(value: &str) -> Result<Self, Self::Error> {
    let mut split = value.split('.');
    let major = split
      .next()
      .context("must provide at least major version")?
      .parse::<i32>()
      .context("major version must be integer")?;
    let minor = split
      .next()
      .map(|minor| minor.parse::<i32>())
      .transpose()
      .context("minor version must be integer")?
      .unwrap_or_default();
    let patch = split
      .next()
      .map(|patch| patch.parse::<i32>())
      .transpose()
      .context("patch version must be integer")?
      .unwrap_or_default();
    Ok(Version {
      major,
      minor,
      patch,
    })
  }
}

impl Version {
  pub fn increment(&mut self) {
    self.patch += 1;
  }

  pub fn is_none(&self) -> bool {
    self.major == 0 && self.minor == 0 && self.patch == 0
  }
}

#[typeshare]
#[derive(
  Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Parser,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct EnvironmentVar {
  pub variable: String,
  pub value: String,
}

pub fn environment_vars_from_str(
  input: &str,
) -> anyhow::Result<Vec<EnvironmentVar>> {
  parse_key_value_list(input).map(|list| {
    list
      .into_iter()
      .map(|(variable, value)| EnvironmentVar { variable, value })
      .collect()
  })
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LatestCommit {
  pub hash: String,
  pub message: String,
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FileContents {
  /// The path to the file
  pub path: String,
  /// The contents of the file
  pub contents: String,
}

/// Example:
/// apache/tika@sha256:c0154cb95587cde64be74f35ada1a2bd7892219f3f0ac3c9dc6cab34046b3573
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ImageDigest(String);

impl ImageDigest {
  pub fn new(image: &str, digest: &str) -> Self {
    Self(format!("{image}@{digest}"))
  }

  /// Handles incoming forms:
  /// - image-name@sha256:HASH
  /// - sha256:HASH
  pub fn parse(digest: &str) -> Option<Self> {
    if digest.contains('@') {
      Some(Self(digest.to_string()))
    } else if digest.starts_with("sha256:") {
      Some(Self(format!("__unknown__@{digest}")))
    } else {
      None
    }
  }

  /// Handles incoming forms:
  /// - image-name@sha256:HASH
  /// - sha256:HASH (replaces image with __unknown__)
  pub fn vec(image_digests: &[String]) -> Vec<Self> {
    image_digests
      .iter()
      .filter_map(|digest| ImageDigest::parse(digest))
      .collect()
  }

  pub fn into_inner(self) -> String {
    self.0
  }

  pub fn as_str(&self) -> &str {
    self.0.as_str()
  }

  /// Assumes this ImageDigest represents latest.
  /// Checks all the digests against latest, if none are equal
  /// then there is an update available.
  pub fn update_available(
    &self,
    current_digests: &[ImageDigest],
  ) -> bool {
    let Some(latest_digest) = self.digest() else {
      return false;
    };
    let digests = current_digests
      .iter()
      .filter_map(|digest| digest.digest())
      .collect::<Vec<_>>();
    // No valid digests to compare to,
    // avoid potentially false positive
    if digests.is_empty() {
      return false;
    }
    // If the image digests do not contain latest
    // digest, then there is update available.
    !digests.contains(&latest_digest)
  }

  pub fn is_empty(&self) -> bool {
    self.0.is_empty()
  }

  /// Returns (image, digest)
  pub fn image_digest(&self) -> Option<(&str, &str)> {
    self.0.split_once('@')
  }

  /// Get the image part of the digest
  pub fn image(&self) -> Option<&str> {
    self.image_digest().map(|(image, _)| image)
  }

  /// Get the image part of the digest
  pub fn digest(&self) -> Option<&str> {
    self.image_digest().map(|(_, digest)| digest)
  }
}

/// Represents a scheduled maintenance window
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct MaintenanceWindow {
  /// Name for the maintenance window (required)
  pub name: String,
  /// Description of what maintenance is performed (optional)
  #[serde(default)]
  pub description: String,
  /// The type of maintenance schedule:
  ///   - Daily (default)
  ///   - Weekly
  ///   - OneTime
  #[serde(default)]
  pub schedule_type: MaintenanceScheduleType,
  /// For Weekly schedules: Specify the day of the week (Monday, Tuesday, etc.)
  #[serde(default)]
  pub day_of_week: String,
  /// For OneTime window: ISO 8601 date format (YYYY-MM-DD)
  #[serde(default)]
  pub date: String,
  /// Start hour in 24-hour format (0-23) (optional, defaults to 0)
  #[serde(default)]
  pub hour: u8,
  /// Start minute (0-59) (optional, defaults to 0)
  #[serde(default)]
  pub minute: u8,
  /// Duration of the maintenance window in minutes (required)
  pub duration_minutes: u32,
  /// Timezone for maintenance window specificiation.
  /// If empty, will use Core timezone.
  #[serde(default)]
  pub timezone: String,
  /// Whether this maintenance window is currently enabled
  #[serde(default = "default_enabled")]
  pub enabled: bool,
}

fn default_enabled() -> bool {
  true
}

#[typeshare]
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum DefaultRepoFolder {
  /// /${root_directory}/stacks
  Stacks,
  /// /${root_directory}/builds
  Builds,
  /// /${root_directory}/repos
  Repos,
  /// If the repo is only cloned
  /// in the core repo cache (resource sync),
  /// this isn't relevant.
  NotApplicable,
}

#[typeshare]
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RepoExecutionArgs {
  /// Resource name (eg Build name, Repo name)
  pub name: String,
  /// Git provider domain. Default: `github.com`
  pub provider: String,
  /// Use https (vs http).
  pub https: bool,
  /// Configure the account used to access repo (if private)
  pub account: Option<String>,
  /// Full repo identifier. {namespace}/{repo_name}
  /// Its optional to force checking and produce error if not defined.
  pub repo: Option<String>,
  /// Git Branch. Default: `main`
  pub branch: String,
  /// Specific commit hash. Optional
  pub commit: Option<String>,
  /// The clone destination path
  pub destination: Option<String>,
  /// The default folder to use.
  /// Depends on the resource type.
  pub default_folder: DefaultRepoFolder,
}

/// The url-encoded `user:secret` userinfo which [RepoExecutionArgs::remote_url]
/// embeds in the remote url for the given access token
/// (without the trailing `@`). Also used to sanitize the token
/// from command logs, where it appears in this encoded form.
pub fn encode_git_userinfo(access_token: &str) -> String {
  match access_token.split_once(':') {
    Some((username, token)) => format!(
      "{}:{}",
      urlencoding::encode(username.trim()),
      urlencoding::encode(token.trim())
    ),
    None => {
      format!("token:{}", urlencoding::encode(access_token.trim()))
    }
  }
}

impl RepoExecutionArgs {
  pub fn path(&self, root_repo_dir: &Path) -> PathBuf {
    match &self.destination {
      Some(destination) => root_repo_dir
        .join(to_path_compatible_name(&self.name))
        .join(destination),
      None => root_repo_dir.join(to_path_compatible_name(&self.name)),
    }
    .components()
    .collect()
  }

  pub fn remote_url(
    &self,
    access_token: Option<&str>,
  ) -> anyhow::Result<String> {
    let access_token_at = match access_token {
      Some(token) => format!("{}@", encode_git_userinfo(token)),
      None => String::new(),
    };
    let protocol = if self.https { "https" } else { "http" };
    let provider = strip_git_provider_scheme(&self.provider);
    let repo = self
      .repo
      .as_ref()
      .context("resource has no repo attached")?;
    Ok(format!("{protocol}://{access_token_at}{provider}/{repo}"))
  }

  pub fn unique_path(
    &self,
    repo_dir: &Path,
  ) -> anyhow::Result<PathBuf> {
    let repo = self
      .repo
      .as_ref()
      .context("resource has no repo attached")?;
    // These are user controlled and joined onto the Core repo cache,
    // none of them may escape it (eg. `commit = "../../etc"`).
    let provider = self.provider.replace('/', "-");
    let repo = repo.replace('/', "-");
    let branch = self.branch.replace('/', "-");
    let commit = self.commit.as_deref().unwrap_or("latest");
    for (field, value) in [
      ("provider", provider.as_str()),
      ("repo", repo.as_str()),
      ("branch", branch.as_str()),
      ("commit", commit),
    ] {
      validate_safe_path(value, false)
        .with_context(|| format!("Invalid {field}"))?;
    }
    let res = repo_dir
      .join(provider)
      .join(repo)
      .join(branch)
      .join(commit)
      .components()
      .collect();
    Ok(res)
  }
}

/// The git source fields of a resource config
/// (Stack / Build / Repo / ResourceSync), as configured.
pub struct GitSource<'a> {
  pub provider: &'a str,
  pub https: bool,
  pub account: &'a str,
  pub repo: &'a str,
  pub branch: &'a str,
  pub commit: &'a str,
}

impl RepoExecutionArgs {
  /// The args to clone / pull a resource's repo: the fields of `git`
  /// left empty are unset, or their defaults (provider `github.com`,
  /// branch `main`). `destination` empty: the default folder.
  pub fn new(
    name: &str,
    git: GitSource<'_>,
    destination: &str,
    default_folder: DefaultRepoFolder,
  ) -> RepoExecutionArgs {
    RepoExecutionArgs {
      name: name.to_string(),
      provider: git_clone_provider(git.provider),
      https: git.https,
      account: optional_string(git.account),
      repo: optional_string(git.repo),
      branch: optional_string(git.branch)
        .unwrap_or_else(default_branch),
      commit: optional_string(git.commit),
      destination: optional_string(destination),
      default_folder,
    }
  }
}

impl From<&self::stack::Stack> for RepoExecutionArgs {
  fn from(stack: &self::stack::Stack) -> Self {
    let config = &stack.config;
    RepoExecutionArgs::new(
      &stack.name,
      GitSource {
        provider: &config.git_provider,
        https: config.git_https,
        account: &config.git_account,
        repo: &config.repo,
        branch: &config.branch,
        commit: &config.commit,
      },
      &config.clone_path,
      DefaultRepoFolder::Stacks,
    )
  }
}

impl From<&self::build::Build> for RepoExecutionArgs {
  fn from(build: &self::build::Build) -> RepoExecutionArgs {
    let config = &build.config;
    RepoExecutionArgs::new(
      &build.name,
      GitSource {
        provider: &config.git_provider,
        https: config.git_https,
        account: &config.git_account,
        repo: &config.repo,
        branch: &config.branch,
        commit: &config.commit,
      },
      "",
      DefaultRepoFolder::Builds,
    )
  }
}

impl From<&self::repo::Repo> for RepoExecutionArgs {
  fn from(repo: &self::repo::Repo) -> RepoExecutionArgs {
    let config = &repo.config;
    RepoExecutionArgs::new(
      &repo.name,
      GitSource {
        provider: &config.git_provider,
        https: config.git_https,
        account: &config.git_account,
        repo: &config.repo,
        branch: &config.branch,
        commit: &config.commit,
      },
      &config.path,
      DefaultRepoFolder::Repos,
    )
  }
}

impl From<&self::sync::ResourceSync> for RepoExecutionArgs {
  fn from(sync: &self::sync::ResourceSync) -> Self {
    let config = &sync.config;
    RepoExecutionArgs::new(
      &sync.name,
      GitSource {
        provider: &config.git_provider,
        https: config.git_https,
        account: &config.git_account,
        repo: &config.repo,
        branch: &config.branch,
        commit: &config.commit,
      },
      "",
      DefaultRepoFolder::NotApplicable,
    )
  }
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct RepoExecutionResponse {
  /// Response logs
  pub logs: Vec<Log>,
  /// Absolute path to the repo root on the host.
  #[cfg_attr(feature = "utoipa", schema(value_type = String))]
  pub path: PathBuf,
  /// Latest short commit hash, if it could be retrieved
  pub commit_hash: Option<String>,
  /// Latest commit message, if it could be retrieved
  pub commit_message: Option<String>,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Hash,
  Default,
  Serialize,
  Deserialize,
  Display,
  EnumString,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Timelength {
  /// `1-sec`
  #[serde(rename = "1-sec")]
  #[strum(serialize = "1-sec")]
  OneSecond,
  /// `2-sec`
  #[serde(rename = "2-sec")]
  #[strum(serialize = "2-sec")]
  TwoSeconds,
  /// `3-sec`
  #[serde(rename = "3-sec")]
  #[strum(serialize = "3-sec")]
  ThreeSeconds,
  /// `5-sec`
  #[serde(rename = "5-sec")]
  #[strum(serialize = "5-sec")]
  FiveSeconds,
  /// `10-sec`
  #[serde(rename = "10-sec")]
  #[strum(serialize = "10-sec")]
  TenSeconds,
  /// `15-sec`
  #[serde(rename = "15-sec")]
  #[strum(serialize = "15-sec")]
  FifteenSeconds,
  /// `30-sec`
  #[serde(rename = "30-sec")]
  #[strum(serialize = "30-sec")]
  ThirtySeconds,
  #[default]
  /// `1-min`
  #[serde(rename = "1-min")]
  #[strum(serialize = "1-min")]
  OneMinute,
  /// `2-min`
  #[serde(rename = "2-min")]
  #[strum(serialize = "2-min")]
  TwoMinutes,
  /// `3-min`
  #[serde(rename = "3-min")]
  #[strum(serialize = "3-min")]
  ThreeMinutes,
  /// `5-min`
  #[serde(rename = "5-min")]
  #[strum(serialize = "5-min")]
  FiveMinutes,
  /// `10-min`
  #[serde(rename = "10-min")]
  #[strum(serialize = "10-min")]
  TenMinutes,
  /// `15-min`
  #[serde(rename = "15-min")]
  #[strum(serialize = "15-min")]
  FifteenMinutes,
  /// `30-min`
  #[serde(rename = "30-min")]
  #[strum(serialize = "30-min")]
  ThirtyMinutes,
  /// `1-hr`
  #[serde(rename = "1-hr")]
  #[strum(serialize = "1-hr")]
  OneHour,
  /// `2-hr`
  #[serde(rename = "2-hr")]
  #[strum(serialize = "2-hr")]
  TwoHours,
  /// `3-hr`
  #[serde(rename = "3-hr")]
  #[strum(serialize = "3-hr")]
  ThreeHours,
  /// `6-hr`
  #[serde(rename = "6-hr")]
  #[strum(serialize = "6-hr")]
  SixHours,
  /// `8-hr`
  #[serde(rename = "8-hr")]
  #[strum(serialize = "8-hr")]
  EightHours,
  /// `12-hr`
  #[serde(rename = "12-hr")]
  #[strum(serialize = "12-hr")]
  TwelveHours,
  /// `1-day`
  #[serde(rename = "1-day")]
  #[strum(serialize = "1-day")]
  OneDay,
  /// `2-day`
  #[serde(rename = "2-day")]
  #[strum(serialize = "2-day")]
  TwoDays,
  /// `3-day`
  #[serde(rename = "3-day")]
  #[strum(serialize = "3-day")]
  ThreeDays,
  /// `1-wk`
  #[serde(rename = "1-wk")]
  #[strum(serialize = "1-wk")]
  OneWeek,
  /// `2-wk`
  #[serde(rename = "2-wk")]
  #[strum(serialize = "2-wk")]
  TwoWeeks,
  /// `30-day`
  #[serde(rename = "30-day")]
  #[strum(serialize = "30-day")]
  ThirtyDays,
}

impl TryInto<async_timing_util::Timelength> for Timelength {
  type Error = anyhow::Error;
  fn try_into(
    self,
  ) -> Result<async_timing_util::Timelength, Self::Error> {
    async_timing_util::Timelength::from_str(&self.to_string())
      .context("failed to parse timelength?")
  }
}

/// Days of the week. Parses the full names (as the UI and the
/// serialized form write them), lowercase names and abbreviations.
#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Default,
  EnumString,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum DayOfWeek {
  #[default]
  #[serde(alias = "monday", alias = "Mon", alias = "mon")]
  #[strum(
    serialize = "Monday",
    serialize = "monday",
    serialize = "Mon",
    serialize = "mon"
  )]
  Monday,
  #[serde(alias = "tuesday", alias = "Tue", alias = "tue")]
  #[strum(
    serialize = "Tuesday",
    serialize = "tuesday",
    serialize = "Tue",
    serialize = "tue"
  )]
  Tuesday,
  #[serde(alias = "wednesday", alias = "Wed", alias = "wed")]
  #[strum(
    serialize = "Wednesday",
    serialize = "wednesday",
    serialize = "Wed",
    serialize = "wed"
  )]
  Wednesday,
  #[serde(
    alias = "thursday",
    alias = "Thurs",
    alias = "thurs",
    alias = "Thu",
    alias = "thu"
  )]
  #[strum(
    serialize = "Thursday",
    serialize = "thursday",
    serialize = "Thurs",
    serialize = "thurs",
    serialize = "Thu",
    serialize = "thu"
  )]
  Thursday,
  #[serde(alias = "friday", alias = "Fri", alias = "fri")]
  #[strum(
    serialize = "Friday",
    serialize = "friday",
    serialize = "Fri",
    serialize = "fri"
  )]
  Friday,
  #[serde(alias = "saturday", alias = "Sat", alias = "sat")]
  #[strum(
    serialize = "Saturday",
    serialize = "saturday",
    serialize = "Sat",
    serialize = "sat"
  )]
  Saturday,
  #[serde(alias = "sunday", alias = "Sun", alias = "sun")]
  #[strum(
    serialize = "Sunday",
    serialize = "sunday",
    serialize = "Sun",
    serialize = "sun"
  )]
  Sunday,
}

/// Types of maintenance schedules
#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Default,
  EnumString,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum MaintenanceScheduleType {
  /// Daily at the specified time
  #[default]
  Daily,
  /// Weekly on the specified day and time
  Weekly,
  /// One-time maintenance on a specific date and time
  OneTime, // ISO 8601 date format (YYYY-MM-DD)
}

/// One representative IANA zone for each distinct base UTC offset in the tz database.
/// https://en.wikipedia.org/wiki/List_of_tz_database_time_zones.
///
/// And `America/Vancouver`: British Columbia has had no daylight saving
/// time since November 2026, so no other zone listed here follows it.
///
/// The `serde`/`strum` renames ensure the canonical identifier is used
/// when serializing or parsing from a string such as `"Etc/UTC"`.
#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Default,
  EnumString,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum IanaTimezone {
  /// UTC−12:00
  #[serde(rename = "Etc/GMT+12")]
  #[strum(serialize = "Etc/GMT+12")]
  EtcGmtMinus12,

  /// UTC−11:00
  #[serde(rename = "Pacific/Pago_Pago")]
  #[strum(serialize = "Pacific/Pago_Pago")]
  PacificPagoPago,

  /// UTC−10:00
  #[serde(rename = "Pacific/Honolulu")]
  #[strum(serialize = "Pacific/Honolulu")]
  PacificHonolulu,

  /// UTC−09:30
  #[serde(rename = "Pacific/Marquesas")]
  #[strum(serialize = "Pacific/Marquesas")]
  PacificMarquesas,

  /// UTC−09:00
  #[serde(rename = "America/Anchorage")]
  #[strum(serialize = "America/Anchorage")]
  AmericaAnchorage,

  /// UTC−08:00
  #[serde(rename = "America/Los_Angeles")]
  #[strum(serialize = "America/Los_Angeles")]
  AmericaLosAngeles,

  /// UTC−07:00, without daylight saving time (British Columbia)
  #[serde(rename = "America/Vancouver")]
  #[strum(serialize = "America/Vancouver")]
  AmericaVancouver,

  /// UTC−07:00
  #[serde(rename = "America/Denver")]
  #[strum(serialize = "America/Denver")]
  AmericaDenver,

  /// UTC−06:00
  #[serde(rename = "America/Chicago")]
  #[strum(serialize = "America/Chicago")]
  AmericaChicago,

  /// UTC−05:00
  #[serde(rename = "America/New_York")]
  #[strum(serialize = "America/New_York")]
  AmericaNewYork,

  /// UTC−04:00
  #[serde(rename = "America/Halifax")]
  #[strum(serialize = "America/Halifax")]
  AmericaHalifax,

  /// UTC−03:30
  #[serde(rename = "America/St_Johns")]
  #[strum(serialize = "America/St_Johns")]
  AmericaStJohns,

  /// UTC−03:00
  #[serde(rename = "America/Sao_Paulo")]
  #[strum(serialize = "America/Sao_Paulo")]
  AmericaSaoPaulo,

  /// UTC−02:00
  #[serde(rename = "America/Noronha")]
  #[strum(serialize = "America/Noronha")]
  AmericaNoronha,

  /// UTC−01:00
  #[serde(rename = "Atlantic/Azores")]
  #[strum(serialize = "Atlantic/Azores")]
  AtlanticAzores,

  /// UTC±00:00
  #[default]
  #[serde(rename = "Etc/UTC")]
  #[strum(serialize = "Etc/UTC")]
  EtcUtc,

  /// UTC+01:00
  #[serde(rename = "Europe/Berlin")]
  #[strum(serialize = "Europe/Berlin")]
  EuropeBerlin,

  /// UTC+02:00
  #[serde(rename = "Europe/Bucharest")]
  #[strum(serialize = "Europe/Bucharest")]
  EuropeBucharest,

  /// UTC+03:00
  #[serde(rename = "Europe/Moscow")]
  #[strum(serialize = "Europe/Moscow")]
  EuropeMoscow,

  /// UTC+03:30
  #[serde(rename = "Asia/Tehran")]
  #[strum(serialize = "Asia/Tehran")]
  AsiaTehran,

  /// UTC+04:00
  #[serde(rename = "Asia/Dubai")]
  #[strum(serialize = "Asia/Dubai")]
  AsiaDubai,

  /// UTC+04:30
  #[serde(rename = "Asia/Kabul")]
  #[strum(serialize = "Asia/Kabul")]
  AsiaKabul,

  /// UTC+05:00
  #[serde(rename = "Asia/Karachi")]
  #[strum(serialize = "Asia/Karachi")]
  AsiaKarachi,

  /// UTC+05:30
  #[serde(rename = "Asia/Kolkata")]
  #[strum(serialize = "Asia/Kolkata")]
  AsiaKolkata,

  /// UTC+05:45
  #[serde(rename = "Asia/Kathmandu")]
  #[strum(serialize = "Asia/Kathmandu")]
  AsiaKathmandu,

  /// UTC+06:00
  #[serde(rename = "Asia/Dhaka")]
  #[strum(serialize = "Asia/Dhaka")]
  AsiaDhaka,

  /// UTC+06:30
  #[serde(rename = "Asia/Yangon")]
  #[strum(serialize = "Asia/Yangon")]
  AsiaYangon,

  /// UTC+07:00
  #[serde(rename = "Asia/Bangkok")]
  #[strum(serialize = "Asia/Bangkok")]
  AsiaBangkok,

  /// UTC+08:00
  #[serde(rename = "Asia/Shanghai")]
  #[strum(serialize = "Asia/Shanghai")]
  AsiaShanghai,

  /// UTC+08:45
  #[serde(rename = "Australia/Eucla")]
  #[strum(serialize = "Australia/Eucla")]
  AustraliaEucla,

  /// UTC+09:00
  #[serde(rename = "Asia/Tokyo")]
  #[strum(serialize = "Asia/Tokyo")]
  AsiaTokyo,

  /// UTC+09:30
  #[serde(rename = "Australia/Adelaide")]
  #[strum(serialize = "Australia/Adelaide")]
  AustraliaAdelaide,

  /// UTC+10:00
  #[serde(rename = "Australia/Sydney")]
  #[strum(serialize = "Australia/Sydney")]
  AustraliaSydney,

  /// UTC+10:30
  #[serde(rename = "Australia/Lord_Howe")]
  #[strum(serialize = "Australia/Lord_Howe")]
  AustraliaLordHowe,

  /// UTC+11:00
  #[serde(rename = "Pacific/Port_Moresby")]
  #[strum(serialize = "Pacific/Port_Moresby")]
  PacificPortMoresby,

  /// UTC+12:00
  #[serde(rename = "Pacific/Auckland")]
  #[strum(serialize = "Pacific/Auckland")]
  PacificAuckland,

  /// UTC+12:45
  #[serde(rename = "Pacific/Chatham")]
  #[strum(serialize = "Pacific/Chatham")]
  PacificChatham,

  /// UTC+13:00
  #[serde(rename = "Pacific/Tongatapu")]
  #[strum(serialize = "Pacific/Tongatapu")]
  PacificTongatapu,

  /// UTC+14:00
  #[serde(rename = "Pacific/Kiritimati")]
  #[strum(serialize = "Pacific/Kiritimati")]
  PacificKiritimati,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Hash,
  Serialize,
  Deserialize,
  Default,
  Display,
  EnumString,
  AsRefStr,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum Operation {
  // do nothing
  #[default]
  None,

  // Swarm
  CreateSwarm,
  UpdateSwarm,
  RenameSwarm,
  DeleteSwarm,
  RemoveSwarmNodes,
  UpdateSwarmNode,
  RemoveSwarmStacks,
  RemoveSwarmServices,
  CreateSwarmConfig,
  RotateSwarmConfig,
  RemoveSwarmConfigs,
  CreateSwarmSecret,
  RotateSwarmSecret,
  RemoveSwarmSecrets,

  // Server
  CreateServer,
  UpdateServer,
  UpdateServerKey,
  DeleteServer,
  RenameServer,
  StartContainer,
  RestartContainer,
  PauseContainer,
  UnpauseContainer,
  StopContainer,
  DestroyContainer,
  StartAllContainers,
  RestartAllContainers,
  PauseAllContainers,
  UnpauseAllContainers,
  StopAllContainers,
  PruneContainers,
  CreateNetwork,
  DeleteNetwork,
  PruneNetworks,
  DeleteImage,
  PruneImages,
  DeleteVolume,
  PruneVolumes,
  PruneDockerBuilders,
  PruneBuildx,
  PruneSystem,

  // Stack
  CreateStack,
  UpdateStack,
  RenameStack,
  DeleteStack,
  WriteStackContents,
  RefreshStackCache,
  PullStack,
  DeployStack,
  CancelStackDeploy,
  StartStack,
  RestartStack,
  PauseStack,
  UnpauseStack,
  StopStack,
  DestroyStack,
  RunStackService,
  CheckStackForUpdate,

  // Stack (Service)
  DeployStackService,
  PullStackService,
  StartStackService,
  RestartStackService,
  PauseStackService,
  UnpauseStackService,
  StopStackService,
  DestroyStackService,

  // Deployment
  CreateDeployment,
  UpdateDeployment,
  RenameDeployment,
  DeleteDeployment,
  Deploy,
  CancelDeploy,
  PullDeployment,
  StartDeployment,
  RestartDeployment,
  PauseDeployment,
  UnpauseDeployment,
  StopDeployment,
  DestroyDeployment,
  CheckDeploymentForUpdate,

  // Build
  CreateBuild,
  UpdateBuild,
  RenameBuild,
  DeleteBuild,
  RunBuild,
  CancelBuild,
  WriteDockerfile,

  // Repo
  CreateRepo,
  UpdateRepo,
  RenameRepo,
  DeleteRepo,
  CloneRepo,
  PullRepo,
  BuildRepo,
  CancelRepoBuild,

  // Procedure
  CreateProcedure,
  UpdateProcedure,
  RenameProcedure,
  DeleteProcedure,
  RunProcedure,
  CancelProcedure,

  // Action
  CreateAction,
  UpdateAction,
  RenameAction,
  DeleteAction,
  RunAction,
  CancelAction,

  // Sync
  CreateResourceSync,
  UpdateResourceSync,
  RenameResourceSync,
  DeleteResourceSync,
  WriteSyncContents,
  CommitSync,
  RunSync,

  // Builder
  CreateBuilder,
  UpdateBuilder,
  RenameBuilder,
  DeleteBuilder,

  // Alerter
  CreateAlerter,
  UpdateAlerter,
  RenameAlerter,
  DeleteAlerter,
  TestAlerter,
  SendAlert,

  // Maintenance
  ClearRepoCache,
  BackupCoreDatabase,
  GlobalAutoUpdate,
  RotateAllServerKeys,
  RotateCoreKeys,
  RotateEncryptionKey,

  // Variable
  CreateVariable,
  UpdateVariableValue,
  /// A Variable made secret, or no longer secret (which discloses
  /// its value to every user from then on).
  UpdateVariableIsSecret,
  DeleteVariable,

  // Git Provider
  CreateGitProviderAccount,
  UpdateGitProviderAccount,
  DeleteGitProviderAccount,

  // Docker Registry
  CreateDockerRegistryAccount,
  UpdateDockerRegistryAccount,
  DeleteDockerRegistryAccount,

  // Login Provider
  CreateLoginProvider,
  UpdateLoginProvider,
  DeleteLoginProvider,

  // Trusted Issuer
  CreateTrustedIssuer,
  UpdateTrustedIssuer,
  DeleteTrustedIssuer,
}

#[typeshare]
#[derive(
  Serialize,
  Deserialize,
  Debug,
  Default,
  Display,
  EnumString,
  PartialEq,
  Hash,
  Eq,
  Clone,
  Copy,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum SearchCombinator {
  #[default]
  Or,
  And,
}

#[typeshare]
#[derive(
  Serialize,
  Deserialize,
  Debug,
  PartialEq,
  Hash,
  Eq,
  Clone,
  Copy,
  Default,
  Display,
  EnumString,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "UPPERCASE")]
#[strum(serialize_all = "UPPERCASE")]
pub enum TerminationSignal {
  #[serde(alias = "1")]
  SigHup,
  #[serde(alias = "2")]
  SigInt,
  #[serde(alias = "3")]
  SigQuit,
  #[default]
  #[serde(alias = "15")]
  SigTerm,
}

/// Used to reference a specific resource across all resource types
#[typeshare]
#[derive(
  Debug,
  Clone,
  PartialEq,
  Eq,
  Hash,
  Serialize,
  Deserialize,
  EnumDiscriminants,
)]
#[strum_discriminants(name(ResourceTargetVariant))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  not(feature = "utoipa"),
  strum_discriminants(derive(
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    EnumString,
    AsRefStr,
    ValueEnum,
  ))
)]
#[cfg_attr(
  feature = "utoipa",
  strum_discriminants(derive(
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    Display,
    EnumString,
    AsRefStr,
    ValueEnum,
    utoipa::ToSchema,
  ))
)]
#[cfg_attr(
  feature = "schemars",
  strum_discriminants(derive(schemars::JsonSchema))
)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(tag = "type", content = "id")]
pub enum ResourceTarget {
  System(String),
  Swarm(String),
  Server(String),
  Stack(String),
  Deployment(String),
  Build(String),
  Repo(String),
  Procedure(String),
  Action(String),
  Builder(String),
  Alerter(String),
  ResourceSync(String),
}

impl ResourceTarget {
  pub fn system() -> ResourceTarget {
    Self::System("system".to_string())
  }
}

impl Default for ResourceTarget {
  fn default() -> Self {
    ResourceTarget::system()
  }
}

impl ResourceTarget {
  pub fn is_empty(&self) -> bool {
    match self {
      ResourceTarget::System(id) => id.is_empty(),
      ResourceTarget::Swarm(id) => id.is_empty(),
      ResourceTarget::Server(id) => id.is_empty(),
      ResourceTarget::Stack(id) => id.is_empty(),
      ResourceTarget::Deployment(id) => id.is_empty(),
      ResourceTarget::Build(id) => id.is_empty(),
      ResourceTarget::Repo(id) => id.is_empty(),
      ResourceTarget::Procedure(id) => id.is_empty(),
      ResourceTarget::Action(id) => id.is_empty(),
      ResourceTarget::Builder(id) => id.is_empty(),
      ResourceTarget::Alerter(id) => id.is_empty(),
      ResourceTarget::ResourceSync(id) => id.is_empty(),
    }
  }

  pub fn extract_variant(&self) -> ResourceTargetVariant {
    self.into()
  }

  pub fn extract_variant_id(
    &self,
  ) -> (ResourceTargetVariant, &String) {
    let id = match self {
      ResourceTarget::System(id) => id,
      ResourceTarget::Swarm(id) => id,
      ResourceTarget::Server(id) => id,
      ResourceTarget::Stack(id) => id,
      ResourceTarget::Build(id) => id,
      ResourceTarget::Builder(id) => id,
      ResourceTarget::Deployment(id) => id,
      ResourceTarget::Repo(id) => id,
      ResourceTarget::Alerter(id) => id,
      ResourceTarget::Procedure(id) => id,
      ResourceTarget::Action(id) => id,
      ResourceTarget::ResourceSync(id) => id,
    };
    (self.into(), id)
  }
}

impl From<&server::Server> for ResourceTarget {
  fn from(server: &server::Server) -> Self {
    Self::Server(server.id.clone())
  }
}

impl From<&stack::Stack> for ResourceTarget {
  fn from(stack: &stack::Stack) -> Self {
    Self::Stack(stack.id.clone())
  }
}

impl From<&deployment::Deployment> for ResourceTarget {
  fn from(deployment: &deployment::Deployment) -> Self {
    Self::Deployment(deployment.id.clone())
  }
}

impl From<&build::Build> for ResourceTarget {
  fn from(build: &build::Build) -> Self {
    Self::Build(build.id.clone())
  }
}

impl From<&repo::Repo> for ResourceTarget {
  fn from(repo: &repo::Repo) -> Self {
    Self::Repo(repo.id.clone())
  }
}

impl From<&procedure::Procedure> for ResourceTarget {
  fn from(procedure: &procedure::Procedure) -> Self {
    Self::Procedure(procedure.id.clone())
  }
}

impl From<&action::Action> for ResourceTarget {
  fn from(action: &action::Action) -> Self {
    Self::Action(action.id.clone())
  }
}

impl From<&sync::ResourceSync> for ResourceTarget {
  fn from(resource_sync: &sync::ResourceSync) -> Self {
    Self::ResourceSync(resource_sync.id.clone())
  }
}

impl From<&builder::Builder> for ResourceTarget {
  fn from(builder: &builder::Builder) -> Self {
    Self::Builder(builder.id.clone())
  }
}

impl From<&alerter::Alerter> for ResourceTarget {
  fn from(alerter: &alerter::Alerter) -> Self {
    Self::Alerter(alerter.id.clone())
  }
}

impl ResourceTargetVariant {
  /// These need to use snake case
  pub fn toml_header(&self) -> &'static str {
    match self {
      ResourceTargetVariant::System => "system",
      ResourceTargetVariant::Swarm => "swarm",
      ResourceTargetVariant::Server => "server",
      ResourceTargetVariant::Stack => "stack",
      ResourceTargetVariant::Deployment => "deployment",
      ResourceTargetVariant::Build => "build",
      ResourceTargetVariant::Repo => "repo",
      ResourceTargetVariant::Procedure => "procedure",
      ResourceTargetVariant::Action => "action",
      ResourceTargetVariant::ResourceSync => "resource_sync",
      ResourceTargetVariant::Builder => "builder",
      ResourceTargetVariant::Alerter => "alerter",
    }
  }
}

#[typeshare]
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub enum ScheduleFormat {
  #[default]
  English,
  Cron,
}

#[typeshare]
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
  #[default]
  KeyValue,
  Toml,
  Yaml,
  Json,
}

/// Used with ExecuteTerminal to capture the exit code
pub const KOMODO_EXIT_CODE: &str = "__KOMODO_EXIT_CODE:";

/// Marks a value Core stores encrypted on the database (secrets,
/// and the environments and file contents of resource configs).
/// Core decrypts them before they reach the api, so a value with
/// this prefix is only seen as stored. The deserializers which
/// normalize a field (eg. add the last line break) leave such a
/// value as it is, since it is opened after reading.
pub const ENCRYPTED_VALUE_PREFIX: &str = "enc:v1:";

/// Whether the value carries [ENCRYPTED_VALUE_PREFIX].
pub fn is_encrypted_value(value: &str) -> bool {
  value.starts_with(ENCRYPTED_VALUE_PREFIX)
}

/// The UI link to a resource on `host`.
pub fn resource_link(
  host: &str,
  resource_type: ResourceTargetVariant,
  id: &str,
) -> String {
  let path = match resource_type {
    // System has no page of its own: its Updates are listed there.
    ResourceTargetVariant::System => String::from("/updates"),
    ResourceTargetVariant::Swarm => format!("/swarms/{id}"),
    ResourceTargetVariant::Server => {
      format!("/servers/{id}")
    }
    ResourceTargetVariant::Stack => {
      format!("/stacks/{id}")
    }
    ResourceTargetVariant::Deployment => {
      format!("/deployments/{id}")
    }
    ResourceTargetVariant::Build => format!("/builds/{id}"),
    ResourceTargetVariant::Repo => format!("/repos/{id}"),
    ResourceTargetVariant::Procedure => {
      format!("/procedures/{id}")
    }
    ResourceTargetVariant::Action => {
      format!("/actions/{id}")
    }
    ResourceTargetVariant::ResourceSync => {
      format!("/resource-syncs/{id}")
    }
    ResourceTargetVariant::Builder => {
      format!("/builders/{id}")
    }
    ResourceTargetVariant::Alerter => {
      format!("/alerters/{id}")
    }
  };
  format!("{host}{path}")
}

#[allow(clippy::large_enum_variant)]
pub enum SwarmOrServer {
  Swarm(swarm::Swarm),
  Server(server::Server),
  None,
}

impl SwarmOrServer {
  pub fn verify_has_target(&self) -> mogh_error::Result<()> {
    if let Self::None = self {
      Err(
        anyhow!("Must attach either swarm or server")
          .status_code(StatusCode::BAD_REQUEST),
      )
    } else {
      Ok(())
    }
  }

  pub fn swarm_id(&self) -> Option<&str> {
    let Self::Swarm(swarm) = self else {
      return None;
    };
    Some(&swarm.id)
  }

  pub fn swarm_name(&self) -> Option<&str> {
    let Self::Swarm(swarm) = self else {
      return None;
    };
    Some(&swarm.name)
  }

  pub fn server_id(&self) -> Option<&str> {
    let Self::Server(server) = self else {
      return None;
    };
    Some(&server.id)
  }

  pub fn server_name(&self) -> Option<&str> {
    let Self::Server(server) = self else {
      return None;
    };
    Some(&server.name)
  }
}

#[cfg(test)]
mod tests {
  use super::{DayOfWeek, to_path_compatible_name};
  use std::path::Path;

  /// The four resources with a repo fill the clone args alike,
  /// empty fields left unset or at their default.
  #[test]
  fn repo_execution_args_fill_the_defaults() {
    use super::*;
    let mut stack = stack::Stack {
      name: String::from("app"),
      ..Default::default()
    };
    stack.config.repo = String::from("team/app");
    stack.config.git_provider = String::new();
    stack.config.branch = String::new();
    stack.config.clone_path = String::from("/srv/app");
    let args = RepoExecutionArgs::from(&stack);
    assert_eq!(args.name, "app");
    assert_eq!(args.provider, "github.com");
    assert_eq!(args.branch, "main");
    assert_eq!(args.repo.as_deref(), Some("team/app"));
    assert_eq!(args.account, None);
    assert_eq!(args.commit, None);
    assert_eq!(args.destination.as_deref(), Some("/srv/app"));
    assert!(matches!(args.default_folder, DefaultRepoFolder::Stacks));
    let mut build = build::Build::default();
    build.config.git_provider = String::from("git.example.com");
    build.config.branch = String::from("dev");
    let args = RepoExecutionArgs::from(&build);
    assert_eq!(args.provider, "git.example.com");
    assert_eq!(args.branch, "dev");
    assert_eq!(args.destination, None);
    // The config defaults are the ones the args fall back to.
    let repo = repo::RepoConfig::default();
    assert_eq!(repo.git_provider, default_git_provider());
    assert_eq!(repo.branch, default_branch());
  }

  /// The provider a git token is looked up by is the one the clone
  /// goes to: an empty one is github.com, in both.
  #[test]
  fn git_tokens_go_by_the_clone_provider() {
    use super::*;
    assert_eq!(git_clone_provider(""), "github.com");
    assert_eq!(
      git_clone_provider("git.example.com"),
      "git.example.com"
    );
    for provider in ["", "git.example.com"] {
      let mut stack = stack::Stack::default();
      stack.config.git_provider = provider.to_string();
      stack.config.repo = String::from("team/app");
      assert_eq!(
        RepoExecutionArgs::from(&stack).provider,
        git_clone_provider(provider)
      );
      let mut build = build::Build::default();
      build.config.git_provider = provider.to_string();
      assert_eq!(
        RepoExecutionArgs::from(&build).provider,
        git_clone_provider(provider)
      );
      let mut repo = repo::Repo::default();
      repo.config.git_provider = provider.to_string();
      assert_eq!(
        RepoExecutionArgs::from(&repo).provider,
        git_clone_provider(provider)
      );
    }
  }

  /// A provider configured with a scheme prefix (eg. `https://git.example.com`)
  /// must not produce a duplicate protocol prefix in the clone url.
  #[test]
  fn remote_url_avoids_duplicate_scheme_prefix() {
    use super::*;
    let make = |provider: &str, https: bool| RepoExecutionArgs {
      name: String::from("app"),
      provider: provider.to_string(),
      https,
      account: None,
      repo: Some(String::from("owner/repo")),
      branch: String::from("main"),
      commit: None,
      destination: None,
      default_folder: DefaultRepoFolder::Builds,
    };

    assert_eq!(
      make("https://git.example.com", true)
        .remote_url(None)
        .unwrap(),
      "https://git.example.com/owner/repo"
    );
    assert_eq!(
      make("https://git.example.com", true)
        .remote_url(Some("user:secret"))
        .unwrap(),
      "https://user:secret@git.example.com/owner/repo"
    );
    assert_eq!(
      make("http://git.example.com", false)
        .remote_url(None)
        .unwrap(),
      "http://git.example.com/owner/repo"
    );
    assert_eq!(
      make("https://git.example.com/", false)
        .remote_url(None)
        .unwrap(),
      "http://git.example.com/owner/repo"
    );
    assert_eq!(
      make("HTTPS://git.example.com:8443/", true)
        .remote_url(None)
        .unwrap(),
      "https://git.example.com:8443/owner/repo"
    );
    assert_eq!(
      make("git.example.com", true).remote_url(None).unwrap(),
      "https://git.example.com/owner/repo"
    );
  }

  /// Every target has a link, System included (it panicked).
  #[test]
  fn resource_links_cover_every_target() {
    use super::{ResourceTargetVariant, resource_link};
    assert_eq!(
      resource_link(
        "https://komodo",
        ResourceTargetVariant::System,
        ""
      ),
      "https://komodo/updates"
    );
    assert_eq!(
      resource_link(
        "https://komodo",
        ResourceTargetVariant::Stack,
        "id"
      ),
      "https://komodo/stacks/id"
    );
  }

  /// The UI and the serialized form use the full day names.
  #[test]
  fn day_of_week_parses_full_names() {
    use std::str::FromStr as _;
    for (input, day) in [
      ("Monday", DayOfWeek::Monday),
      ("Tuesday", DayOfWeek::Tuesday),
      ("Wednesday", DayOfWeek::Wednesday),
      ("Thursday", DayOfWeek::Thursday),
      ("Friday", DayOfWeek::Friday),
      ("Saturday", DayOfWeek::Saturday),
      ("Sunday", DayOfWeek::Sunday),
      ("tuesday", DayOfWeek::Tuesday),
      ("Tue", DayOfWeek::Tuesday),
      ("thurs", DayOfWeek::Thursday),
      // The common abbreviation.
      ("Thu", DayOfWeek::Thursday),
      ("thu", DayOfWeek::Thursday),
    ] {
      assert_eq!(DayOfWeek::from_str(input).unwrap(), day, "{input}");
      assert_eq!(
        serde_json::from_value::<DayOfWeek>(serde_json::json!(input))
          .unwrap(),
        day,
        "{input}"
      );
    }
  }

  #[test]
  fn path_compatible_name_replaces_unsafe_whitespace() {
    assert_eq!(to_path_compatible_name("  my repo  "), "my_repo");
    assert_eq!(to_path_compatible_name("multi\nline"), "multi_line");
    assert_eq!(to_path_compatible_name("back\\slash"), "back_slash");
  }

  #[test]
  fn path_compatible_name_keeps_nested_names() {
    assert_eq!(
      to_path_compatible_name("team/project"),
      "team/project"
    );
    assert_eq!(to_path_compatible_name("a/b/c"), "a/b/c");
  }

  #[test]
  fn path_compatible_name_normalizes_separators() {
    assert_eq!(to_path_compatible_name("a//b/./c/"), "a/b/c");
    assert_eq!(to_path_compatible_name("/leading"), "leading");
    assert_eq!(to_path_compatible_name("trailing/"), "trailing");
  }

  #[test]
  fn path_compatible_name_cannot_escape_root() {
    assert_eq!(to_path_compatible_name("../../etc"), "etc");
    assert_eq!(to_path_compatible_name("foo/../bar"), "foo/bar");
    assert_eq!(to_path_compatible_name("/etc/passwd"), "etc/passwd");
    for name in ["", "   ", ".", "..", "/", "//", "./.."] {
      assert_eq!(to_path_compatible_name(name), "_", "{name:?}");
    }
    let root = Path::new("/repos");
    for name in [
      "..",
      "../x",
      "/",
      "/etc",
      "a/../../b",
      "a/./../..",
      "\\..\\x",
    ] {
      let path = root.join(to_path_compatible_name(name));
      assert!(path.starts_with(root), "{name:?} -> {path:?}");
      assert_ne!(path, root, "{name:?} resolved to the root itself");
    }
  }
}
