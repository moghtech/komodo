//! Where Core decides what of a secret its users see: a secret
//! Variable's value in the read API ([mask_variable_value]), and the
//! secret values in the texts users read ([SecretMasker]): the Stack
//! files and the execution logs (every secret Core knows, each as
//! its `<NAME>`), and the Sync file contents (as [REDACTED]).
//!
//! One masking engine, with the forms a secret value is written in
//! as a strategy ([ValueForms]): YAML / compose for the Stack files
//! and logs, TOML for the Sync contents.

use std::{collections::HashMap, fmt::Write as _};

use database::encryption::REDACTED;
use komodo_client::entities::{komodo_timestamp, update::Log};

use crate::{
  helpers::validations::MAX_VARIABLE_NAME_LENGTH,
  variables::{VariablesAndSecrets, get_variables_and_secrets},
};

/// A secret Variable value as users without access to it see it
/// (the read API, TOML exports, a Sync's pending view): the
/// [REDACTED] placeholder rather than a mask of the same length, so
/// the length isn't shown either. Contents with the placeholder
/// applied in a Sync keep the current value.
pub fn mask_variable_value(value: &str) -> String {
  if value.is_empty() {
    String::new()
  } else {
    REDACTED.to_string()
  }
}

/// How a secret value is written in the texts being masked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueForms {
  /// The Stack files, compose output and logs: as it is, and as
  /// `docker compose config` writes YAML ([compose_forms]), folded
  /// at ~80 columns too.
  Compose,
  /// The Sync file contents: as the sync export writes TOML, and as
  /// the parser reads it ([toml_forms]).
  Toml,
}

impl ValueForms {
  /// The forms of `value`, each with whether it only matches
  /// filling a whole line.
  fn of(self, value: &str) -> Vec<(String, bool)> {
    match self {
      ValueForms::Compose => compose_forms(value),
      ValueForms::Toml => toml_forms(value),
    }
  }
}

/// Lines of a multi-line secret value shorter than this are only
/// masked filling a whole line (see [multi_line_forms]), so the
/// short lines common to many values (`true`, `done`) don't mask
/// inside other text.
const MIN_LINE_LEN: usize = 8;

/// Masks secret values in text, compiled once to mask many texts.
///
/// Each non empty secret value, in each of its [ValueForms], is
/// replaced with its replacement. At each position the longest match
/// wins, and a match is extended over the secrets overlapping it, so
/// none is left partly in plaintext. The replacements themselves and
/// `[[VARIABLE]]` references are kept as they are, so masking is
/// idempotent and the contents keep interpolating the same variables.
pub struct SecretMasker {
  /// Longest pattern first. The replacements are patterns too,
  /// kept as they are.
  patterns: Vec<Pattern>,
  /// For each byte, the indexes of the patterns starting with it
  /// (longest first), so each position only tries those.
  by_first_byte: Vec<Vec<usize>>,
  /// Whether there is any secret value to mask.
  has_values: bool,
}

struct Pattern {
  text: String,
  /// The `<NAME>` placeholder.
  replacement: String,
  /// Whether this is the placeholder, kept as it is.
  placeholder: bool,
  /// For a value form with a space or a line separator inside: also
  /// matches it as the YAML emitter folds it (see [Pattern::match_len]).
  fold: bool,
  /// Only matches filling a whole line (see [multi_line_forms]).
  whole_line: bool,
}

impl Pattern {
  /// The length of the text the pattern matches
  /// at the start of `text`, if it does.
  fn match_len(&self, text: &[u8]) -> Option<usize> {
    let pattern = self.text.as_bytes();
    if !self.fold {
      return text.starts_with(pattern).then_some(pattern.len());
    }
    let mut len = 0;
    let mut i = 0;
    while let Some(&byte) = pattern.get(i) {
      // The YAML emitter never folds at the first or last char.
      if byte == b' '
        && i != 0
        && let Some(next) = pattern.get(i + 1)
        && let Some(folded) =
          folded_space_len(&text[len..], *next == b' ')
      {
        len += folded;
        i += 1;
        continue;
      }
      if text.get(len) != Some(&byte) {
        return None;
      }
      len += 1;
      i += 1;
      // A line separator (U+2028, U+2029) is written as it is in a
      // single quoted or block scalar, followed by the indentation of
      // the next line, which the spaces after it in the value (if
      // any) are part of.
      if i < pattern.len()
        && matches!(pattern[..i], [.., 0xE2, 0x80, 0xA8 | 0xA9])
      {
        let spaces = leading_spaces(&pattern[i..]);
        let indent = leading_spaces(&text[len..]);
        if indent < spaces {
          return None;
        }
        len += indent;
        i += spaces;
      }
    }
    Some(len)
  }
}

