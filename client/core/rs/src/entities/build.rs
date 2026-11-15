use std::{fmt::Write, sync::OnceLock};

use anyhow::{Context as _, anyhow};
use bson::{Document, doc};
use derive_builder::Builder;
use derive_default_builder::DefaultBuilder;
use partial_derive2::Partial;
use serde::{Deserialize, Serialize};
use strum::Display;
use typeshare::typeshare;

use crate::{
  deserializers::{
    env_vars_deserializer, item_or_vec_deserializer,
    labels_deserializer, option_env_vars_deserializer,
    option_item_or_vec_deserializer, option_labels_deserializer,
    option_string_list_deserializer, string_list_deserializer,
  },
  entities::I64,
};

use super::{
  SystemCommand, Version, default_branch, default_git_https,
  default_git_provider, default_webhook_enabled,
  resource::{Resource, ResourceListItem, ResourceQuery},
};

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  BuildSchema, "Build", Build,
  deps: [BuildConfig, BuildInfo]
);

#[typeshare]
pub type Build = Resource<BuildConfig, BuildInfo>;

impl Build {
  pub fn get_image_names(&self) -> Vec<String> {
    let Build {
      name,
      config:
        BuildConfig {
          image_name,
          image_registry,
          ..
        },
      ..
    } = self;
    let name = if image_name.is_empty() {
      name
    } else {
      image_name
    };
    // Local only
    if image_registry.is_empty() {
      return vec![name.to_string()];
    }
    image_registry
      .iter()
      .map(|registry| registry.full_image_name(name))
      .collect()
  }

  /// The tags a build pushes for each of the `image_names`.
  /// [Build::get_deployment_image_tag] picks one of these.
  pub fn get_image_tags(
    &self,
    image_names: &[String],
    commit_hash: Option<&str>,
    additional: &[String],
  ) -> Vec<String> {
    let BuildConfig {
      version,
      image_tag,
      include_latest_tag,
      include_version_tags,
      include_commit_tag,
      ..
    } = &self.config;

    let Version { major, minor, .. } = version;

    let image_tag_postfix = self.image_tag_postfix();

    let mut tags = Vec::new();

    for image_name in image_names {
      // Pure image tag passthrough when provided
      if !image_tag.is_empty() {
        tags.push(format!("{image_name}:{image_tag}"));
      }
      // `:latest` / `:latest-tag`
      if *include_latest_tag {
        tags.push(format!("{image_name}:{}", self.latest_tag()));
      }
      // `:1.19.5` + `:1.19` etc. / `1.19.5-tag`
      if *include_version_tags {
        tags.push(format!(
          "{image_name}:{}",
          self.version_tag(version)
        ));
        tags.push(format!(
          "{image_name}:{major}.{minor}{image_tag_postfix}"
        ));
        tags.push(format!("{image_name}:{major}{image_tag_postfix}"));
      }
      if *include_commit_tag && let Some(hash) = commit_hash {
        tags.push(format!("{image_name}:{}", self.commit_tag(hash)));
      }
      for tag in additional {
        tags.push(format!("{image_name}:{tag}"))
      }
    }

    tags
  }

  /// `-{image_tag}`, put after the version /
  /// latest / commit tags when `image_tag` is set.
  fn image_tag_postfix(&self) -> String {
    if self.config.image_tag.is_empty() {
      String::new()
    } else {
      format!("-{}", self.config.image_tag)
    }
  }

  /// `latest` / `latest-{image_tag}`
  fn latest_tag(&self) -> String {
    format!("latest{}", self.image_tag_postfix())
  }

  /// `1.19.5` / `1.19.5-{image_tag}`
  fn version_tag(&self, version: &Version) -> String {
    format!("{version}{}", self.image_tag_postfix())
  }

  /// `a6v8h83` / `a6v8h83-{image_tag}`
  fn commit_tag(&self, hash: &str) -> String {
    format!("{hash}{}", self.image_tag_postfix())
  }

  pub fn get_image_tags_as_arg(
    &self,
    commit_hash: Option<&str>,
    additional: &[String],
  ) -> anyhow::Result<String> {
    let mut res = String::new();
    for image_tag in self.get_image_tags(
      &self.get_image_names(),
      commit_hash,
      additional,
    ) {
      write!(&mut res, " -t {image_tag}")?;
    }
    Ok(res)
  }

  /// Used in build -> deployment flow to choose
  /// the associated image to deploy.
  pub fn get_deployment_image_name(&self) -> String {
    let Build {
      name,
      config:
        BuildConfig {
          image_name,
          image_registry,
          ..
        },
      ..
    } = self;
    let name = if image_name.is_empty() {
      name
    } else {
      image_name
    };
    if let Some(registry) = image_registry.first() {
      registry.full_image_name(name)
    } else {
      name.to_string()
    }
  }

