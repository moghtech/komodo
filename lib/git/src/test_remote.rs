//! A git remote over smart HTTP for the tests: `git http-backend`
//! behind a minimal HTTP/1.1 server which answers only requests
//! carrying the expected `Authorization: Basic` header, and checks on
//! every request whether a process on the host has the secret on its
//! argv (`/proc/<pid>/cmdline`) at that moment. Also what the tests
//! of this crate share: a folder of their own ([TestDir]), and git
//! without the user's git config ([isolate_git_config]).

use std::{
  path::{Path, PathBuf},
  sync::{
    Arc, Once,
    atomic::{AtomicBool, AtomicUsize, Ordering},
  },
};

use data_encoding::BASE64;
use komodo_client::entities::{DefaultRepoFolder, RepoExecutionArgs};
use tokio::{
  io::{AsyncReadExt, AsyncWriteExt},
  net::{TcpListener, TcpStream},
};

/// Keeps the user's git config out of the tests: each git they
/// start, also through the code under test, reads no global config
/// (`~/.gitconfig`, whose credential helper the tests' remote
/// started) and no system config (`/etc/gitconfig`). The global
/// config is a file in a folder which doesn't exist: git reads it as
/// empty and can't write it, where `ensure_global_git_config_set`
/// set the user's name and email in `~/.gitconfig` when they were
/// unset. Commits take their author from the environment instead.
/// Called by each test before it starts git: the code under test
/// starts git with the environment of the test process.
pub fn isolate_git_config() {
  static ISOLATED: Once = Once::new();
  ISOLATED.call_once(|| {
    let global = std::env::temp_dir()
      .join(format!(
        "komodo-git-test-no-config-{}",
        std::process::id()
      ))
      .join("gitconfig");
    // SAFETY: Rust reads and writes the environment under one lock
    // (`std::env`, and `std::process::Command` when it starts a
    // process). The tests of this crate read it in no other way (no
    // name lookups or time zones through libc), so no read can run
    // at the same time as these writes.
    unsafe {
      std::env::set_var("GIT_CONFIG_GLOBAL", global);
      std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
      for name in ["GIT_AUTHOR_NAME", "GIT_COMMITTER_NAME"] {
        std::env::set_var(name, "komodo");
      }
      for email in ["GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"] {
        std::env::set_var(email, "komodo@komo.do");
      }
    }
  });
}

/// A folder of its own for a test in the system's temporary folder,
/// removed when it is dropped: when the test ends, and also when it
/// fails, as the panic drops it. The commit tests never removed
/// theirs, and the others removed theirs on their last line, which a
/// failing test never reaches.
pub struct TestDir(PathBuf);

impl std::ops::Deref for TestDir {
  type Target = Path;

  fn deref(&self) -> &Path {
    &self.0
  }
}

impl AsRef<Path> for TestDir {
  fn as_ref(&self) -> &Path {
    &self.0
  }
}

impl Drop for TestDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

/// An empty folder of its own for a test ([TestDir]). A number makes
/// it unique, so tests which run at the same time and name theirs
/// alike don't remove each other's.
pub fn test_dir(name: &str) -> TestDir {
  static NEXT: AtomicUsize = AtomicUsize::new(0);
  let dir = std::env::temp_dir().join(format!(
    "komodo-git-test-{}-{}-{name}",
    std::process::id(),
    NEXT.fetch_add(1, Ordering::Relaxed)
  ));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  TestDir(dir)
}

pub struct TestRemote {
  pub port: u16,
  /// The bare repo served at `/repo.git`.
  pub bare: PathBuf,
  /// Requests answered with 401.
  pub refused: Arc<AtomicUsize>,
  /// Whether the secret was on some process's argv during a request.
  pub secret_on_argv: Arc<AtomicBool>,
}

