use anyhow::Context as _;
use command::{CommandOptions, run_komodo_standard_command};
use komodo_client::entities::{
  docker::{SwarmLists, node::SwarmNode, task::SwarmTask},
  update::Log,
};
use mogh_resolver::Resolve;
use periphery_client::api::swarm::*;
use shell_escape::unix::escape;

use crate::{
  docker::{config::list_swarm_configs, stack::list_swarm_stacks},
  state::docker_client,
};

mod config;
mod secret;
mod service;
mod stack;

impl Resolve<crate::api::Args> for PollSwarmStatus {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<PollSwarmStatusResponse> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    let (inspect, nodes, services, tasks) = tokio::join!(
      client.inspect_swarm(),
      client.list_swarm_nodes(),
      client.list_swarm_services(),
      client.list_swarm_tasks(),
    );
    // All of these need an active manager with quorum. A Server which
    // can't answer them (a worker, a manager which was demoted or left
    // the swarm, or one which lost quorum) can't report on the swarm,
    // and empty lists would read as a healthy swarm with nothing
    // deployed on it. So the poll fails instead: Core tries the next
    // manager, and marks the Swarm Unknown when none can answer.
    let (inspect, nodes, services, tasks) =
      (inspect?, nodes?, services?, tasks?);
    let (stacks, configs, secrets) = tokio::join!(
      list_swarm_stacks(&services),
      list_swarm_configs(&services),
      client.list_swarm_secrets(&services),
    );
    Ok(PollSwarmStatusResponse {
      inspect: Some(inspect),
      lists: SwarmLists {
        services,
        nodes,
        tasks,
        stacks: stacks?,
        configs: configs?,
        secrets: secrets?,
      },
    })
  }
}

// ======
//  Node
// ======

impl Resolve<crate::api::Args> for InspectSwarmNode {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<SwarmNode> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    client.inspect_swarm_node(&self.node).await
  }
}

impl Resolve<crate::api::Args> for UpdateSwarmNode {
  #[instrument(
    "UpdateSwarmNode",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      node = self.node,
      update = serde_json::to_string(&self).unwrap_or_else(|e| e.to_string())
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    Ok(
      run_komodo_standard_command(
        "Update Swarm Node",
        update_node_command(self),
        CommandOptions::default(),
      )
      .await,
    )
  }
}

/// The command is split into arguments like a shell would, so the
/// values are escaped: a label value with a space or a quote stays
/// one argument.
fn update_node_command(
  UpdateSwarmNode {
    node,
    availability,
    label_add,
    label_rm,
    role,
  }: UpdateSwarmNode,
) -> String {
  let mut command = String::from("docker node update");

  if let Some(role) = role {
    command += " --role=";
    command += role.as_ref();
  }

  if let Some(availability) = availability {
    command += " --availability=";
    command += availability.as_ref();
  }

  for key_value in label_add.into_iter().flatten() {
    command += " --label-add ";
    command += &escape(key_value.into());
  }

  for key in label_rm.into_iter().flatten() {
    command += " --label-rm ";
    command += &escape(key.into());
  }

  // `--` so a node beginning with `-` is not parsed as a flag.
  command += " -- ";
  command += &escape(node.into());

  command
}

impl Resolve<crate::api::Args> for RemoveSwarmNodes {
  #[instrument(
    "RemoveSwarmNodes",
    skip_all,
    fields(
      id = args.id.to_string(),
      core = args.core,
      nodes = serde_json::to_string(&self.nodes).unwrap_or_else(|e| e.to_string()),
      force = self.force,
    )
  )]
  async fn resolve(
    self,
    args: &crate::api::Args,
  ) -> anyhow::Result<Log> {
    let mut command = String::from("docker node rm");
    if self.force {
      command += " --force"
    }
    // `--` so a node beginning with `-` is not parsed as a flag.
    command += " --";
    for node in self.nodes {
      command += " ";
      command += &escape(node.into());
    }
    Ok(
      run_komodo_standard_command(
        "Remove Swarm Nodes",
        command,
        CommandOptions::default(),
      )
      .await,
    )
  }
}

// ======
//  Task
// ======

impl Resolve<crate::api::Args> for InspectSwarmTask {
  async fn resolve(
    self,
    _: &crate::api::Args,
  ) -> anyhow::Result<SwarmTask> {
    let client = docker_client().load();
    let client = client
      .iter()
      .next()
      .context("Could not connect to docker client")?;
    client.inspect_swarm_task(&self.task).await
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::docker::node::NodeSpecRoleEnum;

  use super::*;

  #[test]
  fn node_update_keeps_each_value_one_argument() {
    let command = update_node_command(UpdateSwarmNode {
      node: String::from("node 1"),
      availability: None,
      label_add: Some(vec![
        String::from("description=rack 4 east"),
        String::from("owner=o'brien"),
      ]),
      label_rm: Some(vec![String::from("old label")]),
      role: Some(NodeSpecRoleEnum::WORKER),
    });
    assert_eq!(
      shlex::split(&command).unwrap(),
      [
        "docker",
        "node",
        "update",
        "--role=WORKER",
        "--label-add",
        "description=rack 4 east",
        "--label-add",
        "owner=o'brien",
        "--label-rm",
        "old label",
        "--",
        "node 1",
      ]
    );
  }
}
