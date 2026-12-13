use std::{
  fmt::Write, net::IpAddr, path::PathBuf, str::FromStr as _,
  sync::OnceLock, time::Duration,
};

use anyhow::Context;
use command::{
  CommandOptions, KomodoCommandMode,
  run_komodo_command_with_sanitization, run_standard_command,
};
use environment::write_env_file;
use interpolate::Interpolator;
use komodo_client::{
  entities::{
    EnvironmentVar, RepoExecutionArgs, RepoExecutionResponse,
    SearchCombinator, SystemCommand, all_logs_success,
    deployment::Conversion,
  },
  parsers::QUOTE_PATTERN,
};
use periphery_client::api::git::PeripheryRepoExecutionResponse;
use shell_escape::unix::escape;

use crate::config::periphery_config;

// ============
//  Formatting
// ============

pub fn format_extra_args(extra_args: &[String]) -> String {
  let args = extra_args.join(" ");
  if !args.is_empty() {
    format!(" {args}")
  } else {
    args
  }
}

pub fn push_extra_args(
  command: &mut String,
  extra_args: &[String],
) -> anyhow::Result<()> {
  for arg in extra_args {
    write!(command, " {arg}")
      .context("Failed to write extra args to command")?
  }
  Ok(())
}

/// Format an [EnvironmentVar] as ` {flag} {variable}="{value}"`,
/// not re-wrapping values which are already wrapped in quotes.
pub fn format_flag_var(flag: &str, var: &EnvironmentVar) -> String {
  if var.value.starts_with(QUOTE_PATTERN)
    && var.value.ends_with(QUOTE_PATTERN)
  {
    // If the value already wrapped in quotes, don't wrap it again
    format!(" {flag} {}={}", var.variable, var.value)
  } else {
    format!(" {flag} {}=\"{}\"", var.variable, var.value)
  }
}

pub fn format_labels(labels: &[EnvironmentVar]) -> String {
  labels
    .iter()
    .map(|label| format_flag_var("--label", label))
    .collect::<String>()
}

pub fn push_labels(
  command: &mut String,
  labels: &[EnvironmentVar],
) -> anyhow::Result<()> {
  for label in labels {
    command.push_str(&format_flag_var("--label", label));
  }
  Ok(())
}

pub fn push_conversions(
  command: &mut String,
  conversions: &[Conversion],
  flag: &str,
) -> anyhow::Result<()> {
  for Conversion { local, container } in conversions {
    write!(command, " {flag} {local}:{container}")
      .context("Failed to format conversions")?;
  }
  Ok(())
}

pub fn push_environment(
  command: &mut String,
  environment: &[EnvironmentVar],
) -> anyhow::Result<()> {
  for var in environment {
    command.push_str(&format_flag_var("--env", var));
  }
  Ok(())
}

/// The `grep` a log search pipes the log into.
///
/// The pattern goes behind `-e`. The terms are the caller's text,
/// and quoting doesn't stop a pattern beginning with `-` from being
/// parsed as grep options: `-rIetoken` made grep search Periphery's
/// working directory recursively (its config and keys on a user
/// install) instead of the piped log, `-f<file>` read the patterns
/// from a file. Behind `-e` it is always the pattern.
pub fn format_log_grep(
  terms: &[String],
  combinator: SearchCombinator,
  invert: bool,
) -> String {
  let maybe_invert = if invert { " -v" } else { Default::default() };
  match combinator {
    SearchCombinator::Or => {
      format!(
        "grep{maybe_invert} -E -e {}",
        escape(terms.join("|").into())
      )
    }
    SearchCombinator::And => {
      format!(
        "grep{maybe_invert} -P -e {}",
        escape(format!("^(?=.*{})", terms.join(")(?=.*")).into())
      )
    }
  }
}

// =====
//  Git
// =====

