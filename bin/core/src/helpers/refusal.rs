use std::fmt;

use mogh_rate_limit::FailedAttempt;

/// Shows an error the failure rate limiter returned (a refused
/// Periphery login, a refused webhook) in a log line once, with its
/// causes. On a refusal it counts, the limiter puts [FailedAttempt] on
/// top, which shows the error of the attempt with its causes, followed
/// by the attempts left. The chain below it would show them all again
/// (`{:#}`), so only that is shown. Any other error (a `429`, a
/// failure the limiter doesn't count, an error it didn't return)
/// shows its whole chain.
pub(crate) struct Refusal<'a>(pub(crate) &'a anyhow::Error);

impl fmt::Display for Refusal<'_> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self.0.downcast_ref::<FailedAttempt>() {
      Some(attempt) => attempt.fmt(f),
      None => write!(f, "{:#}", self.0),
    }
  }
}
