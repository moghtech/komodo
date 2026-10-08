use std::{collections::HashMap, sync::OnceLock};

use anyhow::anyhow;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumDiscriminants, EnumString};
use typeshare::typeshare;

use crate::entities::{I64, MongoId};

use super::{
  JsonValue, ResourceTargetVariant,
  permission::PermissionLevelAndSpecifics,
};

#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
#[cfg_attr(feature = "mongo", doc_index({ "config.type": 1 }))]
#[cfg_attr(feature = "mongo", doc_index({ "external_logins.provider_id": 1, "external_logins.external_id": 1 }))]
#[cfg_attr(feature = "mongo", sparse_doc_index({ "config.data.issuer_id": 1, "config.data.rule_id": 1 }))]
pub struct User {
  /// The Mongo ID of the User.
  /// This field is de/serialized from/to JSON as
  /// `{ "_id": { "$oid": "..." }, ...(rest of User schema) }`
  #[serde(
    default,
    rename = "_id",
    skip_serializing_if = "String::is_empty",
    with = "bson::serde_helpers::hex_string_as_object_id"
  )]
  pub id: MongoId,

  /// The globally unique username for the user.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub username: String,

  /// Whether user is enabled / able to access the api.
  /// A Workload user is enabled while its trusted issuer
  /// rule and the issuer are.
  #[cfg_attr(feature = "mongo", index)]
  #[serde(default)]
  pub enabled: bool,

  /// Can give / take other users admin priviledges.
  #[serde(default)]
  pub super_admin: bool,

  /// Whether the user has global admin permissions.
  #[serde(default)]
  pub admin: bool,

  /// Whether the user has permission to create servers.
  #[serde(default)]
  pub create_server_permissions: bool,

  /// Whether the user has permission to create builds
  #[serde(default)]
  pub create_build_permissions: bool,

  /// The primary user login.
  pub config: UserConfig,

  /// Additional linked login methods.
  /// Only holds a 'Local' login (a password set on
  /// a user who signed up through a login provider).
  #[serde(default)]
  pub linked_logins: LinkedLoginsMap,

  /// The users logins through external login providers,
  /// at most one per provider. This is the source of truth
  /// for external logins, including the primary one.
  #[serde(default)]
  pub external_logins: Vec<UserExternalLogin>,

  /// TOTP 2fa credentials
  #[serde(default)]
  pub totp: UserTotpConfig,

  /// WebAuthn Passkey 2fa credentials
  #[serde(default)]
  pub passkey: UserPasskeyConfig,

  /// Allow external / third party logins to skip 2fa.
  #[serde(default = "default_external_skip_2fa")]
  pub external_skip_2fa: bool,

  /// Ends the user's login sessions issued before a time:
  /// on a password or 2FA change, and on request (log out everywhere).
  #[serde(default)]
  pub sessions: UserSessions,

  /// When the user last opened updates dropdown.
  #[serde(default)]
  pub last_update_view: I64,

  /// Recently viewed ids
  #[serde(default)]
  pub recents: HashMap<ResourceTargetVariant, Vec<String>>,

  /// Give the user elevated permissions on all resources of a certain type
  #[serde(default)]
  #[cfg_attr(feature = "utoipa", schema(value_type = HashMap<ResourceTargetVariant, PermissionLevelAndSpecifics>))]
  pub all:
    IndexMap<ResourceTargetVariant, PermissionLevelAndSpecifics>,

  #[serde(default)]
  pub updated_at: I64,
}

fn default_external_skip_2fa() -> bool {
  true
}

pub struct NewUserParams {
  pub username: String,
  pub enabled: bool,
  pub admin: bool,
  pub super_admin: bool,
  pub config: UserConfig,
  pub updated_at: i64,
}

impl User {
  pub fn new(
    NewUserParams {
      username,
      enabled,
      admin,
      super_admin,
      config,
      updated_at,
    }: NewUserParams,
  ) -> User {
    User {
      id: Default::default(),
      username,
      enabled,
      admin,
      super_admin,
      create_server_permissions: admin,
      create_build_permissions: admin,
      updated_at,
      last_update_view: 0,
      config,
      recents: Default::default(),
      all: Default::default(),
      linked_logins: Default::default(),
      external_logins: Default::default(),
      totp: Default::default(),
      passkey: Default::default(),
      external_skip_2fa: Default::default(),
      sessions: Default::default(),
    }
  }
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, EnumDiscriminants)]
#[strum_discriminants(name(UserConfigVariant))]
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
    AsRefStr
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
    utoipa::ToSchema
  ))
)]
#[serde(tag = "type", content = "data")]
pub enum UserConfig {
  /// User that logs in with username / password
  Local { password: String },

  /// User that signed up through an external login provider.
  /// The logins themselves are [User::external_logins],
  /// this marks which provider the user came from.
  /// Empty `provider_id` if that login is no longer linked.
  External { provider_id: String },

  /// Non-human managed user, can have it's own permissions / api keys
  Service { description: String },

