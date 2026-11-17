//! The secrets embedded in resource configs (webhook secrets,
//! alerter endpoint urls), which are stored encrypted.
//! Each resource type lists them with
//! [KomodoResource::config_secrets] /
//! [KomodoResource::partial_config_secrets].
//!
//! The secrets stay encrypted in every resource read from the
//! database. Code which needs the plaintext (webhook verification,
//! sending alerts) decrypts the one value it needs, and api
//! responses are opened or redacted for the user.
//!
//! A redacted secret ([REDACTED]) sent back in a config means
//! "unchanged": updates restore the current value in its place,
//! and creates clear it. The same holds for the config contents
//! ([contents]: environments, files, a Build's secret args), which a
//! TOML export made without Write gives as [REDACTED] where they
//! hold a secret ([contents::redact_masked_config]).

use database::encryption::{FieldId, REDACTED};
use komodo_client::entities::{
  permission::PermissionLevel, resource::Resource, user::User,
};
use zeroize::Zeroizing;

use crate::{
  encryption, helpers::mask::SecretMasker,
  permission::get_user_permission_on_resource,
};

use super::{KomodoResource, contents};

/// Encrypts the secrets of a config before it is written.
pub fn seal_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) -> anyhow::Result<()> {
  seal_all(id, T::config_secrets(config))
}

/// Encrypts the secrets present in a partial
/// config before it is written.
pub fn seal_partial_config<T: KomodoResource>(
  id: &str,
  config: &mut T::PartialConfig,
) -> anyhow::Result<()> {
  seal_all(id, T::partial_config_secrets(config))
}

fn seal_all(
  id: &str,
  secrets: Vec<(FieldId, &mut String)>,
) -> anyhow::Result<()> {
  for (field, value) in secrets {
    let plaintext: Zeroizing<String> =
      Zeroizing::new(std::mem::take(value));
    *value = encryption::seal(&plaintext, field, id)?;
  }
  Ok(())
}

/// Decrypts the secrets of a config read from the database.
/// A secret which fails to decrypt is logged and left as
/// stored, so it still compares equal to itself: a diff or
/// redacted restore against it leaves the stored value
/// untouched, while a new value replaces it.
pub fn open_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
) {
  for (field, value) in T::config_secrets(config) {
    match encryption::open(value, field, id) {
      Ok(plaintext) => *value = plaintext.to_string(),
      Err(e) => {
        warn!(
          "{} {id} | Secret failed to decrypt, left encrypted | {e:#}",
          field.entity
        )
      }
    }
  }
}

/// Decrypts (`open`) or redacts the secrets of a config read
/// from the database, for an api response. A secret which
/// fails to decrypt is logged and redacted.
pub fn open_or_redact_config<T: KomodoResource>(
  id: &str,
  config: &mut T::Config,
  open: bool,
) {
  for (field, value) in T::config_secrets(config) {
    if !open {
      redact(value);
      continue;
    }
    match encryption::open(value, field, id) {
      Ok(plaintext) => *value = plaintext.to_string(),
      Err(e) => {
        warn!(
          "{} {id} | Secret failed to decrypt, redacted | {e:#}",
          field.entity
        );
        *value = REDACTED.to_string();
      }
    }
  }
}

/// Opens the secrets of a resource read from the database for
/// admins and users with write permissions on it, and redacts
/// them for everyone else, who also get the config contents masked
/// ([contents::config_contents_for_access]).
pub async fn open_or_redact_for_user<T: KomodoResource>(
  resource: &mut Resource<T::Config, T::Info>,
  user: &User,
) -> anyhow::Result<()> {
  let Some(open) =
    open_or_redact_secrets_for_user::<T>(resource, user).await?
  else {
    return Ok(());
  };
  contents::config_contents_for_access::<T>(
    &mut resource.config,
    open,
    &mut None,
  )
  .await
}

/// [open_or_redact_for_user] for a TOML export, which a Sync reads
/// back: without write permissions on the resource, a config content
/// holding a known secret is redacted as a whole rather than masked
/// ([contents::config_contents_for_export]), so everything the export
/// hides is a [REDACTED] the Sync leaves unchanged. The masker is
/// loaded on first use into `masker`, once for the export.
pub async fn open_or_redact_for_export<T: KomodoResource>(
  resource: &mut Resource<T::Config, T::Info>,
  user: &User,
  masker: &mut Option<SecretMasker>,
) -> anyhow::Result<()> {
  let Some(open) =
    open_or_redact_secrets_for_user::<T>(resource, user).await?
  else {
    return Ok(());
  };
  contents::config_contents_for_export::<T>(
    &mut resource.config,
    open,
    masker,
  )
  .await
}

