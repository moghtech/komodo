use anyhow::{Context, anyhow};
use komodo_client::{
  api::read::*,
  entities::{
    permission::{PermissionLevel, PermissionLevelAndSpecifics},
    swarm::{
      Swarm, SwarmActionState, SwarmListItem, SwarmSortBy, SwarmState,
    },
  },
};
use mogh_resolver::Resolve;

use crate::{
  helpers::{
    log_search::periphery_log_search_terms, query::get_all_tags,
    swarm::swarm_request,
  },
  permission::{
    cached_resources_for_user, get_check_permissions,
    get_user_permission_on_resource,
  },
  resource,
  state::{
    action_states, all_resources_cache, server_status_cache,
    swarm_status_cache,
  },
};

use super::{ReadArgs, deployment::MAX_LOG_LENGTH, list_limit};

impl Resolve<ReadArgs> for GetSwarm {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Swarm> {
    Ok(
      get_check_permissions::<Swarm>(
        &self.swarm,
        user,
        PermissionLevel::Read.into(),
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarms {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<Vec<SwarmListItem>> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    let sort_by: resource::ListItemSort<SwarmListItem> =
      match self.sort_by {
        SwarmSortBy::Name => resource::ListItemSort::Name,
        SwarmSortBy::State => {
          resource::ListItemSort::InMemory(Box::new(|a, b| {
            a.info
              .state
              .cmp(&b.info.state)
              .then_with(|| a.name.cmp(&b.name))
          }))
        }
      };
    Ok(
      resource::list_items_for_user::<Swarm>(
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
        |_| true,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListFullSwarms {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListFullSwarmsResponse> {
    let all_tags = if self.query.tags.is_empty() {
      vec![]
    } else {
      get_all_tags(None).await?
    };
    let limit = list_limit(self.limit);
    Ok(
      resource::list_full_for_user::<Swarm>(
        self.query,
        limit as i64,
        self.page.saturating_mul(limit),
        user,
        PermissionLevel::Read.into(),
        &all_tags,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for GetSwarmActionState {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SwarmActionState> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let action_state = action_states()
      .swarm
      .get(&swarm.id)
      .await
      .unwrap_or_default()
      .get()?;
    Ok(action_state)
  }
}

impl Resolve<ReadArgs> for GetSwarmsSummary {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetSwarmsSummaryResponse> {
    let all = all_resources_cache().load_full();
    let swarms = cached_resources_for_user::<Swarm>(
      &all,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let mut res = GetSwarmsSummaryResponse::default();

    let cache = swarm_status_cache();

    for swarm in swarms {
      res.total += 1;

      match cache
        .get(&swarm.id)
        .await
        .map(|status| status.state)
        .unwrap_or_default()
      {
        SwarmState::Unknown => {
          res.unknown += 1;
        }
        SwarmState::Healthy => {
          res.healthy += 1;
        }
        SwarmState::Unhealthy => {
          res.unhealthy += 1;
        }
        SwarmState::Down => {
          res.down += 1;
        }
      }
    }

    Ok(res)
  }
}

impl Resolve<ReadArgs> for InspectSwarm {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    let mut inspect = cache
      .inspect
      .as_ref()
      .cloned()
      .context("SwarmInspectInfo not available")?;
    // The join tokens, and the secrets Komodo knows in plaintext:
    // for admins and users with Write on the Swarm.
    let write = user.admin
      || join_tokens_visible(
        &get_user_permission_on_resource::<Swarm>(user, &swarm.id)
          .await?,
      );
    if !write {
      inspect.join_tokens = None;
    }
    Ok(
      resource::contents::inspect_for_access(
        inspect, write, &mut None,
      )
      .await?,
    )
  }
}

/// Whether InspectSwarm returns the join tokens to a (non admin)
/// user with `permission` on the Swarm: with Write only. The join
/// tokens let any machine which can reach a manager join the swarm,
/// with the manager token as a manager: in control of every node,
/// service and secret. So they're for those who can change the
/// Swarm, not everyone who can inspect it.
fn join_tokens_visible(
  permission: &PermissionLevelAndSpecifics,
) -> bool {
  permission.level >= PermissionLevel::Write
}

impl Resolve<ReadArgs> for ListSwarmNodes {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmNodesResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.nodes.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmNode {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmNodeResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmNode {
        node: self.node,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarmServices {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmServicesResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.services.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmService {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmServiceResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmService {
        service: self.service,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for GetSwarmServiceLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<GetSwarmServiceLogResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;
    swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::GetSwarmServiceLog {
        service: self.service,
        tail: self.tail.min(MAX_LOG_LENGTH),
        timestamps: self.timestamps,
        no_task_ids: self.no_task_ids,
        no_resolve: self.no_resolve,
        details: self.details,
      },
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ReadArgs> for SearchSwarmServiceLog {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<SearchSwarmServiceLogResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.logs(),
    )
    .await?;
    swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::GetSwarmServiceLogSearch {
        service: self.service,
        terms: periphery_log_search_terms(
          self.terms,
          self.combinator,
        ),
        combinator: self.combinator,
        invert: self.invert,
        timestamps: self.timestamps,
        no_task_ids: self.no_task_ids,
        no_resolve: self.no_resolve,
        details: self.details,
      },
    )
    .await
    .map_err(Into::into)
  }
}

impl Resolve<ReadArgs> for ListSwarmTasks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmTasksResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.tasks.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmTask {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmTaskResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmTask {
        task: self.task,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarmSecrets {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmSecretsResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.secrets.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmSecret {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmSecretResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmSecret {
        secret: self.secret,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarmConfigs {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmConfigsResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.configs.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmConfig {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmConfigResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmConfig {
        config: self.config,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarmStacks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<ListSwarmStacksResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    let cache =
      swarm_status_cache().get_or_insert_default(&swarm.id).await;
    if let Some(lists) = &cache.lists {
      Ok(lists.stacks.clone())
    } else {
      Ok(Vec::new())
    }
  }
}

impl Resolve<ReadArgs> for InspectSwarmStack {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> mogh_error::Result<InspectSwarmStackResponse> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.inspect(),
    )
    .await?;
    let res = swarm_request(
      &swarm.config.server_ids,
      periphery_client::api::swarm::InspectSwarmStack {
        stack: self.stack,
      },
    )
    .await?;
    // Masked without Write on the Swarm.
    Ok(
      resource::contents::inspect_for_user::<Swarm, _>(
        res, user, &swarm.id,
      )
      .await?,
    )
  }
}

impl Resolve<ReadArgs> for ListSwarmNetworks {
  async fn resolve(
    self,
    ReadArgs { user }: &ReadArgs,
  ) -> Result<Self::Response, Self::Error> {
    let swarm = get_check_permissions::<Swarm>(
      &self.swarm,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;

    let cache = server_status_cache();

    for server_id in swarm.config.server_ids {
      let Some(status) = cache.get(&server_id).await else {
        continue;
      };
      let Some(docker) = &status.docker else {
        continue;
      };
      let networks = docker
        .networks
        .iter()
        .filter(|network| {
          network.driver.as_deref() == Some("overlay")
        })
        .cloned()
        .collect::<Vec<_>>();
      return Ok(networks);
    }

    Err(
      anyhow!(
        "Failed to retrieve swarm networks from any manager node."
      )
      .into(),
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// K2-10: InspectSwarm (which needs Inspect) returns the join
  /// tokens to Write only: never to Read or Execute with Inspect.
  #[test]
  fn join_tokens_need_write() {
    for (permission, visible) in [
      (PermissionLevel::Read.inspect(), false),
      (PermissionLevel::Execute.inspect(), false),
      (PermissionLevel::Execute.all(), false),
      (PermissionLevel::Write.into(), true),
      (PermissionLevel::Write.inspect(), true),
    ] {
      assert_eq!(
        join_tokens_visible(&permission),
        visible,
        "{permission:?}"
      );
    }
  }
}
