use std::collections::HashSet;

use anyhow::Context;
use colored::Colorize;
use comfy_table::{Attribute, Cell, Color};
use futures_util::{TryStreamExt, stream::FuturesUnordered};
use komodo_client::{
  api::read::{self, ListAllContainers},
  entities::{
    config::cli::args::container::{
      Container, ContainerCommand, InspectContainer,
    },
    docker::{
      self,
      container::{
        ContainerListItem, ContainerSortBy, ContainerStateStatusEnum,
      },
    },
  },
};

use crate::{
  command::{
    Page, PrintTable, clamp_sha, exact_names, matches_wildcards,
    parse_wildcards, print_items,
  },
  config::cli_config,
};

pub async fn handle(container: &Container) -> anyhow::Result<()> {
  match &container.command {
    None => list_containers(container).await,
    Some(ContainerCommand::Inspect(inspect)) => {
      inspect_container(inspect).await
    }
  }
}

async fn list_containers(
  Container {
    all,
    down,
    links,
    reverse,
    containers: names,
    images,
    networks,
    servers,
    format,
    page,
    command: _,
  }: &Container,
) -> anyhow::Result<()> {
  let client = super::komodo_client().await?;
  // Every matching container: the filters Core has are given to it,
  // the others are applied here, and the page after them.
  // Containers carry `server_name` inline, no Server lookup needed.
  let containers = client
    .read(ListAllContainers {
      servers: exact_names(servers),
      tags: Default::default(),
      terms: Default::default(),
      state: if *all || *down {
        Vec::new()
      } else {
        vec![ContainerStateStatusEnum::Running]
      },
      limit: Some(0),
      page: 0,
      sort_by: ContainerSortBy::Server,
      sort_desc: false,
    })
    .await?;

  let names = parse_wildcards(names);
  let servers = parse_wildcards(servers);
  let images = parse_wildcards(images);
  let networks = parse_wildcards(networks);

  let mut containers = containers
    .into_iter()
    .filter(|c| {
      let state_check = if *all {
        true
      } else if *down {
        !matches!(c.state, ContainerStateStatusEnum::Running)
      } else {
        matches!(c.state, ContainerStateStatusEnum::Running)
      };
      let network_check = matches_wildcards(
        &networks,
        &c.network_mode
          .as_deref()
          .map(|n| vec![n])
          .unwrap_or_default(),
      ) || matches_wildcards(
        &networks,
        &c.networks.iter().map(String::as_str).collect::<Vec<_>>(),
      );
      state_check
        && network_check
        && matches_wildcards(&names, &[c.name.as_str()])
        && matches_wildcards(
          &servers,
          &c.server_name
            .as_deref()
            .map(|i| vec![i])
            .unwrap_or_default(),
        )
        && matches_wildcards(
          &images,
          &c.image.as_deref().map(|i| vec![i]).unwrap_or_default(),
        )
    })
    .collect::<Vec<_>>();
  containers.sort_by(|a, b| {
    a.state
      .cmp(&b.state)
      .then(a.name.cmp(&b.name))
      .then(a.server_name.cmp(&b.server_name))
      .then(a.network_mode.cmp(&b.network_mode))
      .then(a.image.cmp(&b.image))
  });
  if *reverse {
    containers.reverse();
  }
  let page = Page::of(containers, *page, CONTAINER_PAGE_SIZE);
  let hint = page.hint("Containers");
  if !page.items.is_empty() {
    print_items(page.items, *format, *links)?;
  }
  if let Some(hint) = hint {
    eprintln!("{hint}");
  }
  Ok(())
}

/// Containers are listed this many per page.
const CONTAINER_PAGE_SIZE: usize = 100;