/// Opens or redacts the secrets of the resource for the user
/// ([open_or_redact_config]). Returns whether the user sees them in
/// plaintext ([user_can_open_secrets]), which decides the config
/// contents too, or `None` for a config with neither secrets nor
/// config contents (no permission to look up).
async fn open_or_redact_secrets_for_user<T: KomodoResource>(
  resource: &mut Resource<T::Config, T::Info>,
  user: &User,
) -> anyhow::Result<Option<bool>> {
  if T::config_secrets(&mut resource.config).is_empty()
    && T::config_contents(&mut resource.config)
      .iter()
      .all(|(_, value)| value.is_empty())
  {
    return Ok(None);
  }
  let open = user_can_open_secrets::<T>(user, &resource.id).await?;
  open_or_redact_config::<T>(
    &resource.id,
    &mut resource.config,
    open,
  );
  Ok(Some(open))
}

/// Whether the user sees the secrets of the resource in plaintext:
/// admins and users with write permissions on it.
pub async fn user_can_open_secrets<T: KomodoResource>(
  user: &User,
  id: &str,
) -> anyhow::Result<bool> {
  Ok(
    user.admin
      || get_user_permission_on_resource::<T>(user, id).await?.level
        >= PermissionLevel::Write,
  )
}

/// For full resource lists: opens the secrets for admins,
/// and redacts them for everyone else (without looking up
/// the permissions on each resource).
pub fn open_or_redact_list<T: KomodoResource>(
  resources: &mut [Resource<T::Config, T::Info>],
  user: &User,
) {
  for resource in resources {
    open_or_redact_config::<T>(
      &resource.id,
      &mut resource.config,
      user.admin,
    );
  }
}

/// Replaces the non empty secrets with [REDACTED], and the
/// [contents::WITHHELD_CONTENTS] (a Build's secret args), which are redacted
/// like a secret wherever a config is quoted (the Update tomls and
/// logs, a Sync's pending view).
pub fn redact_config<T: KomodoResource>(config: &mut T::Config) {
  for (_, value) in T::config_secrets(config) {
    redact(value);
  }
  for (_, value) in contents::withheld_contents::<T>(config) {
    redact(value);
  }
}

/// Replaces the non empty secrets (and [contents::WITHHELD_CONTENTS]) present
/// in a partial config with [REDACTED].
pub fn redact_partial_config<T: KomodoResource>(
  config: &mut T::PartialConfig,
) {
  for (_, value) in T::partial_config_secrets(config) {
    redact(value);
  }
  for (_, value) in contents::partial_withheld_contents::<T>(config) {
    redact(value);
  }
}

fn redact(value: &mut String) {
  if !value.is_empty() {
    *value = REDACTED.to_string();
  }
}

/// The partial config as JSON with its secrets redacted,
/// eg. for tracing fields.
pub fn redacted_partial_json<T: KomodoResource>(
  config: &T::PartialConfig,
) -> String {
  let mut config = config.clone();
  redact_partial_config::<T>(&mut config);
  serde_json::to_string(&config).unwrap_or_default()
}

/// Clears [REDACTED] secrets and config contents (a Build's secret
/// args as a copy gives them, an environment or file as a TOML
/// export does, see [contents::redact_masked_config]), which carry
/// no value for a new resource (eg. copied or exported from a
/// resource the user can only read).
pub fn clear_redacted_partial<T: KomodoResource>(
  config: &mut T::PartialConfig,
) {
  for (_, value) in T::partial_config_secrets(config) {
    if value.as_str() == REDACTED {
      value.clear();
    }
  }
  for (_, value) in T::partial_config_contents(config) {
    if is_redacted_content(value) {
      value.clear();
    }
  }
}

/// Replaces [REDACTED] secrets and config contents in a partial
/// config with the current value (from the config with its secrets
/// opened), so they are unchanged. Cleared when there is no current
/// value for the field (eg. the Builder type changes).
///
/// Only a field which is the placeholder and nothing else is
/// restored ([is_redacted_content]): the placeholder inside a text
/// (eg. a Sync file as a user without Write on the Sync sees it,
/// [crate::sync::mask]) is text, as is a line of `#` in a script.
pub fn restore_redacted_partial<T: KomodoResource>(
  config: &mut T::PartialConfig,
  current_opened: &T::Config,
) {
  restore(
    T::partial_config_secrets(config),
    current_opened,
    T::config_secrets,
    is_redacted,
  );
  restore(
    T::partial_config_contents(config),
    current_opened,
    T::config_contents,
    is_redacted_content,
  );
}

