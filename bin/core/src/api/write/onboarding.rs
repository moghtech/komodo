use anyhow::{Context, anyhow};
use database::mungos::mongodb::bson::{Document, doc};
use komodo_client::{
  api::write::{
    CreateOnboardingKey, CreateOnboardingKeyResponse,
    DeleteOnboardingKey, DeleteOnboardingKeyResponse,
    UpdateOnboardingKey, UpdateOnboardingKeyResponse,
  },
  entities::{komodo_timestamp, onboarding_key::OnboardingKey},
};
use mogh_error::{AddStatusCode, AddStatusCodeError};
use mogh_pki::EncodedKeyPair;
use mogh_resolver::Resolve;
use reqwest::StatusCode;

use crate::{
  api::write::WriteArgs,
  helpers::{
    query::get_all_tags, status::conflict_on_duplicate,
    user::check_can_make_credentials,
  },
  state::db_client,
};

/// The refusal of a chosen onboarding private key mogh_pki doesn't
/// take as a key given inline (see [onboarding_key_pair]), naming the
/// forms it takes and never the value.
const INVALID_CHOSEN_KEY: &str = "Invalid onboarding private key: give it as PKCS#8 (PEM or base64 DER, as 'km key gen' or 'openssl genpkey -algorithm X25519' write it) or exactly 32 raw bytes, or leave it empty to have one generated";

/// The onboarding key pair of a create ([onboarding_key_pair]).
#[derive(Debug)]
struct OnboardingKeyPair {
  /// The private key, handed back once.
  private_key: String,
  /// The public key Core stores.
  public_key: String,
  /// The fingerprint of the post-quantum key the private key
  /// carries, stored with the public key
  /// ([OnboardingKey::post_quantum]): a Periphery onboarding with
  /// the key has to prove it too. Empty for a private key without
  /// one.
  post_quantum: String,
}

/// The onboarding key pair of a create.
///
/// A chosen private key (`chosen`, given in the UI or with
/// `km create onboarding-key -k`) is parsed as mogh_pki parses a key
/// given inline ([EncodedKeyPair::from_inline_key]): PKCS#8 (PEM, or
/// base64 DER) or exactly 32 raw bytes, used as given. mogh_pki's
/// lenient parse ([EncodedKeyPair::from_private_key]) also takes a
/// shorter value as the raw key itself, zero padded and with no key
/// derivation, so `prod` or the Server's name would be an onboarding
/// key anyone can find by trying values (offline against the public
/// key, or against Core's Periphery login), and onboard a Periphery
/// of their own with (or, with `privileged`, take over an existing
/// Server's identity). A value reading as the path of a key file is
/// refused too, rather than taken as the key its text makes. Every
/// refusal is a `400` with [INVALID_CHOSEN_KEY] and mogh_pki's
/// reason, never the value. An empty one is no choice: a key is
/// generated.
///
/// The generated key is one as `km key gen` makes it (PKCS#8, base64
/// DER), which carries a post-quantum key: its fingerprint is stored
/// with the public key, so somebody who broke the X25519 key alone
/// can't onboard with it. A Periphery before v2.4 can't read such a
/// key: for one, a key of 32 raw bytes is chosen, which is its
/// X25519 key alone (so is a chosen PKCS#8 key without a
/// post-quantum key).
fn onboarding_key_pair(
  chosen: Option<String>,
) -> mogh_error::Result<OnboardingKeyPair> {
  let mutual = mogh_pki::PkiKind::Mutual;
  let chosen =
    chosen.filter(|private_key| !private_key.trim().is_empty());
  let (private_key, pair) = match chosen {
    Some(private_key) => {
      let pair =
        EncodedKeyPair::from_inline_key(mutual, &private_key)
          .map_err(|e| {
            e.context(INVALID_CHOSEN_KEY)
              .status_code(StatusCode::BAD_REQUEST)
          })?;
      (private_key, pair)
    }
    None => {
      let pair = EncodedKeyPair::generate(mutual)?;
      (pair.private().to_string(), pair)
    }
  };
  let post_quantum = pair
    .hybrid_public_key(mutual)?
    .post_quantum
    .map(|fingerprint| fingerprint.into_inner())
    .unwrap_or_default();
  Ok(OnboardingKeyPair {
    private_key,
    public_key: pair.public.into_inner(),
    post_quantum,
  })
}

