//! The credentials of the git commands which reach the remote.

use std::{
  hash::{BuildHasher, RandomState},
  sync::OnceLock,
  time::Duration,
};

use command::{CommandOptions, run_standard_command};
use data_encoding::BASE64;
use komodo_client::entities::{
  RepoExecutionArgs, encode_git_userinfo, update::Log,
};
use tokio::sync::OnceCell;

/// The access token of the git commands which reach a repo's remote
/// (clone, fetch, pull, push), handed to git in their environment as
/// an `Authorization` header (`http.<remote url>.extraHeader`).
///
/// The token is never put in the remote url. git saves that url in
/// the clone's `.git/config`, where every Terminal user, every command
/// run in the clone and every container mounting it can read it, and
/// a Docker build whose context is the clone ships it into the image
/// (`COPY . .` without `.git` in `.dockerignore`). Nor on the git
/// argv, which every local user can read in `ps`, and Komodo users
/// with the Processes permission in the process list. A process's
/// environment is only readable by its own user (and root), and git
/// doesn't save config it reads from the environment.
///
/// The header is scoped to the remote url, so git sends it to that
/// repo only, not to another remote a command may be pointed at.
#[derive(Clone)]
pub struct GitAuth {
  /// The remote url, without credentials.
  url: String,
  /// The access token as given: `secret`, or `user:secret`.
  token: String,
}

impl std::fmt::Debug for GitAuth {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("GitAuth")
      .field("url", &self.url)
      .finish_non_exhaustive()
  }
}

impl GitAuth {
  /// The credentials for the remote of `args` (the url it is cloned
  /// from), with the access token of the repo's git account.
  pub fn new(
    args: &RepoExecutionArgs,
    access_token: impl Into<String>,
  ) -> anyhow::Result<GitAuth> {
    Ok(GitAuth::with_url(args.remote_url(None)?, access_token))
  }

  /// The credentials for the remote `url` (without credentials).
  pub(crate) fn with_url(
    url: String,
    access_token: impl Into<String>,
  ) -> GitAuth {
    GitAuth {
      url,
      token: access_token.into(),
    }
  }

  /// Tells the credentials apart, without keeping the token: a keyed
  /// hash with keys random to this process.
  pub(crate) fn fingerprint(&self) -> u64 {
    static KEYS: OnceLock<RandomState> = OnceLock::new();
    KEYS
      .get_or_init(RandomState::new)
      .hash_one((&self.url, &self.token))
  }

  /// The HTTP Basic credentials git sent with the token in the remote
  /// url: `user:secret` when the token is given that way, otherwise
  /// the user `token` with the token as password.
  fn basic_credentials(&self) -> String {
    let userinfo = match self.token.split_once(':') {
      Some((user, secret)) => {
        format!("{}:{}", user.trim(), secret.trim())
      }
      None => format!("token:{}", self.token.trim()),
    };
    BASE64.encode(userinfo.as_bytes())
  }

  /// The environment entries which give git the header, added to
  /// `inherited` config of the same kind (eg. a `safe.directory` set
  /// for Periphery this way) rather than replacing it.
  pub(crate) fn config_env(
    &self,
    config_env: ConfigEnv,
    inherited: impl Fn(&str) -> Option<String>,
  ) -> Vec<(String, String)> {
    let key = format!("http.{}.extraHeader", self.url);
    let value =
      format!("Authorization: Basic {}", self.basic_credentials());
    match config_env {
      ConfigEnv::Count => {
        let index = inherited("GIT_CONFIG_COUNT")
          .and_then(|count| count.trim().parse::<usize>().ok())
          .unwrap_or_default();
        vec![
          (String::from("GIT_CONFIG_COUNT"), (index + 1).to_string()),
          (format!("GIT_CONFIG_KEY_{index}"), key),
          (format!("GIT_CONFIG_VALUE_{index}"), value),
        ]
      }
      ConfigEnv::Parameters => {
        let parameter = single_quote(&format!("{key}={value}"));
        let parameters = match inherited("GIT_CONFIG_PARAMETERS") {
          Some(inherited) if !inherited.trim().is_empty() => {
            format!("{inherited} {parameter}")
          }
          _ => parameter,
        };
        vec![(String::from("GIT_CONFIG_PARAMETERS"), parameters)]
      }
    }
  }

