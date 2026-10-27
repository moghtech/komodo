//! The credentials a user owns, api keys and signing keys, updated
//! in place: renamed, disabled and enabled again, or held to other
//! source ips ([UpdateApiKey] / [UpdateSigningKey]). A key is
//! managed by its owner, and by an admin when the owner is a service
//! user (the service user requests create and delete them the same
//! way): any other key is refused, whether it exists or not.
//!
//! Enabling a key again, or letting a network into its whitelist the
//! stored one does not, widens what the credential lets in: from a
//! login session it needs a login within the reauthentication window
//! ([require_recent_login]), as minting a key does (D16). Narrowing
//! (disabling, a stricter whitelist) and renaming never ask, and the
//! credentials without a login (api keys, signing keys) pass: what an
//! automation credential may do is unchanged.

use anyhow::{Context as _, anyhow};
use database::{
  bson::{Document, doc},
  mungos::{by_id::find_one_by_id, mongodb::options::ReturnDocument},
};
use komodo_client::{
  api::write::{
    UpdateApiKey, UpdateApiKeyResponse, UpdateSigningKey,
    UpdateSigningKeyResponse,
  },
  entities::{
    komodo_timestamp,
    user::{User, UserConfig},
  },
};
use mogh_auth_server::{
  AuthImpl as _, middleware::require_recent_login,
  validations::normalize_cidr_whitelist,
};
use mogh_error::{AddStatusCodeError as _, StatusCode};
use mogh_resolver::Resolve;

use crate::{
  auth::{KomodoAuthImpl, api_key::whitelist_description},
  helpers::status::NotFoundContext as _,
  state::db_client,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for UpdateApiKey {
  #[instrument(
    "UpdateApiKey",
    skip_all,
    fields(
      operator = user.id,
      key = self.key,
      name = self.name,
      enabled = self.enabled,
      cidr_whitelist = ?self.cidr_whitelist,
    )
  )]
  async fn resolve(
    self,
    WriteArgs {
      user,
      authenticated_at,
    }: &WriteArgs,
  ) -> mogh_error::Result<UpdateApiKeyResponse> {
    let db = db_client();
    let api_key = db
      .api_keys
      .find_one(doc! { "key": &self.key })
      .await
      .context("Failed to query db for api key")?;
    let api_key =
      managed_key(user, api_key, |key| &key.user_id, "api key")
        .await?;
    let update =
      KeyUpdate::new(self.name, self.enabled, self.cidr_whitelist)?;
    update.check_widening(
      *authenticated_at,
      api_key.enabled,
      &api_key.cidr_whitelist,
    )?;
    let mut updated = db
      .api_keys
      .find_one_and_update(
        doc! { "key": &self.key },
        update.document(),
      )
      .return_document(ReturnDocument::After)
      .await
      .context("Failed to update api key on db")?
      // Deleted meanwhile.
      .not_found_context("No api key found with key")?;
    info!(
      "{} updated api key '{}' ({}) of user {}: {}",
      user.username,
      updated.name,
      updated.key,
      updated.user_id,
      update.changes()
    );
    updated.sanitize();
    Ok(updated)
  }
}

impl Resolve<WriteArgs> for UpdateSigningKey {
  #[instrument(
    "UpdateSigningKey",
    skip_all,
    fields(
      operator = user.id,
      public_key = self.public_key,
      name = self.name,
      enabled = self.enabled,
      cidr_whitelist = ?self.cidr_whitelist,
    )
  )]
  async fn resolve(
    self,
    WriteArgs {
      user,
      authenticated_at,
    }: &WriteArgs,
  ) -> mogh_error::Result<UpdateSigningKeyResponse> {
    let db = db_client();
    let signing_key = db
      .signing_keys
      .find_one(doc! { "public_key": &self.public_key })
      .await
      .context("Failed to query db for signing key")?;
    let signing_key = managed_key(
      user,
      signing_key,
      |key| &key.user_id,
      "signing key",
    )
    .await?;
    let update =
      KeyUpdate::new(self.name, self.enabled, self.cidr_whitelist)?;
    update.check_widening(
      *authenticated_at,
      signing_key.enabled,
      &signing_key.cidr_whitelist,
    )?;
    let updated = db
      .signing_keys
      .find_one_and_update(
        doc! { "public_key": &self.public_key },
        update.document(),
      )
      .return_document(ReturnDocument::After)
      .await
      .context("Failed to update signing key on db")?
      // Deleted meanwhile.
      .not_found_context("No signing key found with public key")?;
    info!(
      "{} updated signing key '{}' ({}) of user {}: {}",
      user.username,
      updated.name,
      updated.public_key,
      updated.user_id,
      update.changes()
    );
    Ok(updated)
  }
}

