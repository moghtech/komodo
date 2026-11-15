use std::{
  collections::{HashMap, HashSet},
  fs,
  path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};
use formatting::{Color, bold, colored, format_serror, muted};
use komodo_client::entities::{
  sync::SyncFileContents,
  tag::Tag,
  toml::{ResourceToml, ResourcesToml},
  update::Log,
};

use crate::helpers::validations::{
  contained_path, read_capped_file_blocking,
};

/// The Sync's `match_tags` filter of the declared resources.
///
/// A declared tag may be a tag id or a name ([ResourceToml::tags]),
/// so it is matched by the rule compute_deltas filters with
/// ([super::include_resource_by_tags]: an id counts as its tag's
/// name). Comparing the raw strings instead dropped a resource
/// tagged by id at read time, while the current one still matched
/// and was deleted as undeclared.
#[derive(Clone, Copy)]
pub struct MatchTags<'a> {
  /// The tag names a resource must carry, all of them.
  pub names: &'a [String],
  /// Every tag by id, to read the declared tag ids as names.
  pub id_to_tags: &'a HashMap<String, Tag>,
}

impl MatchTags<'_> {
  pub fn includes(&self, resource_tags: &[String]) -> bool {
    super::include_resource_by_tags(
      resource_tags,
      self.id_to_tags,
      self.names,
    )
  }
}

/// Reads the resource files of a repo / files on host Sync at its
/// `resource_path` (files and directories, relative to `root_path`).
/// A path which can't be read is a file error, and so is an empty
/// `resource_path`: it reads nothing, which a delete pass would take
/// as "nothing is declared" (K3-3).
pub fn read_resources(
  root_path: &Path,
  resource_path: &[String],
  match_tags: MatchTags,
  logs: &mut Vec<Log>,
  files: &mut Vec<SyncFileContents>,
  file_errors: &mut Vec<SyncFileContents>,
) -> anyhow::Result<ResourcesToml> {
  let mut resources = ResourcesToml::default();

  if resource_path.is_empty() {
    file_errors.push(SyncFileContents {
      resource_path: String::new(),
      path: String::from("resource_path"),
      contents: format_serror(&anyhow!(NO_RESOURCE_PATH).into()),
    });
    logs.push(Log::error(
      "Read remote resources",
      format!("{}: {NO_RESOURCE_PATH}", colored("ERROR", Color::Red)),
    ));
    return Ok(resources);
  }

  for resource_path in resource_path {
    let resource_path = resource_path
      .parse::<PathBuf>()
      .context("Invalid resource path")?;
    let full_path = match contained_path(root_path, &resource_path) {
      Ok(full_path) => full_path,
      Err(e) => {
        file_errors.push(SyncFileContents {
          resource_path: String::new(),
          path: resource_path.display().to_string(),
          contents: format_serror(&e.into()),
        });
        logs.push(Log::error(
          "Read remote resources",
          format!(
            "{}: Resource path {} is not allowed.",
            colored("ERROR", Color::Red),
            bold(resource_path.display())
          ),
        ));
        continue;
      }
    };

    let mut log = format!(
      "{}: reading resources from {full_path:?}",
      muted("INFO")
    );

    if full_path.is_file() {
      if let Err(e) = read_resource_file(
        root_path,
        None,
        &resource_path,
        match_tags,
        &mut resources,
        &mut log,
        files,
      )
      .with_context(|| {
        format!("failed to read resources from {full_path:?}")
      }) {
        file_errors.push(SyncFileContents {
          resource_path: String::new(),
          path: resource_path.display().to_string(),
          contents: format_serror(&e.into()),
        });
        logs.push(Log::error("Read remote resources", log));
      } else {
        logs.push(Log::simple("Read remote resources", log));
      };
    } else if full_path.is_dir() {
      if let Err(e) = read_resources_directory(
        root_path,
        &resource_path,
        &PathBuf::new(),
        match_tags,
        &mut resources,
        &mut log,
        files,
        file_errors,
        &mut HashSet::new(),
      )
      .with_context(|| {
        format!("Failed to read resources from {full_path:?}")
      }) {
        file_errors.push(SyncFileContents {
          resource_path: String::new(),
          path: resource_path.display().to_string(),
          contents: format_serror(&e.into()),
        });
        logs.push(Log::error("Read remote resources", log));
      } else {
        logs.push(Log::simple("Read remote resources", log));
      };
    } else if !full_path.exists() {
      file_errors.push(SyncFileContents {
        resource_path: String::new(),
        path: resource_path.display().to_string(),
        contents: format_serror(
          &anyhow!("Initialize the file to proceed.")
            .context(format!("Path {full_path:?} does not exist."))
            .into(),
        ),
      });
      log.push_str(&format!(
        "{}: Resoure path {} does not exist.",
        colored("ERROR", Color::Red),
        bold(resource_path.display())
      ));
      logs.push(Log::error("Read remote resources", log));
    } else {
      log.push_str(&format!(
        "{}: Resoure path {} exists, but is neither a file nor a directory.",
        colored("WARN", Color::Red),
        bold(resource_path.display())
      ));
      logs.push(Log::error("Read remote resources", log));
    }
  }

  Ok(resources)
}

