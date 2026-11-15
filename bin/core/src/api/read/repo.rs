use komodo_client::{
  api::read::*,
  entities::{
    permission::PermissionLevel,
    repo::{
      Repo, RepoActionState, RepoListItem, RepoSortBy, RepoState,
    },
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::query::get_all_tags,
  permission::{cached_resources_for_user, get_check_permissions},
  resource,
  state::{action_states, all_resources_cache, repo_state_cache},
};

use super::{ReadArgs, list_limit};

impl Resolve<ReadArgs> for GetRepo {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Repo> {
    let mut repo = get_check_permissions::<Repo>(
      &self.repo,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    resource::secrets::open_or_redact_for_user::<Repo>(
      &mut repo, user,
    )
    .await?;
    Ok(repo)
  }
}

impl Resolve<ReadArgs> for ListRepos {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<RepoListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<RepoListItem> =
      match self.sort_by {
        RepoSortBy::Name => resource::ListItemSort::Name,
        RepoSortBy::Repo => {
          resource::ListItemSort::DbField("config.repo")
        }
        RepoSortBy::Branch => {
          resource::ListItemSort::DbField("config.branch")
        }
        RepoSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    let repos = resource::list_items_for_user::<Repo>(
      self.query,
      resource::ListItemsQueryOptions {
        limit,
        page: self.page,
        sort_desc: self.sort_desc,
        sort_by,
      },
      user,
      PermissionLevel::Read.into(),
      &all_tags,
      |repo| states.is_empty() || states.contains(&repo.info.state),
    )
    .await?;
    Ok(repos)
  }
}

impl Resolve<ReadArgs> for ListFullRepos {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullReposResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let states = self.query.specific.states.clone();
    let limit = list_limit(self.limit);
    let mut resources =
      resource::list_full_for_user_filtered::<Repo, _>(
        self.query,
        limit,
        self.page,
        user,
        PermissionLevel::Read.into(),
        &all_tags,
        |repo| {
          let states = states.clone();
          async move {
            if states.is_empty()
              || states
                .contains(&resource::get_repo_state(&repo.id).await)
            {
              Some(repo)
            } else {
              None
            }
          }
        },
      )
      .await?;
    // Secrets opened for admins, redacted for everyone else.
    resource::secrets::open_or_redact_list::<Repo>(
      &mut resources,
      user,
    );
    // The environment masked without Write.
    resource::contents::config_contents_list_for_user::<Repo>(
      &mut resources,
      user,
    )
    .await?;
    Ok(resources)
  }
}

impl Resolve<ReadArgs> for GetRepoActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<RepoActionState> {
    let repo = get_check_permissions::<Repo>(
      &self.repo,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .repo
      .get(&repo.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetReposSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetReposSummaryResponse> {
    let all = all_resources_cache().load_full();
    let repos = cached_resources_for_user::<Repo>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let mut res = GetReposSummaryResponse::default();

    let cache = repo_state_cache();
    let action_states = action_states();

    for repo in repos {
      res.total += 1;

      match (
        cache.get(&repo.id).await.unwrap_or_default(),
        action_states
          .repo
          .get(&repo.id)
          .await
          .unwrap_or_default()
          .get()?,
      ) {
        (_, action_states) if action_states.cloning => {
          res.cloning += 1;
        }
        (_, action_states) if action_states.pulling => {
          res.pulling += 1;
        }
        (_, action_states) if action_states.building => {
          res.building += 1;
        }
        (RepoState::Ok, _) => res.ok += 1,
        (RepoState::Failed, _) => res.failed += 1,
        (RepoState::Unknown, _) => {
          if !repo.template {
            res.unknown += 1
          }
        }
        // will never come off the cache in the building state, since that comes from action states
        (RepoState::Cloning, _)
        | (RepoState::Pulling, _)
        | (RepoState::Building, _) => {
          unreachable!()
        }
      }
    }

    Ok(res)
  }
}