impl TestRemote {
  /// Serves a bare repo with one commit (`file.toml` on `main`)
  /// under `dir`, for the user `token` with `secret` as password.
  pub async fn start(dir: &Path, secret: &str) -> TestRemote {
    isolate_git_config();
    let _ = std::fs::remove_dir_all(dir);
    let bare = dir.join("remote/repo.git");
    std::fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "--bare", "--initial-branch", "main"]);
    // Like the big hosts: allow partial (blobless) clones.
    run_git(&bare, &["config", "uploadpack.allowFilter", "true"]);
    let seed = dir.join("seed");
    run_git(dir, &["clone", path_str(&bare), "seed"]);
    commit_file(&seed, "file.toml", "remote contents\n");
    run_git(&seed, &["push", "origin", "main"]);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let refused = Arc::new(AtomicUsize::new(0));
    let secret_on_argv = Arc::new(AtomicBool::new(false));
    let server = Server {
      project_root: bare.parent().unwrap().to_path_buf(),
      authorization: format!(
        "Basic {}",
        BASE64.encode(format!("token:{secret}").as_bytes())
      ),
      secret: secret.to_string(),
      refused: refused.clone(),
      secret_on_argv: secret_on_argv.clone(),
    };
    let server = Arc::new(server);
    tokio::spawn(async move {
      while let Ok((stream, _)) = listener.accept().await {
        let server = server.clone();
        tokio::spawn(async move {
          let _ = server.handle(stream).await;
        });
      }
    });
    TestRemote {
      port,
      bare,
      refused,
      secret_on_argv,
    }
  }

  /// The clone args of the served repo, cloned under `name`.
  pub fn args(&self, name: &str) -> RepoExecutionArgs {
    RepoExecutionArgs {
      name: name.to_string(),
      provider: format!("127.0.0.1:{}", self.port),
      https: false,
      account: Some(String::from("komodo")),
      repo: Some(String::from("repo.git")),
      branch: String::from("main"),
      commit: None,
      destination: None,
      default_folder: DefaultRepoFolder::NotApplicable,
    }
  }

  /// Advances the remote's `main` by a commit writing `file.toml`.
  pub fn advance(&self, dir: &Path, contents: &str) {
    let other = dir.join("other");
    let _ = std::fs::remove_dir_all(&other);
    run_git(dir, &["clone", path_str(&self.bare), "other"]);
    commit_file(&other, "file.toml", contents);
    run_git(&other, &["push", "origin", "main"]);
  }

  /// `git show main:<file>` on the remote.
  pub fn show(&self, file: &str) -> String {
    run_git(&self.bare, &["show", &format!("main:{file}")])
  }
}

/// Whether any file under `dir` contains `needle`.
pub fn any_file_contains(dir: &Path, needle: &str) -> bool {
  std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
    let path = entry.path();
    if path.is_dir() {
      any_file_contains(&path, needle)
    } else {
      std::fs::read(&path).is_ok_and(|contents| {
        contents
          .windows(needle.len())
          .any(|window| window == needle.as_bytes())
      })
    }
  })
}