impl Resolve<WriteArgs> for CreateOnboardingKey {
  #[instrument(
    "CreateOnboardingKey",
    skip_all,
    fields(
      operator = admin.id,
      name = self.name,
      expires = self.expires,
      tags = format!("{:?}", self.tags),
      copy_server = self.copy_server,
      create_builder = self.create_builder,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<CreateOnboardingKeyResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    check_can_make_credentials(admin)?;
    let OnboardingKeyPair {
      private_key,
      public_key,
      post_quantum,
    } = onboarding_key_pair(self.private_key)?;
    let tags = if self.tags.is_empty() {
      self.tags
    } else {
      // fix_tags by ensuring existence, and force replace with tag name.
      let all_tags = get_all_tags(None).await?;
      self
        .tags
        .into_iter()
        .filter_map(|tag| {
          let tag =
            all_tags.iter().find(|t| t.id == tag || t.name == tag)?;
          Some(tag.name.clone())
        })
        .collect()
    };
    let onboarding_key = OnboardingKey {
      public_key,
      post_quantum,
      name: self.name,
      enabled: true,
      onboarded: Default::default(),
      created_at: komodo_timestamp(),
      expires: self.expires,
      tags,
      privileged: self.privileged,
      copy_server: self.copy_server,
      create_builder: self.create_builder,
    };
    let db = db_client();
    // Create the key
    db.onboarding_keys
      .insert_one(&onboarding_key)
      .await
      .map_err(|e| {
        // A private key given twice.
        conflict_on_duplicate(e, || {
          String::from(
            "An onboarding key with this public key already exists",
          )
        })
      })
      .context(
        "Failed to create Server onboarding key on database",
      )?;
    let created = db
      .onboarding_keys
      .find_one(doc! { "public_key": &onboarding_key.public_key })
      .await
      .context("Failed to query database for Server onboarding keys")?
      .context(
        "No Server onboarding key found on database after create",
      )?;
    Ok(CreateOnboardingKeyResponse {
      private_key,
      created,
    })
  }
}

//

impl Resolve<WriteArgs> for UpdateOnboardingKey {
  #[instrument(
    "UpdateOnboardingKey",
    skip_all,
    fields(
      operator = admin.id,
      public_key = self.public_key,
      update = format!("{:?}", self),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<UpdateOnboardingKeyResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }

    let query = doc! { "public_key": &self.public_key };

    // No changes
    if self.is_none() {
      return db_client()
        .onboarding_keys
        .find_one(query)
        .await
        .context("Failed to query database for onboarding key")?
        .context("No matching onboarding key found")
        .status_code(StatusCode::NOT_FOUND);
    }

    let mut update = Document::new();

    if let Some(enabled) = self.enabled {
      update.insert("enabled", enabled);
    }

    if let Some(name) = self.name {
      update.insert("name", name);
    }

    if let Some(expires) = self.expires {
      update.insert("expires", expires);
    }

    if let Some(tags) = self.tags {
      let tags = if tags.is_empty() {
        tags
      } else {
        // fix_tags by ensuring existence, and force replace with tag name.
        let all_tags = get_all_tags(None).await?;
        tags
          .into_iter()
          .filter_map(|tag| {
            let tag = all_tags
              .iter()
              .find(|t| t.id == tag || t.name == tag)?;
            Some(tag.name.clone())
          })
          .collect()
      };
      update.insert("tags", tags);
    }

    if let Some(privileged) = self.privileged {
      update.insert("privileged", privileged);
    }

    if let Some(copy_server) = self.copy_server {
      update.insert("copy_server", copy_server);
    }

    if let Some(create_builder) = self.create_builder {
      update.insert("create_builder", create_builder);
    }

    db_client()
      .onboarding_keys
      .update_one(query.clone(), doc! { "$set": update })
      .await
      .context("Failed to update onboarding key on database")?;

    db_client()
      .onboarding_keys
      .find_one(query)
      .await
      .context("Failed to query database for onboarding key")?
      .context("No matching onboarding key found")
      .status_code(StatusCode::NOT_FOUND)
  }
}

//