  /// Used in build -> deployment flow to choose the tag of the image
  /// built at `version` (the Deployment's pinned version, or the
  /// Build's version) to deploy. Deploy, PullDeployment and the
  /// Sync deploy check all go by this, so they agree.
  ///
  /// It is the first of these the build pushes ([Build::get_image_tags]):
  ///   - Semver version: `1.19.5` / `1.19.5-image_tag`
  ///   - Commit hash of the latest build: `a6v8h83` / `a6v8h83-image_tag`
  ///   - Latest tag: `latest` / `latest-image_tag`
  ///   - The image tag itself: `image_tag`
  ///
  /// With none of them pushed, it is `latest`, docker's default.
  pub fn get_deployment_image_tag(&self, version: Version) -> String {
    let BuildConfig {
      image_tag,
      include_latest_tag,
      include_version_tags,
      include_commit_tag,
      repo,
      linked_repo,
      ..
    } = &self.config;

    if *include_version_tags {
      self.version_tag(&version)
    } else if (!repo.is_empty() || !linked_repo.is_empty())
      && *include_commit_tag
      // Empty after a build which cloned no repo.
      && let Some(hash) =
        self.info.built_hash.as_deref().filter(|h| !h.is_empty())
    {
      self.commit_tag(hash)
    } else if *include_latest_tag || image_tag.is_empty() {
      self.latest_tag()
    } else {
      image_tag.clone()
    }
  }

  /// The image Deployments attached to the Build run:
  /// [Build::get_deployment_image_name] with
  /// [Build::get_deployment_image_tag]. Used by Deploy and
  /// PullDeployment, which send it to the Deployment's host.
  ///
  /// Errors when it is not a valid image reference, eg. for a Build
  /// saved before its image fields were validated
  /// ([validate_image_name] etc.), rather than hand anything else
  /// to `docker` on a host the Build's editors may not otherwise reach.
  pub fn get_deployment_image(
    &self,
    version: Version,
  ) -> anyhow::Result<String> {
    let name = self.get_deployment_image_name();
    let tag = self.get_deployment_image_tag(version);
    validate_image_name(&name).with_context(|| {
      format!("Invalid image name of Build {}", self.name)
    })?;
    validate_image_tag(&tag).with_context(|| {
      format!("Invalid image tag of Build {}", self.name)
    })?;
    Ok(format!("{name}:{tag}"))
  }
}

// =================
//  Image reference
// =================

// Docker's grammar for image references, from
// https://github.com/distribution/reference/blob/main/regexp.go:
//
//   reference        := name [ ":" tag ] [ "@" digest ]
//   name             := [domain '/'] remote-name
//   domain           := host [':' port-number]
//   host             := domain-name | IPv4address | \[ IPv6address \]
//   domain-name      := domain-component ['.' domain-component]*
//   domain-component := /([a-zA-Z0-9]|[a-zA-Z0-9][a-zA-Z0-9-]*[a-zA-Z0-9])/
//   port-number      := /[0-9]+/
//   remote-name      := path-component ['/' path-component]*
//   path-component   := alpha-numeric [separator alpha-numeric]*
//   alpha-numeric    := /[a-z0-9]+/
//   separator        := /[_.]|__|[-]+/
//   tag              := /[\w][\w.-]{0,127}/
//
// The name is at most 255 characters.
//
// The Build's image fields go into the image its Deployments run,
// passed to docker on the Deployment's host. Holding them to the
// grammar keeps out anything but an image reference (like shell
// syntax), and catches mistakes before docker does.

const IMAGE_NAME_MAX_LEN: usize = 255;
const IMAGE_TAG_MAX_LEN: usize = 128;

/// Checks a full image name (`[domain/]path`, without the tag)
/// against Docker's reference grammar.
pub fn validate_image_name(name: &str) -> anyhow::Result<()> {
  if name.is_empty() {
    return Err(anyhow!("Image name cannot be empty"));
  }
  if name.len() > IMAGE_NAME_MAX_LEN {
    return Err(anyhow!(
      "Image name {name:?} is longer than {IMAGE_NAME_MAX_LEN} characters"
    ));
  }
  let valid = is_image_path(name)
    || name.split_once('/').is_some_and(|(domain, path)| {
      is_image_domain(domain) && is_image_path(path)
    });
  if valid {
    Ok(())
  } else {
    Err(anyhow!(
      "Invalid image name {name:?}. Use lowercase letters, digits and separators ('.', '_', '__', '-') between them, in '/' separated parts, optionally after a registry domain (eg. 'ghcr.io/org/app')"
    ))
  }
}