#[instrument(
  "PostRepoExecution",
  skip_all,
  fields(
    path = res.path.display().to_string(),
    env_file_path
  )
)]
pub async fn handle_post_repo_execution(
  mut res: RepoExecutionResponse,
  mut environment: Vec<EnvironmentVar>,
  env_file_path: &str,
  mut on_clone: Option<SystemCommand>,
  mut on_pull: Option<SystemCommand>,
  skip_secret_interp: bool,
  mut replacers: Vec<(String, String)>,
) -> anyhow::Result<PeripheryRepoExecutionResponse> {
  if !skip_secret_interp {
    let mut interpolotor =
      Interpolator::new(None, &periphery_config().secrets);
    interpolotor.interpolate_env_vars(&mut environment)?;
    if let Some(on_clone) = on_clone.as_mut() {
      interpolotor.interpolate_string(&mut on_clone.command)?;
    }
    if let Some(on_pull) = on_pull.as_mut() {
      interpolotor.interpolate_string(&mut on_pull.command)?;
    }
    replacers.extend(interpolotor.secret_replacers);
  }

  // A failed git step (clone, fetch, checkout, pull, or the reset to
  // the pinned commit) leaves the checkout at another commit than
  // asked, or none: the hooks would deploy that (eg. a "Repo deploys
  // itself" On Pull running `docker compose up --build`).
  if !all_logs_success(&res.logs) {
    return Ok(PeripheryRepoExecutionResponse {
      res,
      env_file_path: None,
    });
  }

  let env_file_path = write_env_file(
    &environment,
    &res.path,
    env_file_path,
    &mut res.logs,
  )
  .await;

  let mut res = PeripheryRepoExecutionResponse { res, env_file_path };

  // Nor do they run without the environment they may read.
  if !all_logs_success(&res.res.logs) {
    return Ok(res);
  }

  if let Some(on_clone) = on_clone
    && !on_clone.is_none()
  {
    let path = res
      .res
      .path
      .join(on_clone.path)
      .components()
      .collect::<PathBuf>();
    if let Some(log) = run_komodo_command_with_sanitization(
      "On Clone",
      on_clone.command,
      CommandOptions::default().path(path.as_path()),
      if on_clone.shell_mode {
        KomodoCommandMode::Shell
      } else {
        KomodoCommandMode::Multiline
      },
      &replacers,
    )
    .await
    {
      res.res.logs.push(log);
      if !all_logs_success(&res.res.logs) {
        return Ok(res);
      }
    }
  }

  if let Some(on_pull) = on_pull
    && !on_pull.is_none()
  {
    let path = res
      .res
      .path
      .join(on_pull.path)
      .components()
      .collect::<PathBuf>();
    if let Some(log) = run_komodo_command_with_sanitization(
      "On Pull",
      on_pull.command,
      CommandOptions::default().path(path.as_path()),
      if on_pull.shell_mode {
        KomodoCommandMode::Shell
      } else {
        KomodoCommandMode::Multiline
      },
      &replacers,
    )
    .await
    {
      res.res.logs.push(log);
    }
  }

  Ok(res)
}

// =======
//  Token
// =======

pub fn git_token_simple(
  domain: &str,
  account_username: &str,
) -> anyhow::Result<&'static str> {
  periphery_config()
    .git_providers
    .iter()
    .find(|provider| provider.domain == domain)
    .and_then(|provider| {
      provider.accounts.iter().find(|account| account.username == account_username).map(|account| account.token.as_str())
    })
    .with_context(|| format!("Did not find token in config for git account {account_username} | domain {domain}"))
}

pub fn git_token(
  core_token: Option<String>,
  args: &RepoExecutionArgs,
) -> anyhow::Result<Option<String>> {
  if core_token.is_some() {
    return Ok(core_token);
  }
  let Some(account) = &args.account else {
    return Ok(None);
  };
  let token = git_token_simple(&args.provider, account)?;
  Ok(Some(token.to_string()))
}

pub fn registry_token(
  domain: &str,
  account_username: &str,
) -> anyhow::Result<&'static str> {
  periphery_config()
    .image_registries
    .iter()
    .find(|registry| registry.domain == domain)
    .and_then(|registry| {
      registry.accounts.iter().find(|account| account.username == account_username).map(|account| account.token.as_str())
    })
    .with_context(|| format!("did not find token in config for docker registry account {account_username} | domain {domain}"))
}

