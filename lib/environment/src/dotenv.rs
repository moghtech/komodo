//! Reads env files the way `docker compose --env-file` does.
//!
//! `docker stack deploy` has no `--env-file`: it interpolates the
//! compose files with its own process environment. To give Swarm
//! mode Stacks the same env files as Compose mode ones, Periphery
//! reads them with this parser and passes the variables as the
//! environment of the `docker stack` commands.
//!
//! The rules follow the compose dotenv parser, checked against
//! `docker compose config --environment`:
//!
//! - `KEY=VALUE` and `KEY: VALUE`, with an optional `export ` prefix.
//!   Spaces around the key and the separator are ignored.
//! - Blank lines, and lines starting with `#`, are skipped. So is a
//!   UTF-8 byte order mark at the start of the file.
//! - A key alone on its line is taken from the shell environment.
//! - Unquoted values end at the line end, or at ` #` (inline comment),
//!   are trimmed, and have variables expanded.
//! - Single quoted values are literal (only `\'` is unescaped).
//! - Double quoted values support `\n`, `\r`, `\t`, `\\`, `\"` and `\$`,
//!   and have variables expanded. Quoted values may span lines.
//! - Expansion: `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR-default}`,
//!   `${VAR:+alt}`, `${VAR+alt}`, `${VAR:?error}`, `${VAR?error}`,
//!   and `$$` for a literal `$`. A variable resolves from the shell
//!   environment first, then from the values defined before it
//!   (also in earlier files).
//! - The shell environment wins over the files: a key it already has
//!   is not overridden.

use std::path::Path;

use anyhow::{Context as _, anyhow};

/// Reads the env files in order, later files overriding earlier
/// ones, and returns the variables to add to the environment of a
/// child process: those the current process doesn't already have
/// (see the [module docs](self)).
pub fn read_env_files(
  paths: &[impl AsRef<Path>],
) -> anyhow::Result<Vec<(String, String)>> {
  let shell = |name: &str| std::env::var(name).ok();
  let mut env = Vec::new();
  for path in paths {
    let path = path.as_ref();
    let contents = std::fs::read_to_string(path)
      .with_context(|| format!("Failed to read env file {path:?}"))?;
    parse_env(&contents, &mut env, &shell).with_context(|| {
      format!("Failed to parse env file {path:?}")
    })?;
  }
  env.retain(|(key, _)| shell(key).is_none());
  Ok(env)
}

/// Parses env file `contents` into `env`, replacing the value of a
/// key already in it. `shell` is the shell environment.
pub fn parse_env(
  contents: &str,
  env: &mut Vec<(String, String)>,
  shell: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<()> {
  // Editors on Windows often start a UTF-8 file with a byte order
  // mark, which compose skips. Kept, it would be part of the first
  // key (or stop the first line being read as a comment).
  let contents =
    contents.strip_prefix('\u{feff}').unwrap_or(contents);
  let contents = contents.replace("\r\n", "\n");
  let mut rest = contents.as_str();
  let mut line = 1;
  loop {
    rest = skip_blank_and_comments(rest, &mut line);
    if rest.is_empty() {
      return Ok(());
    }
    if let Some(after) = rest.strip_prefix("export")
      && after.starts_with([' ', '\t'])
    {
      rest = after.trim_start_matches([' ', '\t']);
    }

    let key_end = rest.find(['=', ':', '\n']).unwrap_or(rest.len());
    let key = rest[..key_end].trim();
    validate_key(key, line)?;

    // A key alone on its line inherits the shell value.
    if key_end == rest.len() || rest[key_end..].starts_with('\n') {
      if let Some(value) = shell(key) {
        insert(env, key, value);
      }
      rest = &rest[key_end..];
      continue;
    }

    let value_src =
      rest[key_end + 1..].trim_start_matches([' ', '\t']);
    let (value, after) = match value_src.chars().next() {
      Some(quote @ ('\'' | '"')) => {
        let (raw, after) = split_quoted(value_src, quote, &mut line)?;
        let value = if quote == '"' {
          expand(&expand_escapes(raw), env, shell)?
        } else {
          raw.replace("\\'", "'")
        };
        // Anything after the closing quote is ignored.
        let after = match after.find('\n') {
          Some(newline) => &after[newline..],
          None => "",
        };
        (value, after)
      }
      _ => {
        let (value, after) = match value_src.find('\n') {
          Some(newline) => {
            (&value_src[..newline], &value_src[newline..])
          }
          None => (value_src, ""),
        };
        let value = match value.find(" #") {
          Some(comment) => &value[..comment],
          None => value,
        };
        (expand(value.trim_end(), env, shell)?, after)
      }
    };
    insert(env, key, value);
    rest = after;
  }
}

fn insert(env: &mut Vec<(String, String)>, key: &str, value: String) {
  match env.iter_mut().find(|(k, _)| k == key) {
    Some((_, existing)) => *existing = value,
    None => env.push((key.to_string(), value)),
  }
}

fn skip_blank_and_comments<'a>(
  mut rest: &'a str,
  line: &mut usize,
) -> &'a str {
  loop {
    let trimmed = rest.trim_start_matches([' ', '\t']);
    if let Some(after) = trimmed.strip_prefix('\n') {
      *line += 1;
      rest = after;
    } else if trimmed.starts_with('#') {
      match trimmed.find('\n') {
        Some(newline) => {
          *line += 1;
          rest = &trimmed[newline + 1..];
        }
        None => return "",
      }
    } else {
      return trimmed;
    }
  }
}