/// Checks an image tag against Docker's reference grammar:
/// `[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}`.
pub fn validate_image_tag(tag: &str) -> anyhow::Result<()> {
  let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
  let valid = tag.len() <= IMAGE_TAG_MAX_LEN
    && tag.chars().next().is_some_and(is_word)
    && tag.chars().all(|c| is_word(c) || matches!(c, '.' | '-'));
  if valid {
    Ok(())
  } else {
    Err(anyhow!(
      "Invalid image tag {tag:?}. Use letters, digits, '_', '.' and '-', starting with a letter, digit or '_', at most {IMAGE_TAG_MAX_LEN} characters"
    ))
  }
}

/// `path-component ['/' path-component]*`
fn is_image_path(path: &str) -> bool {
  path.split('/').all(is_image_path_component)
}

/// `alpha-numeric [separator alpha-numeric]*`, where
/// `alpha-numeric := [a-z0-9]+` and `separator := [_.]|__|[-]+`.
fn is_image_path_component(component: &str) -> bool {
  let is_alphanumeric =
    |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
  // Starts and ends with an alpha-numeric, so every
  // separator between them is followed by one.
  if !component.starts_with(is_alphanumeric)
    || !component.ends_with(is_alphanumeric)
  {
    return false;
  }
  component
    .split(is_alphanumeric)
    .filter(|separator| !separator.is_empty())
    .all(|separator| {
      matches!(separator, "_" | "." | "__")
        || separator.chars().all(|c| c == '-')
    })
}

/// `host [':' port-number]`
fn is_image_domain(domain: &str) -> bool {
  // The port follows the last ':', unless that is inside an IPv6 host.
  let (host, port) = match domain.rsplit_once(':') {
    Some((host, port)) if !port.contains(']') => (host, Some(port)),
    _ => (domain, None),
  };
  let valid_port = port.is_none_or(|port| {
    !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
  });
  let valid_host = if let Some(ipv6) = host
    .strip_prefix('[')
    .and_then(|host| host.strip_suffix(']'))
  {
    !ipv6.is_empty()
      && ipv6.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
  } else {
    host.split('.').all(|component| {
      component.starts_with(|c: char| c.is_ascii_alphanumeric())
        && component.ends_with(|c: char| c.is_ascii_alphanumeric())
        && component
          .chars()
          .all(|c| c.is_ascii_alphanumeric() || c == '-')
    })
  };
  valid_port && valid_host
}

#[typeshare]
pub type BuildListItem = ResourceListItem<BuildListItemInfo>;

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  BuildListItemSchema, "BuildListItem", BuildListItem,
  deps: [BuildListItemInfo]
);

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct BuildListItemInfo {
  /// State of the build. Reflects whether most recent build successful.
  pub state: BuildState,
  /// Unix timestamp in milliseconds of last build
  pub last_built_at: I64,
  /// The current version of the build
  pub version: Version,
  /// The builder attached to build.
  pub builder_id: String,
  /// The name of the builder attached to build.
  #[serde(default)]
  pub builder_name: String,

  /// Whether build is in files on host mode.
  pub files_on_host: bool,
  /// Whether build has UI defined dockerfile contents
  pub dockerfile_contents: bool,

  /// Linked repo, if one is attached.
  pub linked_repo: String,
  /// The name of the linked repo, if one is attached.
  #[serde(default)]
  pub linked_repo_name: String,
  /// The git provider domain
  pub git_provider: String,
  /// The repo used as the source of the build
  pub repo: String,
  /// The branch of the repo
  pub branch: String,
  /// Full link to the repo.
  pub repo_link: String,

  /// Latest built short commit hash, or null.
  pub built_hash: Option<String>,
  /// Latest short commit hash, or null. Only for repo based stacks
  pub latest_hash: Option<String>,

  /// The first listed image registry domain
  pub image_registry_domain: Option<String>,
}

#[typeshare]
#[derive(
  Debug,
  Clone,
  Copy,
  Default,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Serialize,
  Deserialize,
  Display,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum BuildState {
  /// Currently building
  Building,
  /// Last build successful (or never built)
  Ok,
  /// Last build failed
  Failed,
  /// Other case
  #[default]
  Unknown,
}