impl Resolve<WriteArgs> for DeleteOnboardingKey {
  #[instrument(
    "DeleteOnboardingKey",
    skip_all,
    fields(
      operator = admin.id,
      public_key = self.public_key,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user: admin, .. }: &WriteArgs,
  ) -> mogh_error::Result<DeleteOnboardingKeyResponse> {
    if !admin.admin {
      return Err(
        anyhow!("This call is admin only")
          .status_code(StatusCode::FORBIDDEN),
      );
    }
    let db = db_client();
    let query = doc! { "public_key": &self.public_key };
    let creation_key = db
      .onboarding_keys
      .find_one(query.clone())
      .await
      .context("Failed to query database for Server onboarding keys")?
      .context("Server onboarding key matching provided public key not found")
      .status_code(StatusCode::NOT_FOUND)?;
    db.onboarding_keys.delete_one(query).await.context(
      "Failed to delete Server onboarding key from database",
    )?;
    Ok(creation_key)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A chosen private key must be PKCS#8 or exactly 32 raw bytes: a
  /// shorter one (zero padded into the key itself) or a path is a 400
  /// naming the accepted forms, never the value (L2-3). Without one,
  /// the generated key is used.
  #[test]
  fn chosen_onboarding_keys_must_be_full_keys() {
    let mutual = mogh_pki::PkiKind::Mutual;
    for weak in [
      "prod",
      "my-server",
      "0123456789abcdef0123456789abcde",
      "./keys/onboarding.key",
      "/etc/komodo/keys/onboarding.key",
    ] {
      let e =
        onboarding_key_pair(Some(weak.to_string())).unwrap_err();
      assert_eq!(e.status, StatusCode::BAD_REQUEST, "{weak}");
      let message = format!("{:#}", e.error);
      assert!(message.contains(INVALID_CHOSEN_KEY), "{message}");
      assert!(!message.contains(weak), "{message}");
    }
    // PKCS#8, as `km key gen` writes it: its own public key, and
    // the fingerprint of the post-quantum key it carries.
    let generated = EncodedKeyPair::generate(mutual).unwrap();
    let hybrid = generated.hybrid_public_key(mutual).unwrap();
    let fingerprint = hybrid.post_quantum.clone().unwrap();
    for private_key in
      [generated.private().to_string(), generated.private.as_pem()]
    {
      let pair =
        onboarding_key_pair(Some(private_key.clone())).unwrap();
      assert_eq!(pair.private_key, private_key);
      assert_eq!(pair.public_key, generated.public());
      assert_eq!(pair.post_quantum, fingerprint.as_str());
    }
    // PKCS#8 without a post-quantum key (`openssl genpkey -algorithm
    // X25519`): the X25519 key alone.
    let classical = EncodedKeyPair::from_private_key(
      mutual,
      "0123456789abcdef0123456789abcdeX",
    )
    .unwrap();
    let pair =
      onboarding_key_pair(Some(classical.private().to_string()))
        .unwrap();
    assert_eq!(pair.private_key, classical.private());
    assert_eq!(pair.public_key, classical.public());
    assert_eq!(pair.post_quantum, "");
    // Exactly 32 raw bytes, used as given: Periphery's lenient parse
    // of the same value makes the same key. No post-quantum key: the
    // key a Periphery before v2.4 can onboard with.
    let raw = "0123456789abcdef0123456789abcdef";
    let pair = onboarding_key_pair(Some(raw.to_string())).unwrap();
    assert_eq!(pair.private_key, raw);
    let lenient =
      EncodedKeyPair::from_private_key(mutual, raw).unwrap();
    assert_eq!(pair.public_key, lenient.public());
    assert_eq!(pair.post_quantum, "");
    // None or blank: a generated key with a post-quantum key, which
    // the public key and the fingerprint match as Periphery reads
    // the private key.
    for chosen in
      [None, Some(String::new()), Some(String::from("  "))]
    {
      let pair = onboarding_key_pair(chosen).unwrap();
      let read =
        EncodedKeyPair::from_private_key(mutual, &pair.private_key)
          .unwrap();
      assert_eq!(pair.public_key, read.public());
      let fingerprint =
        read.hybrid_public_key(mutual).unwrap().post_quantum.expect(
          "a generated onboarding key has a post-quantum key",
        );
      assert_eq!(pair.post_quantum, fingerprint.as_str());
      // One line of base64, as it goes into a config or a command.
      assert!(
        pair
          .private_key
          .chars()
          .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)),
        "{}",
        pair.private_key
      );
    }
  }
}
