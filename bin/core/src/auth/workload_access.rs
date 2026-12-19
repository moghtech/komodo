//! Keeps the tokens of workload users (see [workload](super::workload))
//! from outliving the access of their rule.
//!
//! The rule and its issuer define the user ([super::workload::sync_workload_users]
//! applies them to it), and request authentication only reads the
//! user. Two checks cover what the user alone can't tell:
//!
//! - **Out of sync issuers**: when syncing the users of a trusted
//!   issuer fails (on startup, or after an update of the issuer), its
//!   users may still have the access the rule had before, eg. stay
//!   enabled after the rule was disabled, or keep groups it no longer
//!   grants. Until a background retry syncs them, their tokens are
//!   refused (`503`), and so are the token exchanges of the issuer.
//!   The auth server stores and syncs an update of the issuer in a
//!   task of its own, which a request ending early (the client
//!   disconnected) doesn't stop. An update whose store reported an
//!   error is not synced by it, though it may have been written: the
//!   issuer is marked out of sync, and the retry syncs its users with
//!   the issuer as stored ([update_store_failed]). When the
//!   issuers can't even be listed (on startup), every workload user is
//!   refused until they can. Only the out of sync issuers are synced
//!   again, each under its lock, with the issuer read fresh once the
//!   lock is held, like an update of the issuer. This state is kept
//!   in the Core process's memory (one Core per database).
//!
//!   The refusal of a request (or websocket login) doesn't count as
//!   a failed authentication against the client's auth rate limit
//!   ([OutOfSync]: a `503`, marked uncounted), it can last minutes.
//! - **The rule, on every request**: the issuer and the rule of the
//!   user must still exist and be enabled, and the user can only be
//!   an admin if the rule makes it one (`401` otherwise, uncounted
//!   against the auth rate limit: [Revoked::error]). This reads
//!   the cached stored issuers (see [super::trusted_issuer]: the
//!   `TrustedIssuer` collection, the only source of issuers), so it
//!   costs no database query while the cache is fresh, and fails
//!   closed (`500`) when they can't be loaded. It refuses the users
//!   of rules or issuers which were removed while deleting their
//!   users failed (their users are deleted again in the background).
//!   Changes made directly on the database reach it within the
//!   cache's 30 seconds.
//!
//! Workload users whose issuer or rule no longer exists are deleted
//! on startup, and in the background after that fails
//! ([super::workload::prune_workload_users], which never deletes the
//! user of an issuer or rule created while it runs).

use std::{
  collections::BTreeSet,
  fmt,
  sync::{
    Mutex, MutexGuard, PoisonError,
    atomic::{AtomicBool, Ordering},
  },
  time::Duration,
};

use anyhow::Context as _;
use komodo_client::entities::user::{User, UserConfig};
use mogh_auth_client::config::TrustedIssuer;
use mogh_auth_server::provider::{
  external::validate_provider_id,
  workload::{WorkloadAccess, lock_trusted_issuer},
};
use mogh_error::{AddStatusCodeError as _, StatusCode};

use crate::auth::{authentication_failed, trusted_issuer, workload};

/// What is out of sync. Marked and cleared holding the issuer's lock
/// ([lock_trusted_issuer]), like the syncs themselves.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SyncState {
  /// The trusted issuers couldn't be listed: which of them are out
  /// of sync is unknown, so every workload user is refused.
  all: bool,
  /// The trusted issuers whose last sync failed.
  issuers: BTreeSet<String>,
  /// Deleting the users of issuers / rules which no longer exist
  /// failed. Those users are refused by [rule_access] regardless,
  /// this only retries deleting them.
  prune: bool,
}

impl SyncState {
  const fn new() -> SyncState {
    SyncState {
      all: false,
      issuers: BTreeSet::new(),
      prune: false,
    }
  }

  /// The state on startup, before anything is synced.
  fn nothing_synced() -> SyncState {
    SyncState {
      all: true,
      issuers: BTreeSet::new(),
      prune: true,
    }
  }

  fn is_synced(&self) -> bool {
    !self.all && self.issuers.is_empty() && !self.prune
  }

  /// Whether the users of the issuer are refused as out of sync.
  fn refuses(&self, issuer_id: &str) -> bool {
    self.all || self.issuers.contains(issuer_id)
  }

