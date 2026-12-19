use anyhow::{Context, anyhow};

pub const QUOTE_PATTERN: &[char] = &['"', '\''];

/// Parses a list of key value pairs from a multiline string
///
/// Example source:
/// ```text
/// # Supports comments
/// KEY_1 = value_1 # end of line comments
///
/// # Supports string wrapped values
/// KEY_2="value_2"
/// 'KEY_3 = value_3'
///
/// # Also supports yaml list formats
/// - KEY_4: 'value_4'
/// - "KEY_5=value_5"
///
/// # Wrapping outer quotes are removed while inner quotes are preserved
/// "KEY_6 = 'value_6'"
/// ```
///
/// Note this preserves the wrapping string around value.
/// Writing environment file should format the value exactly as it comes in,
/// including the given wrapping quotes.
///
/// Returns:
/// ```text
/// [
///   ("KEY_1", "value_1"),
///   ("KEY_2", "\"value_2\""),
///   ("KEY_3", "value_3"),
///   ("KEY_4", "'value_4'"),
///   ("KEY_5", "value_5"),
///   ("KEY_6", "'value_6'"),
/// ]
/// ```
pub fn parse_key_value_list(
  input: &str,
) -> anyhow::Result<Vec<(String, String)>> {
  if input.trim().is_empty() {
    return Ok(Vec::new());
  }
  input
    .split('\n')
    // Enumerate before trimming, so reported line numbers
    // match the input (1-based).
    .enumerate()
    .map(|(i, line)| (i + 1, line.trim()))
    .filter(|(_, line)| {
      !line.is_empty()
        && !line.starts_with('#')
        && !line.starts_with("//")
    })
    .map(|(line_number, line)| {
      let line = line
        // Remove end of line comments
        .split_once(" #")
        .unwrap_or((line, ""))
        .0
        .trim()
        // Remove preceding '-' (yaml list)
        .trim_start_matches('-')
        .trim();
      let (key, value) =
        line.split_once(['=', ':']).with_context(|| {
          format!(
            "line {line_number}: missing assignment character ('=' or ':')"
          )
        })?;
      let key = key.trim();
      let value = value.trim();

      // Remove wrapping quotes when around key AND value
      let (key, value) = if key.starts_with(QUOTE_PATTERN)
        && !key.ends_with(QUOTE_PATTERN)
        && value.ends_with(QUOTE_PATTERN)
      {
        (
          key.strip_prefix(QUOTE_PATTERN).unwrap().trim(),
          value.strip_suffix(QUOTE_PATTERN).unwrap().trim(),
        )
      } else {
        (key, value)
      };

      if key.is_empty() {
        return Err(anyhow!(
          "line {line_number}: missing key before assignment character"
        ));
      }

      anyhow::Ok((key.to_string(), value.to_string()))
    })
    .collect::<anyhow::Result<Vec<_>>>()
}

/// Parses commands out of multiline string
/// and chains them together with '&&'
///
/// Supports full line and end of line comments, and escaped newlines.
///
/// ## Example:
/// ```sh
/// # comments supported
/// sh ./shell1.sh # end of line supported
/// sh ./shell2.sh
///
/// # escaped newlines supported
/// curl --header "Content-Type: application/json" \
///   --request POST \
///   --data '{"key": "value"}' \
///   https://destination.com
///
/// # print done
/// echo done
/// ```
/// becomes
/// ```sh
/// sh ./shell1.sh && sh ./shell2.sh && {long curl command} && echo done
/// ```
pub fn parse_multiline_command(command: impl AsRef<str>) -> String {
  let mut commands = Vec::<String>::new();
  let mut current = String::new();
  for line in command.as_ref().split('\n') {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
      continue;
    }
    // Remove end of line comments
    let line = line.split(" #").next().unwrap_or_default().trim();
    // A line ending in '\\' continues on the next line.
    // Only a trailing backslash is a continuation, backslashes
    // inside the line (eg. `-exec rm {} \\;`) are kept.
    if let Some(continued) = line.strip_suffix('\\') {
      current.push_str(continued.trim_end());
      current.push(' ');
      continue;
    }
    current.push_str(line);
    let finished = current.trim();
    if !finished.is_empty() {
      commands.push(finished.to_string());
    }
    current.clear();
  }
  // Trailing continuation without a following line
  let finished = current.trim();
  if !finished.is_empty() {
    commands.push(finished.to_string());
  }
  commands.join(" && ")
}

/// Parses a list of strings from a comment seperated and multiline string
///
/// Example source:
/// ```text
/// # supports comments
/// path/to/file1 # comment1
/// path/to/file2
///
/// # also supports comma seperated values
/// path/to/file3,path/to/file4
/// ```
///
/// Returns:
/// ```text
/// ["path/to/file1", "path/to/file2", "path/to/file3", "path/to/file4"]
/// ```
pub fn parse_string_list(source: impl AsRef<str>) -> Vec<String> {
  source
    .as_ref()
    .split('\n')
    .map(str::trim)
    .filter(|line| !line.is_empty() && !line.starts_with('#'))
    .filter_map(|line| line.split(" #").next())
    .flat_map(|line| line.split(','))
    .map(str::trim)
    .filter(|entry| !entry.is_empty())
    .map(str::to_string)
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn multiline_command_keeps_inner_backslashes() {
    assert_eq!(
      parse_multiline_command("find . -exec rm {} \\;"),
      "find . -exec rm {} \\;"
    );
    assert_eq!(
      parse_multiline_command("echo \"a \\\"q\\\" b\""),
      "echo \"a \\\"q\\\" b\""
    );
    assert_eq!(
      parse_multiline_command("printf \"%s \\n\" hello"),
      "printf \"%s \\n\" hello"
    );
  }

  #[test]
  fn multiline_command_joins_continuations() {
    assert_eq!(
      parse_multiline_command(
        "curl -X POST \\\n  --data '{}' \\\n  https://x.com\necho done"
      ),
      "curl -X POST --data '{}' https://x.com && echo done"
    );
    // Continuation without a space before the backslash
    assert_eq!(
      parse_multiline_command("echo a\\\necho b"),
      "echo a echo b"
    );
    // Comments and blank lines between continuations
    assert_eq!(
      parse_multiline_command(
        "# full line comment\nsh ./a.sh # end of line\n\nsh ./b.sh\n"
      ),
      "sh ./a.sh && sh ./b.sh"
    );
  }

  #[test]
  fn key_value_list_rejects_empty_key_and_reports_real_line() {
    assert!(parse_key_value_list("=value").is_err());
    assert!(parse_key_value_list(":").is_err());
    let err = parse_key_value_list("\n\nA=1\nBROKEN")
      .unwrap_err()
      .to_string();
    assert!(err.contains("line 4"), "{err}");
    assert_eq!(
      parse_key_value_list("KEY=").unwrap(),
      vec![("KEY".to_string(), String::new())]
    );
    assert_eq!(
      parse_key_value_list("  A = 1 # comment\n- B: two").unwrap(),
      vec![
        ("A".to_string(), "1".to_string()),
        ("B".to_string(), "two".to_string())
      ]
    );
  }
}