fn leading_spaces(text: &[u8]) -> usize {
  text.iter().take_while(|byte| **byte == b' ').count()
}

/// `docker compose config` writes YAML folding a long scalar (plain,
/// single or double quoted) at ~80 columns: a single space in the
/// value becomes a line break and the indentation of the next line.
/// In a double quoted scalar, a space right after the fold is kept by
/// a `\` before it (`next_is_space`).
///
/// Returns the length of the folded space at the start of `text`.
fn folded_space_len(
  text: &[u8],
  next_is_space: bool,
) -> Option<usize> {
  let mut len = match text {
    [b'\n', ..] => 1,
    [b'\r', b'\n', ..] => 2,
    _ => return None,
  };
  while let Some(b' ' | b'\t') = text.get(len) {
    len += 1;
  }
  if next_is_space && text[len..].starts_with(b"\\ ") {
    len += 1;
  }
  Some(len)
}

/// Whether the YAML emitter may fold the value form at a char inside
/// it: a space, or a line separator followed by more of the value.
fn can_fold(form: &str) -> bool {
  let bytes = form.as_bytes();
  (bytes.len() > 2 && bytes[1..bytes.len() - 1].contains(&b' '))
    || form
      .trim_end_matches(['\u{2028}', '\u{2029}'])
      .contains(['\u{2028}', '\u{2029}'])
}

/// Whether `text[start..end]` fills a whole line,
/// but for the indentation and trailing whitespace.
fn is_whole_line(text: &[u8], start: usize, end: usize) -> bool {
  let before = &text[..start];
  let indent = before
    .iter()
    .rev()
    .take_while(|byte| matches!(byte, b' ' | b'\t'))
    .count();
  if !matches!(before[..before.len() - indent], [] | [.., b'\n']) {
    return false;
  }
  let after = &text[end..];
  let trailing = after
    .iter()
    .take_while(|byte| matches!(byte, b' ' | b'\t'))
    .count();
  matches!(after[trailing..], [] | [b'\n', ..] | [b'\r', b'\n', ..])
}

impl SecretMasker {
  /// Masks all the secrets available to interpolate:
  /// the secret Variables and the Core config secrets.
  pub async fn load() -> anyhow::Result<SecretMasker> {
    let VariablesAndSecrets { secrets, .. } =
      get_variables_and_secrets().await?;
    Ok(SecretMasker::new(&secrets))
  }

  /// `secrets`: secret name => secret value, each masked as its
  /// `<NAME>`, the same placeholder the interpolator's secret
  /// replacers put in logs ([ValueForms::Compose]).
  pub fn new(secrets: &HashMap<String, String>) -> SecretMasker {
    let secrets = secrets
      .iter()
      .map(|(name, value)| (value.as_str(), format!("<{name}>")))
      .collect::<Vec<_>>();
    SecretMasker::build(
      secrets.iter().map(|(value, name)| (*value, name.as_str())),
      ValueForms::Compose,
    )
  }

  /// Every value masked as [REDACTED], in the forms TOML writes it
  /// ([ValueForms::Toml]), for the Sync file contents.
  pub fn redacting(values: &[String]) -> SecretMasker {
    SecretMasker::build(
      values.iter().map(|value| (value.as_str(), REDACTED)),
      ValueForms::Toml,
    )
  }

