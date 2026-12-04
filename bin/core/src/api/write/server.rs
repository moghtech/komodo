use anyhow::Context;
use formatting::{bold, format_serror};
use komodo_client::{
  api::write::*,
  entities::{
    Operation,
    permission::PermissionLevel,
    server::{PartialServerConfig, Server, ServerConfig, ServerInfo},
    to_docker_compatible_name,
    update::{Update, UpdateStatus},
  },
};
use mogh_error::AddStatusCode;
use mogh_pki::{PkiKind, pq::HybridPublicKey};
use mogh_resolver::Resolve;
use periphery_client::api;
use reqwest::StatusCode;

use crate::{
  config::periphery_public_keys,
  connection::{
    LoginKeyStore as _, ServerKeys, check_listed_post_quantum,
    replace_stale_connection,
  },
  helpers::{
    reachable_periphery_client,
    update::{add_update, make_update, update_update},
  },
  permission::{
    get_check_permissions, get_user_permission_on_resource,
  },
  resource::{
    self, PeripheryKey, ServerKeyRotation, check_key_free,
    key_pin_lock, lock_key_rotation, rotate_server_keys,
    update_server_key,
  },
};

use super::WriteArgs;

/// A Server public key as a user gives it, in the form the Periphery
/// login compares keys by (base64 spki der). PEM is taken as well,
/// and what is no X25519 public key is refused: stored as given, it
/// could never match the key Periphery logs in with. Empty stays
/// empty (no key pinned).
///
/// The key may come with the fingerprint of Periphery's post-quantum
/// key behind it (`<public key>.<fingerprint>`, as Periphery logs its
/// key and the Server shows it): kept in that form
/// ([PeripheryKey]'s), so it is pinned with the key. What follows the
/// key and is no fingerprint is refused too.
fn normalize_public_key(
  public_key: &str,
) -> mogh_error::Result<String> {
  let public_key = public_key.trim();
  if public_key.is_empty() {
    return Ok(String::new());
  }
  Ok(
    HybridPublicKey::parse(PkiKind::Mutual, public_key)
      .context("Invalid Server public key")
      .status_code(StatusCode::BAD_REQUEST)?
      .to_string(),
  )
}

/// The public key `UpdateServerPublicKey` saves on a Server for the
/// one given ([normalize_public_key]). One with a fingerprint the
/// Core config contradicts is refused (`400`): its
/// `periphery_public_keys` (`listed`) give the key with other
/// fingerprints, which a login is held to, so the pair could never
/// log in ([check_listed_post_quantum]).
fn public_key_to_save(
  public_key: &str,
  listed: Option<&[HybridPublicKey]>,
) -> mogh_error::Result<String> {
  let public_key = normalize_public_key(public_key)?;
  check_listed_post_quantum(listed, PeripheryKey::split(&public_key))
    .status_code(StatusCode::BAD_REQUEST)?;
  Ok(public_key)
}

/// What `UpdateServerPublicKey` saves on a Server, and what becomes
/// of the post-quantum key pinned with its key ([key_update]).
#[derive(Debug, PartialEq)]
struct KeyUpdate {
  /// The X25519 key to save. Empty: the Server's key is cleared.
  public_key: String,
  /// The fingerprint of the post-quantum key saved with it, empty
  /// for none.
  post_quantum: String,
  change: PostQuantumChange,
  /// The key was given without a fingerprint, and the post-quantum
  /// key the Server has pinned for it stays: only
  /// `remove_post_quantum` removes one.
  not_removed: bool,
}

/// What a key update does to the post-quantum key pinned with the
/// Server's key, by the fingerprints.
#[derive(Debug, PartialEq)]
enum PostQuantumChange {
  /// None before, none now.
  None,
  Added(String),
  Replaced {
    previous: String,
    new: String,
  },
  Removed {
    previous: String,
  },
  Kept(String),
}

