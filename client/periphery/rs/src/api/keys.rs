use komodo_client::entities::NoData;
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};

//

/// Begins a rotation of Periphery's private key, the first of its
/// two phases: Periphery generates its next key pair (beside its key
/// file, as `<key file>.next`), or resumes the one a rotation which
/// wasn't committed left there, and keeps logging in with its current
/// key. Core stores the next public key as one it accepts too, then
/// switches Periphery to it with [CommitPrivateKeyRotation]. A
/// response which doesn't arrive, or a database write which fails,
/// leaves Periphery on the key Core has.
///
/// Replaces the single phase `RotatePrivateKey` of earlier versions,
/// which switched Periphery before Core had the key: Core and
/// Periphery are upgraded together, as each refuses the other's
/// request (no key changes).
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(BeginPrivateKeyRotationResponse)]
#[error(anyhow::Error)]
pub struct BeginPrivateKeyRotation {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeginPrivateKeyRotationResponse {
  /// The public key Periphery logs in with until the commit.
  pub public_key: String,
  /// The public key Periphery switches to on the commit. The same as
  /// `public_key` when Periphery's private key isn't a key file
  /// (given inline), which isn't rotated.
  pub next_public_key: String,
}

/// Switches Periphery to the next key of [BeginPrivateKeyRotation],
/// once Core stored its public key: Periphery logs in with it from
/// then on. Committing the key Periphery already uses succeeds (a
/// commit whose response didn't arrive), any other key is refused.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct CommitPrivateKeyRotation {
  /// The next public key, as [BeginPrivateKeyRotation] returned it.
  pub public_key: String,
}

//

#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct RotateCorePublicKey {
  /// The new Core public key.
  pub public_key: String,
  /// The key of the Core rotating, which the new key replaces:
  /// Periphery rewrites the pin file holding it, and leaves the pins
  /// of other Cores alone. Cores before v2.4 don't send it, then only
  /// a single pin file is rewritten.
  #[serde(default)]
  pub previous_public_key: Option<String>,
}