  /// `secrets`: (value, replacement).
  pub fn build<'a>(
    secrets: impl IntoIterator<Item = (&'a str, &'a str)>,
    forms: ValueForms,
  ) -> SecretMasker {
    let mut placeholders = Vec::new();
    let mut values = Vec::new();
    for (value, replacement) in secrets {
      // Same as the interpolator, an empty value can't be masked.
      if value.is_empty() {
        continue;
      }
      placeholders.push(replacement.to_string());
      values.extend(forms.of(value).into_iter().map(
        |(form, whole_line)| {
          (form, whole_line, replacement.to_string())
        },
      ));
    }
    // At any position the longest match wins, and a placeholder wins
    // over a value of the same length. Ties between values are broken
    // by the replacement, so the result never depends on the order.
    placeholders.sort();
    placeholders.dedup();
    values.retain(|(form, ..)| {
      !form.is_empty() && !placeholders.contains(form)
    });
    values.sort();
    values.dedup();
    let has_values = !values.is_empty();
    let fold = forms == ValueForms::Compose;
    let mut patterns = placeholders
      .into_iter()
      .map(|text| Pattern {
        replacement: text.clone(),
        text,
        placeholder: true,
        fold: false,
        whole_line: false,
      })
      .chain(values.into_iter().map(
        |(text, whole_line, replacement)| Pattern {
          fold: fold && can_fold(&text),
          text,
          replacement,
          placeholder: false,
          whole_line,
        },
      ))
      .collect::<Vec<_>>();
    // Stable, so the order above is kept for equal lengths.
    patterns
      .sort_by_key(|pattern| std::cmp::Reverse(pattern.text.len()));
    let mut by_first_byte = vec![Vec::new(); 256];
    for (index, pattern) in patterns.iter().enumerate() {
      by_first_byte[pattern.text.as_bytes()[0] as usize].push(index);
    }
    SecretMasker {
      patterns,
      by_first_byte,
      has_values,
    }
  }

  /// Whether there is no secret value to mask.
  pub fn is_empty(&self) -> bool {
    !self.has_values
  }

  /// The first (longest) pattern matching at `start` of `text`
  /// and ending after `min_end`, with the end of the match.
  fn match_at(
    &self,
    text: &[u8],
    start: usize,
    min_end: usize,
  ) -> Option<(usize, &Pattern)> {
    self.by_first_byte[text[start] as usize].iter().find_map(
      |&index| {
        let pattern = &self.patterns[index];
        let end = start + pattern.match_len(&text[start..])?;
        (end > min_end
          && (!pattern.whole_line || is_whole_line(text, start, end)))
        .then_some((end, pattern))
      },
    )
  }

  /// Replaces the secret values in `contents`
  /// with their replacement.
  pub fn mask(&self, contents: &str) -> String {
    if !self.has_values {
      return contents.to_string();
    }
    let text = contents.as_bytes();
    let mut res = String::with_capacity(contents.len());
    // The end of the contents already in `res`.
    let mut done = 0;
    let mut start = 0;
    // Steps over single bytes, but a pattern only starts with the
    // first byte of a char, so every match starts on a char boundary.
    // A match ends where the pattern does, or after the ASCII
    // whitespace of a fold, always on a char boundary.
    while start < text.len() {
      // Kept as it is (`[[` is ASCII, so on a char boundary).
      if let Some(len) = reference_len(&text[start..]) {
        start += len;
        continue;
      }
      let Some((mut end, pattern)) =
        self.match_at(text, start, start)
      else {
        start += 1;
        continue;
      };
      res.push_str(&contents[done..start]);
      res.push_str(&pattern.replacement);
      // A secret overlapping the end of the value is masked along
      // with it, rather than leaving the rest of it in plaintext.
      // A placeholder is kept as it is.
      if !pattern.placeholder {
        let mut last = &pattern.replacement;
        let mut inner = start + 1;
        while inner < end {
          if let Some((inner_end, inner_pattern)) =
            self.match_at(text, inner, end)
            && !inner_pattern.placeholder
          {
            end = inner_end;
            if inner_pattern.replacement != *last {
              last = &inner_pattern.replacement;
              res.push_str(last);
            }
          }
          inner += 1;
        }
      }
      done = end;
      start = end;
    }
    res.push_str(&contents[done..]);
    res
  }

  /// Masks the command, stdout and stderr of each log.
  pub fn mask_logs(&self, logs: &mut [Log]) {
    if !self.has_values {
      return;
    }
    for log in logs {
      log.command = self.mask(&log.command);
      log.stdout = self.mask(&log.stdout);
      log.stderr = self.mask(&log.stderr);
    }
  }
}

/// Masks the logs of an execution (eg. the ones Periphery returns for
/// a Stack), before they are stored on the Update, which every user
/// with Read on its target can see. Periphery only sanitizes the
/// secrets interpolated into the Stack, but the logs can show any
/// secret in plaintext: the 'Compose Config' log is the whole
/// resolved compose config (with the env files in a repo / on the
/// host), and the compose output can quote it.
///
/// `masker` is loaded once for the execution. When it failed to load,
/// the logs are kept as they are, with a warning log after them,
/// without failing the execution.
pub fn mask_logs(
  masker: &anyhow::Result<SecretMasker>,
  logs: &mut Vec<Log>,
) {
  match masker {
    Ok(masker) => masker.mask_logs(logs),
    Err(e) => {
      let ts = komodo_timestamp();
      logs.push(Log {
        stage: String::from("Mask Secrets"),
        stderr: format!(
          "WARN: Failed to load the secrets to mask in the logs above, they may show secret values. | {e:#}"
        ),
        success: true,
        start_ts: ts,
        end_ts: ts,
        ..Default::default()
      });
    }
  }
}

/// The lines of a multi-line secret value, each masked on its own
/// (where they are indented, or written with other line endings).
/// A line shorter than [MIN_LINE_LEN] only filling a whole line (the
/// `bool`), and not the short lines of only punctuation (`{`, `-----`).
fn multi_line_forms(value: &str) -> Vec<(String, bool)> {
  let mut forms = Vec::new();
  for line in value.lines().map(str::trim) {
    if line.len() >= MIN_LINE_LEN {
      forms.push((line.to_string(), false));
    } else if line.chars().any(char::is_alphanumeric) {
      forms.push((line.to_string(), true));
    }
  }
  forms
}