pub fn run_git(dir: &Path, args: &[&str]) -> String {
  isolate_git_config();
  let output = std::process::Command::new("git")
    .args(args)
    .current_dir(dir)
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .env("GIT_AUTHOR_NAME", "komodo")
    .env("GIT_AUTHOR_EMAIL", "komodo@komo.do")
    .env("GIT_COMMITTER_NAME", "komodo")
    .env("GIT_COMMITTER_EMAIL", "komodo@komo.do")
    .output()
    .expect("Failed to run git");
  assert!(
    output.status.success(),
    "git {args:?} failed in {dir:?} | {}",
    String::from_utf8_lossy(&output.stderr)
  );
  String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn commit_file(repo: &Path, file: &str, contents: &str) {
  std::fs::write(repo.join(file), contents).unwrap();
  run_git(repo, &["add", "-A"]);
  run_git(repo, &["commit", "-m", "update"]);
}

fn path_str(path: &Path) -> &str {
  path.to_str().unwrap()
}

struct Server {
  project_root: PathBuf,
  authorization: String,
  secret: String,
  refused: Arc<AtomicUsize>,
  secret_on_argv: Arc<AtomicBool>,
}

impl Server {
  async fn handle(
    &self,
    mut stream: TcpStream,
  ) -> anyhow::Result<()> {
    // The request head.
    let mut data = Vec::new();
    let head_end = loop {
      if let Some(end) = find(&data, b"\r\n\r\n") {
        break end;
      }
      let mut buf = [0u8; 8192];
      let n = stream.read(&mut buf).await?;
      if n == 0 {
        return Ok(());
      }
      data.extend_from_slice(&buf[..n]);
    };
    let head =
      String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut rest = data[head_end + 4..].to_vec();
    let mut lines = head.split("\r\n");
    let mut request_line =
      lines.next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default().to_string();
    let target = request_line.next().unwrap_or_default().to_string();
    let headers = lines
      .filter_map(|line| line.split_once(':'))
      .map(|(name, value)| {
        (name.trim().to_ascii_lowercase(), value.trim().to_string())
      })
      .collect::<Vec<_>>();
    let header = |name: &str| {
      headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
    };

    if self.argv_holds_secret() {
      self.secret_on_argv.store(true, Ordering::SeqCst);
    }

    if header("authorization") != Some(self.authorization.as_str()) {
      self.refused.fetch_add(1, Ordering::SeqCst);
      stream
        .write_all(
          b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"komodo\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
      return Ok(());
    }

    if header("expect")
      .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
    {
      stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await?;
    }

    // The request body.
    let body = if header("transfer-encoding")
      .is_some_and(|value| value.contains("chunked"))
    {
      let mut body = Vec::new();
      loop {
        let line_end = loop {
          if let Some(end) = find(&rest, b"\r\n") {
            break end;
          }
          read_more(&mut stream, &mut rest).await?;
        };
        let size = String::from_utf8_lossy(&rest[..line_end]);
        let size = usize::from_str_radix(
          size.split(';').next().unwrap_or_default().trim(),
          16,
        )?;
        rest.drain(..line_end + 2);
        if size == 0 {
          break body;
        }
        while rest.len() < size + 2 {
          read_more(&mut stream, &mut rest).await?;
        }
        body.extend_from_slice(&rest[..size]);
        rest.drain(..size + 2);
      }
    } else {
      let length = header("content-length")
        .and_then(|length| length.parse().ok())
        .unwrap_or(0);
      while rest.len() < length {
        read_more(&mut stream, &mut rest).await?;
      }
      rest.truncate(length);
      rest
    };

    // `git http-backend` as CGI.
    let (path, query) =
      target.split_once('?').unwrap_or((target.as_str(), ""));
    let mut command = tokio::process::Command::new("git");
    command
      .arg("http-backend")
      .env("GIT_PROJECT_ROOT", &self.project_root)
      .env("GIT_HTTP_EXPORT_ALL", "1")
      .env("REQUEST_METHOD", &method)
      .env("PATH_INFO", path)
      .env("QUERY_STRING", query)
      .env("CONTENT_LENGTH", body.len().to_string())
      // Enables receive-pack (push).
      .env("REMOTE_USER", "token")
      .env("REMOTE_ADDR", "127.0.0.1")
      .stdin(std::process::Stdio::piped())
      .stdout(std::process::Stdio::piped())
      .stderr(std::process::Stdio::null());
    if let Some(content_type) = header("content-type") {
      command.env("CONTENT_TYPE", content_type);
    }
    if let Some(encoding) = header("content-encoding") {
      command.env("HTTP_CONTENT_ENCODING", encoding);
    }
    if let Some(protocol) = header("git-protocol") {
      command.env("HTTP_GIT_PROTOCOL", protocol);
    }
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    tokio::spawn(async move {
      let _ = stdin.write_all(&body).await;
    });
    let output = child.wait_with_output().await?;
    let output = output.stdout;
    let (cgi_head, cgi_body) = match find(&output, b"\r\n\r\n") {
      Some(end) => (&output[..end], &output[end + 4..]),
      None => match find(&output, b"\n\n") {
        Some(end) => (&output[..end], &output[end + 2..]),
        None => (&output[..0], &output[..]),
      },
    };
    let mut status = String::from("200 OK");
    let mut response_headers = String::new();
    for line in String::from_utf8_lossy(cgi_head).lines() {
      let Some((name, value)) = line.split_once(':') else {
        continue;
      };
      if name.eq_ignore_ascii_case("status") {
        status = value.trim().to_string();
      } else if !name.eq_ignore_ascii_case("content-length") {
        response_headers.push_str(&format!("{line}\r\n"));
      }
    }
    stream
      .write_all(
        format!(
          "HTTP/1.1 {status}\r\n{response_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
          cgi_body.len()
        )
        .as_bytes(),
      )
      .await?;
    stream.write_all(cgi_body).await?;
    stream.shutdown().await?;
    Ok(())
  }

  /// Whether a process on the host has the secret on its argv.
  fn argv_holds_secret(&self) -> bool {
    let Ok(processes) = std::fs::read_dir("/proc") else {
      return false;
    };
    processes.flatten().any(|process| {
      std::fs::read(process.path().join("cmdline")).is_ok_and(
        |cmdline| {
          cmdline
            .windows(self.secret.len())
            .any(|window| window == self.secret.as_bytes())
        },
      )
    })
  }
}

async fn read_more(
  stream: &mut TcpStream,
  data: &mut Vec<u8>,
) -> anyhow::Result<()> {
  let mut buf = [0u8; 8192];
  let n = stream.read(&mut buf).await?;
  if n == 0 {
    return Err(anyhow::anyhow!("Connection closed mid request"));
  }
  data.extend_from_slice(&buf[..n]);
  Ok(())
}

fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
  data
    .windows(needle.len())
    .position(|window| window == needle)
}

/// The tests' git reads none of the user's config, and a write to
/// the global config (`ensure_global_git_config_set`, where the
/// user's name or email is unset) goes nowhere. On failure it names
/// the config files git read, never what is in them.
#[test]
fn the_tests_git_reads_and_writes_no_user_config() {
  isolate_git_config();
  let dir = test_dir("no-user-config");
  let git = |args: &[&str]| {
    std::process::Command::new("git")
      .args(args)
      .current_dir(&*dir)
      .output()
      .unwrap()
  };
  let list = git(&["config", "--list", "--show-origin"]);
  assert!(list.status.success());
  let files = String::from_utf8_lossy(&list.stdout)
    .lines()
    .filter_map(|line| line.split('\t').next())
    .filter(|origin| origin.starts_with("file:"))
    .map(str::to_string)
    .collect::<std::collections::BTreeSet<_>>();
  assert!(files.is_empty(), "git read {files:?}");

  // Checked before the write: without the isolation, the write would
  // go to the user's own global config.
  let global = PathBuf::from(
    std::env::var_os("GIT_CONFIG_GLOBAL")
      .expect("the tests set their own global config"),
  );
  assert!(!global.parent().unwrap().exists());
  let set =
    git(&["config", "--global", "user.email", "komodo@komo.do"]);
  assert!(!set.status.success());
  assert!(!global.parent().unwrap().exists());
}
