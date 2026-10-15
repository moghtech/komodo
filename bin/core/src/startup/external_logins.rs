//! Migrates the users of Komodo < 2.4 to the external logins of
//! mogh auth v4, where users link to any number of login providers
//! by (provider id, external id).
//!
//! - `config: Oidc / Github / Google` users become `config: External`,
//!   with the login moved to `external_logins`.
//! - `linked_logins.{Oidc,Github,Google}` move to `external_logins`.
//!
//! The providers of the Core config use the reserved ids `oidc`,
//! `github`, and `google`, and the external ids didn't change
//! (OIDC subject, Github user id, Google subject), so existing
//! logins keep working.
//!
//! OIDC logins are only migrated when they were made with the
//! currently configured `oidc_provider`: another issuer may issue
//! the same subject to someone else. These already couldn't log in
//! before (the lookup matched the provider exactly), and are kept
//! in `legacy_logins`, retried on every startup in case the
//! provider is configured again.
//!
//! Runs on the raw documents, before anything reads users typed.

use std::collections::HashMap;

use anyhow::Context as _;
use database::{
  bson::{Bson, Document, doc, oid::ObjectId, to_bson},
  mungos::mongodb::Collection,
};
use futures_util::TryStreamExt as _;
use komodo_client::entities::{
  komodo_timestamp, user::UserExternalLogin,
};

use crate::{config::core_config, state::db_client};

const LEGACY_KINDS: [&str; 3] = ["Oidc", "Github", "Google"];

pub async fn migrate_v2_user_logins() -> anyhow::Result<()> {
  let users = db_client().db.collection::<Document>("User");
  let configured_oidc =
    normalize_issuer(&core_config().oidc.provider);

  let filter = doc! {
    "$or": [
      { "config.type": { "$in": LEGACY_KINDS.to_vec() } },
      { "linked_logins.Oidc": { "$exists": true } },
      { "linked_logins.Github": { "$exists": true } },
      { "linked_logins.Google": { "$exists": true } },
      { "legacy_logins": { "$exists": true } },
    ]
  };
  let docs: Vec<Document> = users
    .find(filter)
    .await
    .context("Failed to query database for users to migrate")?
    .try_collect()
    .await
    .context("Failed to query database for users to migrate")?;

  let mut migrated = 0;
  for doc in docs {
    if migrate_user(&users, doc, &configured_oidc).await? {
      migrated += 1;
    }
  }

  if migrated > 0 {
    info!(
      "Migrated the logins of {migrated} user(s) to external logins"
    );
    dedupe_external_logins(&users).await?;
  }

  drop_legacy_indexes(&users).await;

  Ok(())
}

enum Legacy {
  /// The login maps to a provider of the Core config.
  Mapped(UserExternalLogin),
  /// A legacy login which can't be safely mapped.
  Unmappable,
  /// Not a legacy external login.
  Other,
}

fn string_field(data: Option<&Document>, key: &str) -> String {
  match data.and_then(|data| data.get(key)) {
    Some(Bson::String(value)) => value.clone(),
    Some(Bson::Int32(value)) => value.to_string(),
    Some(Bson::Int64(value)) => value.to_string(),
    _ => String::new(),
  }
}

fn map_legacy(login: &Document, configured_oidc: &str) -> Legacy {
  let Ok(kind) = login.get_str("type") else {
    return Legacy::Other;
  };
  let data = login.get_document("data").ok();
  let link =
    |provider_id: &str, external_id: String, avatar: String| {
      Legacy::Mapped(UserExternalLogin {
        provider_id: provider_id.to_string(),
        external_id,
        avatar_url: (!avatar.is_empty()).then_some(avatar),
        user_groups: Vec::new(),
        admin: false,
        linked_at: komodo_timestamp(),
      })
    };
  match kind {
    "Github" => {
      let id = string_field(data, "github_id");
      if id.is_empty() {
        return Legacy::Unmappable;
      }
      link("github", id, string_field(data, "avatar"))
    }
    "Google" => {
      let id = string_field(data, "google_id");
      if id.is_empty() {
        return Legacy::Unmappable;
      }
      link("google", id, string_field(data, "avatar"))
    }
    "Oidc" => {
      let provider =
        normalize_issuer(&string_field(data, "provider"));
      let subject = string_field(data, "user_id");
      if configured_oidc.is_empty()
        || provider != configured_oidc
        || subject.is_empty()
      {
        return Legacy::Unmappable;
      }
      link("oidc", subject, String::new())
    }
    _ => Legacy::Other,
  }
}

/// Compares issuers loosely: case of scheme and host,
/// default ports, and trailing slashes don't matter.
fn normalize_issuer(issuer: &str) -> String {
  let issuer = issuer.trim();
  if issuer.is_empty() {
    return String::new();
  }
  match url::Url::parse(issuer) {
    Ok(url) => url.as_str().trim_end_matches('/').to_string(),
    Err(_) => issuer.trim_end_matches('/').to_string(),
  }
}