/// [ValueForms::Compose]: the forms a secret value takes in the
/// Stack files and logs: as it is, and re-encoded, as
/// `docker compose config` (the deployed config)
/// writes YAML: single quoted (`'` doubled), double quoted (escaped
/// the same as JSON and double quoted env values, and as go-yaml
/// escapes it), or for a multi-line value, a block scalar with each
/// line indented, so each line is masked on its own
/// ([multi_line_forms]). Each form also with a
/// literal `$` written as `$$` (escaped from interpolation), as
/// `docker compose config` writes it. A long scalar folded onto the
/// next line at a space is matched by the [Pattern] (see
/// [folded_space_len]).
fn compose_forms(value: &str) -> Vec<(String, bool)> {
  let mut forms = vec![value.to_string()];
  if value.contains('\'') {
    forms.push(value.replace('\'', "''"));
  }
  for escaped in [
    escape_double_quoted(value),
    escape_yaml_double_quoted(value),
  ] {
    if !forms.contains(&escaped) {
      forms.push(escaped);
    }
  }
  let mut forms = forms
    .into_iter()
    .map(|form| (form, false))
    .collect::<Vec<_>>();
  if value.contains('\n') {
    forms.extend(multi_line_forms(value));
  }
  if value.contains('$') {
    let escaped = forms
      .iter()
      .filter(|(form, _)| form.contains('$'))
      .map(|(form, whole_line)| {
        (form.replace('$', "$$"), *whole_line)
      })
      .collect::<Vec<_>>();
    forms.extend(escaped);
  }
  forms
}

fn escape_double_quoted(value: &str) -> String {
  let mut res = String::with_capacity(value.len());
  for c in value.chars() {
    match c {
      '\\' => res.push_str("\\\\"),
      '"' => res.push_str("\\\""),
      '\n' => res.push_str("\\n"),
      '\r' => res.push_str("\\r"),
      '\t' => res.push_str("\\t"),
      c => res.push(c),
    }
  }
  res
}

/// A double quoted scalar as go-yaml (`docker compose config`) writes
/// it, mirroring `yaml_emitter_write_double_quoted_scalar` (yaml.v3).
fn escape_yaml_double_quoted(value: &str) -> String {
  // go-yaml escapes every char of a value starting with a BOM
  // (its `is_bom` looks at the start of the value, not the char).
  let bom = value.starts_with('\u{FEFF}');
  let mut res = String::with_capacity(value.len());
  for c in value.chars() {
    if !bom
      && is_yaml_printable(c)
      && !matches!(
        c,
        '\r' | '\n' | '\u{2028}' | '\u{2029}' | '"' | '\\'
      )
    {
      res.push(c);
      continue;
    }
    res.push('\\');
    match c {
      '\0' => res.push('0'),
      '\x07' => res.push('a'),
      '\x08' => res.push('b'),
      '\t' => res.push('t'),
      '\n' => res.push('n'),
      '\x0B' => res.push('v'),
      '\x0C' => res.push('f'),
      '\r' => res.push('r'),
      '\x1B' => res.push('e'),
      '"' => res.push('"'),
      '\\' => res.push('\\'),
      '\u{85}' => res.push('N'),
      '\u{A0}' => res.push('_'),
      '\u{2028}' => res.push('L'),
      '\u{2029}' => res.push('P'),
      c if u32::from(c) <= 0xFF => {
        res.push_str(&format!("x{:02X}", u32::from(c)))
      }
      c if u32::from(c) <= 0xFFFF => {
        res.push_str(&format!("u{:04X}", u32::from(c)))
      }
      c => res.push_str(&format!("U{:08X}", u32::from(c))),
    }
  }
  res
}

/// go-yaml's `is_printable`: the chars it writes as they are.
fn is_yaml_printable(c: char) -> bool {
  matches!(
    c,
    '\n'
      | ' '..='~'
      | '\u{A0}'..='\u{D7FF}'
      | '\u{E000}'..='\u{FEFE}'
      | '\u{FF00}'..='\u{FFFD}'
  )
}

