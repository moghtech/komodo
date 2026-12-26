use komodo_client::entities::{
  FileContents, NoData, repo::Repo, update::Log,
};
use mogh_resolver::Resolve;
use serde::{Deserialize, Serialize};

//

#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[response(BuildResponse)]
#[error(anyhow::Error)]
pub struct Build {
  pub build: komodo_client::entities::build::Build,
  /// Send the linked repo if it exists.
  pub repo: Option<Repo>,
  /// Override registry tokens with ones sent from core.
  /// maps (domain, account) -> token.
  #[serde(default)]
  pub registry_tokens: Vec<(String, String, String)>,
  /// Propogate any secret replacers from core interpolation.
  #[serde(default)]
  pub replacers: Vec<(String, String)>,
  /// Pass the commit hash to use with tagging
  pub commit_hash: Option<String>,
  /// Add more tags for this build in addition to the version tags.
  #[serde(default)]
  pub additional_tags: Vec<String>,
}

pub type BuildResponse = Vec<Log>;

//

#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[response(NoData)]
#[error(anyhow::Error)]
pub struct CancelBuild {
  pub id: String,
}

//

/// Get the dockerfile contents on the host, for builds using
/// `files_on_host`.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(GetDockerfileContentsOnHostResponse)]
#[error(anyhow::Error)]
pub struct GetDockerfileContentsOnHost {
  /// The name of the build
  pub name: String,
  /// The build path for the build.
  pub build_path: String,
  /// The dockerfile path for the build, relative to the build_path
  pub dockerfile_path: String,
}

pub type GetDockerfileContentsOnHostResponse = FileContents;

//

/// Write the dockerfile contents to the file on the host, for build using
/// `files_on_host`.
#[derive(Debug, Clone, Serialize, Deserialize, Resolve)]
#[response(Log)]
#[error(anyhow::Error)]
pub struct WriteDockerfileContentsToHost {
  /// The name of the build
  pub name: String,
  /// The build path for the build.
  pub build_path: String,
  /// The dockerfile path for the build, relative to the build_path
  pub dockerfile_path: String,
  /// The contents to write.
  pub contents: String,
}

//

#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[response(Log)]
#[error(anyhow::Error)]
pub struct PruneBuilders {}

//

#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[response(Log)]
#[error(anyhow::Error)]
pub struct PruneBuildx {}

// Use a distinct request so older agents cannot silently prune without a limit.
#[derive(Serialize, Deserialize, Debug, Clone, Resolve)]
#[response(Log)]
#[error(anyhow::Error)]
pub struct PruneBuildxWithLimit {
  pub max_used_space: String,
}
