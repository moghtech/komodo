//! The secrets embedded in resource configs (webhook secrets,
//! alerter endpoint urls, server / builder passkeys), which
//! are stored encrypted. Each resource type lists them with
//! [KomodoResource::config_secrets] /
//! [KomodoResource::partial_config_secrets].
//!
//! The secrets stay encrypted in every resource read from the
//! database. Code which needs the plaintext (webhook verification,
//! sending alerts, connecting to Periphery) decrypts the one value
//! it needs, and api responses are opened or redacted for the user.
//!
//! A redacted secret ([REDACTED]) sent back in a config means
//! "unchanged": updates restore the current value in its place,
//! and creates clear it.

use database::encryption::{FieldId, REDACTED};
use komodo_client::entities::{
  permission::PermissionLevel, resource::Resource, user::User,
};
use zeroize::Zeroizing;

use crate::{
  encryption, permission::get_user_permission_on_resource,
};

use super::KomodoResource;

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
/// them for everyone else.
pub async fn open_or_redact_for_user<T: KomodoResource>(
  resource: &mut Resource<T::Config, T::Info>,
  user: &User,
) -> anyhow::Result<()> {
  if T::config_secrets(&mut resource.config).is_empty() {
    return Ok(());
  }
  let open = user_can_open_secrets::<T>(user, &resource.id).await?;
  open_or_redact_config::<T>(
    &resource.id,
    &mut resource.config,
    open,
  );
  Ok(())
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

/// Replaces the non empty secrets with [REDACTED].
pub fn redact_config<T: KomodoResource>(config: &mut T::Config) {
  for (_, value) in T::config_secrets(config) {
    redact(value);
  }
}

/// Replaces the non empty secrets present
/// in a partial config with [REDACTED].
pub fn redact_partial_config<T: KomodoResource>(
  config: &mut T::PartialConfig,
) {
  for (_, value) in T::partial_config_secrets(config) {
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

/// Clears [REDACTED] secrets, which carry no value
/// for a new resource (eg. copied from a resource
/// the user can only read).
pub fn clear_redacted_partial<T: KomodoResource>(
  config: &mut T::PartialConfig,
) {
  for (_, value) in T::partial_config_secrets(config) {
    if value.as_str() == REDACTED {
      value.clear();
    }
  }
}

/// Replaces [REDACTED] secrets in a partial config with the
/// current value (from the config with its secrets opened),
/// so they are unchanged. Cleared when there is no current
/// value for the field (eg. the Builder type changes).
pub fn restore_redacted_partial<T: KomodoResource>(
  config: &mut T::PartialConfig,
  current_opened: &T::Config,
) {
  restore(
    T::partial_config_secrets(config),
    current_opened,
    T::config_secrets,
  )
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
  )
}

fn restore<C: Clone>(
  secrets: Vec<(FieldId, &mut String)>,
  current: &C,
  current_secrets: fn(&mut C) -> Vec<(FieldId, &mut String)>,
) {
  if !secrets.iter().any(|(_, value)| value.as_str() == REDACTED) {
    return;
  }
  let mut current = current.clone();
  let current = current_secrets(&mut current);
  for (field, value) in secrets {
    if value.as_str() != REDACTED {
      continue;
    }
    match current.iter().find(|(f, _)| *f == field) {
      Some((_, current)) => value.clone_from(current),
      None => value.clear(),
    }
  }
}

/// The names of the secrets in a partial config (eg. an update
/// diff) which differ from the current (opened) config.
pub fn changed_secrets<T: KomodoResource>(
  config: &mut T::PartialConfig,
  current_opened: &T::Config,
) -> Vec<&'static str> {
  let secrets = T::partial_config_secrets(config);
  if secrets.is_empty() {
    return Vec::new();
  }
  let mut current = current_opened.clone();
  let current = T::config_secrets(&mut current);
  secrets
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
      AwsBuilderConfig, Builder, BuilderConfig, PartialBuilderConfig,
      PartialUrlBuilderConfig, ServerBuilderConfig, UrlBuilderConfig,
    },
    deployment::{Deployment, DeploymentConfig},
    procedure::{PartialProcedureConfig, Procedure, ProcedureConfig},
    repo::{PartialRepoConfig, Repo, RepoConfig},
    server::{PartialServerConfig, Server, ServerConfig},
    stack::{PartialStackConfig, Stack, StackConfig},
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

  fn url_builder(passkey: &str) -> BuilderConfig {
    BuilderConfig::Url(UrlBuilderConfig {
      passkey: passkey.to_string(),
      ..Default::default()
    })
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
      fields_of::<Server>(ServerConfig::default()),
      fields_of::<Builder>(url_builder("")),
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
      Server::resource_type(),
      Builder::resource_type(),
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

    // Only Url builders have a passkey, none without secrets.
    assert!(
      fields_of::<Builder>(BuilderConfig::Aws(
        AwsBuilderConfig::default()
      ))
      .is_empty()
    );
    assert!(
      fields_of::<Builder>(BuilderConfig::Server(
        ServerBuilderConfig::default()
      ))
      .is_empty()
    );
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
    assert_eq!(
      partial_fields_of::<Server>(PartialServerConfig {
        passkey: Some(String::new()),
        ..Default::default()
      }),
      vec![encryption::SERVER_PASSKEY]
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
    assert!(
      partial_fields_of::<Builder>(PartialBuilderConfig::Url(
        Default::default()
      ))
      .is_empty()
    );
    assert_eq!(
      partial_fields_of::<Builder>(PartialBuilderConfig::Url(
        PartialUrlBuilderConfig {
          passkey: Some(String::new()),
          ..Default::default()
        }
      )),
      vec![encryption::BUILDER_PASSKEY]
    );
    assert!(
      partial_fields_of::<Builder>(PartialBuilderConfig::Aws(
        Default::default()
      ))
      .is_empty()
    );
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

    let mut partial = PartialServerConfig {
      passkey: Some(String::from("hunter2")),
      ..Default::default()
    };
    redact_partial_config::<Server>(&mut partial);
    assert_eq!(partial.passkey.as_deref(), Some(REDACTED));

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

    // Builder: no current passkey when the type changes.
    let current = BuilderConfig::Aws(Default::default());
    let mut config = url_builder(REDACTED);
    restore_redacted_config::<Builder>(&mut config, &current);
    assert_eq!(secrets_of::<Builder>(&config), vec![String::new()]);
    let current = url_builder("current");
    let mut config = url_builder(REDACTED);
    restore_redacted_config::<Builder>(&mut config, &current);
    assert_eq!(
      secrets_of::<Builder>(&config),
      vec![String::from("current")]
    );
  }

  #[test]
  fn changed_secrets_compares_against_current() {
    let current = ServerConfig {
      passkey: String::from("current"),
      ..Default::default()
    };
    let mut partial = PartialServerConfig {
      passkey: Some(String::from("current")),
      ..Default::default()
    };
    assert!(
      changed_secrets::<Server>(&mut partial, &current).is_empty()
    );
    let mut partial = PartialServerConfig {
      passkey: Some(String::from("new")),
      ..Default::default()
    };
    assert_eq!(
      changed_secrets::<Server>(&mut partial, &current),
      vec!["passkey"]
    );
    let mut partial = PartialServerConfig::default();
    assert!(
      changed_secrets::<Server>(&mut partial, &current).is_empty()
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
      // Sealing again is refused rather than double encrypting.
      assert!(seal_config::<T>(ID, &mut sealed.clone()).is_err());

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
    round_trip::<Server>(ServerConfig {
      passkey: secret.clone(),
      ..Default::default()
    });
    round_trip::<Builder>(url_builder(&secret));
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
    let mut config = ServerConfig {
      passkey: String::from("legacy"),
      ..Default::default()
    };
    open_config::<Server>(ID, &mut config);
    assert_eq!(config.passkey, "legacy");
  }
}