  /// The user of a workload identity rule, which only acts
  /// through short lived tokens gained by token exchange.
  /// The rule fully defines its admin status and groups.
  Workload {
    /// The id of the trusted issuer.
    issuer_id: String,
    /// The id of the matched rule of the issuer.
    rule_id: String,
    /// The subject of the last exchanged token.
    #[serde(default)]
    subject: String,
  },
}

impl Default for UserConfig {
  fn default() -> Self {
    Self::Local {
      password: String::new(),
    }
  }
}

impl UserConfig {
  pub fn sanitize(&mut self) {
    if let UserConfig::Local { password } = self
      && !password.is_empty()
    {
      *password = "#".repeat(8);
    }
  }
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct LinkedLoginsMap(HashMap<UserConfigVariant, UserConfig>);

impl LinkedLoginsMap {
  pub fn get(
    &self,
    variant: UserConfigVariant,
  ) -> Option<&UserConfig> {
    self.0.get(&variant)
  }

  pub fn update(&mut self, login: UserConfig) -> anyhow::Result<()> {
    if !matches!(login, UserConfig::Local { .. }) {
      return Err(anyhow!(
        "Only a Local login can be linked as additional login method."
      ));
    }
    self.0.insert((&login).into(), login);
    Ok(())
  }

  pub fn remove(&mut self, variant: UserConfigVariant) {
    self.0.remove(&variant);
  }
}

/// A users login through an external login provider.
#[typeshare]
#[derive(
  Debug, Clone, Default, PartialEq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UserExternalLogin {
  /// The id of the login provider.
  /// The providers configured in the Core config use
  /// the reserved ids `oidc`, `github`, and `google`.
  pub provider_id: String,
  /// The id of the user at the provider
  /// (OIDC subject, Github user id, Google subject).
  /// Only unique per provider.
  pub external_id: String,
  /// The users avatar at the provider.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub avatar_url: Option<String>,
  /// The ids of the UserGroups this login added the user to,
  /// through the providers group mapping. These are removed
  /// again when the provider stops reporting the group.
  #[serde(default)]
  pub user_groups: Vec<String>,
  /// Whether this login owns the users admin status: its provider
  /// made the user admin through its admin groups, or reports the
  /// user as admin while another login owns it. Admin status granted
  /// inside Komodo is never owned by a login. Owned admin status is
  /// taken away when the provider reports the user as not admin, the
  /// login is unlinked, or its provider is deleted, unless another
  /// login owns it too.
  #[serde(default)]
  pub admin: bool,
  /// Unix timestamp in milliseconds when the login was linked.
  #[serde(default)]
  pub linked_at: I64,
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UserTotpConfig {
  /// TOTP shared secret, encrypted at rest.
  pub secret: String,
  /// Unix timestamp in milliseconds when secret confirmed
  pub confirmed_at: I64,
  /// Hashed recovery codes, encrypted at rest.
  pub recovery_codes: Vec<String>,
  /// The last accepted TOTP time step, to reject reuse
  /// of an already accepted code within its window.
  #[serde(default)]
  pub last_step: I64,
}

impl UserTotpConfig {
  pub fn sanitize(&mut self) {
    self.secret.clear();
    self.recovery_codes.clear();
  }

  pub fn enrolled(&self) -> bool {
    !self.secret.is_empty()
  }
}

#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UserPasskeyConfig {
  /// Passkey config for 2fa. The exact schema is not public.
  /// Stored as an encrypted JSON string.
  pub passkey: Option<JsonValue>,
  /// Unix timestamp in milliseconds when key created
  pub created_at: I64,
}

impl UserPasskeyConfig {
  pub fn sanitize(&mut self) {
    self.passkey = None;
  }
}

/// Ends a user's login sessions (the login tokens of the UI and
/// `km`) issued before [UserSessions::valid_after]. Api keys are
/// separate credentials, these don't end them.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct UserSessions {
  /// Login sessions issued before this time (unix seconds) are ended,
  /// except the [UserSessions::kept] one.
  #[serde(default)]
  pub valid_after: I64,
  /// The SHA-256 (hex) of the login token of the one session issued
  /// before `valid_after` which isn't ended: the one which changed
  /// the password or 2FA. Empty when every session was ended.
  #[serde(default)]
  pub kept: String,
}

impl UserSessions {
  pub fn sanitize(&mut self) {
    self.kept.clear();
  }
}

impl User {
  /// Prepares user object for transport by clearing any sensitive fields
  pub fn sanitize(&mut self) {
    self.config.sanitize();
    self
      .linked_logins
      .0
      .values_mut()
      .for_each(UserConfig::sanitize);
    self.totp.sanitize();
    self.passkey.sanitize();
    self.sessions.sanitize();
  }

  /// The users password hash, if local login is enabled for them.
  pub fn hashed_password(&self) -> Option<&str> {
    let password = match &self.config {
      UserConfig::Local { password } => password,
      _ => match self.linked_logins.get(UserConfigVariant::Local) {
        Some(UserConfig::Local { password }) => password,
        _ => return None,
      },
    };
    (!password.is_empty()).then_some(password.as_str())
  }