  /// Whether the issuer itself is out of sync (its sync failed).
  fn pending(&self, issuer_id: &str) -> bool {
    self.issuers.contains(issuer_id)
  }

  /// The issuers could be listed: from now on only these (and the
  /// ones marked since) are out of sync.
  fn listed<'a>(
    &mut self,
    issuer_ids: impl Iterator<Item = &'a str>,
  ) {
    if self.all {
      self.issuers.extend(issuer_ids.map(str::to_string));
      self.all = false;
    }
  }

  /// Records whether syncing the users of the issuer succeeded.
  /// Returns whether its last sync had failed before.
  fn record(&mut self, issuer_id: &str, synced: bool) -> bool {
    if synced {
      self.issuers.remove(issuer_id)
    } else {
      !self.issuers.insert(issuer_id.to_string())
    }
  }

  /// What is refused while this is the state, for the logs.
  fn describe(&self) -> String {
    if self.all {
      String::from("every trusted issuer")
    } else if self.issuers.is_empty() {
      String::from("no trusted issuer")
    } else {
      let ids = self.issuers.iter().cloned().collect::<Vec<_>>();
      format!("trusted issuer(s) {}", ids.join(", "))
    }
  }
}

static STATE: Mutex<SyncState> = Mutex::new(SyncState::new());

fn state() -> MutexGuard<'static, SyncState> {
  STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

// ===========
// = REFUSAL =
// ===========

/// The refusal (`503`) of the users and token exchanges of an issuer
/// whose users are out of sync ([check_synced]).
#[derive(Debug, Clone, Copy)]
pub struct OutOfSync;

impl fmt::Display for OutOfSync {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(
      "The workload users of this trusted issuer are out of sync with it, \
      Core is retrying. Try again shortly.",
    )
  }
}

impl std::error::Error for OutOfSync {}

impl OutOfSync {
  /// Not counted against the auth rate limit (no server error is,
  /// and it is marked uncounted besides): it can last minutes, and
  /// counted, the retries of a CI job would lock every client
  /// sharing its ip out.
  pub(crate) fn error() -> mogh_error::Error {
    anyhow::Error::from(OutOfSync)
      .status_code(StatusCode::SERVICE_UNAVAILABLE)
      .uncounted()
  }
}

/// Refuses (`503`) the users and token exchanges of an issuer whose
/// users are out of sync.
pub fn check_synced(issuer_id: &str) -> mogh_error::Result<()> {
  if state().refuses(issuer_id) {
    return Err(OutOfSync::error());
  }
  Ok(())
}

/// Checks the credentials of a workload user against its issuer and
/// rule, see the [module docs](self). Users of other kinds pass.
pub async fn check_workload_user(
  user: &User,
) -> mogh_error::Result<()> {
  let UserConfig::Workload {
    issuer_id, rule_id, ..
  } = &user.config
  else {
    return Ok(());
  };
  check_synced(issuer_id)?;
  trusted_issuer::read_issuers(|issuers| {
    rule_access(issuers, issuer_id, rule_id, user.admin)
  })
  .await
  .map_err(|e| authentication_failed(e.error))?
  .map_err(Revoked::error)
}

/// Why a workload user's rule no longer lets it authenticate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Revoked {
  IssuerRemoved,
  IssuerDisabled,
  RuleRemoved,
  RuleDisabled,
  NotAdmin,
}

impl fmt::Display for Revoked {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(match self {
      Revoked::IssuerRemoved => {
        "The trusted issuer of this workload no longer exists"
      }
      Revoked::IssuerDisabled => {
        "The trusted issuer of this workload is disabled"
      }
      Revoked::RuleRemoved => {
        "The trusted issuer rule of this workload no longer exists"
      }
      Revoked::RuleDisabled => {
        "The trusted issuer rule of this workload is disabled"
      }
      Revoked::NotAdmin => {
        "The trusted issuer rule of this workload no longer makes it an admin"
      }
    })
  }
}

impl std::error::Error for Revoked {}

