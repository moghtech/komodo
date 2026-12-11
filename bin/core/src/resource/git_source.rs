use std::collections::HashMap;

use komodo_client::entities::repo::Repo;

use crate::{helpers::repo_link, state::all_resources_cache};

/// The git fields of a repo backed Stack / Build / Sync.
pub struct GitSource {
  pub git_provider: String,
  pub repo: String,
  pub branch: String,
  pub git_https: bool,
}

/// The git source a list item shows: the linked Repo's, else the
/// resource's own.
pub struct ListedGitSource {
  pub git_provider: String,
  pub repo: String,
  pub branch: String,
  pub repo_link: String,
  /// Empty when it isn't linked to a Repo (or the Repo is gone).
  pub linked_repo_name: String,
}

/// The git source a list item shows for a resource with `own` git
/// fields, linked to the Repo `linked_repo` (an id, empty when not
/// linked), which overrides them. Repos from the all resources cache.
pub fn listed_git_source(
  linked_repo: &str,
  own: GitSource,
) -> ListedGitSource {
  listed_git_source_in(
    &all_resources_cache().load().repos,
    linked_repo,
    own,
  )
}

fn listed_git_source_in(
  repos: &HashMap<String, Repo>,
  linked_repo: &str,
  own: GitSource,
) -> ListedGitSource {
  let linked = (!linked_repo.is_empty())
    .then(|| repos.get(linked_repo))
    .flatten();
  let (source, linked_repo_name) = match linked {
    Some(repo) => (
      GitSource {
        git_provider: repo.config.git_provider.clone(),
        repo: repo.config.repo.clone(),
        branch: repo.config.branch.clone(),
        git_https: repo.config.git_https,
      },
      repo.name.clone(),
    ),
    None => (own, String::new()),
  };
  ListedGitSource {
    repo_link: repo_link(
      &source.git_provider,
      &source.repo,
      &source.branch,
      source.git_https,
    ),
    git_provider: source.git_provider,
    repo: source.repo,
    branch: source.branch,
    linked_repo_name,
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::repo::RepoConfig;

  use super::*;

  fn own() -> GitSource {
    GitSource {
      git_provider: String::from("github.com"),
      repo: String::from("me/own"),
      branch: String::from("main"),
      git_https: true,
    }
  }

  #[test]
  fn a_linked_repo_overrides_the_own_git_source() {
    let repos = HashMap::from([(
      String::from("repo-id"),
      Repo {
        id: String::from("repo-id"),
        name: String::from("infra"),
        config: RepoConfig {
          git_provider: String::from("git.example.com"),
          repo: String::from("ops/infra"),
          branch: String::from("prod"),
          git_https: false,
          ..Default::default()
        },
        ..Default::default()
      },
    )]);

    let source = listed_git_source_in(&repos, "repo-id", own());
    assert_eq!(source.repo, "ops/infra");
    assert_eq!(source.branch, "prod");
    assert_eq!(source.linked_repo_name, "infra");
    assert_eq!(source.repo_link, "http://git.example.com/ops/infra");

    // Not linked, or linked to a Repo which is gone.
    for linked_repo in ["", "deleted-id"] {
      let source = listed_git_source_in(&repos, linked_repo, own());
      assert_eq!(source.repo, "me/own");
      assert_eq!(source.linked_repo_name, "");
      assert_eq!(
        source.repo_link,
        "https://github.com/me/own/tree/main"
      );
    }
  }
}
