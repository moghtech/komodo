use std::path::PathBuf;

use anyhow::Context;
use formatting::format_serror;
use komodo_client::{
  api::write::*,
  entities::{
    NoData, Operation, RepoExecutionArgs, all_logs_success,
    build::Build,
    permission::PermissionLevel,
    repo::Repo,
    update::{Log, Update, file_contents_stage},
  },
};
use mogh_resolver::Resolve;
use periphery_client::api::build::WriteDockerfileContentsToHost;

use crate::{
  helpers::{
    mask::SecretMasker,
    source_file::SourceFileCommit,
    status::bad_request,
    update::{add_update, make_update},
  },
  permission::get_check_permissions,
  resource,
};

use super::WriteArgs;

impl Resolve<WriteArgs> for CreateBuild {
  #[instrument(
    "CreateBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.name,
      config = resource::secrets::redacted_partial_json::<Build>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    resource::create::<Build>(&self.name, self.config, None, user)
      .await
  }
}

impl Resolve<WriteArgs> for CopyBuild {
  #[instrument(
    "CopyBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.name,
      copy_build = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    let mut source = get_check_permissions::<Build>(
      &self.id,
      user,
      PermissionLevel::Read.into(),
    )
    .await?;
    // The secrets are copied if the user can write to the source,
    // otherwise they are redacted (and cleared on create).
    resource::secrets::open_or_redact_for_user::<Build>(
      &mut source,
      user,
    )
    .await?;
    let Build { mut config, .. } = source;
    // reset version to 0.0.0
    config.version = Default::default();
    resource::create::<Build>(&self.name, config.into(), None, user)
      .await
  }
}

impl Resolve<WriteArgs> for DeleteBuild {
  #[instrument(
    "DeleteBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    Ok(resource::delete::<Build>(&self.id, user).await?)
  }
}

impl Resolve<WriteArgs> for UpdateBuild {
  #[instrument(
    "UpdateBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
      update = resource::secrets::redacted_partial_json::<Build>(
        &self.config
      ),
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Build> {
    Ok(resource::update::<Build>(&self.id, self.config, user).await?)
  }
}

impl Resolve<WriteArgs> for RenameBuild {
  #[instrument(
    "RenameBuild",
    skip_all,
    fields(
      operator = user.id,
      build = self.id,
      new_name = self.name,
    )
  )]
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    Ok(resource::rename::<Build>(&self.id, &self.name, user).await?)
  }
}

/// The log of the dockerfile WriteBuildFileContents writes. Anyone
/// who can read the Build sees the Update (with the Inspect
/// permission: the log is hidden without it, see
/// [file_contents_stage]), so the secrets Core knows are masked, as
/// in the Stack and Sync file logs.
fn dockerfile_to_write_log(
  masker: &SecretMasker,
  contents: &str,
) -> Log {
  Log::simple(
    file_contents_stage::DOCKERFILE_TO_WRITE,
    masker.mask(contents),
  )
}

impl Resolve<WriteArgs> for WriteBuildFileContents {
  #[instrument(
    "WriteBuildFileContents",
    skip_all,
    fields(
      operator = args.user.id,
      build = self.build,
    )
  )]
  async fn resolve(
    self,
    args: &WriteArgs,
  ) -> mogh_error::Result<Update> {
    let build = get_check_permissions::<Build>(
      &self.build,
      &args.user,
      PermissionLevel::Write.into(),
    )
    .await?;

    if !build.config.files_on_host
      && build.config.repo.is_empty()
      && build.config.linked_repo.is_empty()
    {
      return Err(bad_request(
        "Build is not configured to use Files on Host or Git Repo, can't write dockerfile contents"
      ).into());
    }

    let mut update =
      make_update(&build, Operation::WriteDockerfile, &args.user);

    let masker = SecretMasker::load()
      .await
      .context("Failed to load secrets to mask the dockerfile")?;
    update
      .logs
      .push(dockerfile_to_write_log(&masker, &self.contents));

    if build.config.files_on_host {
      let request = WriteDockerfileContentsToHost {
        name: build.name.clone(),
        build_path: build.config.build_path.clone(),
        dockerfile_path: build.config.dockerfile_path.clone(),
        contents: self.contents,
      };
      // Failing to reach the builder fails the call (no Update), a
      // failed write is logged on the Update.
      match resource::with_on_host_periphery(
        &build,
        async move |periphery| periphery.request(request).await,
      )
      .await?
      .context("Failed to write dockerfile contents to host")
      {
        Ok(log) => {
          update.logs.push(log);
        }
        Err(e) => {
          update.push_error_log(
            "Write Dockerfile Contents",
            format_serror(&e.into()),
          );
        }
      };

      if !all_logs_success(&update.logs) {
        update.finalize();
        update.id = add_update(update.clone()).await?;

        return Ok(update);
      }

      if let Err(e) =
        (RefreshBuildCache { build: build.id }).resolve(args).await
      {
        update.push_error_log(
          "Refresh build cache",
          format_serror(&e.error.into()),
        );
      }

      update.finalize();
      update.id = add_update(update.clone()).await?;

      Ok(update)
    } else {
      write_dockerfile_contents_git(self, args, build, update).await
    }
  }
}

#[instrument("WriteDockerfileContentsGit", skip_all)]
async fn write_dockerfile_contents_git(
  req: WriteBuildFileContents,
  args: &WriteArgs,
  build: Build,
  mut update: Update,
) -> mogh_error::Result<Update> {
  let WriteBuildFileContents { build: _, contents } = req;

  let source: RepoExecutionArgs =
    if build.config.linked_repo.is_empty() {
      (&build).into()
    } else {
      (&crate::resource::get_stored::<Repo>(
        &build.config.linked_repo,
      )
      .await?)
        .into()
    };
  let file_path = PathBuf::from(&build.config.build_path)
    .join(&build.config.dockerfile_path);
  let write = SourceFileCommit::prepare(source, file_path).await?;

  let written = write
    .commit(
      &format!("{}: Commit Dockerfile", args.user.username),
      &contents,
      &mut update.logs,
    )
    .await;

  if written
    && let Err(e) =
      (RefreshBuildCache { build: build.id }).resolve(args).await
  {
    update.push_error_log(
      "Refresh build cache",
      format_serror(&e.error.into()),
    );
  }

  update.finalize();
  update.id = add_update(update.clone()).await?;

  Ok(update)
}

impl Resolve<WriteArgs> for RefreshBuildCache {
  async fn resolve(
    self,
    WriteArgs { user, .. }: &WriteArgs,
  ) -> mogh_error::Result<NoData> {
    // Even though this is a write request, this doesn't change any config. Anyone that can execute the
    // build should be able to do this.
    let build = get_check_permissions::<Build>(
      &self.build,
      user,
      PermissionLevel::Execute.into(),
    )
    .await?;
    resource::refresh_build_cache(build).await?;
    Ok(NoData {})
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// K10-3: the dockerfile written is logged with the secrets Core
  /// knows masked, under the stage hidden without Inspect.
  #[test]
  fn dockerfile_to_write_is_masked() {
    let masker = SecretMasker::new(
      &[(String::from("TOKEN"), String::from("ghp_hunter2"))].into(),
    );
    let log = dockerfile_to_write_log(
      &masker,
      "FROM alpine\nARG TOKEN=ghp_hunter2\n",
    );
    assert_eq!(log.stage, file_contents_stage::DOCKERFILE_TO_WRITE);
    assert!(file_contents_stage::ALL.contains(&log.stage.as_str()));
    assert_eq!(log.stdout, "FROM alpine\nARG TOKEN=<TOKEN>\n");
    assert!(log.success);
  }
}
