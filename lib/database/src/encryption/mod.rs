//! At-rest encryption of the secrets Core stores in the database.
//!
//! Secrets are envelope encrypted under the one configured
//! `encryption_key`, and the stored form names that key by id
//! (`enc:v1:<key id>:<envelope>`). So a rotation (the previous
//! keys: `last_encryption_key`, or the key a runtime rotation kept
//! beside the key file) can tell which values still need
//! rewrapping, and a value under a key which is not configured is
//! reported by id rather than failing as garbage.
//!
//! - `format`: the stored form, key ids, seal / open / rewrap
//!   ([EncryptionKeys]), as text and as bytes ([SealedBytes]).
//! - [fields]: the encrypted fields and their associated data.
//! - `sweep`: census and migration of the stored values
//!   ([census], [sweep()]).
//! - [updates]: the texts of the Updates, which are sealed together
//!   per Update (compressed, as bytes: `sealed`), rewrapped by a
//!   rotation ([updates::rewrap_updates]) and sealed from their own
//!   places on each start ([updates::seal_updates]).
//! - [pin]: how both pin a value as read in a write's
//!   compare-and-swap filter, small whatever the value's size.

pub mod fields;
mod format;
pub mod pin;
mod sweep;
pub mod updates;

pub use fields::FieldId;
pub use format::*;
pub use sweep::*;