#[typeshare]
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct BuildInfo {
  /// The timestamp build was last built.
  pub last_built_at: I64,

  /// Latest built short commit hash, or null.
  pub built_hash: Option<String>,
  /// Latest built commit message, or null. Only for repo based stacks
  pub built_message: Option<String>,
  /// The last built dockerfile contents.
  /// This is updated whenever Komodo successfully runs the build: the
  /// UI defined dockerfile, or the one on the host / in the repo as
  /// read right after the build (null when the repo had moved on to
  /// another commit by then).
  /// Returned as is with Write on the Build, masked with only the
  /// Inspect permission, null without either (see
  /// [GetBuild][crate::api::read::GetBuild]).
  pub built_contents: Option<String>,

  /// The absolute path to the file
  pub remote_path: Option<String>,
  /// The remote dockerfile contents, whether on host or in repo.
  /// This is updated whenever Komodo refreshes the build cache.
  /// It will be empty if the dockerfile is defined directly in the build config.
  /// Returned as is with Write on the Build, masked with only the
  /// Inspect permission, null without either (see
  /// [GetBuild][crate::api::read::GetBuild]).
  pub remote_contents: Option<String>,
  /// If there was an error in getting the remote contents, it will be here.
  /// Returned as is with Write on the Build, masked with only the
  /// Inspect permission, null without either (see
  /// [GetBuild][crate::api::read::GetBuild]).
  pub remote_error: Option<String>,

  /// Latest remote short commit hash, or null.
  pub latest_hash: Option<String>,
  /// Latest remote commit message, or null
  pub latest_message: Option<String>,
}

#[typeshare(serialized_as = "Partial<BuildConfig>")]
pub type _PartialBuildConfig = PartialBuildConfig;

