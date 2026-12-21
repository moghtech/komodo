use std::collections::{HashMap, HashSet};

use anyhow::Context;
use komodo_client::entities::{
  EnvironmentVar, build::Build, deployment::Deployment, repo::Repo,
  stack::Stack, update::Log,
};

pub struct Interpolator<'a> {
  variables: Option<&'a HashMap<String, String>>,
  secrets: &'a HashMap<String, String>,
  variable_replacers: HashSet<(String, String)>,
  pub secret_replacers: HashSet<(String, String)>,
}

#[cfg(test)]
mod compose_include_tests {
  use super::*;
  use komodo_client::entities::FileContents;

  #[test]
  fn compose_include_inline_interpolation_preserves_opt_out_and_redacts_secrets()
  -> anyhow::Result<()> {
    for skip in [false, true] {
      let mut stack = Stack::default();
      stack.config.skip_secret_interp = skip;
      stack.config.file_contents =
        "include: [modules/child.yaml]".into();
      stack.config.inline_files = vec![FileContents {
        path: "modules/child.yaml".into(),
        contents: "services:\n  app:\n    image: [[IMAGE]]\n    environment:\n      TOKEN: [[TOKEN]]\n".into(),
      }];
      let variables =
        HashMap::from([("IMAGE".into(), "synthetic/app".into())]);
      let secrets =
        HashMap::from([("TOKEN".into(), "synthetic-secret".into())]);
      let mut interpolator =
        Interpolator::new(Some(&variables), &secrets);
      interpolator.interpolate_stack(&mut stack)?;
      let text = &stack.config.inline_files[0].contents;
      if skip {
        assert!(text.contains("[[TOKEN]]"));
        assert!(interpolator.secret_replacers.is_empty());
      } else {
        assert!(text.contains("synthetic/app"));
        assert!(text.contains("synthetic-secret"));
        let replacers = interpolator
          .secret_replacers
          .into_iter()
          .collect::<Vec<_>>();
        let redacted = svi::replace_in_string(text, &replacers);
        assert!(!redacted.contains("synthetic-secret"));
        assert!(redacted.contains("<TOKEN>"));
      }
    }
    Ok(())
  }
}

