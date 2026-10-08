//! Finds the config files which the config loader (`mogh_config`)
//! would skip, so Core and Periphery can refuse to start rather than
//! start without the settings in them.
//!
//! The loader reports a file which can't be read or doesn't parse
//! with a warning, and goes on without it. For a Periphery whose only
//! config file has a typo, that is an inbound server on the defaults,
//! without the `allowed_ips` or Core public keys set in the file.
//! Which files it loads is mirrored here (`mogh_config` 3.0: the
//! paths, directory scans by keyword, include files), as the loader
//! doesn't expose it.

use std::{
  collections::HashSet,
  path::{Path, PathBuf},
};

/// A config file which the config loader would skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnloadableConfigFile {
  pub path: PathBuf,
  /// Why, never including the contents (they may hold secrets).
  pub reason: String,
}

impl std::fmt::Display for UnloadableConfigFile {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "Config file {:?} {}. Not starting without the settings in it: fix the file, or remove it from the config paths.",
      self.path, self.reason
    )
  }
}

/// The first config file the config loader would load from `paths`
/// (with the same `keywords` and `include_file_name`) which it would
/// skip instead: one which can't be read, or doesn't parse.
///
/// `parses`: Whether the loader parses the file into a non empty
/// config, the loader run on that file alone. It reports why a file
/// doesn't parse itself. A file holding no settings (blank, comments
/// only, `{}`) is never one to skip, and isn't passed to it.
pub fn find_unloadable_config_file(
  paths: &[&Path],
  keywords: &[&str],
  include_file_name: &str,
  parses: impl Fn(&Path) -> bool,
) -> Option<UnloadableConfigFile> {
  for path in config_files(paths, keywords, include_file_name) {
    // Not a config file type: the loader can't read settings
    // from it either way, it skips it with a warning.
    if !has_config_type(&path) {
      continue;
    }
    let contents = match std::fs::read_to_string(&path) {
      Ok(contents) => contents,
      Err(e) => {
        return Some(UnloadableConfigFile {
          path,
          reason: format!("can't be read: {e}"),
        });
      }
    };
    if holds_no_settings(&contents) {
      continue;
    }
    if !parses(&path) {
      return Some(UnloadableConfigFile {
        path,
        reason: String::from(
          "doesn't parse, see the warning before this one",
        ),
      });
    }
  }
  None
}

/// The files the config loader loads from `paths`, deduplicated.
fn config_files(
  paths: &[&Path],
  keywords: &[&str],
  include_file_name: &str,
) -> Vec<PathBuf> {
  let mut files = Vec::new();
  for &path in paths {
    // A cicada source which fails to load stops the loader itself.
    if is_cicada_path(path) {
      continue;
    }
    // The loader skips paths which don't exist.
    let Ok(metadata) = std::fs::metadata(path) else {
      continue;
    };
    if metadata.is_dir() {
      collect_config_files(
        &mut files,
        &mut HashSet::new(),
        path,
        keywords,
        include_file_name,
      );
    } else if metadata.is_file() {
      files.push(path.to_path_buf());
    }
  }
  let mut seen = HashSet::new();
  files.retain(|file| {
    seen.insert(file.canonicalize().unwrap_or_else(|_| file.clone()))
  });
  files
}

/// A directory's own files matching a keyword (every file but env
/// files without keywords), then the paths of its include file,
/// recursively.
fn collect_config_files(
  files: &mut Vec<PathBuf>,
  // canonical directories on the current include stack
  visiting: &mut HashSet<PathBuf>,
  path: &Path,
  keywords: &[&str],
  include_file_name: &str,
) {
  if is_cicada_path(path) {
    return;
  }
  if path.is_file() {
    files.push(path.to_path_buf());
    return;
  }
  if !path.is_dir() {
    return;
  }
  let Ok(folder) = path.canonicalize() else {
    return;
  };
  if !visiting.insert(folder.clone()) {
    return;
  }
  let Ok(read_dir) = std::fs::read_dir(&folder) else {
    visiting.remove(&folder);
    return;
  };
  for entry in read_dir.flatten() {
    let path = entry.path();
    // Follows symlinks, like the loader.
    let Ok(metadata) = std::fs::metadata(&path) else {
      continue;
    };
    if !metadata.is_file() {
      continue;
    }
    let file_name = entry.file_name();
    let Some(file_name) = file_name.to_str() else {
      continue;
    };
    if file_name == include_file_name {
      continue;
    }
    let matches = if keywords.is_empty() {
      !is_env_file(&path)
    } else {
      keywords
        .iter()
        .any(|keyword| matches_config_keyword(keyword, file_name))
    };
    if matches {
      files.push(path);
    }
  }
  for include in includes(&folder, include_file_name) {
    collect_config_files(
      files,
      visiting,
      &include,
      keywords,
      include_file_name,
    );
  }
  visiting.remove(&folder);
}

