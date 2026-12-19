use std::sync::Arc;

use axum::{Router, http::HeaderMap};
use database::encryption::FieldId;
use komodo_client::entities::resource::Resource;
use mogh_cache::CloneCache;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::{encryption, resource::KomodoResource};

mod integrations;
mod resources;
mod router;

use integrations::*;

pub fn router() -> Router {
  Router::new()
    .nest("/github", router::router::<github::Github>())
    .nest("/gitlab", router::router::<gitlab::Gitlab>())
}

type ListenerLockCache = CloneCache<String, Arc<Mutex<()>>>;

/// Implemented for all resources which can recieve webhook.
trait CustomSecret: KomodoResource {
  /// The field the webhook secret is encrypted as.
  const WEBHOOK_SECRET: FieldId;

  /// The webhook secret as stored (encrypted).
  fn stored_custom_secret(
    resource: &Resource<Self::Config, Self::Info>,
  ) -> &str;

  /// The decrypted webhook secret.
  /// Empty if the resource doesn't configure one.
  fn custom_secret(
    resource: &Resource<Self::Config, Self::Info>,
  ) -> anyhow::Result<Zeroizing<String>> {
    encryption::open(
      Self::stored_custom_secret(resource),
      Self::WEBHOOK_SECRET,
      &resource.id,
    )
  }
}

/// Implemented on the integration struct, eg [integrations::github::Github]
trait VerifySecret {
  fn verify_secret(
    headers: &HeaderMap,
    body: &str,
    custom_secret: &str,
  ) -> anyhow::Result<()>;
}

/// Implemented on the integration struct, eg [integrations::github::Github]
trait ExtractBranch {
  /// The `ref` the push is to (eg. `refs/heads/main`).
  fn extract_ref(body: &str) -> anyhow::Result<String>;

  /// The branch the push is to, `None` for a push of another kind
  /// of ref (a tag), see [branch_of_ref].
  fn extract_branch(body: &str) -> anyhow::Result<Option<String>> {
    Ok(branch_of_ref(&Self::extract_ref(body)?).map(str::to_string))
  }

  /// Whether the webhook body's push is to the branch `expected`.
  /// A mismatch (or a push of a tag) is routine and only logged at
  /// debug; errors only when the body has no ref.
  fn branch_matches(
    body: &str,
    expected: &str,
  ) -> anyhow::Result<bool> {
    match Self::extract_branch(body)? {
      Some(branch) if branch == expected => Ok(true),
      Some(branch) => {
        debug!(
          "Ignoring webhook | push to branch '{branch}' does not match expected branch '{expected}'"
        );
        Ok(false)
      }
      None => {
        debug!(
          "Ignoring webhook | push of a ref which is no branch, expected branch '{expected}'"
        );
        Ok(false)
      }
    }
  }
}

/// The branch of a pushed `ref`: without its leading `refs/heads/`,
/// and only that one. The branch `mairefs/heads/n` (a valid name,
/// pushed as `refs/heads/mairefs/heads/n`) is not `main`, which
/// removing every `refs/heads/` made it: anyone who could push any
/// branch could fire the webhooks filtered to another one. A ref of
/// another kind (`refs/tags/v1`, notes) is no branch.
fn branch_of_ref(git_ref: &str) -> Option<&str> {
  git_ref
    .strip_prefix("refs/heads/")
    .filter(|branch| !branch.is_empty())
}

/// For Procedures and Actions, incoming webhook
/// can be triggered by any branch by using `__ANY__`
/// as the branch in the webhook URL.
const ANY_BRANCH: &str = "__ANY__";

#[cfg(test)]
mod tests {
  use super::*;

  fn push(git_ref: &str) -> String {
    serde_json::json!({ "ref": git_ref, "after": "abc123" })
      .to_string()
  }

  /// Only the leading `refs/heads/` comes off: a branch whose name
  /// holds `refs/heads/` again is not the branch it would read as
  /// with every `refs/heads/` removed, and a tag is no branch.
  #[test]
  fn only_the_leading_refs_heads_makes_a_branch() {
    assert_eq!(branch_of_ref("refs/heads/main"), Some("main"));
    assert_eq!(
      branch_of_ref("refs/heads/feature/refs/heads/x"),
      Some("feature/refs/heads/x")
    );
    assert_eq!(
      branch_of_ref("refs/heads/mairefs/heads/n"),
      Some("mairefs/heads/n")
    );
    assert_eq!(branch_of_ref("refs/tags/v1"), None);
    assert_eq!(branch_of_ref("refs/notes/commits"), None);
    assert_eq!(branch_of_ref("main"), None);
    assert_eq!(branch_of_ref("refs/heads/"), None);
  }

  #[test]
  fn pushes_match_their_own_branch_only() {
    for check in [
      github::Github::branch_matches,
      gitlab::Gitlab::branch_matches,
    ] {
      assert!(check(&push("refs/heads/main"), "main").unwrap());
      assert!(
        !check(&push("refs/heads/mairefs/heads/n"), "main").unwrap()
      );
      assert!(!check(&push("refs/tags/main"), "main").unwrap());
      assert!(!check(&push("refs/heads/dev"), "main").unwrap());
      assert!(check("{}", "main").is_err());
    }
  }
}