impl Revoked {
  /// The refusal (`401`) of a workload user whose rule no longer lets
  /// it authenticate. Not counted against the auth rate limit
  /// (uncounted): the token is authentic, Core issued it and the rule
  /// or issuer was disabled or removed after, so it is no guess.
  /// Counted, the retries of a CI matrix still holding such tokens
  /// behind one NAT would lock every client sharing its ip out until
  /// the tokens expire. The user is refused all the same.
  pub(crate) fn error(self) -> mogh_error::Error {
    anyhow::Error::from(self)
      .status_code(StatusCode::UNAUTHORIZED)
      .uncounted()
  }
}

/// Whether the rule (`issuer_id`, `rule_id`) of a workload user still
/// lets it authenticate, and as an admin if it is one. The issuer is
/// the one the token exchange uses: the first valid issuer with the
/// id. A rule id it doesn't use (not unique in the issuer, or
/// invalid) has no user, like a removed rule.
fn rule_access(
  issuers: &[TrustedIssuer],
  issuer_id: &str,
  rule_id: &str,
  admin: bool,
) -> Result<(), Revoked> {
  let issuer = validate_provider_id(issuer_id)
    .ok()
    .and_then(|()| {
      issuers.iter().find(|issuer| issuer.id == issuer_id)
    })
    .ok_or(Revoked::IssuerRemoved)?;
  if !issuer.enabled {
    return Err(Revoked::IssuerDisabled);
  }
  let mut rules =
    issuer.rules.iter().filter(|rule| rule.id == rule_id);
  let (Some(rule), None) = (rules.next(), rules.next()) else {
    return Err(Revoked::RuleRemoved);
  };
  if validate_provider_id(rule_id).is_err() {
    return Err(Revoked::RuleRemoved);
  }
  if !rule.enabled {
    return Err(Revoked::RuleDisabled);
  }
  if admin && !rule.admin {
    return Err(Revoked::NotAdmin);
  }
  Ok(())
}

// =========
// = SYNCS =
// =========

/// Records whether syncing the users of the issuer succeeded, holding
/// its lock (an update's sync by the auth server, or deleting the
/// issuer with its users). A failure refuses its users until the
/// background retry syncs them.
pub fn record_sync(issuer_id: &str, synced: bool) {
  let was_unsynced = state().record(issuer_id, synced);
  if synced {
    if was_unsynced {
      info!(
        "Synced the workload users of trusted issuer {issuer_id}, their tokens are accepted again"
      );
    }
  } else {
    warn!(
      "Refusing the tokens of the workload users of trusted issuer {issuer_id} until they are synced, \
      retrying in the background"
    );
    ensure_retry();
  }
}

/// Storing an update of the issuer reported an error (holding its
/// lock). The auth server syncs the users of an update only once it
/// is stored, but the update may have been written all the same (eg.
/// a timeout after the database applied it), and the users would keep
/// what the stored rules no longer grant. They are refused until the
/// background retry syncs them with the issuer as stored, like after
/// a failed sync.
///
/// A request ending early (the client disconnecting) needs nothing of
/// this: the auth server stores and syncs the update in a task of its
/// own, which completes either way.
pub fn update_store_failed(issuer_id: &str) {
  record_sync(issuer_id, false);
}

/// The issuer was deleted with its users (holding its lock): nothing
/// of it is out of sync any more.
pub fn issuer_deleted(issuer_id: &str) {
  state().record(issuer_id, true);
}

/// Brings the workload users in line with the stored trusted issuers
/// at startup, before Core serves requests: each issuer's rules are
/// synced to their users ([workload::sync_workload_users], under the
/// issuer's lock), which deletes the users of rules taken out of it,
/// and disables those of disabled rules. Then the users of issuers
/// which are gone are deleted. An update of an issuer over the auth
/// api syncs its users itself, so this catches what those syncs
/// didn't: one which Core stopping cut short, or issuers changed or
/// deleted directly on the database.
///
/// An issuer failing doesn't stop the others. Core starts either
/// way, refusing the tokens and exchanges of the workload users of
/// what failed (all of them if the issuers can't be listed), and
/// retries in the background until it is synced.
pub async fn sync_on_startup() {
  *state() = SyncState::nothing_synced();
  let failures = sync_pending(false).await;
  let after = state().clone();
  if after.is_synced() {
    return;
  }
  for e in &failures {
    error!("{e:#}");
  }
  if after.all || !after.issuers.is_empty() {
    error!(
      "Refusing the tokens and token exchanges of the workload users of {} \
      until they are synced, retrying in the background",
      after.describe()
    );
  }
  ensure_retry();
}