/// The key `user` may update, by [key_access]: `key` as found (`None`
/// when there is none), with the owner loaded when the rule needs
/// it (an admin updating another user's key: a service user's).
async fn managed_key<K>(
  user: &User,
  key: Option<K>,
  owner_id: impl FnOnce(&K) -> &str,
  kind: &str,
) -> mogh_error::Result<K> {
  let Some(key) = key else {
    return key_access(user, None, kind).map(|_| unreachable!());
  };
  let Some(owner_id) = key_access(user, Some(owner_id(&key)), kind)?
  else {
    return Ok(key);
  };
  let owner = find_one_by_id(&db_client().users, &owner_id)
    .await
    .context("Failed to query db for user")?
    .with_context(|| format!("No user found with id {owner_id}"))?;
  if let UserConfig::Service { .. } = owner.config {
    Ok(key)
  } else {
    Err(
      anyhow!(
        "Only the owner can update this {kind}: admins manage the \
        keys of service users"
      )
      .status_code(StatusCode::FORBIDDEN),
    )
  }
}

/// Whether `user` may update a key owned by `owner_id` (`None`: no
/// such key): their own (`Ok(None)`, allowed), or, for an admin,
/// another user's when that user is a service user (`Ok(Some(owner))`
/// for the caller to check). Anyone else is refused with `403`
/// whether the key exists or not: a `404` would tell a user which of
/// another user's keys are real. An admin, who lists the service
/// users' keys, gets the `404` of a key which doesn't exist.
fn key_access(
  user: &User,
  owner_id: Option<&str>,
  kind: &str,
) -> mogh_error::Result<Option<String>> {
  match owner_id {
    Some(owner) if owner == user.id => Ok(None),
    Some(owner) if user.admin => Ok(Some(owner.to_string())),
    None if user.admin => Err(
      anyhow!("No {kind} found").status_code(StatusCode::NOT_FOUND),
    ),
    _ => Err(
      anyhow!("You can only update your own {kind}s")
        .status_code(StatusCode::FORBIDDEN),
    ),
  }
}

/// What an update changes, validated: the name as the auth server
/// validates a new key's (400), the whitelist normalized as
/// `CreateApiKey` stores one (trimmed, deduplicated, each entry a
/// CIDR range or ip: 400 otherwise).
#[derive(Debug)]
struct KeyUpdate {
  name: Option<String>,
  enabled: Option<bool>,
  cidr_whitelist: Option<Vec<String>>,
}

impl KeyUpdate {
  fn new(
    name: Option<String>,
    enabled: Option<bool>,
    cidr_whitelist: Option<Vec<String>>,
  ) -> mogh_error::Result<KeyUpdate> {
    if let Some(name) = &name {
      KomodoAuthImpl.validate_api_key_name(name)?;
    }
    let cidr_whitelist = cidr_whitelist
      .map(|list| normalize_cidr_whitelist(&KomodoAuthImpl, list))
      .transpose()?;
    Ok(KeyUpdate {
      name,
      enabled,
      cidr_whitelist,
    })
  }

