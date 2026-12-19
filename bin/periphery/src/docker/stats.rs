use std::{sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use async_timing_util::wait_until_timelength;
use command::{CommandOptions, run_standard_command};
use komodo_client::entities::docker::container::ContainerStats;

use crate::{config::periphery_config, state::container_stats};

pub fn spawn_polling_thread() {
  tokio::spawn(async move {
    let polling_rate = periphery_config()
      .container_stats_polling_rate
      .to_string()
      .parse()
      .expect("invalid stats polling rate");
    update_container_stats().await;
    loop {
      let _ts = wait_until_timelength(polling_rate, 200).await;
      update_container_stats().await;
    }
  });
}

async fn update_container_stats() {
  match get_container_stats(None).await {
    Ok(stats) => {
      container_stats().store(Arc::new(
        stats.into_iter().map(|s| (s.name.clone(), s)).collect(),
      ));
    }
    Err(e) => {
      error!("Failed to refresh container stats cache | {e:#}");
    }
  }
}

pub async fn get_container_stats(
  container_name: Option<String>,
) -> anyhow::Result<Vec<ContainerStats>> {
  let format = "--format '{\"BlockIO\":\"{{ .BlockIO }}\", \
                           \"CPUPerc\":\"{{ .CPUPerc }}\", \
                           \"ID\":\"{{ .ID }}\", \
                           \"MemPerc\":\"{{ .MemPerc }}\", \
                           \"MemUsage\":\"{{ .MemUsage }}\", \
                           \"Name\":\"{{ .Name }}\", \
                           \"NetIO\":\"{{ .NetIO }}\",\
                           \"PIDs\":\"{{ .PIDs }}\"}'";
  // `--` follows the flags, so a name beginning with `-` is not
  // parsed as a flag and the flags are not parsed as container names.
  let container_name = match container_name {
    Some(name) => format!(" -- {name}"),
    None => "".to_string(),
  };
  let command =
    format!("docker stats --no-stream {format}{container_name}");
  let output = run_standard_command(
    &command,
    CommandOptions::default().timeout(Duration::from_secs(10)),
  )
  .await;
  if output.success() {
    output
      .stdout
      .split('\n')
      .filter(|e| !e.is_empty())
      .map(|e| {
        let parsed = serde_json::from_str(e)
          .context(format!("failed at parsing entry {e}"))?;
        Ok(parsed)
      })
      .collect()
  } else {
    Err(anyhow!("{}", output.stderr.replace('\n', " | ")))
  }
}