/// The build configuration.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, Builder, Partial)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[partial_derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(
  feature = "schemars",
  partial_derive(schemars::JsonSchema)
)]
#[diff_derive(Debug, Clone, Default, Serialize, Deserialize)]
#[partial(skip_serializing_none, from, diff)]
pub struct BuildConfig {
  /// Which builder is used to build the image.
  #[serde(default, alias = "builder")]
  #[partial_attr(serde(alias = "builder"))]
  #[cfg_attr(
    feature = "schemars",
    partial_attr(schemars(rename = "builder"))
  )]
  #[builder(default)]
  pub builder_id: String,

  /// The current version of the build.
  #[serde(default)]
  #[builder(default)]
  #[cfg_attr(
    feature = "schemars",
    partial_attr(schemars(default, schema_with = "version_schema"))
  )]
  pub version: Version,

  /// Whether to automatically increment the patch on every build.
  /// Default is `true`
  #[serde(default = "default_auto_increment_version")]
  #[builder(default = "default_auto_increment_version()")]
  #[partial_default(default_auto_increment_version())]
  pub auto_increment_version: bool,

  /// An alternate name for the image pushed to the repository.
  /// If this is empty, it will use the build name.
  ///
  /// Can be used in conjunction with `image_tag` to direct multiple builds
  /// with different configs to push to the same image registry, under different,
  /// independantly versioned tags.
  #[serde(default)]
  #[builder(default)]
  pub image_name: String,

  /// An extra tag put after the build version, for the image pushed to the repository.
  /// Eg. in image tag of `aarch64` would push to moghtech/komodo-core:1.13.2-aarch64.
  /// If this is empty, the image tag will just be the build version.
  ///
  /// Can be used in conjunction with `image_name` to direct multiple builds
  /// with different configs to push to the same image registry, under different,
  /// independantly versioned tags.
  #[serde(default)]
  #[builder(default)]
  pub image_tag: String,

  /// Push `:latest` / `:latest-image_tag` tags.
  #[serde(default = "default_include_tag")]
  #[builder(default = "default_include_tag()")]
  #[partial_default(default_include_tag())]
  pub include_latest_tag: bool,

  /// Push build version semver `:1.19.5` + `1.19` / `:1.19.5-image_tag` tags.
  #[serde(default = "default_include_tag")]
  #[builder(default = "default_include_tag()")]
  #[partial_default(default_include_tag())]
  pub include_version_tags: bool,

  /// Push commit hash `:a6v8h83` / `:a6v8h83-image_tag` tags.
  #[serde(default = "default_include_tag")]
  #[builder(default = "default_include_tag()")]
  #[partial_default(default_include_tag())]
  pub include_commit_tag: bool,

  /// Configure quick links that are displayed in the resource header
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub links: Vec<String>,

  /// Choose a Komodo Repo (Resource) to source the build files.
  #[serde(default)]
  #[builder(default)]
  pub linked_repo: String,

  /// The git provider domain. Default: github.com
  #[serde(default = "default_git_provider")]
  #[builder(default = "default_git_provider()")]
  #[partial_default(default_git_provider())]
  pub git_provider: String,

  /// Whether to use https to clone the repo (versus http). Default: true
  ///
  /// Note. Komodo does not currently support cloning repos via ssh.
  #[serde(default = "default_git_https")]
  #[builder(default = "default_git_https()")]
  #[partial_default(default_git_https())]
  pub git_https: bool,

  /// The git account used to access private repos.
  /// Passing empty string can only clone public repos.
  ///
  /// Note. A token for the account must be available in the core config or the builder server's periphery config
  /// for the configured git provider.
  #[serde(default)]
  #[builder(default)]
  pub git_account: String,

  /// The repo used as the source of the build.
  #[serde(default)]
  #[builder(default)]
  pub repo: String,

  /// The branch of the repo.
  #[serde(default = "default_branch")]
  #[builder(default = "default_branch()")]
  #[partial_default(default_branch())]
  pub branch: String,

  /// Optionally set a specific commit hash.
  #[serde(default)]
  #[builder(default)]
  pub commit: String,

  /// Whether incoming webhooks actually trigger action.
  #[serde(default = "default_webhook_enabled")]
  #[builder(default = "default_webhook_enabled()")]
  #[partial_default(default_webhook_enabled())]
  pub webhook_enabled: bool,

  /// Optionally provide an alternate webhook secret for this build.
  /// If its an empty string, use the default secret from the config.
  #[serde(default)]
  #[builder(default)]
  pub webhook_secret: String,

  /// If this is checked, the build will source the files on the host.
  /// Use `build_path` and `dockerfile_path` to specify the path on the host.
  /// This is useful for those who wish to setup their files on the host,
  /// rather than defining the contents in UI or in a git repo.
  #[serde(default)]
  #[builder(default)]
  pub files_on_host: bool,

  /// The path of the docker build context relative to the root of the repo.
  /// Default: "." (the root of the repo).
  #[serde(default = "default_build_path")]
  #[builder(default = "default_build_path()")]
  #[partial_default(default_build_path())]
  pub build_path: String,

  /// The path of the dockerfile relative to the build path.
  #[serde(default = "default_dockerfile_path")]
  #[builder(default = "default_dockerfile_path()")]
  #[partial_default(default_dockerfile_path())]
  pub dockerfile_path: String,

  /// Configuration for the registry/s to push the built image to.
  /// The first registry in this list will be used with attached Deployments.
  #[serde(default, deserialize_with = "item_or_vec_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_item_or_vec_deserializer"
  ))]
  #[builder(default)]
  pub image_registry: Vec<ImageRegistryConfig>,

  /// Whether to skip the interpolation of Variables and secrets into
  /// the Build fields (build args, secret args, labels, the Dockerfile,
  /// the pre build command, and extra args).
  #[serde(default)]
  #[builder(default)]
  pub skip_secret_interp: bool,

  /// Whether to use buildx to build (eg `docker buildx build ...`)
  #[serde(default)]
  #[builder(default)]
  pub use_buildx: bool,

  /// Any extra docker cli arguments to be included in the build command
  #[serde(default, deserialize_with = "string_list_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_string_list_deserializer"
  ))]
  #[builder(default)]
  pub extra_args: Vec<String>,

  /// The optional command run after repo clone and before docker build.
  #[serde(default)]
  #[builder(default)]
  pub pre_build: SystemCommand,

  /// UI defined dockerfile contents.
  /// Supports variable / secret interpolation.
  ///
  /// Returned as is to users with Write on the Build, masked for
  /// everyone else (the secrets Komodo knows shown as `<NAME>`).
  #[serde(default)]
  #[builder(default)]
  pub dockerfile: String,

  /// Docker build arguments.
  ///
  /// These values are visible in the final image by running `docker inspect`.
  #[serde(default, deserialize_with = "env_vars_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_env_vars_deserializer"
  ))]
  #[builder(default)]
  pub build_args: String,

  /// Secret arguments.
  ///
  /// These values remain hidden in the final image by using
  /// docker secret mounts. See <https://docs.docker.com/build/building/secrets>.
  ///
  /// The values can be used in RUN commands:
  /// ```sh
  /// RUN --mount=type=secret,id=SECRET_KEY \
  ///   SECRET_KEY=$(cat /run/secrets/SECRET_KEY) ...
  /// ```
  ///
  /// Returned as is to users with Write on the Build. Everyone else
  /// gets them redacted (`##############`), and they are redacted in
  /// the Update logs and a Sync's pending view, like a secret.
  #[serde(default, deserialize_with = "env_vars_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_env_vars_deserializer"
  ))]
  #[builder(default)]
  pub secret_args: String,

  /// Docker labels
  #[serde(default, deserialize_with = "labels_deserializer")]
  #[partial_attr(serde(
    default,
    deserialize_with = "option_labels_deserializer"
  ))]
  #[builder(default)]
  pub labels: String,
}

