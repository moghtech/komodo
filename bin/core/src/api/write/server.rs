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
use mogh_pki::{PkiKind, SpkiPublicKey};
use mogh_resolver::Resolve;
use periphery_client::api;
use reqwest::StatusCode;

use crate::{
  helpers::{
    reachable_periphery_client,
    update::{add_update, make_update, update_update},
  },
  permission::{
    get_check_permissions, get_user_permission_on_resource,
  },
  resource::{
    self, ServerKeyRotation, check_key_free, key_pin_lock,
    lock_key_rotation, rotate_server_keys, update_server_public_key,
  },
};

use super::WriteArgs;

/// A Server public key as a user gives it, in the form the Periphery
/// login compares keys by (base64 spki der). PEM is taken as well,
/// and what is no X25519 public key is refused: stored as given, it
/// could never match the key Periphery logs in with. Empty stays
/// empty (no key pinned).
fn normalize_public_key(
  public_key: &str,
) -> mogh_error::Result<String> {
  let public_key = public_key.trim();
  if public_key.is_empty() {
    return Ok(String::new());
  }
  Ok(
    SpkiPublicKey::from_maybe_pem(PkiKind::Mutual, public_key)
      .context("Invalid Server public key")
      .status_code(StatusCode::BAD_REQUEST)?
      .into_inner(),
  )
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
      check_key_free(public_key, None, user).await?;
    }
    resource::create::<Server>(
      &self.name,
      self.config,
      public_key.map(|public_key| ServerInfo {
        public_key,
        ..Default::default()
      }),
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
      check_key_free(public_key, None, user).await?;
    }

    resource::create::<Server>(
      &self.name,
      copied_config(source.config, can_write),
      public_key.map(|public_key| ServerInfo {
        public_key,
        ..Default::default()
      }),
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

    let public_key = normalize_public_key(&self.public_key)?;

    {
      // The check and the write under one lock, as a first login's
      // pin does: a key can't be given to two Servers at once.
      let _pin = key_pin_lock().lock().await;
      // Saving the key the Server has is no change, also when another
      // Server shares it (pinned before the check existed).
      if public_key != server.info.public_key {
        check_key_free(&public_key, Some(&server.id), &args.user)
          .await?;
      }
      update_server_public_key(&server.id, &public_key).await?;
    }

    let mut update =
      make_update(&server, Operation::UpdateServerKey, &args.user);

    update.push_simple_log(
      "Update Server Public Key",
      format!("Public key updated to {}", bold(&public_key)),
    );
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
    let key =
      EncodedKeyPair::generate(PkiKind::Mutual).unwrap().public;
    let stored = |given: &str| normalize_public_key(given).unwrap();
    assert_eq!(stored(key.as_str()), key.as_str());
    assert_eq!(stored(&format!("  {key}\n")), key.as_str());
    assert_eq!(stored(&key.as_pem()), key.as_str());
    // No key pinned.
    assert_eq!(stored(""), "");
    assert_eq!(stored("  \n"), "");

    // What can never match a login is refused, not stored.
    let signature_key =
      EncodedKeyPair::generate(PkiKind::Signature).unwrap().public;
    for given in [signature_key.as_str(), "not a key", "AAAA"] {
      let e = normalize_public_key(given).err().unwrap();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{given}");
    }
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
