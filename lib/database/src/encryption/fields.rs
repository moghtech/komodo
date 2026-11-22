//! The fields encrypted at rest. Each names the associated data
//! its values are bound to, so a sealed value copied into another
//! field or document fails to open instead of leaking there.

use std::fmt;

/// An encrypted field: the entity (collection) and the dotted
/// path of the field within its documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldId {
  pub entity: &'static str,
  pub path: &'static str,
}

impl FieldId {
  const fn new(entity: &'static str, path: &'static str) -> FieldId {
    FieldId { entity, path }
  }

  /// The associated data a value of this field in the document
  /// identified by `doc_key` is sealed with:
  /// `komodo:<entity>.<path>:<doc key>`. The document key must be
  /// stable over the document's life (an id, or a name which can't
  /// change), or the value must be resealed when it does.
  pub fn aad(&self, doc_key: &str) -> String {
    format!("komodo:{}.{}:{}", self.entity, self.path, doc_key)
  }
}

/// `<entity>.<path>`
impl fmt::Display for FieldId {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}.{}", self.entity, self.path)
  }
}

pub const VARIABLE_VALUE: FieldId = FieldId::new("Variable", "value");

pub const GIT_ACCOUNT_TOKEN: FieldId =
  FieldId::new("GitProviderAccount", "token");
pub const REGISTRY_ACCOUNT_TOKEN: FieldId =
  FieldId::new("ImageRegistryAccount", "token");

pub const USER_TOTP_SECRET: FieldId =
  FieldId::new("User", "totp.secret");
pub const USER_TOTP_RECOVERY_CODES: FieldId =
  FieldId::new("User", "totp.recovery_codes");
pub const USER_PASSKEY: FieldId =
  FieldId::new("User", "passkey.passkey");

pub const LOGIN_PROVIDER_CLIENT_SECRET: FieldId =
  FieldId::new("LoginProvider", "config.params.client_secret");

/// The reviewer credential of a trusted issuer verifying tokens with
/// a cluster's TokenReview API (a Kubernetes service account bearer
/// token), bound to the issuer's id (`issuer_id`, which the auth
/// server generates and never changes). Absent for the other key
/// sources, where `params` is no document.
pub const TRUSTED_ISSUER_REVIEW_TOKEN: FieldId =
  FieldId::new("TrustedIssuer", "issuer.keys.params.token");

/// The Mogh supporter key a super admin set in the UI: one
/// document, holding the key's instance private key.
pub const SUPPORTER_KEY: FieldId =
  FieldId::new("SupporterKey", "key");

pub const BUILD_WEBHOOK_SECRET: FieldId =
  FieldId::new("Build", "config.webhook_secret");
pub const REPO_WEBHOOK_SECRET: FieldId =
  FieldId::new("Repo", "config.webhook_secret");
pub const STACK_WEBHOOK_SECRET: FieldId =
  FieldId::new("Stack", "config.webhook_secret");
pub const RESOURCE_SYNC_WEBHOOK_SECRET: FieldId =
  FieldId::new("ResourceSync", "config.webhook_secret");
pub const ACTION_WEBHOOK_SECRET: FieldId =
  FieldId::new("Action", "config.webhook_secret");
pub const PROCEDURE_WEBHOOK_SECRET: FieldId =
  FieldId::new("Procedure", "config.webhook_secret");

pub const ALERTER_ENDPOINT_URL: FieldId =
  FieldId::new("Alerter", "config.endpoint.params.url");

/// The file contents Core caches on resource infos, which can hold
/// any secret (eg. the secret Variables interpolated into a deployed
/// Stack's files and resolved compose config). The arrays of file
/// documents are sealed per element (the `contents` of each file).
pub const STACK_DEPLOYED_CONTENTS: FieldId =
  FieldId::new("Stack", "info.deployed_contents");
pub const STACK_DEPLOYED_CONFIG: FieldId =
  FieldId::new("Stack", "info.deployed_config");
pub const STACK_REMOTE_CONTENTS: FieldId =
  FieldId::new("Stack", "info.remote_contents");
pub const STACK_REMOTE_ERRORS: FieldId =
  FieldId::new("Stack", "info.remote_errors");
pub const RESOURCE_SYNC_REMOTE_CONTENTS: FieldId =
  FieldId::new("ResourceSync", "info.remote_contents");
pub const RESOURCE_SYNC_REMOTE_ERRORS: FieldId =
  FieldId::new("ResourceSync", "info.remote_errors");
pub const BUILD_BUILT_CONTENTS: FieldId =
  FieldId::new("Build", "info.built_contents");
pub const BUILD_REMOTE_CONTENTS: FieldId =
  FieldId::new("Build", "info.remote_contents");