impl BuildConfig {
  pub fn builder() -> BuildConfigBuilder {
    BuildConfigBuilder::default()
  }
}

fn default_auto_increment_version() -> bool {
  true
}

fn default_include_tag() -> bool {
  true
}

fn default_build_path() -> String {
  String::from(".")
}

fn default_dockerfile_path() -> String {
  String::from("Dockerfile")
}

#[cfg(feature = "schemars")]
fn version_schema(
  _: &mut schemars::SchemaGenerator,
) -> schemars::Schema {
  schemars::json_schema!({
    "description": "The current version of the build.",
    "anyOf": [
      {
        "$ref": "#/$defs/Version"
      },
      {
        "type": "string"
      },
      {
        "type": "null"
      }
    ]
  })
}

impl Default for BuildConfig {
  fn default() -> Self {
    Self {
      builder_id: Default::default(),
      skip_secret_interp: Default::default(),
      version: Default::default(),
      auto_increment_version: default_auto_increment_version(),
      image_name: Default::default(),
      image_tag: Default::default(),
      include_latest_tag: default_include_tag(),
      include_version_tags: default_include_tag(),
      include_commit_tag: default_include_tag(),
      links: Default::default(),
      linked_repo: Default::default(),
      git_provider: default_git_provider(),
      git_https: default_git_https(),
      repo: Default::default(),
      branch: default_branch(),
      commit: Default::default(),
      git_account: Default::default(),
      pre_build: Default::default(),
      build_path: default_build_path(),
      dockerfile_path: default_dockerfile_path(),
      build_args: Default::default(),
      secret_args: Default::default(),
      labels: Default::default(),
      extra_args: Default::default(),
      use_buildx: Default::default(),
      image_registry: Default::default(),
      webhook_enabled: default_webhook_enabled(),
      webhook_secret: Default::default(),
      dockerfile: Default::default(),
      files_on_host: Default::default(),
    }
  }
}

#[cfg(feature = "utoipa")]
impl utoipa::PartialSchema for PartialBuildConfig {
  fn schema()
  -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    utoipa::schema!(#[inline] std::collections::HashMap<String, serde_json::Value>).into()
  }
}

#[cfg(feature = "utoipa")]
impl utoipa::ToSchema for PartialBuildConfig {}

/// Configuration for an image registry
#[typeshare]
#[derive(
  Debug, Clone, Default, PartialEq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ImageRegistryConfig {
  /// Specify the registry provider domain, eg `docker.io`.
  /// If not provided, will not push to any registry.
  #[serde(default)]
  pub domain: String,

  /// Specify an account to use with the registry.
  #[serde(default)]
  pub account: String,

  /// Optional. Specify an organization to push the image under.
  /// Empty string means no organization.
  #[serde(default)]
  pub organization: String,
}

impl ImageRegistryConfig {
  /// Checks the parts of the registry config which go into
  /// the image name ([ImageRegistryConfig::full_image_name])
  /// against Docker's reference grammar.
  pub fn validate(&self) -> anyhow::Result<()> {
    let Self {
      domain,
      organization,
      account,
    } = self;
    if !domain.is_empty() && !is_image_domain(domain) {
      return Err(anyhow!(
        "Invalid image registry domain {domain:?}. Use a host name or IP address, optionally with a port (eg. 'registry.example.com:5000')"
      ));
    }
    if !organization.is_empty() && !is_image_path(organization) {
      return Err(anyhow!(
        "Invalid image registry organization {organization:?}. Use lowercase letters, digits and separators ('.', '_', '__', '-') between them"
      ));
    }
    // Without an organization, the image is named under the account.
    if !domain.is_empty()
      && organization.is_empty()
      && !account.is_empty()
      && !is_image_path(account)
    {
      return Err(anyhow!(
        "Invalid image registry account {account:?} to name the image under. Use lowercase letters, digits and separators ('.', '_', '__', '-') between them, or set an organization"
      ));
    }
    Ok(())
  }

  pub fn static_default() -> &'static ImageRegistryConfig {
    static DEFAULT: OnceLock<ImageRegistryConfig> = OnceLock::new();
    DEFAULT.get_or_init(Default::default)
  }

  pub fn full_image_name(&self, short_name: &str) -> String {
    let Self {
      domain,
      organization,
      account,
    } = self;
    match (
      !domain.is_empty(),
      !organization.is_empty(),
      !account.is_empty(),
    ) {
      // If organization and account provided, name under organization.
      (true, true, true) => {
        format!("{domain}/{organization}/{short_name}")
      }
      // Just domain / account provided
      (true, false, true) => {
        format!("{domain}/{account}/{short_name}")
      }
      // Otherwise, just use name (local only)
      _ => short_name.to_string(),
    }
  }
}

