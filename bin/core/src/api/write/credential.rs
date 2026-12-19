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
//!
//! Whether an update widens is judged on the key as read, so the
//! write only lands while the key is still in that state
//! ([write_judged]): otherwise an update judged "not widening" on a
//! read from before a concurrent disable / narrowing would undo it
//! without the recent login (the holder of a stale session racing
//! the owner who just disabled the key).

use anyhow::{Context as _, anyhow};
use database::{
  bson::{Bson, Document, doc},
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
  request_ip::cidr::whitelist_widened,
  validations::normalize_cidr_whitelist,
};
use mogh_error::{
  AddStatusCode as _, AddStatusCodeError as _, StatusCode,
};
use mogh_resolver::Resolve;

use crate::{
  auth::{
    KomodoAuthImpl, api_key::whitelist_description,
    signing_key::stored_public_key,
  },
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
    let mut updated = write_judged(
      KeyAccess::new(api_key.enabled, api_key.cidr_whitelist),
      |stored| update.check_widening(*authenticated_at, stored),
      |judged| {
        let write = db
          .api_keys
          .find_one_and_update(
            judged.filter("key", &self.key),
            update.document(),
          )
          .return_document(ReturnDocument::After);
        async {
          write.await.context("Failed to update api key on db")
        }
      },
      || {
        let read = db.api_keys.find_one(doc! { "key": &self.key });
        async {
          let key =
            read.await.context("Failed to query db for api key")?;
          Ok(key.map(|key| {
            KeyAccess::new(key.enabled, key.cidr_whitelist)
          }))
        }
      },
      "api key",
    )
    .await?;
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
    // As listed, or with the fingerprint of its post-quantum key.
    let public_key = stored_public_key(&self.public_key);
    let signing_key = db
      .signing_keys
      .find_one(doc! { "public_key": &public_key })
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
    let updated = write_judged(
      KeyAccess::new(signing_key.enabled, signing_key.cidr_whitelist),
      |stored| update.check_widening(*authenticated_at, stored),
      |judged| {
        let write = db
          .signing_keys
          .find_one_and_update(
            judged.filter("public_key", &public_key),
            update.document(),
          )
          .return_document(ReturnDocument::After);
        async {
          write.await.context("Failed to update signing key on db")
        }
      },
      || {
        let read = db
          .signing_keys
          .find_one(doc! { "public_key": &public_key });
        async {
          let key = read
            .await
            .context("Failed to query db for signing key")?;
          Ok(key.map(|key| {
            KeyAccess::new(key.enabled, key.cidr_whitelist)
          }))
        }
      },
      "signing key",
    )
    .await?;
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
/// when there is none). Their own, or for an admin another user's
/// which is a service user's ([service_user_key]).
async fn managed_key<K>(
  user: &User,
  key: Option<K>,
  owner_id: impl Fn(&K) -> &str,
  kind: &str,
) -> mogh_error::Result<K> {
  let Some(key) = key else {
    return key_access(user, None, kind).map(|_| unreachable!());
  };
  if key_access(user, Some(owner_id(&key)), kind)?.is_none() {
    return Ok(key);
  }
  service_user_key(Some(key), owner_id, kind).await
}

/// A service user's key, which admins manage (the updates through
/// [managed_key], `DeleteApiKeyForServiceUser` /
/// `DeleteSigningKeyForServiceUser`): `key` as found (`404` when
/// `None`), its owner loaded and required to be a service user
/// ([require_service_user]). The caller checked it is an admin's
/// request.
pub(super) async fn service_user_key<K>(
  key: Option<K>,
  owner_id: impl Fn(&K) -> &str,
  kind: &str,
) -> mogh_error::Result<K> {
  let key = key
    .with_context(|| format!("No {kind} found"))
    .status_code(StatusCode::NOT_FOUND)?;
  let owner_id = owner_id(&key);
  let owner = find_one_by_id(&db_client().users, owner_id)
    .await
    .context("Failed to query db for user")?
    .with_context(|| format!("No user found with id {owner_id}"))?;
  require_service_user(&owner, kind)?;
  Ok(key)
}

/// Refuses (`403`) the key of `owner` to an admin unless the owner is
/// a service user: the keys of other users are managed by their
/// owners alone.
fn require_service_user(
  owner: &User,
  kind: &str,
) -> mogh_error::Result<()> {
  if let UserConfig::Service { .. } = owner.config {
    Ok(())
  } else {
    Err(
      anyhow!(
        "Only the owner can manage this {kind}: admins manage the \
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
    stored: &KeyAccess,
  ) -> mogh_error::Result<()> {
    if widens(
      self.enabled,
      self.cidr_whitelist.as_deref(),
      stored.enabled,
      &stored.cidr_whitelist,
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

/// How often an update of a key is judged again on the key as it is
/// now, when the key changed between the read the update was judged
/// on and the write, before the caller is asked to try again (`409`).
/// A change in between is a concurrent update of the same key, rare
/// enough that three rounds only run out under a loop of updates.
const KEY_UPDATE_ATTEMPTS: usize = 3;

/// What an update of a key is judged on ([widens]): the stored
/// `enabled` and `cidr_whitelist`.
#[derive(Debug, Clone, PartialEq)]
struct KeyAccess {
  enabled: bool,
  cidr_whitelist: Vec<String>,
}

impl KeyAccess {
  fn new(enabled: bool, cidr_whitelist: Vec<String>) -> KeyAccess {
    KeyAccess {
      enabled,
      cidr_whitelist,
    }
  }

  /// The filter of the key `id_field: id` while it is in this state:
  /// the write of an update judged on it ([write_judged]) matches
  /// nothing once a concurrent update changed `enabled` or the
  /// whitelist. A key created before 2.4 has neither field, which
  /// reads as the defaults (enabled, every ip), so these match a
  /// missing field too: `enabled` anything but `false`, and an empty
  /// whitelist as a missing field or one without a first entry. A
  /// non empty whitelist matches as stored, in its order.
  fn filter(&self, id_field: &str, id: &str) -> Document {
    let enabled = if self.enabled {
      Bson::Document(doc! { "$ne": false })
    } else {
      Bson::Boolean(false)
    };
    let mut filter = doc! { id_field: id, "enabled": enabled };
    if self.cidr_whitelist.is_empty() {
      filter.insert("cidr_whitelist.0", doc! { "$exists": false });
    } else {
      filter.insert("cidr_whitelist", self.cidr_whitelist.clone());
    }
    filter
  }
}

/// Writes an update of a key on the state it was judged on: `judge`
/// (the reauthentication gate, [KeyUpdate::check_widening]) runs on
/// `stored`, then `write` writes conditional on that state
/// ([KeyAccess::filter]); when that matches nothing, the key changed
/// (or was deleted) since the read, so `reread` loads it again
/// (`404` when it is gone) and the update is judged again on what it
/// is now. A concurrent disable / narrowing is then seen by the gate
/// instead of undone by a write judged on the state before it.
/// After [KEY_UPDATE_ATTEMPTS] rounds without a match: `409`.
async fn write_judged<K, Write, Reread>(
  mut stored: KeyAccess,
  judge: impl Fn(&KeyAccess) -> mogh_error::Result<()>,
  mut write: impl FnMut(&KeyAccess) -> Write,
  mut reread: impl FnMut() -> Reread,
  kind: &str,
) -> mogh_error::Result<K>
where
  Write: Future<Output = anyhow::Result<Option<K>>>,
  Reread: Future<Output = anyhow::Result<Option<KeyAccess>>>,
{
  for attempt in 1..=KEY_UPDATE_ATTEMPTS {
    judge(&stored)?;
    if let Some(updated) = write(&stored).await? {
      return Ok(updated);
    }
    if attempt == KEY_UPDATE_ATTEMPTS {
      break;
    }
    // The ownership was checked on the first read, and nothing
    // changes a key's owner: a 404 tells the caller nothing new.
    stored = reread()
      .await?
      .with_context(|| format!("No {kind} found"))
      .status_code(StatusCode::NOT_FOUND)?;
  }
  Err(
    anyhow!("The {kind} changed concurrently, try again")
      .status_code(StatusCode::CONFLICT),
  )
}

/// Whether an update widens what the key lets in: enabling a
/// disabled key, or a whitelist letting in an address the stored one
/// does not, as the auth server applies whitelists to requests
/// ([whitelist_widened]: emptying one, an entry no stored entry
/// contains, an IPv4-mapped entry read as the IPv4 network it
/// matches, anything over a stored whitelist which doesn't parse).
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

#[cfg(test)]
mod tests {
  use super::*;

  fn list(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|s| s.to_string()).collect()
  }

  /// Enabling a disabled key widens, enabling an enabled one or
  /// disabling doesn't; the whitelist is judged on its own, as the
  /// auth server applies it to requests (the lib's
  /// `whitelist_widened`).
  #[test]
  fn updates_widen_by_enabling_or_letting_more_in() {
    let stored = list(&["10.0.0.0/8"]);
    assert!(widens(Some(true), None, false, &stored));
    assert!(!widens(Some(true), None, true, &stored));
    assert!(!widens(Some(false), None, true, &stored));
    assert!(!widens(None, None, false, &stored));
    assert!(widens(None, Some(&[]), true, &stored));
    assert!(!widens(None, Some(&[]), true, &[]));
    assert!(!widens(None, Some(&stored), true, &[]));
    for narrower in [&["10.1.0.0/16"][..], &[" 10.1.2.3 "]] {
      assert!(!widens(None, Some(&list(narrower)), true, &stored));
    }
    for wider in [&["0.0.0.0/0"][..], &["10.0.0.0/7"], &["::1"]] {
      assert!(widens(Some(false), Some(&list(wider)), true, &stored));
    }
    // An IPv4-mapped entry is the IPv4 network it matches, which no
    // IPv6 range contains.
    assert!(widens(
      None,
      Some(&list(&["::ffff:10.0.0.0/104"])),
      true,
      &list(&["::/0"])
    ));
    // A stored whitelist which doesn't parse lets nothing in, so any
    // change of it widens.
    assert!(widens(
      None,
      Some(&list(&["10.1.0.0/16"])),
      true,
      &list(&["10.0.0.0/8", "nope"])
    ));
  }

  /// The write of an update only matches the key in the state the
  /// update was judged on: `enabled` and the whitelist as read, a
  /// key from before 2.4 (neither field) as the defaults.
  #[test]
  fn judged_writes_are_conditional_on_the_state_as_read() {
    let open = KeyAccess::new(true, Vec::new());
    assert_eq!(
      open.filter("key", "K-1"),
      doc! {
        "key": "K-1",
        "enabled": { "$ne": false },
        "cidr_whitelist.0": { "$exists": false },
      }
    );
    let held = KeyAccess::new(false, list(&["10.0.0.0/8", "::1"]));
    assert_eq!(
      held.filter("public_key", "MCow"),
      doc! {
        "public_key": "MCow",
        "enabled": false,
        "cidr_whitelist": ["10.0.0.0/8", "::1"],
      }
    );
  }

  /// A fake key store for [write_judged]: the state the key is in
  /// (`None`: deleted), changed "concurrently" before the first
  /// `changes.len()` writes.
  struct Race {
    current: Option<KeyAccess>,
    changes: Vec<Option<KeyAccess>>,
    writes: Vec<KeyAccess>,
  }

  impl Race {
    fn new(
      current: KeyAccess,
      changes: Vec<Option<KeyAccess>>,
    ) -> std::cell::RefCell<Race> {
      std::cell::RefCell::new(Race {
        current: Some(current),
        changes,
        writes: Vec::new(),
      })
    }
  }

  /// Runs `update` through [write_judged] against `race`, judged
  /// as the gate does for a session older than the window: a
  /// widening update is refused (403).
  async fn race_update(
    race: &std::cell::RefCell<Race>,
    update: &KeyUpdate,
  ) -> mogh_error::Result<KeyAccess> {
    let stored = race.borrow().current.clone().unwrap();
    write_judged(
      stored,
      |stored| {
        if widens(
          update.enabled,
          update.cidr_whitelist.as_deref(),
          stored.enabled,
          &stored.cidr_whitelist,
        ) {
          Err(
            anyhow!("Reauthentication required")
              .status_code(StatusCode::FORBIDDEN),
          )
        } else {
          Ok(())
        }
      },
      |judged| {
        let judged = judged.clone();
        async move {
          let mut race = race.borrow_mut();
          race.writes.push(judged.clone());
          if !race.changes.is_empty() {
            race.current = race.changes.remove(0);
          }
          // The conditional write: only on the state judged.
          match &mut race.current {
            Some(current) if *current == judged => {
              if let Some(enabled) = update.enabled {
                current.enabled = enabled;
              }
              if let Some(whitelist) = &update.cidr_whitelist {
                current.cidr_whitelist = whitelist.clone();
              }
              anyhow::Ok(Some(current.clone()))
            }
            _ => Ok(None),
          }
        }
      },
      || async { Ok(race.borrow().current.clone()) },
      "api key",
    )
    .await
  }

  /// K2-1: an update judged "not widening" on a read from before a
  /// concurrent disable / narrowing doesn't undo it: its write
  /// misses, and judged again on the key as it is now, it widens and
  /// meets the gate. A concurrent change which doesn't make it
  /// widening lets it through on the next round; a key deleted
  /// meanwhile is a 404, one which keeps changing a 409.
  #[tokio::test]
  async fn updates_are_judged_again_after_a_concurrent_change() {
    let office = list(&["10.0.0.0/8"]);
    let enable = KeyUpdate::new(None, Some(true), None).unwrap();

    // The owner disables the key between the read and the write.
    let race = Race::new(
      KeyAccess::new(true, Vec::new()),
      vec![Some(KeyAccess::new(false, Vec::new()))],
    );
    let e = race_update(&race, &enable).await.unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    assert_eq!(
      race.borrow().current,
      Some(KeyAccess::new(false, vec![]))
    );
    assert_eq!(race.borrow().writes.len(), 1);

    // The owner narrows the whitelist while an update re-sends the
    // wide one: the narrowing stays.
    let wide = KeyUpdate::new(None, None, Some(Vec::new())).unwrap();
    let race = Race::new(
      KeyAccess::new(true, Vec::new()),
      vec![Some(KeyAccess::new(true, office.clone()))],
    );
    let e = race_update(&race, &wide).await.unwrap_err();
    assert_eq!(e.status, StatusCode::FORBIDDEN);
    assert_eq!(
      race.borrow().current,
      Some(KeyAccess::new(true, office.clone()))
    );

    // A concurrent change which keeps the update narrowing: written
    // on the second round, on the state read again.
    let disable = KeyUpdate::new(None, Some(false), None).unwrap();
    let race = Race::new(
      KeyAccess::new(true, Vec::new()),
      vec![Some(KeyAccess::new(true, office.clone()))],
    );
    let written = race_update(&race, &disable).await.unwrap();
    assert_eq!(written, KeyAccess::new(false, office.clone()));
    assert_eq!(
      race.borrow().writes,
      [
        KeyAccess::new(true, Vec::new()),
        KeyAccess::new(true, office.clone())
      ]
    );

    // Deleted meanwhile.
    let race =
      Race::new(KeyAccess::new(true, Vec::new()), vec![None]);
    let e = race_update(&race, &disable).await.unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    assert_eq!(e.error.to_string(), "No api key found");

    // Changed before every write: a 409 after the last attempt.
    let race = Race::new(
      KeyAccess::new(true, Vec::new()),
      (0..KEY_UPDATE_ATTEMPTS)
        .map(|i| {
          Some(KeyAccess::new(true, vec![format!("10.{i}.0.0/16")]))
        })
        .collect(),
    );
    let e = race_update(&race, &disable).await.unwrap_err();
    assert_eq!(e.status, StatusCode::CONFLICT);
    assert_eq!(race.borrow().writes.len(), KEY_UPDATE_ATTEMPTS);

    // Nothing in between: one write.
    let race = Race::new(KeyAccess::new(false, Vec::new()), vec![]);
    let written = race_update(&race, &disable).await.unwrap();
    assert_eq!(written, KeyAccess::new(false, Vec::new()));
    assert_eq!(race.borrow().writes.len(), 1);
  }

  /// [judged_writes_are_conditional_on_the_state_as_read] on a real
  /// MongoDB: the filter matches a key from before 2.4 (no `enabled`,
  /// no `cidr_whitelist`) as enabled and open, and stops matching
  /// once either field changed.
  #[tokio::test]
  #[ignore = "needs a throwaway MongoDB at KOMODO_TEST_MONGO_URI"]
  async fn judged_writes_match_the_stored_state_on_mongodb() {
    let db =
      crate::helpers::index_use::live_database("judged_key_writes")
        .await;
    let client =
      database::Client::from_database(db.clone()).await.unwrap();
    // A key as 2.3 stored it.
    client
      .api_keys
      .clone_with_type::<Document>()
      .insert_one(doc! {
        "key": "K-1",
        "secret": "hash",
        "user_id": "u1",
        "name": "ci",
        "created_at": 1_i64,
        "expires": 0_i64,
      })
      .await
      .unwrap();
    let matches = async |access: &KeyAccess| {
      client
        .api_keys
        .find_one(access.filter("key", "K-1"))
        .await
        .unwrap()
        .is_some()
    };
    let open = KeyAccess::new(true, Vec::new());
    let disabled = KeyAccess::new(false, Vec::new());
    let office = KeyAccess::new(true, list(&["10.0.0.0/8"]));
    assert!(matches(&open).await);
    assert!(!matches(&disabled).await);
    assert!(!matches(&office).await);
    // The fields written as 2.4 writes them.
    let set = async |set: Document| {
      client
        .api_keys
        .update_one(doc! { "key": "K-1" }, doc! { "$set": set })
        .await
        .unwrap();
    };
    set(doc! { "enabled": true, "cidr_whitelist": [] }).await;
    assert!(matches(&open).await);
    set(doc! { "enabled": false }).await;
    assert!(!matches(&open).await);
    assert!(matches(&disabled).await);
    set(doc! { "enabled": true, "cidr_whitelist": ["10.0.0.0/8"] })
      .await;
    assert!(!matches(&open).await);
    assert!(matches(&office).await);
    set(doc! { "cidr_whitelist": ["10.0.0.0/8", "::1"] }).await;
    assert!(!matches(&office).await);
    db.drop().await.unwrap();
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

  /// An admin manages (updates, deletes) another user's key only when
  /// that user is a service user, and gets the 404 of a key which
  /// doesn't exist, the same rule for the updates and the service
  /// user deletes (K1-6).
  #[tokio::test]
  async fn admins_manage_only_service_users_keys() {
    let service = User {
      config: UserConfig::Service {
        description: String::new(),
      },
      ..Default::default()
    };
    require_service_user(&service, "api key").unwrap();
    for owner in [
      User::default(),
      User {
        admin: true,
        ..Default::default()
      },
    ] {
      let e =
        require_service_user(&owner, "signing key").unwrap_err();
      assert_eq!(e.status, StatusCode::FORBIDDEN);
      assert!(format!("{:#}", e.error).contains("signing key"));
    }
    let e = service_user_key(None, String::as_str, "api key")
      .await
      .unwrap_err();
    assert_eq!(e.status, StatusCode::NOT_FOUND);
    assert_eq!(e.error.to_string(), "No api key found");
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