const NO_RESOURCE_PATH: &str = "No resource path is configured, so \
  no resource file is read. Set 'resource_path' to the files and / or \
  directories holding the resource files, relative to the repo root \
  (or for files on host, to the Sync's directory under the \
  'sync_directory' of Core).";

/// Use when incoming resource path is a file.
fn read_resource_file(
  root_path: &Path,
  // relative to root path.
  resource_path: Option<&Path>,
  // relative to resource path if provided, or root path.
  file_path: &Path,
  match_tags: MatchTags,
  resources: &mut ResourcesToml,
  log: &mut String,
  files: &mut Vec<SyncFileContents>,
) -> anyhow::Result<()> {
  let relative_path = if let Some(resource_path) = resource_path {
    resource_path.join(file_path)
  } else {
    file_path.to_path_buf()
  };
  if !is_toml(&relative_path) {
    return Ok(());
  }
  // Also checks the files found walking a directory,
  // which can be symlinks out of the root.
  let full_path = contained_path(root_path, &relative_path)?;
  // Only a regular file up to 1 MiB is read.
  let contents = read_capped_file_blocking(&full_path)?;

  files.push(SyncFileContents {
    resource_path: resource_path
      .map(|path| path.display().to_string())
      .unwrap_or_default(),
    path: file_path.display().to_string(),
    contents: contents.clone(),
  });
  let more = super::deserialize_resources_toml(&contents)
    .context("failed to parse resource file contents")?;
  log.push('\n');
  let path_for_view =
    if let Some(resource_path) = resource_path.as_ref() {
      resource_path.join(file_path)
    } else {
      file_path.to_path_buf()
    };
  log.push_str(&format!(
    "{}: {} from {}",
    muted("INFO"),
    colored("adding resources", Color::Green),
    colored(path_for_view.display(), Color::Blue)
  ));

  extend_resources(resources, more, match_tags);

  Ok(())
}