#[typeshare]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct BuildActionState {
  pub building: bool,
}

#[typeshare]
pub type BuildQuery = ResourceQuery<BuildQuerySpecifics>;

#[cfg(feature = "utoipa")]
super::resource::alias_schema!(
  BuildQuerySchema, "BuildQuery", BuildQuery,
  deps: [BuildQuerySpecifics]
);

#[typeshare]
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum BuildSortBy {
  /// Sort by name. Default.
  #[default]
  Name,
  /// Sort by source repo.
  Source,
  /// Sort by state.
  State,
}

#[typeshare]
#[derive(
  Debug, Clone, Default, Serialize, Deserialize, DefaultBuilder,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct BuildQuerySpecifics {
  #[serde(default)]
  pub builder_ids: Vec<String>,

  #[serde(default)]
  pub repos: Vec<String>,

  /// Query only for Builds with these linked repos.
  /// Only accepts Repo id (not name).
  #[serde(default)]
  pub linked_repos: Vec<String>,

  /// query for builds last built more recently than this timestamp
  /// defaults to 0 which is a no op
  #[serde(default)]
  pub built_since: I64,

  /// Query only for Builds matching these states.
  /// If empty, does not filter by state.
  #[serde(default)]
  pub states: Vec<BuildState>,
}

