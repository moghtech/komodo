use std::{
  fmt::Write,
  path::{Path, PathBuf},
};

use anyhow::{Context, anyhow};
use formatting::format_serror;
use komodo_client::entities::{
  EnvironmentVar, random_string, update::Log,
};

pub async fn write_dockerfile(
  build_path: &Path,
  dockerfile_path: &str,
  dockerfile: &str,
  logs: &mut Vec<Log>,
) {
  if let Err(e) = async {
    if dockerfile.is_empty() {
      return Err(anyhow!("UI Defined dockerfile is empty"));
    }

    let full_dockerfile_path = build_path
      .join(dockerfile_path)
      .components()
      .collect::<PathBuf>();

    mogh_secret_file::write_async(&full_dockerfile_path, dockerfile).await.with_context(|| {
      format!(
        "Failed to write dockerfile contents to {full_dockerfile_path:?}"
      )
    })?;

    logs.push(Log::simple(
      "Write Dockerfile",
      format!(
        "Dockerfile contents written to {full_dockerfile_path:?}"
      ),
    ));

    anyhow::Ok(())
  }.await {
    logs.push(Log::error("Write Dockerfile", format_serror(&e.into())));
  }
}

pub fn parse_build_args(build_args: &[EnvironmentVar]) -> String {
  build_args
    .iter()
    .map(|arg| crate::helpers::format_flag_var("--build-arg", arg))
    .collect::<String>()
}

/// The private directory a build's secret files are written to,
/// removed when dropped: after the build, and on every early return
/// (eg. labels or image tags which don't parse after the secrets were
/// written, or the build request dropped), so no secret is left
/// behind on the builder.
pub struct BuildSecretsDir(PathBuf);

impl BuildSecretsDir {
  pub fn path(&self) -> &Path {
    &self.0
  }
}

impl Drop for BuildSecretsDir {
  fn drop(&mut self) {
    // Synchronous: a few small files, and a drop can't await.
    match std::fs::remove_dir_all(&self.0) {
      Ok(()) => {}
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
      Err(e) => warn!(
        "Failed to clean up build secrets directory {:?} | {e:?}",
        self.0
      ),
    }
  }
}

/// <https://docs.docker.com/build/building/secrets/#using-build-secrets>
///
/// The secret files are written to a private temporary directory
/// OUTSIDE the build context, so they are never sent to the docker
/// daemon as part of the context, and can be deleted after the build.
/// Returns the `--secret` args and the directory, removed once the
/// returned guard is dropped.
pub async fn parse_secret_args(
  secret_args: &[EnvironmentVar],
) -> anyhow::Result<(String, Option<BuildSecretsDir>)> {
  if secret_args.is_empty() {
    return Ok((String::new(), None));
  }
  let secrets_dir = BuildSecretsDir(
    std::env::temp_dir()
      .join(format!("komodo-build-secrets-{}", random_string(16))),
  );
  tokio::fs::create_dir_all(secrets_dir.path())
    .await
    .with_context(|| {
      format!(
        "Failed to create build secrets directory {:?}",
        secrets_dir.path()
      )
    })?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(
      secrets_dir.path(),
      std::fs::Permissions::from_mode(0o700),
    )
    .await
    .context("Failed to set build secrets directory permissions")?;
  }
  let res = async {
    let mut res = String::new();
    for EnvironmentVar { variable, value } in secret_args {
      // The variable is used as a file name, restrict it
      // to docker's own `--secret id` charset.
      if variable.is_empty() {
        return Err(anyhow!("secret variable cannot be empty string"));
      } else if !variable.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
      }) || variable == "."
        || variable == ".."
      {
        return Err(anyhow!(
          "invalid secret variable '{variable}'. Only [A-Za-z0-9_.-] are allowed"
        ));
      }
      // Write the value to file to mount
      let path = secrets_dir.path().join(variable);
      mogh_secret_file::write_async(&path, value)
        .await
        .with_context(|| {
          format!(
            "Failed to write build secret {variable} to {}",
            path.display()
          )
        })?;
      // Extend the command
      write!(
        &mut res,
        " --secret id={variable},src={}",
        path.display()
      )
      .with_context(|| {
        format!(
          "Failed to format build secret arguments for {variable}"
        )
      })?;
    }
    anyhow::Ok(res)
  }
  .await;
  // On an error, the guard removes the directory.
  res.map(|res| (res, Some(secrets_dir)))
}