/// Reads down into directories.
///
/// The walk doesn't follow symlinks on its own ('DirEntry::file_type'
/// doesn't). A symlink is only followed after 'contained_path' resolves
/// it inside the root, so the walk (and the errors it reports, which
/// anyone who can read the Sync sees) never reaches outside the root.
/// Each directory is read once, so a symlink back up the tree can't
/// walk in circles.
#[allow(clippy::too_many_arguments)]
fn read_resources_directory(
  root_path: &Path,
  // relative to root path.
  resource_path: &Path,
  // relative to resource path. start as empty path
  curr_path: &Path,
  match_tags: MatchTags,
  resources: &mut ResourcesToml,
  log: &mut String,
  files: &mut Vec<SyncFileContents>,
  file_errors: &mut Vec<SyncFileContents>,
  // The resolved directories already read.
  visited: &mut HashSet<PathBuf>,
) -> anyhow::Result<()> {
  let full_resource_path = root_path.join(resource_path);
  let full_path = full_resource_path.join(curr_path);
  let real_path = full_path.canonicalize().with_context(|| {
    format!("Failed to resolve directory at {full_path:?}")
  })?;
  if !visited.insert(real_path) {
    return Ok(());
  }
  let directory = fs::read_dir(&full_path).with_context(|| {
    format!("Failed to read directory contents at {full_path:?}")
  })?;
  for entry in directory.into_iter().flatten() {
    let path = entry.path();
    let curr_path =
      path.strip_prefix(&full_resource_path).unwrap_or(&path);
    let Ok(file_type) = entry.file_type() else {
      continue;
    };
    let (is_file, is_dir) = if file_type.is_symlink() {
      match contained_path(root_path, resource_path.join(curr_path)) {
        Ok(real) => (real.is_file(), real.is_dir()),
        Err(e) => {
          // Only reported where the walk would have read through
          // the link: a resource file, or a directory. The error
          // names the link, not where it points.
          if is_toml(curr_path) || path.is_dir() {
            file_errors.push(SyncFileContents {
              resource_path: resource_path.display().to_string(),
              path: curr_path.display().to_string(),
              contents: format_serror(&e.into()),
            });
          }
          continue;
        }
      }
    } else {
      (file_type.is_file(), file_type.is_dir())
    };
    if is_file {
      if let Err(e) = read_resource_file(
        root_path,
        Some(resource_path),
        curr_path,
        match_tags,
        resources,
        log,
        files,
      )
      .with_context(|| {
        format!("failed to read resources from {full_path:?}")
      }) {
        file_errors.push(SyncFileContents {
          resource_path: String::new(),
          path: resource_path.display().to_string(),
          contents: format_serror(&e.into()),
        });
      };
    } else if is_dir
      && let Err(e) = read_resources_directory(
        root_path,
        resource_path,
        curr_path,
        match_tags,
        resources,
        log,
        files,
        file_errors,
        visited,
      )
      .with_context(|| {
        format!("failed to read resources from {path:?}")
      })
    {
      file_errors.push(SyncFileContents {
        resource_path: resource_path.display().to_string(),
        path: curr_path.display().to_string(),
        contents: format_serror(&e.into()),
      });
      log.push('\n');
      log.push_str(&format!(
        "{}: {} from {}",
        colored("ERROR", Color::Red),
        colored("adding resources", Color::Green),
        colored(path.display(), Color::Blue)
      ));
    }
  }
  Ok(())
}

fn is_toml(path: &Path) -> bool {
  path
    .extension()
    .map(|ext| ext == "toml")
    .unwrap_or_default()
}

pub fn extend_resources(
  resources: &mut ResourcesToml,
  more: ResourcesToml,
  match_tags: MatchTags,
) {
  macro_rules! extend_filtered {
    ($($field:ident),* $(,)?) => {
      $(
        resources.$field.extend(filter_by_tag(more.$field, match_tags));
      )*
    };
  }
  // New resource types need to be added here manually.
  extend_filtered!(
    servers,
    swarms,
    stacks,
    deployments,
    builds,
    repos,
    procedures,
    actions,
    alerters,
    builders,
    resource_syncs,
  );
  resources.user_groups.extend(more.user_groups);
  resources.variables.extend(more.variables);
}

fn filter_by_tag<T: Default>(
  resources: Vec<ResourceToml<T>>,
  match_tags: MatchTags,
) -> Vec<ResourceToml<T>> {
  resources
    .into_iter()
    .filter(|resource| match_tags.includes(&resource.tags))
    .collect()
}

#[cfg(all(test, unix))]
mod tests {
  use std::os::unix::fs::symlink;

  use super::*;

  fn variable(name: &str) -> String {
    format!("[[variable]]\nname = \"{name}\"\nvalue = \"{name}\"\n")
  }

