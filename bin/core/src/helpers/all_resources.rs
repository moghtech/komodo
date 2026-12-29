use std::collections::HashMap;

use komodo_client::entities::{
  action::Action, alerter::Alerter, build::Build, builder::Builder,
  deployment::Deployment, procedure::Procedure, repo::Repo,
  server::Server, stack::Stack, swarm::Swarm, sync::ResourceSync,
};

#[derive(Debug, Default)]
pub struct AllResourcesById {
  pub swarms: HashMap<String, Swarm>,
  pub servers: HashMap<String, Server>,
  pub deployments: HashMap<String, Deployment>,
  pub stacks: HashMap<String, Stack>,
  pub builds: HashMap<String, Build>,
  pub repos: HashMap<String, Repo>,
  pub procedures: HashMap<String, Procedure>,
  pub actions: HashMap<String, Action>,
  pub builders: HashMap<String, Builder>,
  pub alerters: HashMap<String, Alerter>,
  pub syncs: HashMap<String, ResourceSync>,
}

impl AllResourcesById {
  /// Loads every resource, the collections concurrently.
  pub async fn load() -> anyhow::Result<Self> {
    use crate::resource::get_id_to_resource_map as load;
    let id_to_tags = &HashMap::new();
    let match_tags = &[];
    let (
      swarms,
      servers,
      deployments,
      stacks,
      builds,
      repos,
      procedures,
      actions,
      builders,
      alerters,
      syncs,
    ) = tokio::try_join!(
      load::<Swarm>(id_to_tags, match_tags),
      load::<Server>(id_to_tags, match_tags),
      load::<Deployment>(id_to_tags, match_tags),
      load::<Stack>(id_to_tags, match_tags),
      load::<Build>(id_to_tags, match_tags),
      load::<Repo>(id_to_tags, match_tags),
      load::<Procedure>(id_to_tags, match_tags),
      load::<Action>(id_to_tags, match_tags),
      load::<Builder>(id_to_tags, match_tags),
      load::<Alerter>(id_to_tags, match_tags),
      load::<ResourceSync>(id_to_tags, match_tags),
    )?;
    Ok(Self {
      swarms,
      servers,
      deployments,
      stacks,
      builds,
      repos,
      procedures,
      actions,
      builders,
      alerters,
      syncs,
    })
  }
}