/// What `UpdateServerPublicKey` does with the `public_key` given
/// (normalized) on a Server which has the keys `stored`.
///
/// A key with a fingerprint is saved as that pair. A key the Server
/// has (its key, or the next key of its rotation) given alone keeps
/// the post-quantum key pinned for it, unless `remove_post_quantum`:
/// saving a key again (a script from before v2.4, which knows no
/// fingerprint) never removes one unnoticed. Any other key given
/// alone is saved alone, and an empty one clears the Server's key.
fn key_update(
  stored: &ServerInfo,
  public_key: &str,
  remove_post_quantum: bool,
) -> KeyUpdate {
  let given = PeripheryKey::split(public_key);
  let pinned = if given.public_key.is_empty() {
    ""
  } else if given.public_key == stored.public_key {
    stored.public_key_post_quantum.as_str()
  } else if given.public_key == stored.pending_public_key {
    stored.pending_public_key_post_quantum.as_str()
  } else {
    ""
  };
  let not_removed = given.post_quantum.is_empty()
    && !pinned.is_empty()
    && !remove_post_quantum;
  let saved = PeripheryKey {
    public_key: given.public_key,
    post_quantum: if not_removed {
      pinned
    } else {
      given.post_quantum
    },
  };
  let previous = stored.public_key_post_quantum.as_str();
  let change = match (previous, saved.post_quantum) {
    ("", "") => PostQuantumChange::None,
    ("", new) => PostQuantumChange::Added(new.to_string()),
    (previous, "") => PostQuantumChange::Removed {
      previous: previous.to_string(),
    },
    (previous, new) if previous == new => {
      PostQuantumChange::Kept(new.to_string())
    }
    (previous, new) => PostQuantumChange::Replaced {
      previous: previous.to_string(),
      new: new.to_string(),
    },
  };
  KeyUpdate {
    public_key: saved.public_key.to_string(),
    post_quantum: saved.post_quantum.to_string(),
    change,
    not_removed,
  }
}

impl KeyUpdate {
  /// The key to save, with its post-quantum key.
  fn key(&self) -> PeripheryKey<'_> {
    PeripheryKey {
      public_key: &self.public_key,
      post_quantum: &self.post_quantum,
    }
  }

  /// The Update log: the key saved, and what became of the
  /// post-quantum key.
  fn log(&self) -> String {
    let cleared = self.public_key.is_empty();
    let mut log = if cleared {
      String::from("Public key cleared.")
    } else {
      format!("Public key updated to {}.", bold(self.key().shown()))
    };
    match &self.change {
      PostQuantumChange::None if cleared => {}
      PostQuantumChange::None => log.push_str(
        " No post-quantum key is pinned with it: the first one the Periphery proves will be.",
      ),
      PostQuantumChange::Added(new) => log.push_str(&format!(
        " Post-quantum key added ({new}): the Periphery has to prove both from now on."
      )),
      PostQuantumChange::Replaced { previous, new } => log.push_str(
        &format!(" Post-quantum key replaced: {previous} -> {new}."),
      ),
      PostQuantumChange::Removed { previous } => {
        log.push_str(&format!(
          " Post-quantum key removed (was {previous})."
        ));
        if !cleared {
          log.push_str(
            " The first one the Periphery proves will be pinned.",
          );
        }
      }
      PostQuantumChange::Kept(fingerprint) => log
        .push_str(&format!(" Post-quantum key kept ({fingerprint}).")),
    }
    if self.not_removed {
      log.push_str(
        " The public key was given without a fingerprint, which removes no post-quantum key: set 'remove_post_quantum' to remove it.",
      );
    }
    log
  }
}

/// The `info` a Server is created with for the Periphery
/// `public_key` (normalized): the key, and the post-quantum key
/// pinned with it.
fn info_with_key(public_key: &str) -> ServerInfo {
  let key = PeripheryKey::split(public_key);
  ServerInfo {
    public_key: key.public_key.to_string(),
    public_key_post_quantum: key.post_quantum.to_string(),
    ..Default::default()
  }
}