  /// ```text
  /// base/
  ///   secret
  ///   elsewhere/leaked.toml
  ///   repo/                 <- the root
  ///     resources/          <- the resource path
  ///       a.toml
  ///       sub/b.toml
  ///       inner  -> repo/resources/sub
  ///       self   -> repo/resources
  ///       up     -> repo
  ///       out    -> base/elsewhere
  ///       out.md -> base/secret
  /// ```
  #[test]
  fn walk_stays_inside_root() {
    let base = std::env::temp_dir()
      .join(format!("komodo-sync-walk-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("repo");
    let resources = root.join("resources");
    fs::create_dir_all(resources.join("sub")).unwrap();
    fs::create_dir_all(base.join("elsewhere")).unwrap();
    fs::write(base.join("secret"), "").unwrap();
    fs::write(base.join("elsewhere/leaked.toml"), variable("LEAKED"))
      .unwrap();
    fs::write(resources.join("a.toml"), variable("A")).unwrap();
    fs::write(resources.join("sub/b.toml"), variable("B")).unwrap();
    symlink(resources.join("sub"), resources.join("inner")).unwrap();
    symlink(&resources, resources.join("self")).unwrap();
    symlink(&root, resources.join("up")).unwrap();
    symlink(base.join("elsewhere"), resources.join("out")).unwrap();
    symlink(base.join("secret"), resources.join("out.md")).unwrap();

    let (mut logs, mut files, mut file_errors) =
      (Vec::new(), Vec::new(), Vec::new());
    let id_to_tags = HashMap::new();
    let no_match_tags = MatchTags {
      names: &[],
      id_to_tags: &id_to_tags,
    };
    let resources = read_resources(
      &root,
      &[String::from("resources")],
      no_match_tags,
      &mut logs,
      &mut files,
      &mut file_errors,
    )
    .unwrap();

    // Each file inside is read once, however many links reach it.
    let mut names = resources
      .variables
      .iter()
      .map(|v| v.name.as_str())
      .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["A", "B"]);
    assert_eq!(files.len(), 2);
    // The link out of the root is reported by its own path,
    // without walking it. The non resource file link is ignored.
    assert_eq!(file_errors.len(), 1, "{file_errors:?}");
    assert_eq!(file_errors[0].path, "out");
    let reported = format!("{file_errors:?}{logs:?}");
    assert!(!reported.contains("leaked"), "{reported}");
    assert!(!reported.contains("elsewhere"), "{reported}");

    fs::remove_dir_all(&base).unwrap();
  }

  /// A repo / files on host Sync without a resource path reads
  /// nothing: a file error, so neither RunSync nor the pending view
  /// take it as "nothing declared" (K3-3).
  #[test]
  fn an_empty_resource_path_is_a_file_error() {
    let root = std::env::temp_dir()
      .join(format!("komodo-sync-no-path-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("resources.toml"), variable("A")).unwrap();

    let (mut logs, mut files, mut file_errors) =
      (Vec::new(), Vec::new(), Vec::new());
    let id_to_tags = HashMap::new();
    let no_match_tags = MatchTags {
      names: &[],
      id_to_tags: &id_to_tags,
    };
    let read = read_resources(
      &root,
      &[],
      no_match_tags,
      &mut logs,
      &mut files,
      &mut file_errors,
    )
    .unwrap();

    assert!(read.variables.is_empty());
    assert!(files.is_empty());
    assert_eq!(file_errors.len(), 1, "{file_errors:?}");
    assert!(
      file_errors[0].contents.contains("resource_path"),
      "{:?}",
      file_errors[0]
    );
    assert!(logs.iter().any(|log| !log.success), "{logs:?}");

    fs::remove_dir_all(&root).unwrap();
  }

  #[test]
  fn resource_files_over_the_cap_are_not_read() {
    use git::MAX_READ_FILE_BYTES;

    let root = std::env::temp_dir()
      .join(format!("komodo-sync-cap-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let resources = root.join("resources");
    fs::create_dir_all(&resources).unwrap();
    fs::write(resources.join("a.toml"), variable("A")).unwrap();
    // A valid resource file, padded past the cap with a comment.
    let mut big = variable("BIG");
    big.push('#');
    big.push_str(&"x".repeat(MAX_READ_FILE_BYTES as usize));
    fs::write(resources.join("big.toml"), &big).unwrap();
    fs::write(root.join("big.toml"), &big).unwrap();

    let (mut logs, mut files, mut file_errors) =
      (Vec::new(), Vec::new(), Vec::new());
    let id_to_tags = HashMap::new();
    let no_match_tags = MatchTags {
      names: &[],
      id_to_tags: &id_to_tags,
    };
    let read = read_resources(
      &root,
      &[String::from("resources"), String::from("big.toml")],
      no_match_tags,
      &mut logs,
      &mut files,
      &mut file_errors,
    )
    .unwrap();

    // The directory's other file is still read.
    let names = read
      .variables
      .iter()
      .map(|v| v.name.as_str())
      .collect::<Vec<_>>();
    assert_eq!(names, ["A"]);
    assert_eq!(files.len(), 1);
    // Both big files (in the directory, and as a resource path)
    // are reported, by size.
    assert_eq!(file_errors.len(), 2, "{file_errors:?}");
    for error in &file_errors {
      assert!(error.contents.contains("big.toml"), "{error:?}");
      assert!(error.contents.contains("(1 MiB)"), "{error:?}");
    }

    fs::remove_dir_all(&root).unwrap();
  }

  /// A resource whose `tags` name the matched tag by its id is read,
  /// exactly as compute_deltas includes it (K3-2). Dropped at read
  /// time, it was missing from the declared resources while the
  /// current one still matched, so a deleting Sync deleted it as
  /// undeclared (and without delete it was never updated).
  #[test]
  fn match_tags_keep_resources_tagged_by_id() {
    use komodo_client::entities::deployment::Deployment;

    use crate::sync::{ResourceSyncTrait, managed_declarations};

    const PROD_ID: &str = "6560a1b2c3d4e5f6a7b8c9d0";
    const UNKNOWN_ID: &str = "6560a1b2c3d4e5f6a7b8c9d1";
    let root = std::env::temp_dir()
      .join(format!("komodo-sync-tag-ids-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let declared = [
      ("by-id", PROD_ID),
      ("by-name", "prod"),
      ("other", "dev"),
      ("unknown-id", UNKNOWN_ID),
    ];
    let file = declared
      .iter()
      .map(|(name, tag)| {
        format!(
          "[[deployment]]\nname = \"{name}\"\ntags = [\"{tag}\"]\n"
        )
      })
      .collect::<String>();
    fs::write(root.join("resources.toml"), &file).unwrap();

    let id_to_tags = HashMap::from([(
      PROD_ID.to_string(),
      Tag {
        id: PROD_ID.to_string(),
        name: String::from("prod"),
        owner: String::new(),
        color: Default::default(),
      },
    )]);
    let names = [String::from("prod")];
    let match_tags = MatchTags {
      names: &names,
      id_to_tags: &id_to_tags,
    };
    let (mut logs, mut files, mut file_errors) =
      (Vec::new(), Vec::new(), Vec::new());
    let read = read_resources(
      &root,
      &[String::from("resources.toml")],
      match_tags,
      &mut logs,
      &mut files,
      &mut file_errors,
    )
    .unwrap();
    assert!(file_errors.is_empty(), "{file_errors:?}");

    let read_names = read
      .deployments
      .iter()
      .map(|d| d.name.as_str())
      .collect::<Vec<_>>();
    assert_eq!(read_names, ["by-id", "by-name"]);
    // The read keeps what compute_deltas keeps, no more, no less.
    let all = crate::sync::deserialize_resources_toml(&file).unwrap();
    for deployment in &all.deployments {
      let included = Deployment::include_resource_partial(
        &deployment.name,
        &deployment.config,
        None,
        None,
        &deployment.tags,
        &id_to_tags,
        &names,
      );
      assert_eq!(
        read_names.contains(&deployment.name.as_str()),
        included,
        "{}",
        deployment.name
      );
    }
    // And counts as declared for the empty delete refusal.
    assert_eq!(managed_declarations(&Default::default(), &read), 2);

    // The UI defined contents go through the same filter.
    let mut ui_defined = ResourcesToml::default();
    extend_resources(&mut ui_defined, all, match_tags);
    assert_eq!(ui_defined.deployments.len(), 2);

    fs::remove_dir_all(&root).unwrap();
  }
}