fn validate_key(key: &str, line: usize) -> anyhow::Result<()> {
  if key.is_empty() {
    return Err(anyhow!("line {line}: missing variable name"));
  }
  if key.contains(char::is_whitespace) {
    return Err(anyhow!("line {line}: key cannot contain a space"));
  }
  if let Some(c) = key.chars().find(|c| {
    !(c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '[' | ']'))
  }) {
    return Err(anyhow!(
      "line {line}: unexpected character {c:?} in variable name {key:?}"
    ));
  }
  Ok(())
}

/// Splits a value starting with `quote` into its raw contents
/// (escapes untouched) and what follows the closing quote.
fn split_quoted<'a>(
  src: &'a str,
  quote: char,
  line: &mut usize,
) -> anyhow::Result<(&'a str, &'a str)> {
  let start_line = *line;
  let mut escaped = false;
  for (i, c) in src.char_indices().skip(1) {
    if c == '\n' {
      *line += 1;
    }
    if escaped {
      escaped = false;
    } else if c == '\\' {
      escaped = true;
    } else if c == quote {
      return Ok((&src[1..i], &src[i + 1..]));
    }
  }
  let first_line = src.lines().next().unwrap_or_default();
  Err(anyhow!(
    "line {start_line}: unterminated quoted value {first_line}"
  ))
}

/// The escape sequences of a double quoted value. `\$` becomes
/// `$$`, which expansion turns into a literal `$`.
fn expand_escapes(raw: &str) -> String {
  let mut out = String::with_capacity(raw.len());
  let mut chars = raw.chars();
  while let Some(c) = chars.next() {
    if c != '\\' {
      out.push(c);
      continue;
    }
    match chars.next() {
      Some('n') => out.push('\n'),
      Some('r') => out.push('\r'),
      Some('t') => out.push('\t'),
      Some('\\') => out.push('\\'),
      Some('"') => out.push('"'),
      Some('$') => out.push_str("$$"),
      Some(other) => {
        out.push('\\');
        out.push(other);
      }
      None => out.push('\\'),
    }
  }
  out
}

/// Expands the variables in `value`. A variable resolves from the
/// shell environment first, then from the values defined so far.
fn expand(
  value: &str,
  env: &[(String, String)],
  shell: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
  let lookup = |name: &str| {
    shell(name).or_else(|| {
      env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    })
  };
  substitute(value, &lookup)
}