  /// Refuses (403 `Reauthentication required ...`) an update which
  /// widens what the stored key lets in ([widens]) from a session
  /// whose login is older than the reauthentication window (see the
  /// module docs). `authenticated_at` is `None` without a login: an
  /// api key or signing key, which pass.
  fn check_widening(
    &self,
    authenticated_at: Option<u64>,
    stored_enabled: bool,
    stored_whitelist: &[String],
  ) -> mogh_error::Result<()> {
    if widens(
      self.enabled,
      self.cidr_whitelist.as_deref(),
      stored_enabled,
      stored_whitelist,
    ) {
      require_recent_login(&KomodoAuthImpl, authenticated_at)?;
    }
    Ok(())
  }

  /// The update document: the fields given, and `updated_at`.
  fn document(&self) -> Document {
    let mut set = doc! { "updated_at": komodo_timestamp() };
    if let Some(name) = &self.name {
      set.insert("name", name);
    }
    if let Some(enabled) = self.enabled {
      set.insert("enabled", enabled);
    }
    if let Some(cidr_whitelist) = &self.cidr_whitelist {
      set.insert("cidr_whitelist", cidr_whitelist.clone());
    }
    doc! { "$set": set }
  }

  /// The changes, for the log.
  fn changes(&self) -> String {
    let mut changes = Vec::new();
    if let Some(name) = &self.name {
      changes.push(format!("renamed to '{name}'"));
    }
    match self.enabled {
      Some(true) => changes.push(String::from("enabled")),
      Some(false) => changes.push(String::from("disabled")),
      None => {}
    }
    if let Some(cidr_whitelist) = &self.cidr_whitelist {
      changes.push(whitelist_description(cidr_whitelist));
    }
    if changes.is_empty() {
      String::from("nothing changed")
    } else {
      changes.join(", ")
    }
  }
}

/// Whether an update widens what the key lets in: enabling a
/// disabled key, or a whitelist letting in an address the stored one
/// does not ([whitelist_widened]).
fn widens(
  enabled: Option<bool>,
  cidr_whitelist: Option<&[String]>,
  stored_enabled: bool,
  stored_whitelist: &[String],
) -> bool {
  (enabled == Some(true) && !stored_enabled)
    || cidr_whitelist
      .is_some_and(|new| whitelist_widened(stored_whitelist, new))
}

