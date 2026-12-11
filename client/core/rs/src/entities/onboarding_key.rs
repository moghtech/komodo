use serde::{Deserialize, Serialize};
use typeshare::typeshare;

use super::I64;

/// An public key used to authenticate new Periphery -> Core connections
/// to join Komodo as a newly created Server.
///
/// Server onboarding keys correspond to private / public key pairs.
/// While the public key is stored, the private key will only be returned to the user,
/// The private key will not be stored or available afterwards, just like the api key "secret".
#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
  feature = "mongo",
  derive(mongo_indexed::derive::MongoIndexed)
)]
pub struct OnboardingKey {
  /// Unique public key associated the creation private key.
  #[cfg_attr(feature = "mongo", unique_index)]
  pub public_key: String,

  /// The fingerprint of the post-quantum (ML-DSA-65) key of the
  /// private key, when it has one: a key Komodo generated from v2.4
  /// on, or a chosen PKCS#8 key which carries one (`km key gen`).
  /// A login with the onboarding key has to prove it too, which
  /// takes Periphery v2.4 or newer. Empty for a key without one:
  /// the X25519 key alone is accepted.
  #[serde(default)]
  pub post_quantum: String,

  /// Disable the onboarding key when not in use.
  // Checked on the key found by `public_key`, not queried.
  #[serde(default)]
  pub enabled: bool,

  /// Expiry of key, or 0 if never expires
  // Checked on the key found by `public_key`, not queried.
  #[serde(default)]
  pub expires: I64,

  /// Name associated with the api key for management
  #[serde(default)]
  pub name: String,

  /// The [Server](crate::entities::server::Server) ids onboarded by this Creation Key
  #[serde(default)]
  pub onboarded: Vec<String>,

  /// Timestamp of key creation
  #[serde(default)]
  pub created_at: I64,

  /// Default tags to give to Servers created with this key, by name
  /// (renaming a tag renames it here, deleting one removes it).
  #[serde(default)]
  pub tags: Vec<String>,

  /// Allows the Onboarding Key to be used to:
  ///
  /// 1. Enable a disabled Server
  /// 2. Remove Server 'address' configuration, allowing Periphery -> Core connection.
  /// 3. Update existing Server's public keys.
  #[serde(default)]
  pub privileged: bool,

  /// Optional. If specified, copy this Server config when initializing
  /// the Server.
  #[serde(default)]
  pub copy_server: String,

  /// Also create a Builder for the Server.
  #[serde(default)]
  pub create_builder: bool,
}