// ====================
//  Public IP over DNS
// ====================

type OpenDNSResolver = hickory_resolver::TokioResolver;

fn opendns_resolver() -> &'static OpenDNSResolver {
  static OPENDNS_RESOLVER: OnceLock<OpenDNSResolver> =
    OnceLock::new();
  OPENDNS_RESOLVER.get_or_init(|| {
    // OpenDNS resolver ipv4s.
    let name_servers = [
      IpAddr::from_str("208.67.220.220").unwrap(),
      IpAddr::from_str("208.67.222.222").unwrap(),
    ]
    .into_iter()
    .map(hickory_resolver::config::NameServerConfig::udp_and_tcp)
    .collect();

    hickory_resolver::Resolver::builder_with_config(
      hickory_resolver::config::ResolverConfig::from_parts(
        None,
        vec![],
        name_servers,
      ),
      hickory_resolver::net::runtime::TokioRuntimeProvider::default(),
    )
    .build()
    .expect("Failed to build OpenDNS resolver")
  })
}

/// Includes 1s timeout
pub async fn resolve_host_public_ip() -> anyhow::Result<String> {
  tokio::time::timeout(Duration::from_secs(1), async {
    opendns_resolver()
      .lookup_ip("myip.opendns.com.")
      .await
      .context(
        "Failed to query OpenDNS resolvers for host public IP",
      )?
      .iter()
      .map(|ip| ip.to_string())
      .next()
      .context("OpenDNS call for public IP didn't return anything")
  })
  .await
  .context("OpenDNS call for public IP timed out")
  .flatten()
}

// =====
//  SSL
// =====

pub async fn ensure_ssl_certs() {
  let config = periphery_config();
  if !config.ssl_cert_file().is_file()
    || !config.ssl_key_file().is_file()
  {
    generate_self_signed_ssl_certs().await
  }
}

