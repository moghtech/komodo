use std::{fs, path::PathBuf};

use anyhow::Result;
use clap::Args;
use komodo_client::entities::toml::ResourcesToml;
use schemars::generate::SchemaSettings;

use crate::XTask;

#[derive(Debug, Args)]
pub struct ResourceSchema {
  #[clap(long)]
  pretty: bool,
  #[clap(flatten)]
  output: Output,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
struct Output {
  #[clap(long)]
  stdout: bool,

  #[clap(long)]
  file: Option<PathBuf>,
}

impl XTask for ResourceSchema {
  fn run(self) -> Result<()> {
    let schema_data = resource_schema(self.pretty)?;

    if self.output.stdout {
      println!("{schema_data}")
    } else if let Some(file) = self.output.file {
      fs::write(&file, schema_data)?;
    }

    Ok(())
  }
}

/// The JSON schema of the resource toml files (`ResourcesToml`, what
/// a Resource Sync reads), for TOML linting / completion in editors
/// (eg. taplo). Served by Core at `/schema/resources.json`, from the
/// copy the UI ships (`ui/public/schema/resources.json`), which a test
/// keeps equal to this.
fn resource_schema(pretty: bool) -> Result<String> {
  let schema = SchemaSettings::draft07()
    .into_generator()
    .into_root_schema_for::<ResourcesToml>();
  let schema_data = if pretty {
    serde_json::to_string_pretty(&schema)?
  } else {
    serde_json::to_string(&schema)?
  };
  Ok(schema_data)
}

/// The schema the UI ships, relative to the workspace root, written by
/// `runfile gen-resource-schema` (`cargo xtask generate resource-schema
/// --pretty --file=./ui/public/schema/resources.json`).
#[cfg(test)]
const SHIPPED_SCHEMA: &str = "ui/public/schema/resources.json";

#[cfg(test)]
mod tests {
  use super::*;

  /// The schema the UI ships is the one the resource types give
  /// (D-K14, K6-5): a change of a resource config struct (or of its
  /// doc comments, the schema's descriptions) without regenerating it
  /// fails here, instead of serving editors the old fields. Runs in
  /// `cargo test --workspace`, which builds this crate (and with it
  /// komodo_client's `schemars` feature) anyway.
  #[test]
  fn the_shipped_resource_schema_is_fresh() {
    let shipped = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
      .join("..")
      .join(SHIPPED_SCHEMA);
    let shipped = fs::read_to_string(&shipped)
      .unwrap_or_else(|e| panic!("Failed to read {shipped:?}: {e}"));
    assert!(
      shipped == resource_schema(true).unwrap(),
      "{SHIPPED_SCHEMA} is stale: regenerate it with \
      `runfile gen-resource-schema` (cargo xtask generate \
      resource-schema --pretty --file=./{SHIPPED_SCHEMA})"
    );
  }
}
