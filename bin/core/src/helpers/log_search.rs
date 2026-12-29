//! The search terms of a log search (SearchStackLog,
//! SearchContainerLog, SearchDeploymentLog, SearchSwarmServiceLog),
//! as Core sends them to Periphery.

use komodo_client::entities::SearchCombinator;

/// The `terms` as sent to Periphery, which pipes the log into
/// `grep`. A Periphery before 2.4 puts the `Or` pattern
/// (`terms.join("|")`) right after `grep -E`, where a pattern beginning
/// with `-` is read as grep options (`-rIetoken` searches its working
/// directory instead of the log, K5-1). So the first term's leading
/// `-` is sent as `[-]`: the same regex for `grep -E`, which can't
/// begin an option, and as harmless behind the `-e` of a Periphery
/// from 2.4 on. Only the first term needs it, the others follow a `|`.
///
/// The `And` pattern needs nothing: Periphery wraps the terms as
/// `^(?=.*term)...`, which begins with `^` whatever the first term.
pub fn periphery_log_search_terms(
  mut terms: Vec<String>,
  combinator: SearchCombinator,
) -> Vec<String> {
  if let (SearchCombinator::Or, Some(first)) =
    (combinator, terms.first_mut())
    && let Some(rest) = first.strip_prefix('-')
  {
    *first = format!("[-]{rest}");
  }
  terms
}

#[cfg(test)]
mod tests {
  use super::*;

  fn terms(terms: &[&str]) -> Vec<String> {
    terms.iter().map(|term| term.to_string()).collect()
  }

  /// K5-1: no `Or` pattern Core sends begins with `-`, so an older
  /// Periphery's `grep -E <pattern>` never reads it as options.
  #[test]
  fn a_leading_dash_never_reaches_grep_as_an_option() {
    use SearchCombinator::*;
    for (sent, expected) in [
      (["-rIetoken"].as_slice(), ["[-]rIetoken"].as_slice()),
      (&["--verbose", "-x"], &["[-]-verbose", "-x"]),
      (&["-f/etc/passwd"], &["[-]f/etc/passwd"]),
      (&["-"], &["[-]"]),
      (&["error", "-x"], &["error", "-x"]),
      (&["a-b"], &["a-b"]),
      (&[" -r"], &[" -r"]),
      (&[], &[]),
    ] {
      let sent_terms = periphery_log_search_terms(terms(sent), Or);
      assert_eq!(sent_terms, terms(expected), "{sent:?}");
      assert!(!sent_terms.join("|").starts_with('-'), "{sent:?}");
      // The And pattern begins with `^(` whatever the terms.
      assert_eq!(
        periphery_log_search_terms(terms(sent), And),
        terms(sent)
      );
    }
  }
}