/// One pass over what is out of sync ([SyncState]). Returns what
/// failed. With `announce`, logs the issuers synced again.
async fn sync_pending(announce: bool) -> Vec<anyhow::Error> {
  let pending = state().clone();
  let mut issuer_ids = pending.issuers;
  if pending.all {
    match trusted_issuer::fresh_issuers().await {
      Ok(issuers) => {
        let ids = issuers.iter().map(|issuer| issuer.id.as_str());
        issuer_ids.extend(ids.clone().map(str::to_string));
        state().listed(ids);
      }
      Err(e) => {
        return vec![e.context(
          "Failed to list the trusted issuers to sync their workload users",
        )];
      }
    }
  }
  let mut failures = Vec::new();
  for issuer_id in issuer_ids {
    match sync_issuer(&issuer_id).await {
      Ok(true) if announce => info!(
        "Synced the workload users of trusted issuer {issuer_id}, their tokens are accepted again"
      ),
      Ok(_) => {}
      Err(e) => failures.push(e),
    }
  }
  if pending.prune {
    match workload::prune_workload_users(trusted_issuer::fresh_issuers)
      .await
    {
      Ok(pruned) => {
        if pruned > 0 {
          info!(
            "Deleted {pruned} workload user(s) whose trusted issuer or rule no longer exists"
          );
        }
        state().prune = false;
      }
      Err(e) => failures.push(e.context(
        "Failed to delete the workload users of trusted issuers or rules which no longer exist",
      )),
    }
  }
  failures
}

/// Syncs the users of the issuer, holding its lock. The issuer is
/// read once the lock is held: an update stored meanwhile was synced
/// by its own request, and must not be undone with what the issuer
/// was before. An issuer which no longer exists (deleted meanwhile)
/// has its users deleted: its id is never used again. Returns
/// whether the issuer was out of sync until now: `false` when it was
/// synced meanwhile (eg. by its update), which isn't synced again.
async fn sync_issuer(issuer_id: &str) -> anyhow::Result<bool> {
  let _lock = lock_trusted_issuer(issuer_id).await;
  if !state().pending(issuer_id) {
    return Ok(false);
  }
  let issuers = trusted_issuer::fresh_issuers().await.with_context(|| {
    format!("Failed to load trusted issuer {issuer_id} to sync its workload users")
  })?;
  let res = match issuers.iter().find(|issuer| issuer.id == issuer_id)
  {
    Some(issuer) => workload::sync_workload_users(
      issuer_id,
      &WorkloadAccess::of_issuer(issuer),
    )
    .await
    .with_context(|| {
      format!(
        "Failed to sync the workload users of trusted issuer '{}' ({issuer_id})",
        issuer.name
      )
    }),
    None => workload::delete_workload_users(issuer_id, None)
      .await
      .map(|_| ())
      .with_context(|| {
        format!(
          "Failed to delete the workload users of removed trusted issuer {issuer_id}"
        )
      }),
  };
  res.map(|()| {
    state().record(issuer_id, true);
    true
  })
}

// =========
// = RETRY =
// =========

/// Whether the background retry is running.
static RETRYING: AtomicBool = AtomicBool::new(false);

/// The wait before the first retry, doubling after each failed
/// one up to [MAX_RETRY_WAIT]. A pass lists the issuers and syncs
/// the ones out of sync, which fails fast while the database is
/// down, so the cap stays short: the users are accepted again soon
/// after it is back.
const FIRST_RETRY_WAIT: Duration = Duration::from_secs(2);
const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

/// Starts the background retry, unless it is running.
fn ensure_retry() {
  if RETRYING.swap(true, Ordering::SeqCst) {
    return;
  }
  tokio::spawn(retry_until_synced());
}