  /// Replaces every form of the token which could show up in a
  /// command log with `<TOKEN>`: the header credentials, and (from
  /// remote urls of clones made before the token moved to the
  /// environment) the url-encoded userinfo, the token and its secret.
  pub(crate) fn sanitize(&self, log: &mut Log) {
    let credentials = self.basic_credentials();
    let userinfo = encode_git_userinfo(&self.token);
    let secret = self
      .token
      .split_once(':')
      .map(|(_, secret)| secret)
      .unwrap_or(&self.token);
    let encoded_secret =
      urlencoding::encode(secret.trim()).into_owned();
    let mut candidates = vec![
      credentials.as_str(),
      userinfo.as_str(),
      self.token.trim(),
      secret.trim(),
      encoded_secret.as_str(),
    ];
    // Longest first, and never an empty pattern
    // (which would insert `<TOKEN>` between every character).
    candidates.sort_by_key(|c| std::cmp::Reverse(c.len()));
    candidates.dedup();
    for candidate in candidates {
      if candidate.is_empty() {
        continue;
      }
      log.command = log.command.replace(candidate, "<TOKEN>");
      log.stdout = log.stdout.replace(candidate, "<TOKEN>");
      log.stderr = log.stderr.replace(candidate, "<TOKEN>");
    }
  }
}

/// How git reads config from its environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConfigEnv {
  /// `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_<n>` /
  /// `GIT_CONFIG_VALUE_<n>`, the documented way, git 2.31+.
  Count,
  /// `GIT_CONFIG_PARAMETERS`, which `git -c` hands its config to
  /// git's own subprocesses in. Older git only reads this one (Komodo
  /// needs 2.23+, for `git switch`), newer git still reads it.
  Parameters,
}

/// How the installed git reads config from its environment, probed
/// once with `git --version`. A probe which fails gives the form
/// every git version reads.
pub(crate) async fn config_env() -> ConfigEnv {
  static CONFIG_ENV: OnceCell<ConfigEnv> = OnceCell::const_new();
  *CONFIG_ENV
    .get_or_init(|| async {
      let output = run_standard_command(
        "git --version",
        CommandOptions::default().timeout(Duration::from_secs(2)),
      )
      .await;
      match parse_git_version(&output.stdout) {
        Some(version) if version >= (2, 31) => ConfigEnv::Count,
        _ => ConfigEnv::Parameters,
      }
    })
    .await
}

/// (major, minor) of `git version 2.39.5`, also of vendor suffixed
/// versions like `git version 2.39.3 (Apple Git-146)`.
fn parse_git_version(output: &str) -> Option<(u32, u32)> {
  let version = output.trim().strip_prefix("git version ")?;
  let mut parts = version.split('.');
  let major = parts.next()?.parse().ok()?;
  let minor = parts
    .next()?
    .chars()
    .take_while(char::is_ascii_digit)
    .collect::<String>()
    .parse()
    .ok()?;
  Some((major, minor))
}