/// The paths listed in a directory's include file which exist:
/// one per line, `#` comments (also after whitespace at the end of
/// a line) left out, relative to the directory.
fn includes(folder: &Path, include_file_name: &str) -> Vec<PathBuf> {
  let Ok(contents) =
    std::fs::read_to_string(folder.join(include_file_name))
  else {
    return Vec::new();
  };
  contents
    .split('\n')
    .map(str::trim)
    .filter(|line| !line.is_empty() && !line.starts_with('#'))
    .map(|line| {
      line
        .split_once(" #")
        .or_else(|| line.split_once("\t#"))
        .map(|(line, _)| line.trim())
        .unwrap_or(line)
    })
    // A cicada source which fails to load stops the loader itself.
    .filter(|line| !is_cicada_path(Path::new(line)))
    .map(|line| folder.join(line))
    .filter(|path| path.canonicalize().is_ok())
    .collect()
}

/// Whether a file name matches a config keyword, like the loader
/// matches them (the `wildcard` crate's defaults): the whole name,
/// with `*` matching any sequence, `?` any one byte, and `\`
/// escaping one of these three. A keyword which isn't valid that
/// way matches nothing: the loader refuses it anyway.
pub fn matches_config_keyword(
  keyword: &str,
  file_name: &str,
) -> bool {
  enum Token {
    Any,
    One,
    Byte(u8),
  }
  let mut tokens = Vec::new();
  let mut bytes = keyword.bytes();
  while let Some(byte) = bytes.next() {
    tokens.push(match byte {
      b'*' => Token::Any,
      b'?' => Token::One,
      b'\\' => match bytes.next() {
        Some(byte @ (b'*' | b'?' | b'\\')) => Token::Byte(byte),
        _ => return false,
      },
      byte => Token::Byte(byte),
    });
  }
  let input = file_name.as_bytes();
  let (mut token, mut index) = (0, 0);
  // The token after the last `*`, and the input index it was
  // tried at, to try it one byte further on a mismatch.
  let mut star: Option<(usize, usize)> = None;
  while index < input.len() {
    match tokens.get(token) {
      Some(Token::Any) => {
        token += 1;
        star = Some((token, index));
      }
      Some(Token::One) => {
        token += 1;
        index += 1;
      }
      Some(Token::Byte(byte)) if *byte == input[index] => {
        token += 1;
        index += 1;
      }
      _ => match star {
        Some((after_star, tried)) => {
          token = after_star;
          index = tried + 1;
          star = Some((after_star, tried + 1));
        }
        None => return false,
      },
    }
  }
  tokens[token..]
    .iter()
    .all(|token| matches!(token, Token::Any))
}

/// Whether the loader can parse the file, by its name: an env file,
/// or a toml / yaml / yml / json extension.
fn has_config_type(path: &Path) -> bool {
  is_env_file(path)
    || path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
      matches!(
        e.to_ascii_lowercase().as_str(),
        "toml" | "yaml" | "yml" | "json"
      )
    })
}

/// Named `.env`, or with the `env` extension (`app.env`).
fn is_env_file(path: &Path) -> bool {
  path.file_name().and_then(|name| name.to_str()) == Some(".env")
    || path
      .extension()
      .and_then(|ext| ext.to_str())
      .is_some_and(|ext| ext.eq_ignore_ascii_case("env"))
}

fn is_cicada_path(path: &Path) -> bool {
  path.to_string_lossy().starts_with("cicada:")
}

/// Whether config file contents hold no settings: blank, only
/// comments (toml, yaml, env files), yaml document markers, or an
/// empty object (`{}`).
fn holds_no_settings(contents: &str) -> bool {
  let rest = contents
    .lines()
    .map(str::trim)
    .filter(|line| {
      !line.is_empty()
        && !line.starts_with('#')
        && *line != "---"
        && *line != "..."
    })
    .flat_map(str::chars)
    .filter(|c| !c.is_whitespace())
    .collect::<String>();
  rest.is_empty() || rest == "{}"
}

#[cfg(test)]
mod tests {
  use super::*;

  struct TestDir(PathBuf);

  impl TestDir {
    fn new(name: &str) -> TestDir {
      let path = std::env::temp_dir().join(format!(
        "komodo_config_files_test_{}_{name}",
        std::process::id()
      ));
      let _ = std::fs::remove_dir_all(&path);
      std::fs::create_dir_all(&path).unwrap();
      TestDir(path)
    }

    fn write(&self, file: &str, contents: &str) -> PathBuf {
      let path = self.0.join(file);
      std::fs::create_dir_all(path.parent().unwrap()).unwrap();
      std::fs::write(&path, contents).unwrap();
      path
    }
  }

