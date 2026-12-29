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
  /// `public_key` when Periphery's key isn't rotated: a private key
  /// given inline (not a key file), or a key file which can't be
  /// rotated where it is (`not_rotatable`).
  pub next_public_key: String,
  /// Why Periphery's key file can't be rotated where it is, when it
  /// can't: eg. it is in a read-only directory (a docker / kubernetes
  /// secret), or it is a single file mount Periphery can't write.
  /// Nothing was written; Core skips the Server.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub not_rotatable: Option<String>,
}

/// Switches Periphery to the next key of [BeginPrivateKeyRotation],
/// once Core stored its public key: Periphery logs in with it from
/// then on. Committing the key Periphery already uses succeeds (a
/// commit whose response didn't arrive), any other key is refused.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(CommitPrivateKeyRotationResponse)]
#[error(anyhow::Error)]
pub struct CommitPrivateKeyRotation {
  /// The next public key, as [BeginPrivateKeyRotation] returned it.
  pub public_key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommitPrivateKeyRotationResponse {
  /// Set when Periphery couldn't put the next key in place of its
  /// key file (one which only shows at the switch, eg. a read-only
  /// single file mount): it aborted the rotation (the next key is
  /// gone), and keeps logging in with its current key. Core drops the
  /// next key it stored. Says why.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub aborted: Option<String>,
}

//

/// The single phase Core key rotation of Cores before the two phase
/// one ([PrepareCorePublicKeyRotation]): Periphery replaces the pin of
/// the Core rotating with `public_key` at once. Kept so an older Core
/// can still rotate its key with a newer Periphery.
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

//

/// Phase 1 of a Core key rotation (Core from v2.4 on): Periphery adds
/// Core's next public key to the keys it accepts, beside the pin of
/// the Core rotating (`<pin file>.next`), and keeps accepting the
/// current one. So whichever side restarts before the commit, Core
/// (still on its current key) logs in. Repeating it is a no-op; the
/// next key of an earlier rotation which wasn't committed is replaced.
/// A pin set inline in the config (not a file) can't be prepared.
///
/// Replaces the single phase [RotateCorePublicKey] for these Cores:
/// Core and Periphery are upgraded together, as a Periphery which
/// doesn't know the request aborts the rotation.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct PrepareCorePublicKeyRotation {
  /// Core's next public key.
  pub public_key: String,
  /// The key of the Core rotating, which `public_key` replaces at
  /// the commit: it names the pin file (a Periphery trusting several
  /// Cores keeps the others).
  pub previous_public_key: String,
}

/// Phase 2 of a Core key rotation: Core switched to its next key.
/// Periphery makes it the pin, and no longer accepts the previous
/// key. One whose commit doesn't arrive does the same at Core's first
/// login with the next key. Repeating it is a no-op.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct CommitCorePublicKeyRotation {
  /// Core's new public key, as prepared.
  pub public_key: String,
}

/// Core aborted its key rotation (a Server couldn't prepare): Periphery
/// forgets the next key it prepared. Nothing else changes.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct AbortCorePublicKeyRotation {
  /// The next public key, as prepared.
  pub public_key: String,
}