async fn retry_until_synced() {
  let mut wait = FIRST_RETRY_WAIT;
  loop {
    tokio::time::sleep(wait).await;
    let failures = sync_pending(true).await;
    if state().is_synced() {
      RETRYING.store(false, Ordering::SeqCst);
      // A failure recorded since the check above saw this retry
      // running, and started none: go on unless another started.
      if state().is_synced() || RETRYING.swap(true, Ordering::SeqCst)
      {
        return;
      }
      wait = FIRST_RETRY_WAIT;
      continue;
    }
    wait = next_wait(wait);
    for e in &failures {
      warn!("{e:#} | Retrying in {wait:?}");
    }
  }
}

fn next_wait(wait: Duration) -> Duration {
  (wait * 2).min(MAX_RETRY_WAIT)
}

#[cfg(test)]
mod tests {
  use mogh_auth_client::config::WorkloadRule;

  use super::*;

  fn rule(id: &str, enabled: bool, admin: bool) -> WorkloadRule {
    WorkloadRule {
      id: id.to_string(),
      name: id.to_string(),
      enabled,
      admin,
      ..Default::default()
    }
  }

  fn issuer(
    id: &str,
    enabled: bool,
    rules: Vec<WorkloadRule>,
  ) -> TrustedIssuer {
    let mut issuer: TrustedIssuer =
      serde_json::from_value(serde_json::json!({
        "id": id,
        "name": id,
        "enabled": enabled,
        "issuer": "https://ci.example.com",
      }))
      .unwrap();
    issuer.rules = rules;
    issuer
  }

  #[test]
  fn nothing_is_refused_once_synced() {
    let state = SyncState::new();
    assert!(state.is_synced());
    assert!(!state.refuses("ci"));
  }

  /// On startup every workload user is refused until the issuers are
  /// listed, then only the users of the issuers which failed.
  #[test]
  fn startup_refuses_everything_until_the_issuers_are_listed() {
    let mut state = SyncState::nothing_synced();
    assert!(state.refuses("ci") && state.refuses("other"));
    assert!(!state.is_synced());

    state.listed(["ci", "k8s"].into_iter());
    assert!(!state.all);
    assert!(state.refuses("ci") && state.refuses("k8s"));
    // An issuer created since the listing was never out of sync.
    assert!(!state.refuses("new"));

    assert!(state.record("ci", true));
    assert!(!state.refuses("ci"));
    assert!(state.refuses("k8s"));
    assert!(state.record("k8s", true));
    // Deleting the users of removed issuers / rules is still pending.
    assert!(!state.is_synced());
    state.prune = false;
    assert!(state.is_synced());
  }

  /// Only the failed issuers are refused, and a later listing doesn't
  /// add the others back.
  #[test]
  fn only_failed_issuers_are_refused() {
    let mut state = SyncState::new();
    // Failing again (eg. an update while the retry runs) is idempotent.
    assert!(!state.record("ci", false));
    assert!(state.record("ci", false));
    assert!(state.refuses("ci"));
    assert!(!state.refuses("k8s"));
    state.listed(["ci", "k8s"].into_iter());
    assert!(!state.refuses("k8s"));
    // A sync succeeding (the retry, or the issuer saved again)
    // accepts its users again.
    assert!(state.record("ci", true));
    assert!(state.is_synced());
    // Clearing an issuer which was in sync changes nothing.
    assert!(!state.record("ci", true));
  }

  #[test]
  fn listing_keeps_issuers_marked_while_listing() {
    let mut state = SyncState::nothing_synced();
    state.record("ci", false);
    state.listed(["k8s"].into_iter());
    assert!(state.refuses("ci") && state.refuses("k8s"));
  }

  #[test]
  fn enabled_rules_of_enabled_issuers_grant_access() {
    let issuers =
      [issuer("ci", true, vec![rule("deploy", true, false)])];
    assert_eq!(rule_access(&issuers, "ci", "deploy", false), Ok(()));
    let admin =
      [issuer("ci", true, vec![rule("deploy", true, true)])];
    assert_eq!(rule_access(&admin, "ci", "deploy", true), Ok(()));
    // The rule may make it an admin, the user only follows on sync.
    assert_eq!(rule_access(&admin, "ci", "deploy", false), Ok(()));
  }