impl super::resource::AddFilters for BuildQuerySpecifics {
  fn add_filters(&self, filters: &mut Document) {
    if !self.builder_ids.is_empty() {
      filters.insert(
        "config.builder_id",
        doc! { "$in": &self.builder_ids },
      );
    }
    if !self.repos.is_empty() {
      filters.insert("config.repo", doc! { "$in": &self.repos });
    }
    if !self.linked_repos.is_empty() {
      filters.insert(
        "config.linked_repo",
        doc! { "$in": &self.linked_repos },
      );
    }
    if self.built_since > 0 {
      filters.insert(
        "info.last_built_at",
        doc! { "$gte": self.built_since },
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn image_names_follow_the_reference_grammar() {
    for name in [
      "app",
      "org/app",
      "my-org/my_app.v2",
      "a__b/c--d/e.f",
      "ghcr.io/org/app",
      "docker.io/library/nginx",
      "localhost:5000/app",
      "Registry.Example.com:443/org/app",
      "192.168.1.10:5000/app",
      "[::1]:5000/app",
      "[fe80::1]/app",
    ] {
      assert!(validate_image_name(name).is_ok(), "{name}");
    }
    for name in [
      "",
      "App",
      "org/App",
      "app/",
      "/app",
      "org//app",
      "-app",
      "app-",
      "a___b",
      "a_-b",
      "a..b",
      "localhost:5000",
      "localhost:/app",
      "-host.com/app",
      "[::1/app",
      "app:tag",
      "app@sha256:abc",
      "app name",
      "app$(id)",
      "app;id",
      "app`id`",
      "app\nid",
      "äpp",
    ] {
      assert!(validate_image_name(name).is_err(), "{name:?}");
    }
    assert!(validate_image_name(&"a".repeat(255)).is_ok());
    assert!(validate_image_name(&"a".repeat(256)).is_err());
  }

  #[test]
  fn image_tags_follow_the_reference_grammar() {
    for tag in ["latest", "1.2.3", "1.2.3-dev", "_x", "A.b-C_d"] {
      assert!(validate_image_tag(tag).is_ok(), "{tag}");
    }
    for tag in
      ["", "-dev", ".dev", "dev tag", "dev:1", "dev$(id)", "dev/x"]
    {
      assert!(validate_image_tag(tag).is_err(), "{tag:?}");
    }
    assert!(validate_image_tag(&"a".repeat(128)).is_ok());
    assert!(validate_image_tag(&"a".repeat(129)).is_err());
  }

  #[test]
  fn image_registry_parts_of_the_image_name_are_validated() {
    let registry =
      |domain: &str, organization: &str, account: &str| {
        ImageRegistryConfig {
          domain: domain.to_string(),
          organization: organization.to_string(),
          account: account.to_string(),
        }
      };
    assert!(registry("", "", "").validate().is_ok());
    assert!(registry("ghcr.io", "org", "User").validate().is_ok());
    assert!(registry("ghcr.io", "", "user").validate().is_ok());
    assert!(
      registry("registry:5000", "group/sub", "")
        .validate()
        .is_ok()
    );
    assert!(registry("ghcr.io", "Org", "user").validate().is_err());
    assert!(registry("ghcr.io", "", "User").validate().is_err());
    assert!(
      registry("ghcr.io;id", "org", "user").validate().is_err()
    );
    assert!(registry("ghcr.io", "$(id)", "user").validate().is_err());
    assert!(registry("ghcr.io", "", "$(id)").validate().is_err());
  }

  fn build(
    configure: impl FnOnce(&mut BuildConfig),
    built_hash: Option<&str>,
  ) -> Build {
    let mut build = Build {
      name: String::from("app"),
      ..Default::default()
    };
    build.config.version = Version {
      major: 1,
      minor: 2,
      patch: 3,
    };
    build.config.repo = String::from("org/app");
    configure(&mut build.config);
    build.info.built_hash = built_hash.map(str::to_string);
    build
  }

  #[test]
  fn deployment_image_tag() {
    let version = Version {
      major: 1,
      minor: 2,
      patch: 0,
    };
    let tag = |configure: fn(&mut BuildConfig),
               hash: Option<&str>| {
      build(configure, hash).get_deployment_image_tag(version)
    };
    // Version tags first.
    assert_eq!(tag(|_| {}, Some("a6v8h83")), "1.2.0");
    assert_eq!(
      tag(|c| c.image_tag = String::from("dev"), None),
      "1.2.0-dev"
    );
    // Then the commit of the latest build.
    assert_eq!(
      tag(|c| c.include_version_tags = false, Some("a6v8h83")),
      "a6v8h83"
    );
    assert_eq!(
      tag(
        |c| {
          c.include_version_tags = false;
          c.image_tag = String::from("dev");
        },
        Some("a6v8h83")
      ),
      "a6v8h83-dev"
    );
    // No commit to go by.
    assert_eq!(
      tag(|c| c.include_version_tags = false, Some("")),
      "latest"
    );
    assert_eq!(
      tag(
        |c| {
          c.include_version_tags = false;
          c.repo = String::new();
        },
        Some("a6v8h83")
      ),
      "latest"
    );
    // Then latest, with the image tag postfix.
    assert_eq!(
      tag(
        |c| {
          c.include_version_tags = false;
          c.include_commit_tag = false;
          c.image_tag = String::from("arm64");
        },
        Some("a6v8h83")
      ),
      "latest-arm64"
    );
    // Then the image tag itself.
    assert_eq!(
      tag(
        |c| {
          c.include_version_tags = false;
          c.include_commit_tag = false;
          c.include_latest_tag = false;
          c.image_tag = String::from("arm64");
        },
        None
      ),
      "arm64"
    );
    // Nothing pushed: docker's default.
    assert_eq!(
      tag(
        |c| {
          c.include_version_tags = false;
          c.include_commit_tag = false;
          c.include_latest_tag = false;
        },
        None
      ),
      "latest"
    );
  }

  /// Whatever the tag options, a Deployment runs (and pulls) an
  /// image the build pushed, when it pushed any.
  #[test]
  fn deployment_image_is_one_the_build_pushed() {
    for flags in 0..16 {
      let (latest, versions, commit, image_tag) = (
        flags & 1 != 0,
        flags & 2 != 0,
        flags & 4 != 0,
        flags & 8 != 0,
      );
      let build = build(
        |c| {
          c.include_latest_tag = latest;
          c.include_version_tags = versions;
          c.include_commit_tag = commit;
          if image_tag {
            c.image_tag = String::from("dev");
          }
          c.image_registry = vec![ImageRegistryConfig {
            domain: String::from("ghcr.io"),
            organization: String::from("org"),
            account: String::from("user"),
          }];
        },
        Some("a6v8h83"),
      );
      let pushed = build.get_image_tags(
        &build.get_image_names(),
        Some("a6v8h83"),
        &[],
      );
      let image =
        build.get_deployment_image(build.config.version).unwrap();
      assert!(
        pushed.is_empty() || pushed.contains(&image),
        "{image} not in {pushed:?} (flags {flags:04b})"
      );
    }
  }

  #[test]
  fn deployment_image_refuses_invalid_references() {
    let invalid =
      build(|c| c.image_name = String::from("app$(id)"), None);
    assert!(
      invalid.get_deployment_image(Version::default()).is_err()
    );
    let invalid = build(|c| c.image_tag = String::from("x;id"), None);
    assert!(
      invalid.get_deployment_image(Version::default()).is_err()
    );
    let valid = build(|_| {}, None);
    assert_eq!(
      valid
        .get_deployment_image(Version {
          major: 1,
          minor: 2,
          patch: 3
        })
        .unwrap(),
      "app:1.2.3"
    );
  }
}