#[instrument("GenerateSslCerts")]
async fn generate_self_signed_ssl_certs() {
  info!("Generating certs...");

  let config = periphery_config();

  let ssl_key_file = config.ssl_key_file();
  let ssl_cert_file = config.ssl_cert_file();

  // ensure cert folders exist
  if let Some(parent) = ssl_key_file.parent() {
    let _ = std::fs::create_dir_all(parent);
  }
  if let Some(parent) = ssl_cert_file.parent() {
    let _ = std::fs::create_dir_all(parent);
  }

  let key_path = ssl_key_file.display();
  let cert_path = ssl_cert_file.display();

  let command = format!(
    "openssl req -x509 -newkey rsa:4096 -keyout {key_path} -out {cert_path} -sha256 -days 3650 -nodes -subj \"/C=XX/CN=periphery\""
  );
  let log =
    run_standard_command(&command, CommandOptions::default()).await;

  if log.success() {
    info!("✅ SSL Certs generated");
  } else {
    panic!(
      "🚨 Failed to generate SSL Certs | stdout: {} | stderr: {}",
      log.stdout, log.stderr
    );
  }
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::update::Log;

  use super::*;

  /// The hooks don't run after a failed git step, here a pinned
  /// commit which isn't there, nor after a failed env file write.
  #[tokio::test]
  async fn hooks_run_only_after_the_git_step_succeeded() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-post-repo-hooks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hook = |name: &str| {
      Some(SystemCommand {
        path: String::new(),
        command: format!("touch {name}"),
        shell_mode: true,
      })
    };
    let response = |logs: Vec<Log>| RepoExecutionResponse {
      logs,
      path: dir.clone(),
      commit_hash: None,
      commit_message: None,
    };
    let run = |res: RepoExecutionResponse,
               environment: Vec<EnvironmentVar>,
               env_file_path: &'static str| {
      handle_post_repo_execution(
        res,
        environment,
        env_file_path,
        hook("on-clone"),
        hook("on-pull"),
        // No config read: the test has no Periphery config.
        true,
        Vec::new(),
      )
    };

    // The pinned commit isn't there.
    let failed = response(vec![
      Log::simple("Clone Repo", String::new()),
      Log::error("Set commit", String::from("unknown revision")),
    ]);
    let res = run(failed, Vec::new(), ".env").await.unwrap();
    assert!(!all_logs_success(&res.res.logs));
    assert_eq!(res.res.logs.len(), 2, "{:#?}", res.res.logs);
    assert!(!dir.join("on-clone").exists());
    assert!(!dir.join("on-pull").exists());

    // The env file can't be written (its path is a directory).
    std::fs::create_dir_all(dir.join("env-dir")).unwrap();
    let environment = vec![EnvironmentVar {
      variable: String::from("KEY"),
      value: String::from("value"),
    }];
    let res = run(
      response(vec![Log::simple("Clone Repo", String::new())]),
      environment.clone(),
      "env-dir",
    )
    .await
    .unwrap();
    assert!(!all_logs_success(&res.res.logs));
    assert!(!dir.join("on-clone").exists());

    // Success: both run.
    let res = run(
      response(vec![Log::simple("Clone Repo", String::new())]),
      environment,
      ".env",
    )
    .await
    .unwrap();
    assert!(all_logs_success(&res.res.logs), "{:#?}", res.res.logs);
    assert!(dir.join("on-clone").exists());
    assert!(dir.join("on-pull").exists());

    let _ = std::fs::remove_dir_all(&dir);
  }

  /// Search terms beginning with `-` are the pattern, in both
  /// combinators and inverted or not: grep gets exactly `-E` / `-P`,
  /// maybe `-v`, `-e` and the pattern, never a term as an option.
  #[test]
  fn log_grep_terms_are_never_options() {
    for terms in [
      vec![String::from("-rIetoken")],
      vec![String::from("--verbose")],
      vec![String::from("-f/etc/passwd")],
      vec![String::from("-r"), String::from("-e.")],
    ] {
      for combinator in [SearchCombinator::Or, SearchCombinator::And]
      {
        for invert in [false, true] {
          let grep = format_log_grep(&terms, combinator, invert);
          let args = shlex::split(&grep).unwrap();
          let mut expected = vec!["grep"];
          if invert {
            expected.push("-v");
          }
          expected.push(match combinator {
            SearchCombinator::Or => "-E",
            SearchCombinator::And => "-P",
          });
          expected.push("-e");
          assert_eq!(args[..args.len() - 1], expected, "{grep}");
          let pattern = args.last().unwrap();
          for term in &terms {
            assert!(pattern.contains(term.as_str()), "{grep}");
          }
        }
      }
    }
  }

  /// The built grep searches the piped log, not the working
  /// directory: run in a directory holding a file with the term (as
  /// Periphery's working directory holds its config and keys on a
  /// user install), only the matching piped line comes back.
  #[tokio::test]
  async fn log_grep_searches_only_the_piped_log() {
    let dir = std::env::temp_dir()
      .join(format!("komodo-log-grep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(
      dir.join("sub").join("periphery.config.toml"),
      "token = \"ghp_secret\"\n-rIetoken -f/etc/passwd\n",
    )
    .unwrap();
    let log = "a log line\nthe -rIetoken line\nanother line\n";
    for (terms, combinator, expected) in [
      (
        vec![String::from("-rIetoken")],
        SearchCombinator::Or,
        "the -rIetoken line\n",
      ),
      (
        vec![String::from("-rIe"), String::from("token")],
        SearchCombinator::And,
        "the -rIetoken line\n",
      ),
      (
        vec![String::from("-rIe.")],
        SearchCombinator::Or,
        "the -rIetoken line\n",
      ),
      (
        vec![String::from("-f/etc/passwd")],
        SearchCombinator::Or,
        "",
      ),
    ] {
      let grep = format_log_grep(&terms, combinator, false);
      let out = command::run_shell_command(
        &format!("cat | {grep}"),
        CommandOptions::default().path(dir.as_path()).stdin(log),
      )
      .await;
      assert_eq!(out.stdout, expected, "{grep}: {out:?}");
      assert!(!out.stdout.contains("ghp_secret"), "{grep}");
    }
    let _ = std::fs::remove_dir_all(&dir);
  }
}