fn substitute(
  template: &str,
  lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
  let mut out = String::with_capacity(template.len());
  let mut rest = template;
  while let Some(dollar) = rest.find('$') {
    out.push_str(&rest[..dollar]);
    let after = &rest[dollar + 1..];
    if let Some(after) = after.strip_prefix('$') {
      out.push('$');
      rest = after;
    } else if let Some(braced) = after.strip_prefix('{') {
      let close = closing_brace(braced).with_context(|| {
        format!("Invalid template: \"${{{braced}\"")
      })?;
      out.push_str(&braced_variable(&braced[..close], lookup)?);
      rest = &braced[close + 1..];
    } else if after.starts_with(is_name_start) {
      let end =
        after.find(|c| !is_name_char(c)).unwrap_or(after.len());
      out.push_str(&lookup(&after[..end]).unwrap_or_default());
      rest = &after[end..];
    } else {
      // Not a variable, eg. `$1`, `$-` or a trailing `$`.
      out.push('$');
      rest = after;
    }
  }
  out.push_str(rest);
  Ok(out)
}

/// The index of the `}` closing a `${`, given what follows the `${`.
/// Nested `${...}` (in default values) are skipped.
fn closing_brace(src: &str) -> Option<usize> {
  let bytes = src.as_bytes();
  let mut depth = 1;
  let mut i = 0;
  while i < bytes.len() {
    match bytes[i] {
      b'$' if bytes.get(i + 1) == Some(&b'$') => i += 2,
      b'$' if bytes.get(i + 1) == Some(&b'{') => {
        depth += 1;
        i += 2;
      }
      b'}' => {
        depth -= 1;
        if depth == 0 {
          return Some(i);
        }
        i += 1;
      }
      _ => i += 1,
    }
  }
  None
}

/// Evaluates the inside of `${...}`.
fn braced_variable(
  inner: &str,
  lookup: &dyn Fn(&str) -> Option<String>,
) -> anyhow::Result<String> {
  let invalid = || anyhow!("Invalid template: \"${{{inner}}}\"");
  if !inner.starts_with(is_name_start) {
    return Err(invalid());
  }
  let name_end =
    inner.find(|c| !is_name_char(c)).unwrap_or(inner.len());
  let (name, modifier) = inner.split_at(name_end);
  let value = lookup(name);
  let set_non_empty = value.as_ref().is_some_and(|v| !v.is_empty());
  let res = if modifier.is_empty() {
    value.unwrap_or_default()
  } else if let Some(default) = modifier.strip_prefix(":-") {
    if set_non_empty {
      value.unwrap_or_default()
    } else {
      substitute(default, lookup)?
    }
  } else if let Some(default) = modifier.strip_prefix('-') {
    match value {
      Some(value) => value,
      None => substitute(default, lookup)?,
    }
  } else if let Some(alt) = modifier.strip_prefix(":+") {
    if set_non_empty {
      substitute(alt, lookup)?
    } else {
      String::new()
    }
  } else if let Some(alt) = modifier.strip_prefix('+') {
    if value.is_some() {
      substitute(alt, lookup)?
    } else {
      String::new()
    }
  } else if let Some(error) = modifier.strip_prefix(":?") {
    if set_non_empty {
      value.unwrap_or_default()
    } else {
      return Err(required_variable(name, error));
    }
  } else if let Some(error) = modifier.strip_prefix('?') {
    match value {
      Some(value) => value,
      None => return Err(required_variable(name, error)),
    }
  } else {
    return Err(invalid());
  };
  Ok(res)
}

fn required_variable(name: &str, error: &str) -> anyhow::Error {
  anyhow!("required variable {name} is missing a value: {error}")
}

fn is_name_start(c: char) -> bool {
  c.is_ascii_alphabetic() || c == '_'
}