impl<'a> Interpolator<'a> {
  pub fn new(
    variables: Option<&'a HashMap<String, String>>,
    secrets: &'a HashMap<String, String>,
  ) -> Interpolator<'a> {
    Interpolator {
      variables,
      secrets,
      variable_replacers: Default::default(),
      secret_replacers: Default::default(),
    }
  }

  pub fn interpolate_stack(
    &mut self,
    stack: &mut Stack,
  ) -> anyhow::Result<&mut Self> {
    if stack.config.skip_secret_interp {
      return Ok(self);
    }
    let config = &mut stack.config;
    self
      .interpolate_fields(
        "Stack",
        [
          ("file_contents", &mut config.file_contents),
          ("environment", &mut config.environment),
          ("pre_deploy.command", &mut config.pre_deploy.command),
          ("post_deploy.command", &mut config.post_deploy.command),
          ("compose_cmd_wrapper", &mut config.compose_cmd_wrapper),
        ],
      )?
      .interpolate_args(
        "Stack",
        [
          ("extra_args", &mut config.extra_args),
          ("build_extra_args", &mut config.build_extra_args),
        ],
      )?;
    for file in &mut config.inline_files {
      self.interpolate_fields(
        "Stack",
        [("inline_files.contents", &mut file.contents)],
      )?;
    }
    Ok(self)
  }

  pub fn interpolate_repo(
    &mut self,
    repo: &mut Repo,
  ) -> anyhow::Result<&mut Self> {
    if repo.config.skip_secret_interp {
      return Ok(self);
    }
    let config = &mut repo.config;
    self.interpolate_fields(
      "Repo",
      [
        ("environment", &mut config.environment),
        ("on_clone.command", &mut config.on_clone.command),
        ("on_pull.command", &mut config.on_pull.command),
      ],
    )
  }

  pub fn interpolate_build(
    &mut self,
    build: &mut Build,
  ) -> anyhow::Result<&mut Self> {
    if build.config.skip_secret_interp {
      return Ok(self);
    }
    let config = &mut build.config;
    self
      .interpolate_fields(
        "Build",
        [
          ("build_args", &mut config.build_args),
          ("secret_args", &mut config.secret_args),
          ("labels", &mut config.labels),
          ("pre_build.command", &mut config.pre_build.command),
          ("dockerfile", &mut config.dockerfile),
        ],
      )?
      .interpolate_args(
        "Build",
        [("extra_args", &mut config.extra_args)],
      )
  }

  pub fn interpolate_deployment(
    &mut self,
    deployment: &mut Deployment,
  ) -> anyhow::Result<&mut Self> {
    if deployment.config.skip_secret_interp {
      return Ok(self);
    }
    let config = &mut deployment.config;
    self
      .interpolate_fields(
        "Deployment",
        [
          ("environment", &mut config.environment),
          ("ports", &mut config.ports),
          ("volumes", &mut config.volumes),
          ("labels", &mut config.labels),
          ("command", &mut config.command),
        ],
      )?
      .interpolate_args(
        "Deployment",
        [("extra_args", &mut config.extra_args)],
      )
  }

  /// [Self::interpolate_string] into each of the `resource`'s
  /// fields, in order, naming the field in the error.
  fn interpolate_fields<const N: usize>(
    &mut self,
    resource: &str,
    fields: [(&str, &mut String); N],
  ) -> anyhow::Result<&mut Self> {
    for (field, target) in fields {
      self.interpolate_string(target).with_context(|| {
        format!("failed to interpolate into {resource} '{field}'")
      })?;
    }
    Ok(self)
  }

  /// [Self::interpolate_string] into each arg of the `resource`'s
  /// args fields, naming the field and the arg in the error.
  fn interpolate_args<const N: usize>(
    &mut self,
    resource: &str,
    fields: [(&str, &mut [String]); N],
  ) -> anyhow::Result<&mut Self> {
    for (field, args) in fields {
      for (index, arg) in args.iter_mut().enumerate() {
        self.interpolate_string(arg).with_context(|| {
          format!(
            "failed to interpolate into {resource} '{field}' (arg {})",
            index + 1
          )
        })?;
      }
    }
    Ok(self)
  }

  /// Interpolates the variables, then the secrets, into `target`.
  ///
  /// The error never includes the text of `target`: on a second pass
  /// (Periphery interpolating its own secrets into a config Core
  /// already interpolated) it holds secret values in plaintext, and
  /// errors end up in the Update logs. Callers name the field instead.
  pub fn interpolate_string(
    &mut self,
    target: &mut String,
  ) -> anyhow::Result<&mut Self> {
    if target.is_empty() {
      return Ok(self);
    }

    // first pass - variables
    let res = if let Some(variables) = self.variables {
      let (res, more_replacers) = svi::interpolate_variables(
        target,
        variables,
        svi::Interpolator::DoubleBrackets,
        false,
      )
      .context("failed to interpolate variables")?;
      // Filter out empty values, they cannot be
      // meaningfully replaced in logs and would garble them.
      self.variable_replacers.extend(
        more_replacers
          .into_iter()
          .filter(|(value, _)| !value.is_empty()),
      );
      res
    } else {
      target.to_string()
    };

    // second pass - secrets
    let (res, more_replacers) = svi::interpolate_variables(
      &res,
      self.secrets,
      svi::Interpolator::DoubleBrackets,
      false,
    )
    .context("failed to interpolate secrets")?;
    self.secret_replacers.extend(
      more_replacers
        .into_iter()
        .filter(|(value, _)| !value.is_empty()),
    );

    // Set with result
    *target = res;

    Ok(self)
  }

  pub fn interpolate_extra_args(
    &mut self,
    extra_args: &mut [String],
  ) -> anyhow::Result<&mut Self> {
    for (index, arg) in extra_args.iter_mut().enumerate() {
      self.interpolate_string(arg).with_context(|| {
        format!("failed to interpolate into extra arg {}", index + 1)
      })?;
    }
    Ok(self)
  }

  pub fn interpolate_env_vars(
    &mut self,
    env_vars: &mut Vec<EnvironmentVar>,
  ) -> anyhow::Result<&mut Self> {
    for var in env_vars {
      self.interpolate_string(&mut var.value).with_context(|| {
        format!(
          "failed to interpolate into the value of variable '{}'",
          var.variable
        )
      })?;
    }
    Ok(self)
  }

  pub fn push_logs(&self, logs: &mut Vec<Log>) {
    // Show which variables / values were interpolated
    if !self.variable_replacers.is_empty() {
      logs.push(Log::simple(
        "Interpolate Variables",
        self
          .variable_replacers
          .iter()
          .map(|(value, variable)| {
            format!(
              "{} {value}",
              formatting::muted(format!("{variable} =>"))
            )
          })
          .collect::<Vec<_>>()
          .join("\n"),
      ));
    }

    // Only show names of interpolated secrets
    if !self.secret_replacers.is_empty() {
      logs.push(Log::simple(
        "Interpolate Secrets",
        self
          .secret_replacers
          .iter()
          .map(|(_, variable)| {
            format!("{} {variable}", formatting::muted("replaced:"))
          })
          .collect::<Vec<_>>()
          .join("\n"),
      ));
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
      .iter()
      .map(|(name, value)| (name.to_string(), value.to_string()))
      .collect()
  }

  /// Periphery interpolates its own secrets into the config Core
  /// already interpolated. A Core secret value with `[[` in it then
  /// fails to parse, and the error must not quote the config, which
  /// holds every Core secret in plaintext.
  #[test]
  fn errors_name_the_field_not_its_contents() {
    let core_secrets =
      map(&[("DB_PASS", "Tq8[[vR2!"), ("API_KEY", "sk_live_123")]);
    let mut stack = Stack::default();
    stack.config.environment =
      String::from("DB_PASS=[[DB_PASS]]\nAPI_KEY=[[API_KEY]]");
    Interpolator::new(Some(&HashMap::new()), &core_secrets)
      .interpolate_stack(&mut stack)
      .unwrap();
    assert_eq!(
      stack.config.environment,
      "DB_PASS=Tq8[[vR2!\nAPI_KEY=sk_live_123"
    );

    let periphery_secrets = HashMap::new();
    let e = Interpolator::new(None, &periphery_secrets)
      .interpolate_stack(&mut stack)
      .err()
      .unwrap();
    let message = format!("{e:#} {e:?}");
    assert!(
      message
        .contains("failed to interpolate into Stack 'environment'"),
      "{message}"
    );
    assert!(message.contains("no closing tags"), "{message}");
    assert!(!message.contains("Tq8"), "{message}");
    assert!(!message.contains("sk_live_123"), "{message}");
  }

  #[test]
  fn errors_name_the_arg_and_the_variable() {
    let secrets = map(&[("TOKEN", "t0k3n")]);
    let mut build = Build::default();
    build.config.extra_args = vec![
      String::from("--secret=[[TOKEN]]"),
      String::from("--label=[[TOKEN]] [[open"),
    ];
    let e = Interpolator::new(None, &secrets)
      .interpolate_build(&mut build)
      .err()
      .unwrap();
    let message = format!("{e:#}");
    assert!(
      message.contains(
        "failed to interpolate into Build 'extra_args' (arg 2)"
      ),
      "{message}"
    );
    assert!(!message.contains("--label"), "{message}");

    let mut env_vars = vec![EnvironmentVar {
      variable: String::from("PASSWORD"),
      value: String::from("x[[y"),
    }];
    let e = Interpolator::new(None, &secrets)
      .interpolate_env_vars(&mut env_vars)
      .err()
      .unwrap();
    let message = format!("{e:#}");
    assert!(
      message.contains("value of variable 'PASSWORD'"),
      "{message}"
    );
    assert!(!message.contains("x[[y"), "{message}");

    let mut target = String::from("a=x[[y");
    let e = Interpolator::new(Some(&HashMap::new()), &secrets)
      .interpolate_string(&mut target)
      .err()
      .unwrap();
    let message = format!("{e:#}");
    assert!(
      message.starts_with("failed to interpolate variables"),
      "{message}"
    );
    assert!(!message.contains("a=x"), "{message}");
  }

  #[test]
  fn interpolates_variables_then_secrets() {
    let variables = map(&[("HOST", "db.lan")]);
    let secrets = map(&[("PASSWORD", "hunter2"), ("EMPTY", "")]);
    let mut target =
      String::from("postgres://u:[[PASSWORD]]@[[HOST]]/[[EMPTY]]");
    let mut interpolator =
      Interpolator::new(Some(&variables), &secrets);
    interpolator.interpolate_string(&mut target).unwrap();
    assert_eq!(target, "postgres://u:hunter2@db.lan/");
    // Empty values can't be replaced back in logs.
    assert_eq!(
      interpolator.secret_replacers,
      HashSet::from([(
        String::from("hunter2"),
        String::from("PASSWORD")
      )])
    );
  }
}