pub async fn inspect_container(
  inspect: &InspectContainer,
) -> anyhow::Result<()> {
  let client = super::komodo_client().await?;
  // Containers carry `server_name` inline, no Server lookup needed.
  let containers = client
    .read(ListAllContainers {
      servers: inspect.servers.clone(),
      tags: Default::default(),
      terms: vec![inspect.container.clone()],
      state: Default::default(),
      limit: Some(0),
      page: 0,
      sort_by: ContainerSortBy::Server,
      sort_desc: false,
    })
    .await?;

  let mut containers = containers
    .into_iter()
    .map(|c| async move {
      client
        .read(read::InspectContainer {
          container: c.name,
          server: c
            .server_name
            .context("Container doesn't have server_name")?,
        })
        .await
    })
    .collect::<FuturesUnordered<_>>()
    .try_collect::<Vec<_>>()
    .await?;

  containers.sort_by(|a, b| a.name.cmp(&b.name));

  match containers.len() {
    0 => {
      println!(
        "{}: Did not find any containers matching '{}'",
        "INFO".green(),
        inspect.container.bold()
      );
    }
    1 => {
      println!("{}", serialize_container(inspect, &containers[0])?);
    }
    _ => {
      let containers = containers
        .iter()
        .map(|c| serialize_container(inspect, c))
        .collect::<anyhow::Result<Vec<_>>>()?
        .join("\n");
      println!("{containers}");
    }
  }

  Ok(())
}

fn serialize_container(
  inspect: &InspectContainer,
  container: &docker::container::Container,
) -> anyhow::Result<String> {
  let res = if inspect.state {
    serde_json::to_string_pretty(&container.state)
  } else if inspect.mounts {
    serde_json::to_string_pretty(&container.mounts)
  } else if inspect.host_config {
    serde_json::to_string_pretty(&container.host_config)
  } else if inspect.config {
    serde_json::to_string_pretty(&container.config)
  } else if inspect.network_settings {
    serde_json::to_string_pretty(&container.network_settings)
  } else {
    serde_json::to_string_pretty(container)
  }
  .context("Failed to serialize items to JSON")?;
  Ok(res)
}

// (Option<Server Name>, Container)
impl PrintTable for ContainerListItem {
  fn header(links: bool) -> &'static [&'static str] {
    if links {
      &[
        "Container",
        "State",
        "Server",
        "Ports",
        "Networks",
        "Image",
        "Link",
      ]
    } else {
      &["Container", "State", "Server", "Ports", "Networks", "Image"]
    }
  }
  fn row(self, links: bool) -> Vec<Cell> {
    let unhealthy = self.is_unhealthy();
    let color = match self.state {
      ContainerStateStatusEnum::Running if unhealthy => Color::Red,
      ContainerStateStatusEnum::Running => Color::Green,
      ContainerStateStatusEnum::Paused => Color::DarkYellow,
      ContainerStateStatusEnum::Empty => Color::Grey,
      _ => Color::Red,
    };
    let mut networks = HashSet::new();
    if let Some(network) = self.network_mode {
      networks.insert(network);
    }
    for network in self.networks {
      networks.insert(network);
    }
    let mut networks = networks.into_iter().collect::<Vec<_>>();
    networks.sort();
    let mut ports = self
      .ports
      .into_iter()
      .flat_map(|p| p.public_port.map(|p| p.to_string()))
      .collect::<HashSet<_>>()
      .into_iter()
      .collect::<Vec<_>>();
    ports.sort();
    let ports = if ports.is_empty() {
      Cell::new("")
    } else {
      Cell::new(format!(":{}", ports.join(", :")))
    };

    let image = self.image.as_deref().unwrap_or("Unknown");
    let mut res = vec![
      Cell::new(self.name.clone()).add_attribute(Attribute::Bold),
      Cell::new(if unhealthy {
        format!("{} (unhealthy)", self.state)
      } else {
        self.state.to_string()
      })
      .fg(color)
      .add_attribute(Attribute::Bold),
      Cell::new(self.server_name.as_deref().unwrap_or("Unknown")),
      ports,
      Cell::new(networks.join(", ")),
      Cell::new(clamp_sha(image)),
    ];
    if !links {
      return res;
    }
    let link = if let Some(server_id) = self.server_id {
      format!(
        "{}/servers/{server_id}/container/{}",
        cli_config().host,
        self.name
      )
    } else {
      String::new()
    };
    res.push(Cell::new(link));
    res
  }
}