fn link_documents(logins: &Document) -> Vec<Document> {
  logins
    .get_array("external_logins")
    .map(|logins| {
      logins
        .iter()
        .filter_map(|login| login.as_document().cloned())
        .collect()
    })
    .unwrap_or_default()
}

fn has_provider(logins: &[Document], provider_id: &str) -> bool {
  logins
    .iter()
    .any(|login| login.get_str("provider_id") == Ok(provider_id))
}

async fn held_by_other_user(
  users: &Collection<Document>,
  user_id: ObjectId,
  login: &UserExternalLogin,
) -> anyhow::Result<bool> {
  let count = users
    .count_documents(doc! {
      "_id": { "$ne": user_id },
      "external_logins": {
        "$elemMatch": {
          "provider_id": &login.provider_id,
          "external_id": &login.external_id,
        }
      }
    })
    .await
    .context("Failed to query database for external login")?;
  Ok(count > 0)
}

/// Returns whether the user was changed.
async fn migrate_user(
  users: &Collection<Document>,
  doc: Document,
  configured_oidc: &str,
) -> anyhow::Result<bool> {
  let id = doc.get_object_id("_id").context("User without _id")?;
  let username = doc.get_str("username").unwrap_or_default();
  let config = doc.get_document("config").ok();
  let original_type = config
    .and_then(|config| config.get_str("type").ok())
    .unwrap_or_default()
    .to_string();
  let orphaned_primary = original_type == "External"
    && config
      .and_then(|config| config.get_document("data").ok())
      .and_then(|data| data.get_str("provider_id").ok())
      .unwrap_or_default()
      .is_empty();

  let mut logins = link_documents(&doc);
  let mut legacy = doc
    .get_document("legacy_logins")
    .cloned()
    .unwrap_or_default();
  let original_logins = logins.clone();
  let original_legacy = legacy.clone();
  let mut primary: Option<String> = None;

  let push = |logins: &mut Vec<Document>,
              login: &UserExternalLogin|
   -> anyhow::Result<()> {
    if !has_provider(logins, &login.provider_id) {
      logins.push(
        to_bson(login)?
          .as_document()
          .cloned()
          .context("External login is not a document")?,
      );
    }
    Ok(())
  };

  // The primary login.
  if let Some(config) = config {
    match map_legacy(config, configured_oidc) {
      Legacy::Mapped(login) => {
        primary = Some(login.provider_id.clone());
        push(&mut logins, &login)?;
      }
      Legacy::Unmappable => {
        warn!(
          "User '{username}' ({id}) | {original_type} login NOT migrated, as it was made with another provider than the configured one ({config:?}). Kept in 'legacy_logins'."
        );
        legacy.insert("config", config.clone());
        primary = Some(String::new());
      }
      Legacy::Other => {}
    }
  }

  // The linked logins.
  let linked = doc.get_document("linked_logins").ok();
  for kind in LEGACY_KINDS {
    let Some(login) =
      linked.and_then(|linked| linked.get_document(kind).ok())
    else {
      continue;
    };
    match map_legacy(login, configured_oidc) {
      Legacy::Mapped(login) => push(&mut logins, &login)?,
      Legacy::Unmappable => {
        warn!(
          "User '{username}' ({id}) | Linked {kind} login NOT migrated, as it was made with another provider than the configured one. Kept in 'legacy_logins'."
        );
        legacy.insert(format!("linked_logins_{kind}"), login.clone());
      }
      Legacy::Other => {}
    }
  }

  // Retry the logins kept earlier, eg. after
  // 'oidc_provider' was configured again.
  let keys = legacy.keys().cloned().collect::<Vec<_>>();
  for key in keys {
    // Duplicates were resolved to another user.
    if key.starts_with("dup_") {
      continue;
    }
    let Ok(login) = legacy.get_document(&key) else {
      continue;
    };
    let Legacy::Mapped(login) = map_legacy(login, configured_oidc)
    else {
      continue;
    };
    if has_provider(&logins, &login.provider_id)
      || held_by_other_user(users, id, &login).await?
    {
      continue;
    }
    push(&mut logins, &login)?;
    legacy.remove(&key);
    if key == "config"
      && (orphaned_primary || primary.as_deref() == Some(""))
    {
      primary = Some(login.provider_id.clone());
    }
    info!(
      "User '{username}' ({id}) | Migrated kept {} login",
      login.provider_id
    );
  }

  let has_linked_legacy = linked.is_some_and(|linked| {
    LEGACY_KINDS.iter().any(|kind| linked.contains_key(kind))
  });
  if primary.is_none()
    && logins == original_logins
    && legacy == original_legacy
    && !has_linked_legacy
  {
    return Ok(false);
  }

  let mut set = doc! {
    "external_logins": logins,
    "updated_at": komodo_timestamp(),
  };
  if let Some(primary) = primary {
    set.insert(
      "config",
      doc! { "type": "External", "data": { "provider_id": primary } },
    );
  }
  let mut unset = doc! {
    "linked_logins.Oidc": "",
    "linked_logins.Github": "",
    "linked_logins.Google": "",
  };
  if legacy.is_empty() {
    unset.insert("legacy_logins", "");
  } else {
    set.insert("legacy_logins", legacy);
  }
  users
    .update_one(
      doc! { "_id": id, "config.type": &original_type },
      doc! { "$set": set, "$unset": unset },
    )
    .await
    .with_context(|| {
      format!("Failed to migrate logins of user '{username}' ({id})")
    })?;
  Ok(true)
}