/// Whether a source ip whitelist `new` lets in an address `stored`
/// does not: an empty whitelist lets in every address, so emptying a
/// non-empty one widens it; otherwise an entry (a CIDR range or a
/// bare ip) no stored entry contains does. An entry which doesn't
/// parse counts as widening (a new one is refused anyway, a stored
/// one lets nothing in).
fn whitelist_widened(stored: &[String], new: &[String]) -> bool {
  use ipnet::IpNet;
  let parse = |entry: &str| {
    let entry = entry.trim();
    entry.parse::<IpNet>().ok().or_else(|| {
      entry.parse::<std::net::IpAddr>().ok().map(IpNet::from)
    })
  };
  if new.is_empty() {
    return !stored.is_empty();
  }
  if stored.is_empty() {
    return false;
  }
  let stored: Vec<IpNet> =
    stored.iter().filter_map(|entry| parse(entry)).collect();
  new.iter().any(|entry| match parse(entry) {
    Some(net) => !stored.iter().any(|stored| stored.contains(&net)),
    None => true,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn list(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|s| s.to_string()).collect()
  }

  /// A whitelist widens when it lets an address in the stored one
  /// doesn't: emptying one, an entry outside every stored range. A
  /// stricter or equal one doesn't, nor does the first whitelist of a
  /// key accepted from every ip.
  #[test]
  fn whitelists_widen_when_they_let_more_in() {
    let stored = list(&["10.0.0.0/8", "192.168.1.1"]);
    assert!(whitelist_widened(&stored, &[]));
    assert!(!whitelist_widened(&[], &list(&["10.0.0.0/8"])));
    assert!(!whitelist_widened(&[], &[]));
    // Narrower, equal, reordered: nothing new gets in.
    assert!(!whitelist_widened(&stored, &list(&["10.1.0.0/16"])));
    assert!(!whitelist_widened(&stored, &list(&["10.1.2.3"])));
    assert!(!whitelist_widened(
      &stored,
      &list(&["192.168.1.1", "10.0.0.0/8"])
    ));
    assert!(!whitelist_widened(&stored, &list(&["192.168.1.1/32"])));
    // A wider range, an address outside, a host of another family.
    assert!(whitelist_widened(&stored, &list(&["10.0.0.0/7"])));
    assert!(whitelist_widened(&stored, &list(&["192.168.1.2"])));
    assert!(whitelist_widened(&stored, &list(&["::1"])));
    assert!(whitelist_widened(
      &stored,
      &list(&["10.0.0.0/8", "172.16.0.0/12"])
    ));
    // What doesn't parse counts as widening.
    assert!(whitelist_widened(&stored, &list(&["nope"])));
  }

  /// Enabling a disabled key widens, enabling an enabled one or
  /// disabling doesn't; the whitelist is judged on its own.
  #[test]
  fn updates_widen_by_enabling_or_letting_more_in() {
    let stored = list(&["10.0.0.0/8"]);
    assert!(widens(Some(true), None, false, &stored));
    assert!(!widens(Some(true), None, true, &stored));
    assert!(!widens(Some(false), None, true, &stored));
    assert!(!widens(None, None, false, &stored));
    assert!(widens(None, Some(&[]), true, &stored));
    assert!(!widens(
      None,
      Some(&list(&["10.1.0.0/16"])),
      true,
      &stored
    ));
    assert!(widens(
      Some(false),
      Some(&list(&["0.0.0.0/0"])),
      true,
      &stored
    ));
  }

  /// A user manages their own keys, an admin also another user's
  /// (a service user, which the caller checks), nobody else's: a
  /// 403 whether the key exists or not, except an admin's 404.
  #[test]
  fn keys_are_managed_by_their_owner_and_admins() {
    let user = User {
      id: String::from("u1"),
      username: String::from("alice"),
      ..Default::default()
    };
    let admin = User {
      id: String::from("a1"),
      admin: true,
      ..Default::default()
    };
    assert_eq!(
      key_access(&user, Some("u1"), "api key").unwrap(),
      None
    );
    assert_eq!(
      key_access(&admin, Some("a1"), "api key").unwrap(),
      None
    );
    assert_eq!(
      key_access(&admin, Some("u1"), "api key").unwrap(),
      Some(String::from("u1"))
    );
    let e = key_access(&user, Some("u2"), "api key").unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let e = key_access(&user, None, "api key").unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    let e = key_access(&admin, None, "signing key").unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    assert!(format!("{:#}", e.error).contains("signing key"));
  }

  /// The name follows the creation rule, the whitelist is normalized
  /// (trimmed, deduplicated, each entry parsed), and the document
  /// sets what was given, with `updated_at`.
  #[test]
  fn updates_are_validated_and_set_what_was_given() {
    let update = KeyUpdate::new(
      Some(String::from("ci")),
      Some(false),
      Some(list(&[" 10.0.0.0/8 ", "", "10.0.0.0/8", "::1"])),
    )
    .unwrap();
    assert_eq!(
      update.cidr_whitelist,
      Some(list(&["10.0.0.0/8", "::1"]))
    );
    let document = update.document();
    let set = document.get_document("$set").unwrap();
    assert_eq!(set.get_str("name").unwrap(), "ci");
    assert!(!set.get_bool("enabled").unwrap());
    assert_eq!(set.get_array("cidr_whitelist").unwrap().len(), 2);
    assert!(set.get_i64("updated_at").unwrap() > 0);
    assert_eq!(
      update.changes(),
      "renamed to 'ci', disabled, accepted from 10.0.0.0/8, ::1"
    );

    let nothing = KeyUpdate::new(None, None, None).unwrap();
    let document = nothing.document();
    let set = document.get_document("$set").unwrap();
    assert_eq!(set.len(), 1);
    assert!(set.contains_key("updated_at"));
    assert_eq!(nothing.changes(), "nothing changed");

    let e =
      KeyUpdate::new(Some("n".repeat(201)), None, None).unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
    let e = KeyUpdate::new(None, None, Some(list(&["10.0.0.300/8"])))
      .unwrap_err();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
  }
}
