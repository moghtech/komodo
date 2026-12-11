//! The Swarm executions. Each is one request to a manager Server
//! of the Swarm, run by [swarm_op].

use std::fmt::Debug;

use formatting::format_serror;
use komodo_client::{
  api::execute::*,
  entities::{
    permission::PermissionLevel, swarm::Swarm, update::Update,
    user::User,
  },
};
use mogh_resolver::{HasResponse, Resolve};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
  api::execute::{ExecuteArgs, IntoLogs},
  helpers::{
    swarm::{SwarmRequest, swarm_request},
    update::update_update,
  },
  monitor::refresh_swarm_cache,
  permission::get_check_permissions,
};

/// One Swarm execution: checks Execute on the Swarm, stores the
/// Update, sends `request` to a manager Server ([swarm_request]) and
/// records the outcome: the logs it returns, or the error (`failure`
/// as its context) as a `stage` log. Then refreshes the Swarm's cache
/// (a failed request may still have changed part of it) and
/// finalizes the Update.
async fn swarm_op<R>(
  swarm: &str,
  user: &User,
  update: &Update,
  stage: &str,
  failure: &str,
  request: R,
) -> mogh_error::Result<Update>
where
  R: Debug + Clone + Serialize + HasResponse + SwarmRequest,
  R::Response: IntoLogs + DeserializeOwned,
{
  let swarm = get_check_permissions::<Swarm>(
    swarm,
    user,
    PermissionLevel::Execute.into(),
  )
  .await?;

  let mut update = update.clone();

  update_update(update.clone()).await?;

  match swarm_request(&swarm.config.server_ids, request).await {
    Ok(res) => update.logs.extend(res.into_logs()),
    Err(e) => update.push_error_log(
      stage,
      format_serror(&e.context(failure.to_string()).into()),
    ),
  }

  refresh_swarm_cache(&swarm, true).await;

  update.finalize();
  update_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<ExecuteArgs> for RemoveSwarmNodes {
  #[instrument(
    "RemoveSwarmNodes",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      nodes = serde_json::to_string(&self.nodes).unwrap_or_else(|e| e.to_string()),
      force = self.force,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Remove Swarm Nodes",
      "Failed to remove swarm nodes",
      periphery_client::api::swarm::RemoveSwarmNodes {
        nodes: self.nodes,
        force: self.force,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for UpdateSwarmNode {
  #[instrument(
    "UpdateSwarmNode",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      node = self.node,
      availability = format!("{:?}", self.availability),
      label_add = format!("{:?}", self.label_add),
      label_rm = format!("{:?}", self.label_rm),
      role = format!("{:?}", self.role),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Update Swarm Node",
      "Failed to update swarm node",
      periphery_client::api::swarm::UpdateSwarmNode {
        node: self.node,
        availability: self.availability,
        label_add: self.label_add,
        label_rm: self.label_rm,
        role: self.role,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RemoveSwarmStacks {
  #[instrument(
    "RemoveSwarmStacks",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      stacks = serde_json::to_string(&self.stacks).unwrap_or_else(|e| e.to_string()),
      detach = self.detach,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Remove Swarm Stacks",
      "Failed to remove swarm stacks",
      periphery_client::api::swarm::RemoveSwarmStacks {
        stacks: self.stacks,
        detach: self.detach,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RemoveSwarmServices {
  #[instrument(
    "RemoveSwarmServices",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      services = serde_json::to_string(&self.services).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Remove Swarm Services",
      "Failed to remove swarm services",
      periphery_client::api::swarm::RemoveSwarmServices {
        services: self.services,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for CreateSwarmConfig {
  #[instrument(
    "CreateSwarmConfig",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      config = self.name,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Create Swarm Config",
      "Failed to create swarm config",
      periphery_client::api::swarm::CreateSwarmConfig {
        name: self.name,
        data: self.data,
        labels: self.labels,
        template_driver: self.template_driver,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RotateSwarmConfig {
  #[instrument(
    "RotateSwarmConfig",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      config = self.config,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Rotate Swarm Config",
      "Failed to rotate swarm config",
      periphery_client::api::swarm::RotateSwarmConfig {
        config: self.config,
        data: self.data,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RemoveSwarmConfigs {
  #[instrument(
    "RemoveSwarmConfigs",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      configs = serde_json::to_string(&self.configs).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Remove Swarm Configs",
      "Failed to remove swarm configs",
      periphery_client::api::swarm::RemoveSwarmConfigs {
        configs: self.configs,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for CreateSwarmSecret {
  #[instrument(
    "CreateSwarmSecret",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      secret = self.name,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Create Swarm Secret",
      "Failed to create swarm secret",
      periphery_client::api::swarm::CreateSwarmSecret {
        name: self.name,
        data: self.data,
        driver: self.driver,
        labels: self.labels,
        template_driver: self.template_driver,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RotateSwarmSecret {
  #[instrument(
    "RotateSwarmSecret",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      secret = self.secret,
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Rotate Swarm Secret",
      "Failed to rotate swarm secret",
      periphery_client::api::swarm::RotateSwarmSecret {
        secret: self.secret,
        data: self.data,
      },
    )
    .await
  }
}

impl Resolve<ExecuteArgs> for RemoveSwarmSecrets {
  #[instrument(
    "RemoveSwarmSecrets",
    skip_all,
    fields(
      task_id = task_id.to_string(),
      operator = user.id,
      update_id = update.id,
      swarm = self.swarm,
      secrets = serde_json::to_string(&self.secrets).unwrap_or_else(|e| e.to_string()),
    )
  )]
  async fn resolve(
    self,
    ExecuteArgs {
      user,
      update,
      task_id,
    }: &ExecuteArgs,
  ) -> Result<Self::Response, Self::Error> {
    swarm_op(
      &self.swarm,
      user,
      update,
      "Remove Swarm Secrets",
      "Failed to remove swarm secrets",
      periphery_client::api::swarm::RemoveSwarmSecrets {
        secrets: self.secrets,
      },
    )
    .await
  }
}