  /// Removed or disabled issuers and rules, and admin status the rule
  /// doesn't grant, are refused whether or not the sync reached the
  /// user.
  #[test]
  fn revoked_access_is_refused() {
    let issuers = [
      issuer("ci", true, vec![rule("deploy", true, false)]),
      issuer("off", false, vec![rule("deploy", true, false)]),
      issuer(
        "paused",
        true,
        vec![
          rule("deploy", false, false),
          rule("build", true, false),
        ],
      ),
    ];
    let access = |issuer_id, rule_id, admin| {
      rule_access(&issuers, issuer_id, rule_id, admin)
    };
    assert_eq!(
      access("gone", "deploy", false),
      Err(Revoked::IssuerRemoved)
    );
    assert_eq!(
      access("off", "deploy", false),
      Err(Revoked::IssuerDisabled)
    );
    assert_eq!(
      access("ci", "gone", false),
      Err(Revoked::RuleRemoved)
    );
    assert_eq!(
      access("paused", "deploy", false),
      Err(Revoked::RuleDisabled)
    );
    assert_eq!(access("paused", "build", false), Ok(()));
    assert_eq!(access("ci", "deploy", true), Err(Revoked::NotAdmin));
  }

  /// The issuer is resolved like the token exchange resolves it:
  /// ids it skips have no users.
  #[test]
  fn issuers_resolve_like_the_exchange() {
    // Rules sharing an id, and invalid ids, have no user.
    let shared = [issuer(
      "ci",
      true,
      vec![rule("deploy", true, false), rule("deploy", true, false)],
    )];
    assert_eq!(
      rule_access(&shared, "ci", "deploy", false),
      Err(Revoked::RuleRemoved)
    );
    let invalid =
      [issuer("c i", true, vec![rule("de ploy", true, false)])];
    assert_eq!(
      rule_access(&invalid, "c i", "de ploy", false),
      Err(Revoked::IssuerRemoved)
    );
    let invalid_rule =
      [issuer("ci", true, vec![rule("de ploy", true, false)])];
    assert_eq!(
      rule_access(&invalid_rule, "ci", "de ploy", false),
      Err(Revoked::RuleRemoved)
    );
  }

  #[test]
  fn retries_back_off_up_to_thirty_seconds() {
    let mut wait = FIRST_RETRY_WAIT;
    let mut waits = Vec::new();
    for _ in 0..6 {
      wait = next_wait(wait);
      waits.push(wait.as_secs());
    }
    assert_eq!(waits, [4, 8, 16, 30, 30, 30]);
  }

  /// An update whose store reported an error (it may have been
  /// written all the same) refuses the issuer's users, and its token
  /// exchanges, until a sync succeeds. Other issuers are unaffected.
  #[tokio::test]
  async fn a_failed_update_store_refuses_until_synced() {
    // The state is the process's: an id no other test uses.
    let issuer_id = "k-f4-failed-update-store";
    assert!(check_synced(issuer_id).is_ok());
    update_store_failed(issuer_id);
    let e = check_synced(issuer_id).unwrap_err();
    assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(state().pending(issuer_id));
    assert!(check_synced("k-f4-other-issuer").is_ok());
    // The retry (or the issuer saved again) syncs it.
    record_sync(issuer_id, true);
    assert!(check_synced(issuer_id).is_ok());
  }

  /// The refusal is a 503 marked uncounted: the auth rate limit
  /// never counts it (see the auth module's tests).
  #[test]
  fn out_of_sync_refusals_are_uncounted() {
    let e = OutOfSync::error();
    assert_eq!(e.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(e.is_uncounted());
    assert_eq!(e.error.to_string(), OutOfSync.to_string());
  }

  /// A revoked rule's refusal is a 401 marked uncounted, whatever was
  /// revoked: its token is authentic (K1-2).
  #[test]
  fn revoked_access_refusals_are_uncounted() {
    for revoked in [
      Revoked::IssuerRemoved,
      Revoked::IssuerDisabled,
      Revoked::RuleRemoved,
      Revoked::RuleDisabled,
      Revoked::NotAdmin,
    ] {
      let e = revoked.error();
      assert_eq!(e.status, StatusCode::UNAUTHORIZED, "{revoked}");
      assert!(e.is_uncounted(), "{revoked}");
      assert_eq!(e.error.to_string(), revoked.to_string());
    }
  }
}
