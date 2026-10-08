use std::path::PathBuf;

use anyhow::Context;
use komodo_client::entities::{
  NoData, config::periphery::PeripheryConfig,
};
use mogh_pki::{PkiKind, SpkiPublicKey};
use mogh_resolver::Resolve;
use periphery_client::api::keys::{
  RotateCorePublicKey, RotatePrivateKey, RotatePrivateKeyResponse,
};

use crate::{
  config::periphery_config,
  state::{core_public_keys, periphery_keys},
};

/// The file the Core public key is pinned in, which a Core key
/// rotation rewrites: the first `file:` entry of the spec in use.
/// That includes the default pin of a Periphery -> Core connection
/// (`keys/core.pub`): left out, such a Periphery kept the old key
/// pinned and refused Core from then on.
fn core_public_key_pin(config: &PeripheryConfig) -> Option<PathBuf> {
  config
    .core_public_keys_spec()?
    .iter()
    .find_map(|public_key| public_key.strip_prefix("file:"))
    .map(PathBuf::from)
}

//

impl Resolve<crate::api::Args> for RotatePrivateKey {
  #[instrument(
    "RotatePrivateKey",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<RotatePrivateKeyResponse> {
    let public_key = periphery_keys().rotate().await?.into_inner();
    info!("New Public Key: {public_key}");
    Ok(RotatePrivateKeyResponse { public_key })
  }
}

//

impl Resolve<crate::api::Args> for RotateCorePublicKey {
  #[instrument(
    "RotateCorePublicKey",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<NoData> {
    // Checked before it is pinned: a pin file which doesn't load
    // stops a Periphery server at every start.
    let public_key = SpkiPublicKey::from_maybe_pem(
      PkiKind::Mutual,
      &self.public_key,
    )
    .context("Invalid Core public key")?;

    if let Some(path) = core_public_key_pin(periphery_config()) {
      // Check equality at path before trying to rewrite.
      match SpkiPublicKey::from_file(PkiKind::Mutual, &path) {
        Ok(existing) if existing == public_key => {}
        _ => public_key.write_pem_async(&path).await?,
      }
      core_public_keys().refresh();
    }

    // Keys pinned in the config itself can't be rewritten from
    // here. Core is told, rather than answered as if its next login
    // would be accepted.
    let pinned = core_public_keys().load();
    if !pinned.is_empty() && !pinned.contains(&public_key) {
      return Err(anyhow::anyhow!(
        "The Core public keys of this Periphery are set in its config ('core_public_keys'), not in a file it can update: add the new key there"
      ));
    }

    Ok(NoData {})
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The pin a Core key rotation rewrites is the one the login
  /// checks, also when it is the default of an outbound Periphery.
  #[test]
  fn the_core_public_key_pin_follows_the_spec_in_use() {
    // Periphery -> Core, no keys configured: the default pin.
    let outbound = PeripheryConfig {
      core_addresses: vec![String::from("wss://komodo.example.com")],
      root_directory: PathBuf::from("/etc/komodo"),
      ..Default::default()
    };
    assert!(!outbound.server_enabled());
    assert_eq!(
      core_public_key_pin(&outbound),
      Some(PathBuf::from("/etc/komodo/keys/core.pub"))
    );

    // Configured keys: the first file among them.
    let configured = PeripheryConfig {
      core_public_keys: Some(vec![
        String::from("MCowBQYDK2VuAyEA"),
        String::from("file:/keys/a.pub"),
        String::from("file:/keys/b.pub"),
      ]),
      ..outbound.clone()
    };
    assert_eq!(
      core_public_key_pin(&configured),
      Some(PathBuf::from("/keys/a.pub"))
    );
    // Only inline keys: nothing to rewrite.
    let inline = PeripheryConfig {
      core_public_keys: Some(vec![String::from("MCowBQYDK2VuAyEA")]),
      ..outbound
    };
    assert_eq!(core_public_key_pin(&inline), None);

    // A Periphery server without keys has the default pin too.
    let server = PeripheryConfig::default();
    assert!(server.server_enabled());
    assert_eq!(
      core_public_key_pin(&server),
      Some(PathBuf::from("/etc/komodo/keys/core.pub"))
    );
  }
}