pub const BUILD_REMOTE_ERROR: FieldId =
  FieldId::new("Build", "info.remote_error");

/// The pending view of a Resource Sync: the TOML of each resource and
/// Variable a run would create, update or delete (current and
/// proposed), which quotes their configs (environments, compose files,
/// dockerfiles, ...), and the pending error, which can quote the sync
/// files. Sealed per text, like the cached files: `data.data.proposed`
/// / `data.data.current` of each resource diff, `data.proposed` /
/// `data.current` of each Variable diff.
pub const RESOURCE_SYNC_RESOURCE_UPDATES: FieldId =
  FieldId::new("ResourceSync", "info.resource_updates");
pub const RESOURCE_SYNC_VARIABLE_UPDATES: FieldId =
  FieldId::new("ResourceSync", "info.variable_updates");
pub const RESOURCE_SYNC_PENDING_ERROR: FieldId =
  FieldId::new("ResourceSync", "info.pending_error");

/// The environments, secret args and file contents written in the
/// UI on resource configs, which are meant to hold secrets (the
/// environments and secret args) or can (a compose file, a sync
/// file, a dockerfile, an Action script). Unlike the config secrets,
/// they are returned to everyone who can read the resource: as they
/// are with Write on it, otherwise masked with the secrets Core knows
/// (the secret args withheld).
pub const DEPLOYMENT_ENVIRONMENT: FieldId =
  FieldId::new("Deployment", "config.environment");
pub const STACK_ENVIRONMENT: FieldId =
  FieldId::new("Stack", "config.environment");
pub const STACK_FILE_CONTENTS: FieldId =
  FieldId::new("Stack", "config.file_contents");
pub const REPO_ENVIRONMENT: FieldId =
  FieldId::new("Repo", "config.environment");
pub const BUILD_SECRET_ARGS: FieldId =
  FieldId::new("Build", "config.secret_args");
pub const BUILD_DOCKERFILE: FieldId =
  FieldId::new("Build", "config.dockerfile");
pub const RESOURCE_SYNC_FILE_CONTENTS: FieldId =
  FieldId::new("ResourceSync", "config.file_contents");
pub const ACTION_FILE_CONTENTS: FieldId =
  FieldId::new("Action", "config.file_contents");

/// The texts of an Update, which quote what the operation worked on:
/// the TOML of a resource before and after a config change, and each
/// log's command and output (eg. a create's config, the `docker run`
/// command line with the environment, a deploy's resolved compose
/// config, a written file). Core seals them together where it writes
/// an Update, in one envelope bound to the Update's id and stored at
/// `sealed` ([crate::encryption::updates]), and leaves their own
/// places empty; where it reads an Update back, it opens them into
/// their places.
///
/// Unlike the fields of the registries, they are not swept (the
/// collection grows without bound). Passes of their own go over them
/// in batches ([crate::encryption::updates]): a key rotation rewraps
/// the ones under the previous keys, so an Update never needs a key
/// which is discarded, and each start of Core seals the texts which
/// are stored in their own places in the background (the Updates
/// written before 2.4, a log pushed without sealing). Only an Update
/// tampered with, or sealed under a key which was lost, doesn't show
/// its texts.
pub const UPDATE_SEALED: FieldId = FieldId::new("Update", "sealed");

/// The places of the texts of an Update ([UPDATE_SEALED]), which they
/// were sealed in one by one by the development builds of 2.4, each
/// bound to its field (and the Update's id). Such a text reads through
/// its field, until the pass of a start seals it with the others.
pub const UPDATE_PREV_TOML: FieldId =
  FieldId::new("Update", "prev_toml");
pub const UPDATE_CURRENT_TOML: FieldId =
  FieldId::new("Update", "current_toml");
/// The log fields: `logs.<field>` of each log.
pub const UPDATE_LOG_COMMAND: FieldId =
  FieldId::new("Update", "logs.command");
pub const UPDATE_LOG_STDOUT: FieldId =
  FieldId::new("Update", "logs.stdout");
pub const UPDATE_LOG_STDERR: FieldId =
  FieldId::new("Update", "logs.stderr");

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn aad_and_display() {
    assert_eq!(
      USER_TOTP_SECRET.aad("65f0c0ffee"),
      "komodo:User.totp.secret:65f0c0ffee"
    );
    assert_eq!(
      VARIABLE_VALUE.aad("MY_VAR"),
      "komodo:Variable.value:MY_VAR"
    );
    assert_eq!(
      ALERTER_ENDPOINT_URL.to_string(),
      "Alerter.config.endpoint.params.url"
    );
    assert_eq!(
      TRUSTED_ISSUER_REVIEW_TOKEN.aad("aB3dE5fG7h"),
      "komodo:TrustedIssuer.issuer.keys.params.token:aB3dE5fG7h"
    );
  }
}