fn is_name_char(c: char) -> bool {
  c.is_ascii_alphanumeric() || c == '_'
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Parses with a fixed shell environment.
  fn parse_with(
    contents: &str,
    shell: &[(&str, &str)],
  ) -> anyhow::Result<Vec<(String, String)>> {
    let shell = |name: &str| {
      shell
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
    };
    let mut env = Vec::new();
    parse_env(contents, &mut env, &shell)?;
    Ok(env)
  }

  fn parse(contents: &str) -> Vec<(String, String)> {
    parse_with(contents, &[]).unwrap()
  }

  fn get<'a>(env: &'a [(String, String)], key: &str) -> &'a str {
    env
      .iter()
      .find(|(k, _)| k == key)
      .map(|(_, v)| v.as_str())
      .unwrap_or_else(|| panic!("missing {key} in {env:?}"))
  }

  // The expected values below are what
  // `docker compose --env-file <file> config --environment`
  // (Docker Compose v2, with Docker 29) gives for the same lines.

  #[test]
  fn unquoted_values() {
    let env = parse(
      "PASSWORD=pa$$word\nGREETING=hello world\nA=val #comment\nB=val#nocomment\nC=  lead and trail  \nD= #only\nE=a\\\\b\nF=x\\#y\nG=ab\"cd\nH=it's\nI=\n",
    );
    assert_eq!(get(&env, "PASSWORD"), "pa$word");
    assert_eq!(get(&env, "GREETING"), "hello world");
    assert_eq!(get(&env, "A"), "val");
    assert_eq!(get(&env, "B"), "val#nocomment");
    assert_eq!(get(&env, "C"), "lead and trail");
    assert_eq!(get(&env, "D"), "#only");
    assert_eq!(get(&env, "E"), "a\\\\b");
    assert_eq!(get(&env, "F"), "x\\#y");
    assert_eq!(get(&env, "G"), "ab\"cd");
    assert_eq!(get(&env, "H"), "it's");
    assert_eq!(get(&env, "I"), "");
  }

  #[test]
  fn quoted_values() {
    let env = parse(
      "A=\"line1\\nline2\"\nB=\"q\\\"x\"\nC=\"d\\$ollar\"\nD=\"tab\\tx\"\nE=\"back\\\\slash\"\nF=\"ml\nsecond\"\nG='it\\'s'\nH='a\\nb'\nI='lit$eral'\nJ=\"x\\qy\"\nK=\"val\"trailing\nL=  \"spaced quoted\"  \nM='sq #notcomment' #c\nN=\"dq #notcomment\" # c\nO='l1\nl2'\n",
    );
    assert_eq!(get(&env, "A"), "line1\nline2");
    assert_eq!(get(&env, "B"), "q\"x");
    assert_eq!(get(&env, "C"), "d$ollar");
    assert_eq!(get(&env, "D"), "tab\tx");
    assert_eq!(get(&env, "E"), "back\\slash");
    assert_eq!(get(&env, "F"), "ml\nsecond");
    assert_eq!(get(&env, "G"), "it's");
    assert_eq!(get(&env, "H"), "a\\nb");
    assert_eq!(get(&env, "I"), "lit$eral");
    assert_eq!(get(&env, "J"), "x\\qy");
    assert_eq!(get(&env, "K"), "val");
    assert_eq!(get(&env, "L"), "spaced quoted");
    assert_eq!(get(&env, "M"), "sq #notcomment");
    assert_eq!(get(&env, "N"), "dq #notcomment");
    assert_eq!(get(&env, "O"), "l1\nl2");
  }

  #[test]
  fn keys_and_lines() {
    let env = parse_with(
      "# full comment\n\n  F=indented\nexport A=exp\nexport  B=\"x y\"\nC: colon value\nD = spaced \nA-B=2\nA.B=3\nINHERITED\nUNSET_INHERITED\nexport\nE=crlf\r\nE2=\"q\"\r\n",
      &[("INHERITED", "inh")],
    )
    .unwrap();
    assert_eq!(get(&env, "F"), "indented");
    assert_eq!(get(&env, "A"), "exp");
    assert_eq!(get(&env, "B"), "x y");
    assert_eq!(get(&env, "C"), "colon value");
    assert_eq!(get(&env, "D"), "spaced");
    assert_eq!(get(&env, "A-B"), "2");
    assert_eq!(get(&env, "A.B"), "3");
    assert_eq!(get(&env, "INHERITED"), "inh");
    assert!(env.iter().all(|(k, _)| k != "UNSET_INHERITED"));
    assert!(env.iter().all(|(k, _)| k != "export"));
    assert_eq!(get(&env, "E"), "crlf");
    assert_eq!(get(&env, "E2"), "q");
  }

  #[test]
  fn expansion() {
    let env = parse(
      "A=${UNSET:-def}\nB=${UNSET-def2}\nC=${A:+alt}\nD=${UNSET:+alt}\nE=$A$B\nF=${A}x\nG=$$lit\nH=\\$lit2\nI='${A}'\nJ=$\nK=a$\nL=$1abc\nM=$-x\nN=$ {X}\nO=a$$\nP=${LATER}\nLATER=l\nQ=x\nQ=${Q}y\nR=bee\nS=${UNSET:-${R}x}\nT=\"$UNSETZZ-$$-\\$\"\nEMPTY=\nU=${EMPTY-set}\nV=${EMPTY:-unset}\nW=${EMPTY+plus}\nX=${UNSET+plus}\n",
    );
    assert_eq!(get(&env, "A"), "def");
    assert_eq!(get(&env, "B"), "def2");
    assert_eq!(get(&env, "C"), "alt");
    assert_eq!(get(&env, "D"), "");
    assert_eq!(get(&env, "E"), "defdef2");
    assert_eq!(get(&env, "F"), "defx");
    assert_eq!(get(&env, "G"), "$lit");
    assert_eq!(get(&env, "H"), "\\");
    assert_eq!(get(&env, "I"), "${A}");
    assert_eq!(get(&env, "J"), "$");
    assert_eq!(get(&env, "K"), "a$");
    assert_eq!(get(&env, "L"), "$1abc");
    assert_eq!(get(&env, "M"), "$-x");
    assert_eq!(get(&env, "N"), "$ {X}");
    assert_eq!(get(&env, "O"), "a$");
    assert_eq!(get(&env, "P"), "");
    assert_eq!(get(&env, "Q"), "xy");
    assert_eq!(get(&env, "S"), "beex");
    assert_eq!(get(&env, "T"), "-$-$");
    assert_eq!(get(&env, "U"), "");
    assert_eq!(get(&env, "V"), "unset");
    assert_eq!(get(&env, "W"), "plus");
    assert_eq!(get(&env, "X"), "");
  }

  #[test]
  fn leading_byte_order_mark_is_skipped() {
    let env = parse("\u{feff}APP_PORT=8080\r\nB=2\r\n");
    assert_eq!(get(&env, "APP_PORT"), "8080");
    assert_eq!(get(&env, "B"), "2");
    // A first line comment is still a comment.
    let env = parse("\u{feff}# comment\nA=1\n");
    assert_eq!(env, vec![(String::from("A"), String::from("1"))]);
    // Only at the start of the file, like compose.
    let env = parse("A=1\nB=\u{feff}x\n");
    assert_eq!(get(&env, "B"), "\u{feff}x");
    assert!(
      parse_with("A=1\n\u{feff}C=3\n", &[])
        .unwrap_err()
        .to_string()
        .contains("unexpected character '\\u{feff}'")
    );
  }

  #[test]
  fn shell_environment_wins_in_references() {
    let env = parse_with(
      "ZED=fromfile\nA=${ZED}-ref\n",
      &[("ZED", "fromos")],
    )
    .unwrap();
    assert_eq!(get(&env, "A"), "fromos-ref");
  }

  #[test]
  fn later_files_override_and_reference_earlier() {
    let shell = |_: &str| None;
    let mut env = Vec::new();
    parse_env("A=one\n", &mut env, &shell).unwrap();
    parse_env("B=${A}-two\nA=three\n", &mut env, &shell).unwrap();
    assert_eq!(get(&env, "A"), "three");
    assert_eq!(get(&env, "B"), "one-two");
  }

  #[test]
  fn errors() {
    let err = |contents: &str| {
      format!("{:#}", parse_with(contents, &[]).unwrap_err())
    };
    assert!(err("A=\"open\n").contains("unterminated quoted value"));
    assert!(
      err("BAD KEY=1\n").contains("key cannot contain a space")
    );
    assert!(err("@K=at\n").contains("unexpected character '@'"));
    assert!(err("A=${UNSET:?must set}\n").contains(
      "required variable UNSET is missing a value: must set"
    ));
    assert!(err("A=${UNCLOSED\n").contains("Invalid template"));
    assert!(err("A=${}\n").contains("Invalid template"));
  }
}