/// [restore_redacted_partial] for a full config.
pub fn restore_redacted_config<T: KomodoResource>(
  config: &mut T::Config,
  current_opened: &T::Config,
) {
  restore(
    T::config_secrets(config),
    current_opened,
    T::config_secrets,
    is_redacted,
  );
  restore(
    T::config_contents(config),
    current_opened,
    T::config_contents,
    is_redacted_content,
  );
}

fn is_redacted(secret: &str) -> bool {
  secret == REDACTED
}

/// Whether a config content is the [REDACTED] placeholder: alone in
/// the field, but for the whitespace around it. An environment, a
/// Build's secret args and a file are read ending with a line break
/// (`env_vars_deserializer`, `file_contents_deserializer`), so the
/// placeholder of a sync file or a request arrives as
/// `##############\n`.
fn is_redacted_content(content: &str) -> bool {
  content.trim() == REDACTED
}

fn restore<C: Clone>(
  secrets: Vec<(FieldId, &mut String)>,
  current: &C,
  current_secrets: fn(&mut C) -> Vec<(FieldId, &mut String)>,
  is_redacted: fn(&str) -> bool,
) {
  if !secrets.iter().any(|(_, value)| is_redacted(value)) {
    return;
  }
  let mut current = current.clone();
  let current = current_secrets(&mut current);
  // A field can be listed more than once (eg. the contents of each of
  // a Stack's config files): each is restored from the current value
  // at the same position among those of its field.
  let mut seen = Vec::new();
  for (field, value) in secrets {
    let position = seen.iter().filter(|f| **f == field).count();
    seen.push(field);
    if !is_redacted(value) {
      continue;
    }
    match current.iter().filter(|(f, _)| *f == field).nth(position) {
      Some((_, current)) => value.clone_from(current),
      None => value.clear(),
    }
  }
}

/// The names of the secrets (and [contents::WITHHELD_CONTENTS]) in a partial
/// config (eg. an update diff) which differ from the current (opened)
/// config: the redacted tomls don't show their changes.
pub fn changed_secrets<T: KomodoResource>(
  config: &mut T::PartialConfig,
  current_opened: &T::Config,
) -> Vec<&'static str> {
  let mut names = changed(
    T::partial_config_secrets(config),
    current_opened,
    T::config_secrets,
  );
  names.extend(changed(
    contents::partial_withheld_contents::<T>(config),
    current_opened,
    contents::withheld_contents::<T>,
  ));
  names
}

fn changed<C: Clone>(
  values: Vec<(FieldId, &mut String)>,
  current: &C,
  current_values: fn(&mut C) -> Vec<(FieldId, &mut String)>,
) -> Vec<&'static str> {
  if values.is_empty() {
    return Vec::new();
  }
  let mut current = current.clone();
  let current = current_values(&mut current);
  values
    .into_iter()
    .filter(|(field, value)| {
      current
        .iter()
        .find(|(f, _)| f == field)
        .map(|(_, current)| current.as_str() != value.as_str())
        .unwrap_or(!value.is_empty())
    })
    .map(|(field, _)| secret_name(field))
    .collect()
}

