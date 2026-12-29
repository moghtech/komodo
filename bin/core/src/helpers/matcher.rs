use anyhow::Context;

use crate::helpers::status::bad_request;

/// Matches names by a pattern: a regex when the pattern is wrapped in
/// backslashes (`\^foo-.*$\`), else a wildcard pattern (`foo-*`).
pub enum Matcher<'a> {
  Wildcard(wildcard::Wildcard<'a>),
  Regex(regex::Regex),
}

impl<'a> Matcher<'a> {
  /// A pattern which doesn't parse is a [bad_request] (`400` when
  /// the request carried it).
  pub fn new(pattern: &'a str) -> anyhow::Result<Self> {
    // A lone `\` both starts and ends with one, but wraps nothing:
    // it is taken as a wildcard pattern.
    if let Some(inner) = pattern
      .strip_prefix('\\')
      .and_then(|p| p.strip_suffix('\\'))
    {
      let regex = regex::Regex::new(inner).map_err(|e| {
        bad_request(format!("invalid regex '{inner}': {e}"))
      })?;
      Ok(Self::Regex(regex))
    } else {
      let wildcard = wildcard::Wildcard::new(pattern.as_bytes())
        .map_err(|e| {
          bad_request(format!("invalid wildcard '{pattern}': {e}"))
        })
        .context("Failed to parse pattern")?;
      Ok(Self::Wildcard(wildcard))
    }
  }

  pub fn is_match(&self, source: &str) -> bool {
    match self {
      Matcher::Wildcard(wildcard) => {
        wildcard.is_match(source.as_bytes())
      }
      Matcher::Regex(regex) => regex.is_match(source),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn backslash_patterns_never_panic() {
    // A lone backslash wraps nothing: a wildcard pattern, refused
    // as an escape of nothing, with 400 rather than a panic.
    let e = Matcher::new("\\").err().unwrap();
    assert!(format!("{e:#}").contains("incomplete escape"), "{e:#}");
    let status =
      crate::helpers::status::marked_status(e.into()).status;
    assert_eq!(status, mogh_error::StatusCode::BAD_REQUEST);
    // Two wrap an empty regex, which matches every name.
    let all = Matcher::new("\\\\").unwrap();
    assert!(matches!(all, Matcher::Regex(_)));
    assert!(all.is_match("anything"));
    // A regex.
    let regex = Matcher::new("\\a\\").unwrap();
    assert!(regex.is_match("app") && !regex.is_match("web"));
    // A wildcard.
    let wildcard = Matcher::new("foo-*").unwrap();
    assert!(wildcard.is_match("foo-1") && !wildcard.is_match("bar"));
  }

  #[test]
  fn invalid_patterns_are_bad_requests() {
    let e = Matcher::new("\\(\\").err().unwrap();
    let status =
      crate::helpers::status::marked_status(e.into()).status;
    assert_eq!(status, mogh_error::StatusCode::BAD_REQUEST);
  }
}