  /// The users login through the given provider.
  pub fn external_login(
    &self,
    provider_id: &str,
  ) -> Option<&UserExternalLogin> {
    self
      .external_logins
      .iter()
      .find(|login| login.provider_id == provider_id)
  }

  /// Whether this is the user of a workload identity rule.
  pub fn is_workload(&self) -> bool {
    matches!(self.config, UserConfig::Workload { .. })
  }

  /// The users avatar from their primary login provider,
  /// falling back to any other linked provider with one.
  pub fn avatar(&self) -> Option<&str> {
    let primary = match &self.config {
      UserConfig::External { provider_id } => {
        self.external_login(provider_id)
      }
      _ => None,
    };
    primary
      .and_then(|login| login.avatar_url.as_deref())
      .or_else(|| {
        self
          .external_logins
          .iter()
          .find_map(|login| login.avatar_url.as_deref())
      })
      .filter(|avatar| !avatar.is_empty())
  }

  /// Returns whether user is an inbuilt service user
  ///
  /// NOTE: ALSO UPDATE `ui/src/lib/utils/is_service_user` to match
  pub fn is_service_user(user_id: &str) -> bool {
    matches!(
      user_id,
      "System"
        | "000000000000000000000000"
        | "Procedure"
        | "000000000000000000000001"
        | "Action"
        | "000000000000000000000002"
        | "Git Webhook"
        | "000000000000000000000003"
        | "Auto Redeploy"
        | "000000000000000000000004"
        | "Resource Sync"
        | "000000000000000000000005"
        | "Stack Wizard"
        | "000000000000000000000006"
        | "Build Manager"
        | "000000000000000000000007"
        | "Repo Manager"
        | "000000000000000000000008"
    )
  }
}

pub fn admin_service_user(user_id: &str) -> Option<User> {
  match user_id {
    "000000000000000000000000" | "System" => {
      system_user().to_owned().into()
    }
    "000000000000000000000001" | "Procedure" => {
      procedure_user().to_owned().into()
    }
    "000000000000000000000002" | "Action" => {
      action_user().to_owned().into()
    }
    "000000000000000000000003" | "Git Webhook" => {
      git_webhook_user().to_owned().into()
    }
    "000000000000000000000004" | "Auto Redeploy" => {
      auto_redeploy_user().to_owned().into()
    }
    "000000000000000000000005" | "Resource Sync" => {
      sync_user().to_owned().into()
    }
    "000000000000000000000006" | "Stack Wizard" => {
      stack_user().to_owned().into()
    }
    "000000000000000000000007" | "Build Manager" => {
      build_user().to_owned().into()
    }
    "000000000000000000000008" | "Repo Manager" => {
      repo_user().to_owned().into()
    }
    _ => None,
  }
}

pub fn system_user() -> &'static User {
  static SYSTEM_USER: OnceLock<User> = OnceLock::new();
  SYSTEM_USER.get_or_init(|| {
    let id_name = String::from("System");
    User {
      id: "000000000000000000000000".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn procedure_user() -> &'static User {
  static PROCEDURE_USER: OnceLock<User> = OnceLock::new();
  PROCEDURE_USER.get_or_init(|| {
    let id_name = String::from("Procedure");
    User {
      id: "000000000000000000000001".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn action_user() -> &'static User {
  static ACTION_USER: OnceLock<User> = OnceLock::new();
  ACTION_USER.get_or_init(|| {
    let id_name = String::from("Action");
    User {
      id: "000000000000000000000002".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn git_webhook_user() -> &'static User {
  static GIT_WEBHOOK_USER: OnceLock<User> = OnceLock::new();
  GIT_WEBHOOK_USER.get_or_init(|| {
    let id_name = String::from("Git Webhook");
    User {
      id: "000000000000000000000003".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn auto_redeploy_user() -> &'static User {
  static AUTO_REDEPLOY_USER: OnceLock<User> = OnceLock::new();
  AUTO_REDEPLOY_USER.get_or_init(|| {
    let id_name = String::from("Auto Redeploy");
    User {
      id: "000000000000000000000004".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn sync_user() -> &'static User {
  static SYNC_USER: OnceLock<User> = OnceLock::new();
  SYNC_USER.get_or_init(|| {
    let id_name = String::from("Resource Sync");
    User {
      id: "000000000000000000000005".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn stack_user() -> &'static User {
  static STACK_USER: OnceLock<User> = OnceLock::new();
  STACK_USER.get_or_init(|| {
    let id_name = String::from("Stack Wizard");
    User {
      id: "000000000000000000000006".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn build_user() -> &'static User {
  static BUILD_USER: OnceLock<User> = OnceLock::new();
  BUILD_USER.get_or_init(|| {
    let id_name = String::from("Build Manager");
    User {
      id: "000000000000000000000007".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}

pub fn repo_user() -> &'static User {
  static REPO_USER: OnceLock<User> = OnceLock::new();
  REPO_USER.get_or_init(|| {
    let id_name = String::from("Repo Manager");
    User {
      id: "000000000000000000000008".to_string(),
      username: id_name,
      enabled: true,
      admin: true,
      ..Default::default()
    }
  })
}