/// Every external login must belong to one user only.
/// A duplicate stays with the oldest user, the others
/// keep it in `legacy_logins`.
async fn dedupe_external_logins(
  users: &Collection<Document>,
) -> anyhow::Result<()> {
  let docs: Vec<Document> = users
    .find(doc! { "external_logins": { "$exists": true, "$ne": [] } })
    .sort(doc! { "_id": 1 })
    .await
    .context("Failed to query database for external logins")?
    .try_collect()
    .await
    .context("Failed to query database for external logins")?;
  let mut seen = HashMap::<(String, String), ObjectId>::new();
  for doc in docs {
    let Ok(id) = doc.get_object_id("_id") else {
      continue;
    };
    let username = doc.get_str("username").unwrap_or_default();
    let logins = link_documents(&doc);
    let mut keep = Vec::with_capacity(logins.len());
    let mut duplicates = Document::new();
    for login in logins {
      let key = (
        login.get_str("provider_id").unwrap_or_default().to_string(),
        login.get_str("external_id").unwrap_or_default().to_string(),
      );
      match seen.get(&key) {
        Some(owner) if *owner != id => {
          error!(
            "User '{username}' ({id}) | {} login {} is also linked to user {owner}, which keeps it. Kept in 'legacy_logins'.",
            key.0, key.1
          );
          duplicates.insert(format!("dup_{}", key.0), login);
        }
        _ => {
          seen.insert(key, id);
          keep.push(login);
        }
      }
    }
    if duplicates.is_empty() {
      continue;
    }
    let mut set = doc! { "external_logins": keep };
    for (key, login) in duplicates {
      set.insert(format!("legacy_logins.{key}"), login);
    }
    users
      .update_one(doc! { "_id": id }, doc! { "$set": set })
      .await
      .with_context(|| {
        format!(
          "Failed to remove duplicate logins of user '{username}' ({id})"
        )
      })?;
  }
  Ok(())
}

/// Best effort, the indexes on the removed v2 fields.
async fn drop_legacy_indexes(users: &Collection<Document>) {
  let Ok(names) = users.list_index_names().await else {
    return;
  };
  for name in ["config.data.google_id_1", "config.data.github_id_1"] {
    if names.iter().any(|existing| existing == name)
      && let Err(e) = users.drop_index(name).await
    {
      warn!("Failed to drop legacy user index {name} | {e:#}");
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn issuers_compare_loosely() {
    assert_eq!(
      normalize_issuer("https://Auth.Example.com:443/realms/x/"),
      normalize_issuer("https://auth.example.com/realms/x")
    );
    assert_ne!(
      normalize_issuer("https://auth.example.com/realms/x"),
      normalize_issuer("https://auth.example.com/realms/y")
    );
    assert_eq!(normalize_issuer("  "), "");
  }

  #[test]
  fn legacy_logins_map_to_reserved_providers() {
    let oidc = "https://auth.example.com/app";
    let github = doc! {
      "type": "Github",
      "data": { "github_id": 123_i64, "avatar": "https://a" }
    };
    let Legacy::Mapped(login) = map_legacy(&github, oidc) else {
      panic!("github login not mapped")
    };
    assert_eq!(login.provider_id, "github");
    assert_eq!(login.external_id, "123");
    assert_eq!(login.avatar_url.as_deref(), Some("https://a"));

    let own = doc! {
      "type": "Oidc",
      "data": { "provider": "https://auth.example.com/app/", "user_id": "sub-1" }
    };
    let Legacy::Mapped(login) =
      map_legacy(&own, &normalize_issuer(oidc))
    else {
      panic!("oidc login not mapped")
    };
    assert_eq!(login.provider_id, "oidc");
    assert_eq!(login.external_id, "sub-1");

    // Another issuer may issue the same subject to someone else.
    let foreign = doc! {
      "type": "Oidc",
      "data": { "provider": "https://other.example.com", "user_id": "sub-1" }
    };
    assert!(matches!(
      map_legacy(&foreign, &normalize_issuer(oidc)),
      Legacy::Unmappable
    ));
    // No OIDC configured.
    assert!(matches!(map_legacy(&own, ""), Legacy::Unmappable));

    let local = doc! { "type": "Local", "data": { "password": "x" } };
    assert!(matches!(map_legacy(&local, oidc), Legacy::Other));
  }
}