/// The field path within the config, eg. `webhook_secret`.
pub fn secret_name(field: FieldId) -> &'static str {
  field.path.strip_prefix("config.").unwrap_or(field.path)
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::{
    action::{Action, ActionConfig, PartialActionConfig},
    alerter::{
      Alerter, AlerterConfig, AlerterEndpoint, CustomAlerterEndpoint,
      DiscordAlerterEndpoint, NtfyAlerterEndpoint,
      PartialAlerterConfig, PushoverAlerterEndpoint,
      SlackAlerterEndpoint,
    },
    build::{Build, BuildConfig, PartialBuildConfig},
    builder::{
      AwsBuilderConfig, Builder, BuilderConfig, ServerBuilderConfig,
      UrlBuilderConfig,
    },
    deployment::{Deployment, DeploymentConfig},
    procedure::{PartialProcedureConfig, Procedure, ProcedureConfig},
    repo::{PartialRepoConfig, Repo, RepoConfig},
    server::{Server, ServerConfig},
    stack::{
      PartialStackConfig, Stack, StackConfig, StackFileDependency,
    },
    swarm::{Swarm, SwarmConfig},
    sync::{
      PartialResourceSyncConfig, ResourceSync, ResourceSyncConfig,
    },
  };

  use super::*;

  const ID: &str = "65f0c0ffee65f0c0ffee65f0";

  fn fields_of<T: KomodoResource>(
    mut config: T::Config,
  ) -> Vec<FieldId> {
    T::config_secrets(&mut config)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn partial_fields_of<T: KomodoResource>(
    mut config: T::PartialConfig,
  ) -> Vec<FieldId> {
    T::partial_config_secrets(&mut config)
      .into_iter()
      .map(|(field, _)| field)
      .collect()
  }

  fn secrets_of<T: KomodoResource>(
    config: &T::Config,
  ) -> Vec<String> {
    let mut config = config.clone();
    T::config_secrets(&mut config)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn partial_secrets_of<T: KomodoResource>(
    config: &T::PartialConfig,
  ) -> Vec<String> {
    let mut config = config.clone();
    T::partial_config_secrets(&mut config)
      .into_iter()
      .map(|(_, value)| value.clone())
      .collect()
  }

  fn alerter_endpoints(url: &str) -> Vec<AlerterEndpoint> {
    let url = url.to_string();
    vec![
      AlerterEndpoint::Custom(CustomAlerterEndpoint {
        url: url.clone(),
      }),
      AlerterEndpoint::Slack(SlackAlerterEndpoint {
        url: url.clone(),
      }),
      AlerterEndpoint::Discord(DiscordAlerterEndpoint {
        url: url.clone(),
      }),
      AlerterEndpoint::Ntfy(NtfyAlerterEndpoint {
        url: url.clone(),
        email: Some(String::from("me@example.com")),
      }),
      AlerterEndpoint::Pushover(PushoverAlerterEndpoint { url }),
    ]
  }

  /// Every accessor names exactly the fields the startup sweep
  /// encrypts, so values written and swept agree.
  #[test]
  fn accessor_fields_match_the_sweep_registry() {
    let mut accessed = vec![
      fields_of::<Build>(BuildConfig::default()),
      fields_of::<Repo>(RepoConfig::default()),
      fields_of::<Stack>(StackConfig::default()),
      fields_of::<ResourceSync>(ResourceSyncConfig::default()),
      fields_of::<Action>(ActionConfig::default()),
      fields_of::<Procedure>(ProcedureConfig::default()),
    ];
    for endpoint in alerter_endpoints("") {
      let fields = fields_of::<Alerter>(AlerterConfig {
        endpoint,
        ..Default::default()
      });
      assert_eq!(fields, vec![encryption::ALERTER_ENDPOINT_URL]);
    }
    accessed.push(fields_of::<Alerter>(AlerterConfig::default()));

    // Each resource type names its own entity.
    let entities = [
      Build::resource_type(),
      Repo::resource_type(),
      Stack::resource_type(),
      ResourceSync::resource_type(),
      Action::resource_type(),
      Procedure::resource_type(),
      Alerter::resource_type(),
    ];
    for (fields, entity) in accessed.iter().zip(entities) {
      assert_eq!(fields.len(), 1, "{entity}");
      assert_eq!(fields[0].entity, entity.as_ref());
    }

    let mut accessed =
      accessed.into_iter().flatten().collect::<Vec<_>>();
    let mut registry = database::encryption::resource_registry()
      .into_iter()
      .map(|field| field.field)
      .collect::<Vec<_>>();
    let key = |f: &FieldId| (f.entity, f.path);
    accessed.sort_by_key(key);
    registry.sort_by_key(key);
    assert_eq!(accessed, registry);

    // The other resource types have no config secrets.
    assert!(fields_of::<Server>(ServerConfig::default()).is_empty());
    for config in [
      BuilderConfig::Url(UrlBuilderConfig::default()),
      BuilderConfig::Aws(AwsBuilderConfig::default()),
      BuilderConfig::Server(ServerBuilderConfig::default()),
    ] {
      assert!(fields_of::<Builder>(config).is_empty());
    }
    assert!(
      fields_of::<Deployment>(DeploymentConfig::default()).is_empty()
    );
    assert!(fields_of::<Swarm>(SwarmConfig::default()).is_empty());
  }

  #[test]
  fn partial_accessors_only_yield_present_secrets() {
    assert!(
      partial_fields_of::<Build>(PartialBuildConfig::default())
        .is_empty()
    );
    assert_eq!(
      partial_fields_of::<Build>(PartialBuildConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::BUILD_WEBHOOK_SECRET]
    );
    assert_eq!(
      partial_fields_of::<Repo>(PartialRepoConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::REPO_WEBHOOK_SECRET]
    );
    assert_eq!(
      partial_fields_of::<Stack>(PartialStackConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::STACK_WEBHOOK_SECRET]
    );
    assert_eq!(
      partial_fields_of::<ResourceSync>(PartialResourceSyncConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::RESOURCE_SYNC_WEBHOOK_SECRET]
    );
    assert_eq!(
      partial_fields_of::<Action>(PartialActionConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::ACTION_WEBHOOK_SECRET]
    );
    assert_eq!(
      partial_fields_of::<Procedure>(PartialProcedureConfig {
        webhook_secret: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::PROCEDURE_WEBHOOK_SECRET]
    );
    assert!(
      partial_fields_of::<Alerter>(PartialAlerterConfig::default())
        .is_empty()
    );
    for endpoint in alerter_endpoints("") {
      assert_eq!(
        partial_fields_of::<Alerter>(PartialAlerterConfig {
          endpoint: Some(endpoint),
          ..Default::default()
        }),
        vec![encryption::ALERTER_ENDPOINT_URL]
      );
    }
  }

  #[test]
  fn redact_leaves_empty_secrets_empty() {
    let mut config = BuildConfig {
      webhook_secret: String::from("hunter2"),
      ..Default::default()
    };
    redact_config::<Build>(&mut config);
    assert_eq!(config.webhook_secret, REDACTED);

    let mut config = BuildConfig::default();
    redact_config::<Build>(&mut config);
    assert_eq!(config.webhook_secret, "");

    let mut partial = PartialRepoConfig {
      webhook_secret: Some(String::from("hunter2")),
      ..Default::default()
    };
    redact_partial_config::<Repo>(&mut partial);
    assert_eq!(partial.webhook_secret.as_deref(), Some(REDACTED));

    for endpoint in alerter_endpoints("https://hooks.example.com/abc")
    {
      let mut partial = PartialAlerterConfig {
        endpoint: Some(endpoint),
        ..Default::default()
      };
      redact_partial_config::<Alerter>(&mut partial);
      assert_eq!(
        partial_secrets_of::<Alerter>(&partial),
        vec![REDACTED.to_string()]
      );
      // The ntfy email is not a secret.
      if let Some(AlerterEndpoint::Ntfy(ntfy)) = &partial.endpoint {
        assert_eq!(ntfy.email.as_deref(), Some("me@example.com"));
      }
    }

    let json = redacted_partial_json::<Stack>(&PartialStackConfig {
      webhook_secret: Some(String::from("hunter2")),
      ..Default::default()
    });
    assert!(!json.contains("hunter2"), "{json}");
    assert!(json.contains(REDACTED), "{json}");
  }

  #[test]
  fn clear_redacted_only_clears_placeholders() {
    let mut partial = PartialRepoConfig {
      webhook_secret: Some(REDACTED.to_string()),
      ..Default::default()
    };
    clear_redacted_partial::<Repo>(&mut partial);
    assert_eq!(partial.webhook_secret.as_deref(), Some(""));

    let mut partial = PartialRepoConfig {
      webhook_secret: Some(String::from("new")),
      ..Default::default()
    };
    clear_redacted_partial::<Repo>(&mut partial);
    assert_eq!(partial.webhook_secret.as_deref(), Some("new"));
  }

  #[test]
  fn restore_redacted_takes_the_current_value() {
    let current = ActionConfig {
      webhook_secret: String::from("current"),
      ..Default::default()
    };

    let mut partial = PartialActionConfig {
      webhook_secret: Some(REDACTED.to_string()),
      ..Default::default()
    };
    restore_redacted_partial::<Action>(&mut partial, &current);
    assert_eq!(partial.webhook_secret.as_deref(), Some("current"));

    let mut partial = PartialActionConfig {
      webhook_secret: Some(String::from("new")),
      ..Default::default()
    };
    restore_redacted_partial::<Action>(&mut partial, &current);
    assert_eq!(partial.webhook_secret.as_deref(), Some("new"));

    let mut config = ActionConfig {
      webhook_secret: REDACTED.to_string(),
      ..Default::default()
    };
    restore_redacted_config::<Action>(&mut config, &current);
    assert_eq!(config.webhook_secret, "current");

    // Alerter: the url of whichever endpoint type.
    let current = AlerterConfig {
      endpoint: alerter_endpoints("https://current")[1].clone(),
      ..Default::default()
    };
    let mut partial = PartialAlerterConfig {
      endpoint: Some(alerter_endpoints(REDACTED)[1].clone()),
      ..Default::default()
    };
    restore_redacted_partial::<Alerter>(&mut partial, &current);
    assert_eq!(
      partial_secrets_of::<Alerter>(&partial),
      vec![String::from("https://current")]
    );
  }

  #[test]
  fn changed_secrets_compares_against_current() {
    let current = RepoConfig {
      webhook_secret: String::from("current"),
      ..Default::default()
    };
    let mut partial = PartialRepoConfig {
      webhook_secret: Some(String::from("current")),
      ..Default::default()
    };
    assert!(
      changed_secrets::<Repo>(&mut partial, &current).is_empty()
    );
    let mut partial = PartialRepoConfig {
      webhook_secret: Some(String::from("new")),
      ..Default::default()
    };
    assert_eq!(
      changed_secrets::<Repo>(&mut partial, &current),
      vec!["webhook_secret"]
    );
    let mut partial = PartialRepoConfig::default();
    assert!(
      changed_secrets::<Repo>(&mut partial, &current).is_empty()
    );

    // An alerter endpoint diff from another field (the ntfy email).
    let current = AlerterConfig {
      endpoint: alerter_endpoints("https://ntfy")[3].clone(),
      ..Default::default()
    };
    let mut partial = PartialAlerterConfig {
      endpoint: Some(AlerterEndpoint::Ntfy(NtfyAlerterEndpoint {
        url: String::from("https://ntfy"),
        email: None,
      })),
      ..Default::default()
    };
    assert!(
      changed_secrets::<Alerter>(&mut partial, &current).is_empty()
    );
    assert_eq!(
      secret_name(encryption::ALERTER_ENDPOINT_URL),
      "endpoint.params.url"
    );
  }

  /// D-K3: a Build's secret args are redacted like a secret wherever
  /// a config is quoted (the Update tomls and logs, a Sync's pending
  /// view), a redacted value sent back keeps the current one (an
  /// update, a sync), is cleared on a create (a copy), and a change is
  /// named in the update ("Secrets updated").
  #[test]
  fn secret_args_are_redacted_like_secrets() {
    let config = || BuildConfig {
      webhook_secret: String::from("hook"),
      secret_args: String::from("TOKEN=hunter2"),
      dockerfile: String::from("FROM alpine"),
      build_args: String::from("VERSION=1"),
      ..Default::default()
    };
    let mut redacted = config();
    redact_config::<Build>(&mut redacted);
    assert_eq!(redacted.webhook_secret, REDACTED);
    assert_eq!(redacted.secret_args, REDACTED);
    // The other contents are masked when read, not redacted.
    assert_eq!(redacted.dockerfile, "FROM alpine");
    assert_eq!(redacted.build_args, "VERSION=1");
    let mut empty = BuildConfig::default();
    redact_config::<Build>(&mut empty);
    assert_eq!(empty.secret_args, "");

    let mut partial: PartialBuildConfig = config().into();
    redact_partial_config::<Build>(&mut partial);
    assert_eq!(partial.secret_args.as_deref(), Some(REDACTED));
    let json = redacted_partial_json::<Build>(
      &PartialBuildConfig::from(config()),
    );
    assert!(!json.contains("hunter2"), "{json}");

    // Sent back redacted: the current value.
    let current = config();
    let mut partial = PartialBuildConfig {
      secret_args: Some(REDACTED.to_string()),
      ..Default::default()
    };
    restore_redacted_partial::<Build>(&mut partial, &current);
    assert_eq!(partial.secret_args.as_deref(), Some("TOKEN=hunter2"));
    let mut full = redacted.clone();
    restore_redacted_config::<Build>(&mut full, &current);
    assert_eq!(full.secret_args, "TOKEN=hunter2");
    assert_eq!(full.webhook_secret, "hook");

    // A copy: cleared.
    let mut partial: PartialBuildConfig = redacted.into();
    clear_redacted_partial::<Build>(&mut partial);
    assert_eq!(partial.secret_args.as_deref(), Some(""));
    assert_eq!(partial.webhook_secret.as_deref(), Some(""));

    // Changed: named, never shown.
    let mut partial = PartialBuildConfig {
      secret_args: Some(String::from("TOKEN=new")),
      ..Default::default()
    };
    assert_eq!(
      changed_secrets::<Build>(&mut partial, &current),
      vec!["secret_args"]
    );
    let mut partial = PartialBuildConfig {
      secret_args: Some(String::from("TOKEN=hunter2")),
      webhook_secret: Some(String::from("new")),
      ..Default::default()
    };
    assert_eq!(
      changed_secrets::<Build>(&mut partial, &current),
      vec!["webhook_secret"]
    );
  }

  /// K-B-5: a config content sent back as the placeholder (a TOML
  /// export made without Write gives an environment or a file holding
  /// a known secret so, and a Build's secret args always) keeps the
  /// current one in an update and a Sync, and is cleared in a create,
  /// for every content of every resource type. Also as the requests
  /// and sync files are read: ending with a line break. The
  /// placeholder inside a text is text, kept as written.
  #[test]
  fn redacted_contents_keep_the_current_value() {
    fn contents_of<T: KomodoResource>(
      config: &T::Config,
    ) -> Vec<String> {
      let mut config = config.clone();
      T::config_contents(&mut config)
        .into_iter()
        .map(|(_, value)| value.clone())
        .collect()
    }
    fn partial_contents_of<T: KomodoResource>(
      config: &T::PartialConfig,
    ) -> Vec<String> {
      let mut config = config.clone();
      T::partial_config_contents(&mut config)
        .into_iter()
        .map(|(_, value)| value.clone())
        .collect()
    }
    fn with_contents<T: KomodoResource>(
      text: impl Fn(FieldId) -> String,
    ) -> T::Config {
      let mut config = T::Config::default();
      for (field, value) in T::config_contents(&mut config) {
        *value = text(field);
      }
      config
    }

    fn check<T: KomodoResource>(fields: usize) {
      let current = with_contents::<T>(|field| {
        format!("current {}\n", field.path)
      });
      let currents = contents_of::<T>(&current);
      assert_eq!(currents.len(), fields);

      for placeholder in [
        REDACTED.to_string(),
        format!("{REDACTED}\n"),
        format!("  {REDACTED}\r\n"),
      ] {
        let redacted = with_contents::<T>(|_| placeholder.clone());

        // A Sync (the full config).
        let mut full = redacted.clone();
        restore_redacted_config::<T>(&mut full, &current);
        assert_eq!(contents_of::<T>(&full), currents);

        // An update.
        let mut partial: T::PartialConfig = redacted.clone().into();
        restore_redacted_partial::<T>(&mut partial, &current);
        assert_eq!(partial_contents_of::<T>(&partial), currents);

        // A create.
        let mut partial: T::PartialConfig = redacted.into();
        clear_redacted_partial::<T>(&mut partial);
        let cleared = partial_contents_of::<T>(&partial);
        assert_eq!(cleared.len(), fields);
        assert!(cleared.iter().all(String::is_empty));
      }

      // Nothing current to keep: cleared.
      let mut full = with_contents::<T>(|_| REDACTED.to_string());
      restore_redacted_config::<T>(&mut full, &T::Config::default());
      assert!(contents_of::<T>(&full).iter().all(String::is_empty));

      // Inside a text, or a longer run of `#`: kept as written.
      for text in [
        format!("KEY={REDACTED}\n"),
        format!("{REDACTED}##\n"),
        format!("{REDACTED}\n{REDACTED}\n"),
        String::from("new\n"),
      ] {
        let written = with_contents::<T>(|_| text.clone());
        let mut full = written.clone();
        restore_redacted_config::<T>(&mut full, &current);
        assert_eq!(
          contents_of::<T>(&full),
          contents_of::<T>(&written)
        );
        let mut partial: T::PartialConfig = written.clone().into();
        restore_redacted_partial::<T>(&mut partial, &current);
        assert_eq!(
          partial_contents_of::<T>(&partial),
          contents_of::<T>(&written)
        );
        let mut partial: T::PartialConfig = written.clone().into();
        clear_redacted_partial::<T>(&mut partial);
        assert_eq!(
          partial_contents_of::<T>(&partial),
          contents_of::<T>(&written)
        );
      }
    }

    check::<Deployment>(1);
    check::<Stack>(2);
    check::<Repo>(1);
    check::<Build>(2);
    check::<ResourceSync>(1);
    check::<Action>(1);

    // A secret is the placeholder exactly: a webhook secret is
    // read as it is written.
    let current = StackConfig {
      webhook_secret: String::from("hook"),
      ..Default::default()
    };
    let mut config = StackConfig {
      webhook_secret: format!("{REDACTED}\n"),
      ..Default::default()
    };
    restore_redacted_config::<Stack>(&mut config, &current);
    assert_eq!(config.webhook_secret, format!("{REDACTED}\n"));

    // Each of a Stack's config files gets its own contents back.
    let file = |path: &str, contents: &str| StackFileDependency {
      contents: contents.to_string(),
      ..StackFileDependency::full_redeploy(path.to_string())
    };
    let current = StackConfig {
      config_files: vec![file("a", "one"), file("b", "two")],
      ..Default::default()
    };
    let mut config = StackConfig {
      config_files: vec![file("a", REDACTED), file("b", REDACTED)],
      ..Default::default()
    };
    restore_redacted_config::<Stack>(&mut config, &current);
    assert_eq!(config.config_files, current.config_files);
  }

  #[test]
  fn seal_open_round_trip_per_resource_type() {
    encryption::init_test_keys();

    fn round_trip<T: KomodoResource>(config: T::Config) {
      let plain = secrets_of::<T>(&config);
      assert!(plain.iter().all(|value| !value.is_empty()));

      let mut sealed = config.clone();
      seal_config::<T>(ID, &mut sealed).unwrap();
      for value in secrets_of::<T>(&sealed) {
        assert!(database::encryption::is_sealed(&value), "{value}");
      }
      // Sealing again is refused rather than double encrypting, as
      // a bad request (400): the value came in a create / update.
      let e = seal_config::<T>(ID, &mut sealed.clone()).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::BAD_REQUEST
      );
      let mut resent: T::PartialConfig = sealed.clone().into();
      let e = seal_partial_config::<T>(ID, &mut resent).unwrap_err();
      assert_eq!(
        crate::helpers::status::marked_status(e.into()).status,
        mogh_error::StatusCode::BAD_REQUEST
      );

      let mut opened = sealed.clone();
      open_config::<T>(ID, &mut opened);
      assert_eq!(secrets_of::<T>(&opened), plain);

      // Bound to the resource id: fails to open, left as stored.
      let other = "65f0c0ffee65f0c0ffee65f1";
      let mut kept = sealed.clone();
      open_config::<T>(other, &mut kept);
      assert_eq!(secrets_of::<T>(&kept), secrets_of::<T>(&sealed));
      let mut redacted = sealed.clone();
      open_or_redact_config::<T>(other, &mut redacted, true);
      assert!(
        secrets_of::<T>(&redacted).iter().all(|v| v == REDACTED)
      );
      let mut redacted = sealed.clone();
      open_or_redact_config::<T>(ID, &mut redacted, false);
      assert!(
        secrets_of::<T>(&redacted).iter().all(|v| v == REDACTED)
      );
      let mut opened = sealed.clone();
      open_or_redact_config::<T>(ID, &mut opened, true);
      assert_eq!(secrets_of::<T>(&opened), plain);

      // Partial configs seal the same way.
      let mut partial: T::PartialConfig = config.clone().into();
      seal_partial_config::<T>(ID, &mut partial).unwrap();
      let mut from_partial: T::Config = partial.into();
      for value in secrets_of::<T>(&from_partial) {
        assert!(database::encryption::is_sealed(&value), "{value}");
      }
      open_config::<T>(ID, &mut from_partial);
      assert_eq!(secrets_of::<T>(&from_partial), plain);
    }

    let secret = String::from("hunter2");
    round_trip::<Build>(BuildConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    round_trip::<Repo>(RepoConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    round_trip::<Stack>(StackConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    round_trip::<ResourceSync>(ResourceSyncConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    round_trip::<Action>(ActionConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    round_trip::<Procedure>(ProcedureConfig {
      webhook_secret: secret.clone(),
      ..Default::default()
    });
    for endpoint in alerter_endpoints("https://hooks.example.com/x") {
      round_trip::<Alerter>(AlerterConfig {
        endpoint,
        ..Default::default()
      });
    }

    // Empty secrets stay empty.
    let mut config = BuildConfig::default();
    seal_config::<Build>(ID, &mut config).unwrap();
    assert_eq!(config.webhook_secret, "");

    // Legacy plaintext passes through open.
    let mut config = RepoConfig {
      webhook_secret: String::from("legacy"),
      ..Default::default()
    };
    open_config::<Repo>(ID, &mut config);
    assert_eq!(config.webhook_secret, "legacy");
  }
}