impl Resolve<WriteArgs> for CreateServer {
  #[instrument(
    "CreateServer",
    skip_all,
    fields(
      operator = user.id,
      server = self.name,
      config = resource::secrets::redacted_partial_json::<Server>(
        &self.config
      )
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Server> {
    let public_key = self
      .public_key
      .as_deref()
      .map(normalize_public_key)
      .transpose()?;
    if let Some(public_key) = &public_key {
      check_key_free(
        PeripheryKey::split(public_key).public_key,
        None,
        user,
      )
      .await?;
    }
    resource::create::<Server>(
      &self.name,
      self.config,
      public_key.as_deref().map(info_with_key),
      user,
    )
    .await
  }
}

/// The config of a Server copied from `source`. Its `address` only
/// for a user who can write to the source (`can_write`): the copy of
/// an outbound Server is another handle on the Periphery at that
/// address, with the Terminal and the rest its creator gets. Without
/// it, the copy is an inbound Server (no address). The Periphery
/// public key is never copied either (it isn't config): a Periphery
/// is the identity of one Server.
fn copied_config(
  source: ServerConfig,
  can_write: bool,
) -> PartialServerConfig {
  let mut config = PartialServerConfig::from(source);
  if !can_write {
    config.address = None;
  }
  config
}

impl Resolve<WriteArgs> for CopyServer {
  #[instrument(
    "CopyServer",
    skip_all,
    fields(
      operator = user.id,
      server = self.name,
      copy_server = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Server> {
    let public_key = self
      .public_key
      .as_deref()
      .map(normalize_public_key)
      .transpose()?;
    let mut source = get_check_permissions::<Server>(
      &self.id,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The secrets are copied if the user can write to the source,
    // otherwise they are redacted (and cleared on create).
    resource::secrets::open_or_redact_for_user::<Server>(
      &mut source,
      user,
    )
    .await?;
    let can_write =
      get_user_permission_on_resource::<Server>(user, &source.id)
        .await?
        .level
        >= PermissionLevel::Write;
    if let Some(public_key) = &public_key {
      check_key_free(
        PeripheryKey::split(public_key).public_key,
        None,
        user,
      )
      .await?;
    }

    resource::create::<Server>(
      &self.name,
      copied_config(source.config, can_write),
      public_key.as_deref().map(info_with_key),
      user,
    )
    .await
  }
}

impl Resolve<WriteArgs> for DeleteServer {
  #[instrument(
    "DeleteServer",
    skip_all,
    fields(
      operator = user.id,
      server = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Server> {
    Ok(resource::delete::<Server>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateServer {
  #[instrument(
    "UpdateServer",
    skip_all,
    fields(
      operator = user.id,
      server = self.id,
      update = resource::secrets::redacted_partial_json::<Server>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Server> {
    Ok(resource::update::<Server>(&self.id, self.config, user).await?)
  }
}

impl Resolve<WriteArgs> for RenameServer {
  #[instrument(
    "RenameServer",
    skip_all,
    fields(
      operator = user.id,
      server = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(resource::rename::<Server>(&self.id, &self.name, user).await?)
  }
}

impl Resolve<WriteArgs> for CreateNetwork {
  #[instrument(
    "CreateNetwork",
    skip_all,
    fields(
      operator = user.id,
      server = self.server,
      network = self.name
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let server = get_check_permissions::<Server>(
      &self.server,
      user,
      PermissionLevel::Write.into(),
    )
    .await?;

    let periphery =
      reachable_periphery_client(&server, "create network").await?;

    let mut update =
      make_update(&server, Operation::CreateNetwork, user);
    update.status = UpdateStatus::InProgress;
    update.id = add_update(update.clone()).await?;

    match periphery
      .request(api::docker::CreateNetwork {
        name: to_docker_compatible_name(&self.name),
        driver: None,
      })
      .await
    {
      Ok(log) => update.logs.push(log),
      Err(e) => update.push_error_log(
        "create network",
        format_serror(&e.context("Failed to create network").into()),
      ),
    };

    update.finalize();
    update_update(update.clone()).await?;

    Ok(update)
  }
}

//

impl Resolve<WriteArgs> for UpdateServerPublicKey {
  #[instrument(
    "UpdateServerPublicKey",
    skip_all,
    fields(operator = args.user.id, server = self.server)
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let server = get_check_permissions::<Server>(
      &self.server,
      &args.user,
      PermissionLevel::Write.into(),
    )
    .await?;

    let public_key =
      public_key_to_save(&self.public_key, periphery_public_keys())?;

    let key_update = {
      // The check and the write under one lock, as a first login's
      // pin does: a key can't be given to two Servers at once.
      let _pin = key_pin_lock().lock().await;
      // Against the keys as saved now: a login may have pinned a
      // post-quantum key since the Server was read.
      let stored = ServerKeys
        .stored(&server.id)
        .await?
        .context("The Server doesn't exist anymore")
        .status_code(StatusCode::NOT_FOUND)?;
      let key_update =
        key_update(&stored, &public_key, self.remove_post_quantum);
      // Saving the key the Server has is no change, also when another
      // Server shares it (pinned before the check existed).
      if key_update.public_key != stored.public_key {
        check_key_free(
          &key_update.public_key,
          Some(&server.id),
          &args.user,
        )
        .await?;
      }
      update_server_key(&server.id, key_update.key()).await?;
      key_update
    };

    // The Server's connection logged in against the keys from
    // before: one they no longer accept ends here, not at the next
    // monitor pass.
    if let Ok(server) = resource::get::<Server>(&server.id).await {
      replace_stale_connection(&server).await;
    }

    let mut update =
      make_update(&server, Operation::UpdateServerKey, &args.user);

    update
      .push_simple_log("Update Server Public Key", key_update.log());
    update.finalize();
    update.id = add_update(update.clone()).await?;

    Ok(update)
  }
}

//

impl Resolve<WriteArgs> for RotateServerKeys {
  #[instrument(
    "RotateServerKeys",
    skip_all,
    fields(
      operator = args.user.id,
      server = self.server,
    )
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> Result<Self::Response, Self::Error> {
    let server = get_check_permissions::<Server>(
      &self.server,
      &args.user,
      PermissionLevel::Write.into(),
    )
    .await?;

    // Held until the new public key is stored, so overlapping
    // rotations can't store a key the Periphery no longer holds.
    let _lock = lock_key_rotation()?;

    let rotation = rotate_server_keys(&server).await?;

    let mut update =
      make_update(&server, Operation::UpdateServerKey, &args.user);
    push_rotation_log(&mut update, rotation);
    update.finalize();
    update.id = add_update(update.clone()).await?;

    Ok(update)
  }
}

/// The log of a rotation of one Server's keys (RotateServerKeys). A
/// key file Periphery can't rotate where it is fails the Update with
/// why: the user asked for this rotation, unlike the daily one of all
/// Servers, which skips it.
fn push_rotation_log(
  update: &mut Update,
  rotation: ServerKeyRotation,
) {
  match rotation {
    ServerKeyRotation::Rotated(public_key) => update.push_simple_log(
      "Rotate Server Keys",
      format!(
        "Periphery switched to a new key pair, public key {}",
        bold(&public_key)
      ),
    ),
    ServerKeyRotation::NotRotatable => update.push_simple_log(
      "Rotate Server Keys",
      "Periphery's private key is given inline (not a key file), so it isn't rotated. The public key is unchanged.",
    ),
    ServerKeyRotation::KeyFileNotRotatable(reason) => {
      update.push_error_log(
        "Rotate Server Keys",
        format!(
          "This Server's key can't be rotated: {reason}. Nothing changed, the public key is unchanged. The daily rotation of all Servers skips it (set 'auto_rotate_keys' off to leave it out)."
        ),
      )
    }
  }
}

#[cfg(test)]
mod tests {
  use mogh_pki::EncodedKeyPair;

  use super::*;

  /// D-K7: a Server copy has the source's address only for a user
  /// who can write to the source; without it the copy is an inbound
  /// Server. The rest of the config is copied either way.
  #[test]
  fn copies_have_the_address_only_with_write_on_the_source() {
    let source = ServerConfig {
      address: String::from("https://10.0.0.5:8120"),
      region: String::from("eu"),
      ..ServerConfig::default()
    };
    let copy = copied_config(source.clone(), true);
    assert_eq!(
      copy.address.as_deref(),
      Some("https://10.0.0.5:8120")
    );
    assert_eq!(copy.region.as_deref(), Some("eu"));
    let copy = copied_config(source, false);
    assert_eq!(copy.address, None);
    assert_eq!(copy.region.as_deref(), Some("eu"));
  }

  /// A Server public key is stored in the one form the Periphery
  /// login compares by, whichever form it is given in.
  #[test]
  fn server_public_keys_are_stored_in_one_form() {
    let pair = EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let key = pair.public.clone();
    let stored = |given: &str| normalize_public_key(given).unwrap();
    assert_eq!(stored(key.as_str()), key.as_str());
    assert_eq!(stored(&format!("  {key}\n")), key.as_str());
    assert_eq!(stored(&key.as_pem()), key.as_str());
    // No key pinned.
    assert_eq!(stored(""), "");
    assert_eq!(stored("  \n"), "");

    // With the fingerprint of the post-quantum key, as Periphery
    // logs its key: kept, and stored beside the key.
    let hybrid = pair.hybrid_public_key(PkiKind::Mutual).unwrap();
    let fingerprint = hybrid.post_quantum.clone().unwrap();
    assert_eq!(stored(&format!(" {hybrid}\n")), hybrid.to_string());
    let info = info_with_key(&stored(&hybrid.to_string()));
    assert_eq!(info.public_key, key.as_str());
    assert_eq!(info.public_key_post_quantum, fingerprint.as_str());
    assert!(info.pending_public_key.is_empty());
    let info = info_with_key(&stored(key.as_str()));
    assert_eq!(info.public_key, key.as_str());
    assert!(info.public_key_post_quantum.is_empty());

    // What can never match a login is refused, not stored.
    let signature_key =
      EncodedKeyPair::generate(PkiKind::Signature).unwrap().public;
    let not_a_fingerprint = format!("{key}.AAAA");
    let wrong_kind = format!("{signature_key}.{fingerprint}");
    for given in [
      signature_key.as_str(),
      "not a key",
      "AAAA",
      not_a_fingerprint.as_str(),
      wrong_kind.as_str(),
    ] {
      let e = normalize_public_key(given).err().unwrap();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{given}");
    }
  }

  /// The fingerprint of a post-quantum key (of no real one: 32
  /// times `byte`).
  fn fp(byte: u8) -> String {
    data_encoding::BASE64.encode(&[byte; 32])
  }

  /// What `UpdateServerPublicKey` saves, and what it logs about the
  /// post-quantum key: the Server's key given alone keeps the one
  /// pinned with it, and only `remove_post_quantum` removes it. A
  /// key with a fingerprint is saved as that pair, another key alone
  /// replaces the pair, an empty one clears.
  #[test]
  fn a_post_quantum_key_is_removed_only_on_purpose() {
    let (pinned, other) = (fp(1), fp(2));
    // The saved keys as the log shows them.
    let saved_pinned = bold(format!("key.{pinned}"));
    let saved_other = bold(format!("key.{other}"));
    let saved_key = bold("key");
    let stored = ServerInfo {
      public_key: String::from("key"),
      public_key_post_quantum: pinned.clone(),
      ..Default::default()
    };
    let unpinned = ServerInfo {
      public_key: String::from("key"),
      ..Default::default()
    };
    let update =
      |saved: &str, change: PostQuantumChange, not_removed: bool| {
        let saved = PeripheryKey::split(saved);
        KeyUpdate {
          public_key: saved.public_key.to_string(),
          post_quantum: saved.post_quantum.to_string(),
          change,
          not_removed,
        }
      };
    let removed = || PostQuantumChange::Removed {
      previous: pinned.clone(),
    };
    let replaced = || PostQuantumChange::Replaced {
      previous: pinned.clone(),
      new: other.clone(),
    };

    // The Server's key alone, as a script from before v2.4 saves
    // it: the post-quantum key stays, and the log says so.
    let kept = key_update(&stored, "key", false);
    assert_eq!(
      kept,
      update(
        &format!("key.{pinned}"),
        PostQuantumChange::Kept(pinned.clone()),
        true
      )
    );
    assert_eq!(
      kept.log(),
      format!(
        "Public key updated to {saved_pinned}. Post-quantum key kept ({pinned}). The public key was given without a fingerprint, which removes no post-quantum key: set 'remove_post_quantum' to remove it."
      )
    );
    // On purpose: removed.
    let gone = key_update(&stored, "key", true);
    assert_eq!(gone, update("key", removed(), false));
    assert_eq!(
      gone.log(),
      format!(
        "Public key updated to {saved_key}. Post-quantum key removed (was {pinned}). The first one the Periphery proves will be pinned."
      )
    );

    for remove in [false, true] {
      // With a fingerprint: that pair, whatever was pinned.
      let same =
        key_update(&stored, &format!("key.{pinned}"), remove);
      assert_eq!(
        same,
        update(
          &format!("key.{pinned}"),
          PostQuantumChange::Kept(pinned.clone()),
          false
        )
      );
      assert_eq!(
        same.log(),
        format!(
          "Public key updated to {saved_pinned}. Post-quantum key kept ({pinned})."
        )
      );
      let another =
        key_update(&stored, &format!("key.{other}"), remove);
      assert_eq!(
        another,
        update(&format!("key.{other}"), replaced(), false)
      );
      assert_eq!(
        another.log(),
        format!(
          "Public key updated to {saved_other}. Post-quantum key replaced: {pinned} -> {other}."
        )
      );
      let added =
        key_update(&unpinned, &format!("key.{other}"), remove);
      assert_eq!(
        added,
        update(
          &format!("key.{other}"),
          PostQuantumChange::Added(other.clone()),
          false
        )
      );
      assert_eq!(
        added.log(),
        format!(
          "Public key updated to {saved_other}. Post-quantum key added ({other}): the Periphery has to prove both from now on."
        )
      );
      // Nothing pinned: the key alone, as before.
      let plain = key_update(&unpinned, "key", remove);
      assert_eq!(
        plain,
        update("key", PostQuantumChange::None, false)
      );
      assert_eq!(
        plain.log(),
        format!(
          "Public key updated to {saved_key}. No post-quantum key is pinned with it: the first one the Periphery proves will be."
        )
      );
      // Another key replaces the pair: alone, or with its own.
      assert_eq!(
        key_update(&stored, "new-key", remove),
        update("new-key", removed(), false)
      );
      assert_eq!(
        key_update(&stored, &format!("new-key.{other}"), remove),
        update(&format!("new-key.{other}"), replaced(), false)
      );
      assert_eq!(
        key_update(&unpinned, "new-key", remove),
        update("new-key", PostQuantumChange::None, false)
      );
      // An empty key clears.
      let cleared = key_update(&stored, "", remove);
      assert_eq!(cleared, update("", removed(), false));
      assert_eq!(
        cleared.log(),
        format!(
          "Public key cleared. Post-quantum key removed (was {pinned})."
        )
      );
      let cleared = key_update(&unpinned, "", remove);
      assert_eq!(cleared, update("", PostQuantumChange::None, false));
      assert_eq!(cleared.log(), "Public key cleared.");
    }

    // The next key of the Server's rotation, given alone: the
    // post-quantum key pinned for it stays as well.
    let rotating = ServerInfo {
      pending_public_key: String::from("next"),
      pending_public_key_post_quantum: other.clone(),
      ..stored.clone()
    };
    assert_eq!(
      key_update(&rotating, "next", false),
      update(&format!("next.{other}"), replaced(), true)
    );
    assert_eq!(
      key_update(&rotating, "next", true),
      update("next", removed(), false)
    );
    assert_eq!(
      key_update(&rotating, "key", false),
      update(
        &format!("key.{pinned}"),
        PostQuantumChange::Kept(pinned.clone()),
        true
      )
    );

    // A saved fingerprint which reads as none (the database edited
    // by hand) is one nothing proves: kept as it is, key and
    // fingerprint apart, until it is removed on purpose.
    let broken = ServerInfo {
      public_key_post_quantum: String::from("not-a-fingerprint"),
      ..stored.clone()
    };
    let kept = key_update(&broken, "key", false);
    assert_eq!(kept.key().public_key, "key");
    assert_eq!(kept.key().post_quantum, "not-a-fingerprint");
    assert!(kept.not_removed);
    assert_eq!(
      key_update(&broken, "key", true).key().post_quantum,
      ""
    );
  }

  /// `UpdateServerPublicKey` refuses a key with a fingerprint which
  /// the Core config's 'periphery_public_keys' give otherwise, with
  /// `400` and a text which names the config field: the confirm
  /// button can't save a pair no login is accepted with.
  #[test]
  fn a_public_key_the_core_config_contradicts_is_not_saved() {
    let generate =
      || EncodedKeyPair::generate(PkiKind::Mutual).unwrap();
    let hybrid = |pair: &EncodedKeyPair| {
      pair.hybrid_public_key(PkiKind::Mutual).unwrap()
    };
    let (listed_pair, other_pair) = (generate(), generate());
    let listed_key = hybrid(&listed_pair);
    // The same X25519 key with the post-quantum key of another one.
    let contradicting = HybridPublicKey {
      public_key: listed_pair.public.clone(),
      post_quantum: hybrid(&other_pair).post_quantum,
    };
    let listed = [
      HybridPublicKey::classical(listed_pair.public.clone()),
      listed_key.clone(),
    ];
    let e = public_key_to_save(
      &format!(" {contradicting}\n"),
      Some(&listed),
    )
    .err()
    .unwrap();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
    let text = format!("{:#}", e.error);
    assert!(text.contains("'periphery_public_keys'"), "{text}");
    assert!(
      text
        .contains(listed_key.post_quantum.as_ref().unwrap().as_str()),
      "{text}"
    );
    // The listed pair, the key alone, another key, or no list.
    for (given, listed) in [
      (listed_key.to_string(), Some(listed.as_slice())),
      (listed_pair.public.to_string(), Some(listed.as_slice())),
      (hybrid(&other_pair).to_string(), Some(listed.as_slice())),
      (String::new(), Some(listed.as_slice())),
      (contradicting.to_string(), None),
    ] {
      assert_eq!(
        public_key_to_save(&given, listed).ok().unwrap(),
        given
      );
    }
    // What is no key is refused as before.
    let e = public_key_to_save("not a key", Some(&listed))
      .err()
      .unwrap();
    assert_eq!(e.status, StatusCode::BAD_REQUEST);
  }

  /// K-C-1: rotating one Server whose Periphery key file can't be
  /// rotated where it is says so plainly, with why: a failed Update.
  #[test]
  fn a_key_file_which_cannot_be_rotated_fails_the_explicit_rotation()
  {
    let mut update = Update::default();
    push_rotation_log(
      &mut update,
      ServerKeyRotation::KeyFileNotRotatable(String::from(
        "Periphery's key file \"/run/secrets/periphery_key\" is a single file mount it can't write",
      )),
    );
    update.finalize();
    assert!(!update.success);
    let log = &update.logs[0];
    assert!(
      log.stderr.contains("can't be rotated"),
      "{}",
      log.stderr
    );
    assert!(log.stderr.contains("/run/secrets/periphery_key"));

    let mut update = Update::default();
    push_rotation_log(&mut update, ServerKeyRotation::NotRotatable);
    update.finalize();
    assert!(update.success);
  }
}