/// [ValueForms::Toml]: the forms a secret value takes in TOML: as it
/// is (a literal string, or a multi-line string as Komodo writes and
/// reads them, backslashes as they are), with only `"` escaped (a
/// single line string as the sync export writes it), escaped as a
/// TOML basic string, and for a multi-line value, each line on its
/// own ([multi_line_forms]).
fn toml_forms(value: &str) -> Vec<(String, bool)> {
  let mut forms = vec![(value.to_string(), false)];
  if value.contains('"') {
    forms.push((value.replace('"', "\\\""), false));
  }
  let escaped = escape_basic_string(value);
  if escaped != value {
    forms.push((escaped, false));
  }
  if value.contains('\n') {
    forms.extend(multi_line_forms(value));
  }
  forms
}

/// Escapes a value as a TOML basic string (`"..."`).
fn escape_basic_string(value: &str) -> String {
  let mut res = String::with_capacity(value.len());
  for c in value.chars() {
    match c {
      '\\' => res.push_str("\\\\"),
      '"' => res.push_str("\\\""),
      '\u{8}' => res.push_str("\\b"),
      '\t' => res.push_str("\\t"),
      '\n' => res.push_str("\\n"),
      '\u{c}' => res.push_str("\\f"),
      '\r' => res.push_str("\\r"),
      c if c <= '\u{1f}' || c == '\u{7f}' => {
        let _ = write!(res, "\\u{:04X}", c as u32);
      }
      c => res.push(c),
    }
  }
  res
}