  impl Drop for TestDir {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.0);
    }
  }

  /// A stand in for the loader: the files written as `broken`
  /// don't parse.
  fn parses(path: &Path) -> bool {
    !std::fs::read_to_string(path).unwrap().contains("broken")
  }

  #[test]
  fn keywords_match_whole_file_names() {
    for (keyword, name, matches) in [
      ("*config.*", "config.toml", true),
      ("*config.*", "periphery.config.toml", true),
      ("*config.*", ".default.config.toml", true),
      ("*config.*", "config_a.toml", false),
      ("*config.*", "config", false),
      ("*config*.*", "config_a.toml", true),
      ("periphery", "periphery.config.toml", false),
      ("*periphery*", "periphery.config.toml", true),
      ("config.?oml", "config.toml", true),
      ("config.?oml", "config.tooml", false),
      ("*", "anything", true),
      ("", "", true),
      ("", "a", false),
      ("a*b*c", "aXbYc", true),
      ("a*b*c", "aXbY", false),
      ("**.toml", "config.toml", true),
      (r"config\*.toml", "config*.toml", true),
      (r"config\*.toml", "configX.toml", false),
      (r"config\?", "config?", true),
      (r"a\\b", r"a\b", true),
      // Invalid escapes match nothing, the loader refuses them.
      (r"\a*", "a.toml", false),
      ("config.*\\", "config.toml", false),
      // Case sensitive.
      ("*config.*", "CONFIG.toml", false),
    ] {
      assert_eq!(
        matches_config_keyword(keyword, name),
        matches,
        "{keyword} | {name}"
      );
    }
  }

  #[test]
  fn files_without_settings_are_no_problem() {
    for contents in [
      "",
      "\n  \n",
      "# all commented out\n# port = 8120\n",
      "---\n# yaml\n...\n",
      "{}",
      " { \n } ",
    ] {
      assert!(holds_no_settings(contents), "{contents:?}");
    }
    for contents in
      ["port = 8120", "port: 8120", "{\"port\": 8120}", "["]
    {
      assert!(!holds_no_settings(contents), "{contents:?}");
    }
  }

  #[test]
  fn finds_a_listed_file_which_does_not_parse() {
    let dir = TestDir::new("listed");
    let good = dir.write("periphery.config.toml", "port = 8120");
    let broken = dir.write("broken.toml", "broken = = 1");
    let empty = dir.write("empty.toml", "# nothing set\n");
    let missing = dir.0.join("missing.toml");

    assert_eq!(
      find_unloadable_config_file(
        &[&good, &empty, &missing],
        &["*config.*"],
        ".include",
        parses,
      ),
      None
    );
    let unloadable = find_unloadable_config_file(
      &[&good, &broken],
      // Keywords only apply to directory scans.
      &["*config.*"],
      ".include",
      parses,
    )
    .unwrap();
    assert_eq!(unloadable.path, broken);
    assert!(unloadable.to_string().contains("broken.toml"));
  }

  #[test]
  fn finds_scanned_and_included_files_which_do_not_parse() {
    let dir = TestDir::new("scanned");
    dir.write("config.toml", "port = 8120");
    // Not matched by the keyword, so never loaded.
    dir.write("other.toml", "broken");
    // Not a config file type: the loader skips it with a warning.
    dir.write("config.toml.bak", "broken");
    // Subdirectories are not scanned.
    dir.write("keys/config.toml", "broken");
    let path = dir.0.as_path();
    assert_eq!(
      find_unloadable_config_file(
        &[path],
        &["*config.*"],
        ".include",
        parses
      ),
      None
    );

    // A matching file which doesn't parse.
    let broken = dir.write("broken.config.yaml", "broken: [");
    let unloadable = find_unloadable_config_file(
      &[path],
      &["*config.*"],
      ".include",
      parses,
    )
    .unwrap();
    assert_eq!(unloadable.path.file_name(), broken.file_name());
    std::fs::remove_file(&broken).unwrap();

    // Without keywords every file is loaded, but env files.
    assert!(
      find_unloadable_config_file(&[path], &[], ".include", parses)
        .is_some()
    );
    std::fs::remove_file(dir.0.join("other.toml")).unwrap();
    std::fs::remove_file(dir.0.join("config.toml.bak")).unwrap();
    dir.write(".env", "broken");
    assert_eq!(
      find_unloadable_config_file(&[path], &[], ".include", parses),
      None
    );

    // An included directory's files are loaded too.
    let included = TestDir::new("included");
    included.write("config.toml", "broken");
    dir.write(
      ".include",
      &format!(
        "# shared config\n{} # the shared one\nmissing\n",
        included.0.display()
      ),
    );
    let unloadable = find_unloadable_config_file(
      &[path],
      &["*config.*"],
      ".include",
      parses,
    )
    .unwrap();
    assert!(unloadable.path.starts_with(&included.0));
  }

  #[test]
  fn a_file_which_can_not_be_read_is_unloadable() {
    let dir = TestDir::new("unreadable");
    let file = dir.write("config.toml", "");
    std::fs::write(&file, [0xff, 0xfe, 0x00]).unwrap();
    let unloadable =
      find_unloadable_config_file(&[&file], &[], ".include", parses)
        .unwrap();
    assert!(unloadable.reason.contains("can't be read"));
  }
}