/// Quotes `value` the way git reads `GIT_CONFIG_PARAMETERS` entries.
fn single_quote(value: &str) -> String {
  format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
  use komodo_client::entities::DefaultRepoFolder;

  use super::*;

  fn args(provider: &str, repo: &str) -> RepoExecutionArgs {
    RepoExecutionArgs {
      name: String::from("test"),
      provider: provider.to_string(),
      https: true,
      account: Some(String::from("komodo")),
      repo: Some(repo.to_string()),
      branch: String::from("main"),
      commit: None,
      destination: None,
      default_folder: DefaultRepoFolder::NotApplicable,
    }
  }

  fn decoded_credentials(value: &str) -> String {
    let credentials =
      value.strip_prefix("Authorization: Basic ").unwrap();
    String::from_utf8(BASE64.decode(credentials.as_bytes()).unwrap())
      .unwrap()
  }

  #[test]
  fn the_header_is_scoped_to_the_remote_url() {
    let auth =
      GitAuth::new(&args("github.com", "moghtech/komodo"), "secret")
        .unwrap();
    let env = auth.config_env(ConfigEnv::Count, |_| None);
    assert_eq!(
      env[..2],
      [
        (String::from("GIT_CONFIG_COUNT"), String::from("1")),
        (
          String::from("GIT_CONFIG_KEY_0"),
          String::from(
            "http.https://github.com/moghtech/komodo.extraHeader"
          )
        ),
      ]
    );
    assert_eq!(env[2].0, "GIT_CONFIG_VALUE_0");
    // The user / password the token in the url stood for.
    assert_eq!(decoded_credentials(&env[2].1), "token:secret");
    let auth = GitAuth::new(
      &args("bitbucket.org", "team/repo"),
      " user : app-password ",
    )
    .unwrap();
    let env = auth.config_env(ConfigEnv::Count, |_| None);
    assert_eq!(decoded_credentials(&env[2].1), "user:app-password");
    // Nothing of the token in the debug output.
    assert!(!format!("{auth:?}").contains("password"));
  }

  #[test]
  fn inherited_config_is_kept() {
    let auth =
      GitAuth::new(&args("github.com", "moghtech/komodo"), "secret")
        .unwrap();
    // eg. GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory
    let env = auth.config_env(ConfigEnv::Count, |name| {
      (name == "GIT_CONFIG_COUNT").then(|| String::from("1"))
    });
    assert_eq!(
      env[0],
      (String::from("GIT_CONFIG_COUNT"), "2".into())
    );
    assert_eq!(env[1].0, "GIT_CONFIG_KEY_1");
    assert_eq!(env[2].0, "GIT_CONFIG_VALUE_1");

    let env = auth.config_env(ConfigEnv::Parameters, |_| None);
    let [(name, parameters)] = env.as_slice() else {
      panic!("{env:?}")
    };
    assert_eq!(name, "GIT_CONFIG_PARAMETERS");
    assert!(parameters.starts_with(
      "'http.https://github.com/moghtech/komodo.extraHeader=Authorization: Basic "
    ));
    let env = auth.config_env(ConfigEnv::Parameters, |name| {
      (name == "GIT_CONFIG_PARAMETERS")
        .then(|| String::from("'safe.directory=*'"))
    });
    assert!(env[0].1.starts_with("'safe.directory=*' 'http."));
  }

  #[test]
  fn git_versions_parse() {
    assert_eq!(
      parse_git_version("git version 2.47.3\n"),
      Some((2, 47))
    );
    assert_eq!(
      parse_git_version("git version 2.39.3 (Apple Git-146)"),
      Some((2, 39))
    );
    assert_eq!(
      parse_git_version("git version 2.45.1.windows.1"),
      Some((2, 45))
    );
    assert_eq!(parse_git_version("git version 2.30"), Some((2, 30)));
    assert_eq!(parse_git_version(""), None);
  }

  /// The token reaches the remote as the header (a clone, a push and
  /// a pull all authenticate), and is nowhere in the clone, nor on the
  /// argv of any process while git talks to the remote. A pull also
  /// scrubs the token which a clone made before kept in its remote url.
  #[cfg(target_os = "linux")]
  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn the_token_reaches_the_remote_but_not_the_clone_or_argv() {
    use std::{path::Path, sync::atomic::Ordering};

    use komodo_client::entities::all_logs_success;

    use crate::test_remote::{
      TestRemote, any_file_contains, run_git,
    };

    let dir = std::env::temp_dir()
      .join(format!("komodo-git-auth-{}", std::process::id()));
    let secret = format!("komodo-auth-secret-{}", std::process::id());
    let remote = TestRemote::start(&dir, &secret).await;
    let repos = dir.join("repos");
    let args = remote.args("authed");
    let path = args.path(&repos);
    let url = format!("http://127.0.0.1:{}/repo.git", remote.port);
    let credentials =
      BASE64.encode(format!("token:{secret}").as_bytes());
    let mut logs = Vec::new();

    // Without the token: refused, and git doesn't wait on a prompt.
    let res = tokio::time::timeout(
      Duration::from_secs(60),
      crate::clone(args.clone(), &repos, None),
    )
    .await
    .expect("git waited on a credential prompt")
    .unwrap();
    assert!(!all_logs_success(&res.logs), "{:#?}", res.logs);
    assert!(remote.refused.load(Ordering::SeqCst) > 0);

    let res =
      crate::clone(args.clone(), &repos, Some(secret.clone()))
        .await
        .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    logs.extend(res.logs);
    let config = std::fs::read_to_string(path.join(".git/config"))
      .expect("no clone");
    assert!(config.contains(&format!("url = {url}")), "{config}");
    assert!(!any_file_contains(&path.join(".git"), &secret));
    assert!(!any_file_contains(&path.join(".git"), &credentials));

    // Both forms of the config env reach git
    // (the probe picks one, by git version).
    let auth = GitAuth::new(&args, secret.clone()).unwrap();
    for config_env in [ConfigEnv::Count, ConfigEnv::Parameters] {
      let mut env = auth.config_env(config_env, |_| None);
      env.push((
        String::from("GIT_TERMINAL_PROMPT"),
        String::from("0"),
      ));
      let output = run_standard_command(
        &format!("git ls-remote {url}"),
        CommandOptions::default().env(&env),
      )
      .await;
      assert!(output.success(), "{config_env:?} | {}", output.stderr);
    }

    let res = crate::write_commit_file_or_reset(
      "Test",
      &path,
      Path::new("file.toml"),
      "pushed contents\n",
      "main",
      Some(&auth),
    )
    .await;
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    logs.extend(res.logs);
    assert_eq!(remote.show("file.toml"), "pushed contents");
    // Without it, the push is refused.
    let res = crate::write_commit_file_or_reset(
      "Test",
      &path,
      Path::new("file.toml"),
      "unauthorized contents\n",
      "main",
      None,
    )
    .await;
    assert!(!all_logs_success(&res.logs), "{:#?}", res.logs);
    assert_eq!(remote.show("file.toml"), "pushed contents");

    // A clone made before, with the token in its remote url.
    run_git(
      &path,
      &[
        "remote",
        "set-url",
        "origin",
        &format!(
          "http://token:{secret}@127.0.0.1:{}/repo.git",
          remote.port
        ),
      ],
    );
    remote.advance(&dir, "advanced contents\n");
    let res = crate::pull(args.clone(), &repos, Some(secret.clone()))
      .await
      .unwrap();
    assert!(all_logs_success(&res.logs), "{:#?}", res.logs);
    logs.extend(res.logs);
    assert_eq!(
      std::fs::read_to_string(path.join("file.toml")).unwrap(),
      "advanced contents\n"
    );
    assert!(!any_file_contains(&path.join(".git"), &secret));

    for log in &logs {
      for text in [&log.command, &log.stdout, &log.stderr] {
        assert!(!text.contains(&secret), "{log:#?}");
        assert!(!text.contains(&credentials), "{log:#?}");
      }
    }
    assert!(!remote.secret_on_argv.load(Ordering::SeqCst));

    // Control: with the token in the url (as before), the argv
    // check does see it.
    run_git(
      &dir,
      &[
        "clone",
        &format!(
          "http://token:{secret}@127.0.0.1:{}/repo.git",
          remote.port
        ),
        "control",
      ],
    );
    assert!(remote.secret_on_argv.load(Ordering::SeqCst));

    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn every_form_of_the_token_is_sanitized() {
    let auth = GitAuth::new(
      &args("github.com", "moghtech/komodo"),
      "u:s3cr/t",
    )
    .unwrap();
    let credentials = auth.basic_credentials();
    let mut log = Log::simple(
      "Test",
      format!(
        "Authorization: Basic {credentials} https://u:s3cr%2Ft@github.com u:s3cr/t s3cr/t"
      ),
    );
    auth.sanitize(&mut log);
    assert!(!log.stdout.contains("s3cr"), "{}", log.stdout);
    assert!(!log.stdout.contains(&credentials), "{}", log.stdout);
  }
}