/// The length of the `[[VARIABLE]]` reference `text` starts with.
/// Also matches the TOML array of tables headers (`[[stack]]`).
fn reference_len(text: &[u8]) -> Option<usize> {
  let name = text.strip_prefix(b"[[")?;
  let len = name
    .iter()
    .take(MAX_VARIABLE_NAME_LENGTH + 1)
    .take_while(|b| {
      b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
    })
    .count();
  if len == 0 || len > MAX_VARIABLE_NAME_LENGTH {
    return None;
  }
  name[len..].starts_with(b"]]").then_some(len + 4)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The Stack files and the Sync contents mask a secret the same
  /// way, but for the forms YAML / TOML write it in: a short line of
  /// a multi-line value filling a whole line is masked in both (the
  /// Sync masker left it in plaintext before they were one).
  #[test]
  fn both_forms_mask_short_lines_filling_a_line() {
    let secret = "-----BEGIN KEY-----\nab12cd\n-----END KEY-----";
    let text = "key: |\n    -----BEGIN KEY-----\n    ab12cd\n    -----END KEY-----\n";
    let compose = SecretMasker::new(&HashMap::from([(
      String::from("KEY"),
      secret.to_string(),
    )]));
    let toml = SecretMasker::redacting(&[secret.to_string()]);
    for masked in [compose.mask(text), toml.mask(text)] {
      assert!(!masked.contains("ab12cd"), "{masked}");
    }
    // Not inside other text.
    assert_eq!(toml.mask("xab12cdx"), "xab12cdx");
    assert_eq!(compose.mask("xab12cdx"), "xab12cdx");
  }

  #[test]
  fn secret_variable_values_show_no_length() {
    assert_eq!(mask_variable_value(""), "");
    assert_eq!(mask_variable_value("x"), REDACTED);
    assert_eq!(mask_variable_value("a much longer value"), REDACTED);
  }

  fn masker(secrets: &[(&str, &str)]) -> SecretMasker {
    SecretMasker::new(
      &secrets
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect(),
    )
  }

  #[test]
  fn masks_secret_values() {
    let masker =
      masker(&[("DB_PASSWORD", "hunter2"), ("API_KEY", "abc123")]);
    assert_eq!(
      masker.mask(
        "services:\n  db:\n    environment:\n      PASSWORD: hunter2\n      KEY: \"abc123\"\n"
      ),
      "services:\n  db:\n    environment:\n      PASSWORD: <DB_PASSWORD>\n      KEY: \"<API_KEY>\"\n"
    );
    // The same placeholder the logs get.
    assert_eq!(
      masker.mask("hunter2"),
      command::replace_secrets(
        "hunter2",
        &[(String::from("hunter2"), String::from("DB_PASSWORD"))]
      )
    );
  }

  #[test]
  fn leaves_contents_without_secrets() {
    let contents =
      "services:\n  app:\n    image: nginx:1.27 # ünïcödé\n";
    assert_eq!(masker(&[]).mask(contents), contents);
    assert_eq!(masker(&[("EMPTY", "")]).mask(contents), contents);
    assert_eq!(masker(&[("OTHER", "zzz")]).mask(contents), contents);
  }

  #[test]
  fn masks_re_encoded_values() {
    let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\nBKcwggSjAgEAAoIBAQC7\nab\n-----END PRIVATE KEY-----\n";
    let masker = masker(&[
      ("QUOTED", "@bc'd%x"),
      ("ESCAPED", "a\\b \"c\"\td"),
      ("PEM", pem),
    ]);
    // As `docker compose config` writes them.
    assert_eq!(
      masker.mask(
        "SINGLE: '@bc''d%x'\nDOUBLE: \"a\\\\b \\\"c\\\"\\td\"\n"
      ),
      "SINGLE: '<QUOTED>'\nDOUBLE: \"<ESCAPED>\"\n"
    );
    // A multi-line value as a YAML block scalar, each line indented.
    let block = pem
      .lines()
      .map(|line| format!("      {line}\n"))
      .collect::<String>();
    assert_eq!(
      masker.mask(&format!("    KEY: |\n{block}")),
      "    KEY: |\n      <PEM>\n      <PEM>\n      <PEM>\n      <PEM>\n      <PEM>\n"
    );
    // And the same value in JSON, or a double quoted env value.
    assert_eq!(
      masker.mask(&format!("KEY=\"{}\"", pem.replace('\n', "\\n"))),
      "KEY=\"<PEM>\""
    );
    // As it is, the whole value is one placeholder.
    assert_eq!(masker.mask(&format!("KEY={pem}")), "KEY=<PEM>");
  }

  #[test]
  fn masks_dollar_escaped_values() {
    let masker = masker(&[
      ("PLAIN", "pa$word"),
      ("QUOTED", "@it's a pa$word: yes"),
      ("ESCAPED", "pa$word \"quoted\"\ttab"),
      ("MULTI", "line one is long enough\nline two $ has dollar\n"),
    ]);
    // As `docker compose config` (v5.5.1) writes them,
    // a literal `$` escaped as `$$` in every form.
    let config = r#"    environment:
      DQ: "pa$$word \"quoted\"\ttab"
      MULTI: |
        line one is long enough
        line two $$ has dollar
      PLAIN: pa$$word
      SQ: '@it''s a pa$$word: yes'
"#;
    assert_eq!(
      masker.mask(config),
      r#"    environment:
      DQ: "<ESCAPED>"
      MULTI: |
        <MULTI>
        <MULTI>
      PLAIN: <PLAIN>
      SQ: '<QUOTED>'
"#
    );
    // And still as it is.
    assert_eq!(masker.mask("PLAIN=pa$word"), "PLAIN=<PLAIN>");
    let once = masker.mask(config);
    assert_eq!(masker.mask(&once), once);
  }

  #[test]
  fn masks_folded_values() {
    let masker = masker(&[
      (
        "LONG",
        "correct horse battery staple correct horse battery staple correct horse battery staple zz",
      ),
      (
        "QUOTED",
        "@correct horse's battery staple correct horse battery staple correct horse battery: staple zz",
      ),
      (
        "ESCAPED",
        "correct horse battery staple correct horse battery staple \"correct horse\" battery\ttab  two spaces staple horse battery staple more more more",
      ),
      (
        "SPACES",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\t  bbbbbbbbbbbbbbbbbbb  cc  dd",
      ),
    ]);
    // As `docker compose config` (v5.5.1) writes them, folded at ~80
    // columns: plain, single quoted, double quoted (with a `\` keeping
    // the space after the fold), and in a list.
    let config = r#"    command:
      - echo
      - correct horse battery staple correct horse battery staple correct horse battery
        staple zz
    environment:
      DQTWO: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\t
        \ bbbbbbbbbbbbbbbbbbb  cc  dd"
      LONG: correct horse battery staple correct horse battery staple correct horse
        battery staple zz
      LONGDQ: "correct horse battery staple correct horse battery staple \"correct
        horse\" battery\ttab  two spaces staple horse battery staple more more more"
      SQLONG: '@correct horse''s battery staple correct horse battery staple correct
        horse battery: staple zz'
"#;
    assert_eq!(
      masker.mask(config),
      r#"    command:
      - echo
      - <LONG>
    environment:
      DQTWO: "<SPACES>"
      LONG: <LONG>
      LONGDQ: "<ESCAPED>"
      SQLONG: '<QUOTED>'
"#
    );
    let once = masker.mask(config);
    assert_eq!(masker.mask(&once), once);
    // With CRLF line endings too.
    assert_eq!(
      masker.mask(&config.replace('\n', "\r\n")),
      once.replace('\n', "\r\n")
    );
    // Only a space in the value matches a fold,
    // and only the whole value is masked.
    for contents in [
      "correct horse battery staple correct horse battery staple correct horse battery\nstaple",
      "correct horse battery staple correct horse battery staple correct horse batterystaple zz",
      "correct horse battery staple correct horse battery staple correct horse battery\n\nstaple zz",
    ] {
      assert_eq!(masker.mask(contents), contents);
    }
    // Never at the first or last char of the value.
    let masker = self::masker(&[("EDGES", " edge value ")]);
    assert_eq!(masker.mask("x edge value y"), "x<EDGES>y");
    assert_eq!(
      masker.mask("x\n edge\n  value\n y"),
      "x\n edge\n  value\n y"
    );
    assert_eq!(masker.mask("x edge\n  value y"), "x<EDGES>y");
  }

  #[test]
  fn masks_yaml_escaped_values() {
    let masker = masker(&[
      ("EMOJI", "pass😀word"),
      ("ESC", "pass\x1bword1"),
      ("DEL", "pass\x7fword"),
      ("NEL", "pass\u{85}word"),
      ("BOM", "pass\u{FEFF}word"),
      ("BOM_START", "\u{FEFF}pass word$x"),
      ("C1", "pass\u{9F}word"),
      ("NUL", "pass\0word"),
      ("CONTROL", "a\x0bb\x0cc\x07d\x08e"),
      ("DOLLAR", "a$b😀c"),
      ("LS", "pass\u{2028}word"),
      ("LS_SPACE", "pass\u{2028} words"),
      ("PS", "pass\u{2029}word"),
      ("LS_MULTI", "line one long enough\nline\u{2028}two\n"),
      ("NBSP", "pass\u{A0}word"),
    ]);
    // As `docker compose config` (v5.5.1) writes them: escaped by
    // go-yaml in a double quoted scalar, or a line separator followed
    // by the indentation of the next line.
    let config = "    environment:
      BOM: \"pass\\uFEFFword\"
      BOM_START: \"\\uFEFF\\x70\\x61\\x73\\x73\\x20\\x77\\x6F\\x72\\x64\\x24\\x78\"
      C1: \"pass\\x9Fword\"
      CONTROL: \"a\\vb\\fc\\ad\\be\"
      DEL: \"pass\\x7Fword\"
      DOLLAR: \"a$$b\\U0001F600c\"
      EMOJI: \"pass\\U0001F600word\"
      ESC: \"pass\\eword1\"
      LS: 'pass\u{2028}        word'
      LS_MULTI: |
        line one long enough
        line\u{2028}        two
      LS_SPACE: 'pass\u{2028}        words'
      NBSP: pass\u{A0}word
      NEL: \"pass\\Nword\"
      NUL: \"pass\\0word\"
      PS: 'pass\u{2029}        word'
";
    assert_eq!(
      masker.mask(config),
      "    environment:
      BOM: \"<BOM>\"
      BOM_START: \"<BOM_START>\"
      C1: \"<C1>\"
      CONTROL: \"<CONTROL>\"
      DEL: \"<DEL>\"
      DOLLAR: \"<DOLLAR>\"
      EMOJI: \"<EMOJI>\"
      ESC: \"<ESC>\"
      LS: '<LS>'
      LS_MULTI: |
        <LS_MULTI>
        <LS_MULTI>
      LS_SPACE: '<LS_SPACE>'
      NBSP: <NBSP>
      NEL: \"<NEL>\"
      NUL: \"<NUL>\"
      PS: '<PS>'
"
    );
    let once = masker.mask(config);
    assert_eq!(masker.mask(&once), once);
    // And still as they are (JSON and env files).
    assert_eq!(masker.mask("A=pass😀word"), "A=<EMOJI>");
    assert_eq!(masker.mask("A=pass\u{2028}word"), "A=<LS>");
    // The spaces after a line separator are part of the indentation.
    assert_eq!(
      masker.mask("'pass\u{2028}word' 'pass\u{2028}  words'"),
      "'<LS>' '<LS_SPACE>'"
    );
  }

  #[test]
  fn masks_short_lines_filling_a_line() {
    let masker = masker(&[
      ("CREDS", "admin\nhunter2\n"),
      ("JSON", "{\n  \"key\": \"long enough value\"\n}"),
      ("DOLLAR", "a$b\nlong enough line\n"),
    ]);
    // As `docker compose config` (v5.5.1) writes them.
    let config = r#"    environment:
      CREDS: |
        admin
        hunter2
      DOLLAR: |
        a$$b
        long enough line
      JSON: |-
        {
          "key": "long enough value"
        }
"#;
    assert_eq!(
      masker.mask(config),
      r#"    environment:
      CREDS: |
        <CREDS>
        <CREDS>
      DOLLAR: |
        <DOLLAR>
        <DOLLAR>
      JSON: |-
        {
          <JSON>
        }
"#
    );
    let once = masker.mask(config);
    assert_eq!(masker.mask(&once), once);
    assert_eq!(
      masker.mask(&config.replace('\n', "\r\n")),
      once.replace('\n', "\r\n")
    );
    // A short line is only masked filling a whole line.
    for contents in [
      "user: admin\n",
      "admin: x",
      "hunter2s",
      "  xhunter2\n",
      "{ admin }",
    ] {
      assert_eq!(masker.mask(contents), contents);
    }
    assert_eq!(masker.mask("admin"), "<CREDS>");
    assert_eq!(
      masker.mask("x\n\thunter2 \t\ny"),
      "x\n\t<CREDS> \t\ny"
    );
  }

  #[test]
  fn masks_overlapping_secrets() {
    for secrets in [
      [("A", "xy1"), ("B", "1secretvalue")],
      [("B", "1secretvalue"), ("A", "xy1")],
    ] {
      let masker = masker(&secrets);
      // The rest of the secret overlapping
      // the end of a match is masked with it.
      let once = masker.mask("TOKEN=xy1secretvalue x");
      assert_eq!(once, "TOKEN=<A><B> x");
      assert_eq!(masker.mask(&once), once);
      assert_eq!(masker.mask("xy1 1secretvalue"), "<A> <B>");
    }
    // A secret overlapping itself.
    let masker = masker(&[("REPEAT", "abab")]);
    assert_eq!(masker.mask("x abababab x"), "x <REPEAT> x");
  }

  #[test]
  fn masks_stack_logs() {
    let masker = Ok(masker(&[("DB_PASSWORD", "hunter2")]));
    let mut logs = vec![Log {
      stage: String::from(
        komodo_client::entities::update::file_contents_stage::COMPOSE_CONFIG,
      ),
      command: String::from("docker compose config # hunter2"),
      stdout: String::from("PASSWORD: hunter2\nOTHER: <DB_PASSWORD>"),
      stderr: String::from("hunter2"),
      success: true,
      ..Default::default()
    }];
    mask_logs(&masker, &mut logs);
    assert_eq!(logs.len(), 1);
    assert_eq!(
      logs[0].command,
      "docker compose config # <DB_PASSWORD>"
    );
    assert_eq!(
      logs[0].stdout,
      "PASSWORD: <DB_PASSWORD>\nOTHER: <DB_PASSWORD>"
    );
    assert_eq!(logs[0].stderr, "<DB_PASSWORD>");

    // Failing to load the secrets keeps the logs, adding a warning
    // which doesn't fail the execution.
    let mut logs =
      vec![Log::simple("Compose Up", String::from("hunter2"))];
    mask_logs(&Err(anyhow::anyhow!("db down")), &mut logs);
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].stdout, "hunter2");
    assert!(logs[1].stderr.contains("db down"));
    assert!(komodo_client::entities::all_logs_success(&logs));
  }

  #[test]
  fn longest_value_wins() {
    // In either map order, the longer secret is masked whole
    // rather than leaving the rest of it in plaintext.
    for secrets in [
      [("SHORT", "abc"), ("LONG", "abcdef")],
      [("LONG", "abcdef"), ("SHORT", "abc")],
    ] {
      assert_eq!(
        masker(&secrets).mask("a=abcdef b=abc c=abcde"),
        "a=<LONG> b=<SHORT> c=<SHORT>de"
      );
    }
  }

  #[test]
  fn masking_is_deterministic() {
    let secrets = [
      ("B_SAME", "same-value"),
      ("A_SAME", "same-value"),
      ("PART", "value"),
      ("OVERLAP", "e-val"),
    ];
    let contents = "x: same-value\ny: value\nz: some-value\n";
    // Each HashMap gets its own random iteration order.
    let expected = masker(&secrets).mask(contents);
    assert_eq!(
      expected,
      "x: <A_SAME>\ny: <PART>\nz: som<OVERLAP><PART>\n"
    );
    for _ in 0..50 {
      assert_eq!(masker(&secrets).mask(contents), expected);
    }
  }

  #[test]
  fn masking_is_idempotent() {
    // Secret values which show up in placeholders
    // would be masked again by a plain replace.
    let masker = masker(&[
      ("PASSWORD", "PASSWORD"),
      ("A", "B"),
      ("B", "secret"),
      ("LT", "<"),
      ("UNICODE", "pässwörd"),
    ]);
    for contents in [
      "PASSWORD",
      "secret B",
      "a < b",
      "<B> is <PASSWORD>",
      "ünïcödé pässwörd ünïcödé",
      "<UNKNOWN> <",
      "",
    ] {
      let once = masker.mask(contents);
      assert_eq!(masker.mask(&once), once, "{contents:?}");
    }
    assert_eq!(masker.mask("PASSWORD"), "<PASSWORD>");
    assert_eq!(masker.mask("secret B"), "<B> <A>");
    assert_eq!(masker.mask("a < b"), "a <LT> b");
    assert_eq!(
      masker.mask("ünïcödé pässwörd ünïcödé"),
      "ünïcödé <UNICODE> ünïcödé"
    );
  }
}
