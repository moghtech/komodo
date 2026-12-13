use std::io::{IsTerminal as _, Read};

use anyhow::{Context, anyhow};
use colored::Colorize;
use comfy_table::{Attribute, Cell, Table};
use komodo_client::{
  KomodoClient,
  entities::{
    config::{
      DatabaseConfig,
      cli::{
        CliTableBorders,
        args::{CliFormat, Command, Execute},
      },
    },
    optional_string,
  },
};
use serde::Serialize;
use tokio::sync::OnceCell;
use wildcard::Wildcard;

use crate::config::{cli_args, cli_config};

pub mod container;
pub mod core_info;
pub mod create;
pub mod database;
pub mod encryption_key;
pub mod execute;
pub mod list;
pub mod terminal;
pub mod update;

async fn komodo_client() -> anyhow::Result<&'static KomodoClient> {
  static KOMODO_CLIENT: OnceCell<KomodoClient> =
    OnceCell::const_new();
  KOMODO_CLIENT
    .get_or_try_init(|| async {
      new_client(&cli_config().host, credentials().await?)?
        .with_healthcheck()
        .await
    })
    .await
}

/// The client for Core at `host`. The host is checked first: a
/// signing key client fails on an address it can't sign requests for
/// too, which would read as a bad key under the key's error.
fn new_client(
  host: &str,
  credentials: CliCredentials,
) -> anyhow::Result<KomodoClient> {
  if host.trim().is_empty() {
    return Err(anyhow!(
      "No host configured: set `host` in the config, KOMODO_CLI_HOST, or pass `--host` \
      (eg. https://komodo.example.com)"
    ));
  }
  match credentials {
    CliCredentials::SigningKey(private_key) => {
      // Credentials in the host (`user:password@`) are no part of
      // the signed host: they go along as basic auth (a proxy's),
      // and stay out of an error.
      mogh_auth_client::signature::url_host(host).with_context(
        || {
          format!(
            "Invalid host '{}' to sign requests for: expected eg. https://komodo.example.com",
            mogh_logger::redact_url_credentials(host)
          )
        },
      )?;
      KomodoClient::new_with_signing_key(host, &private_key).context(
        "Invalid signing key: expected the private key of a signing key \
        (an Ed25519 key, pkcs8 pem or base64 der), or `file:/path/to/key`",
      )
    }
    CliCredentials::ApiKey { key, secret } => {
      Ok(KomodoClient::new(host, key, secret))
    }
  }
}

/// What km authenticates with.
enum CliCredentials {
  ApiKey {
    key: String,
    secret: String,
  },
  /// The private key of a signing key, as
  /// [KomodoClient::new_with_signing_key] takes it.
  SigningKey(String),
}

/// The credentials km uses, in this order: the signing key `km
/// execute --signing-key` points to, the api key of `km execute
/// --key` (its secret from [api_secret]), the configured signing key
/// (`cli_signing_key`: `KOMODO_CLI_SIGNING_KEY(_FILE)`, the config
/// file), the configured api key (`cli_key` / `cli_secret`). So a
/// configured signing key is used over a configured api key, unless
/// `--key` names the api key.
async fn credentials() -> anyhow::Result<CliCredentials> {
  let config = cli_config();
  let (key_arg, signing_key_source) = match &cli_args().command {
    Command::Execute(Execute {
      key, signing_key, ..
    }) => (key.is_some(), signing_key.clone()),
    _ => (false, None),
  };
  if let Some(source) = signing_key_source {
    let private_key = tokio::task::spawn_blocking(move || {
      crate::secret::read_secret(&source, "signing key", false)
    })
    .await
    .context("Failed to read the signing key")??;
    return Ok(CliCredentials::SigningKey(private_key));
  }
  if !key_arg && let Some(signing_key) = &config.cli_signing_key {
    return Ok(CliCredentials::SigningKey(signing_key.clone()));
  }
  let Some(key) = &config.cli_key else {
    return Err(anyhow!(
      "No credentials: provide cli_key and cli_secret (KOMODO_CLI_KEY / KOMODO_CLI_SECRET), \
      or cli_signing_key (KOMODO_CLI_SIGNING_KEY)"
    ));
  };
  let secret = api_secret(config.cli_secret.clone()).await?;
  Ok(CliCredentials::ApiKey {
    key: key.clone(),
    secret,
  })
}

/// The api secret: read from where `km execute --secret` points,
/// else the configured one (`KOMODO_CLI_SECRET(_FILE)`, the config
/// file), else typed at a hidden prompt on a terminal.
async fn api_secret(
  configured: Option<String>,
) -> anyhow::Result<String> {
  let source = match &cli_args().command {
    Command::Execute(Execute { secret, .. }) => secret.clone(),
    _ => None,
  };
  if source.is_none()
    && let Some(secret) = configured
  {
    return Ok(secret);
  }
  if source.is_none() && !std::io::stdin().is_terminal() {
    return Err(anyhow!("Must provide both cli_key and cli_secret"));
  }
  let source = source.unwrap_or_else(|| String::from("-"));
  tokio::task::spawn_blocking(move || {
    crate::secret::read_secret(&source, "api secret", false)
  })
  .await
  .context("Failed to read the api secret")?
}

fn wait_for_enter(
  press_enter_to: &str,
  skip: bool,
) -> anyhow::Result<()> {
  if skip {
    println!();
    return Ok(());
  }
  println!(
    "\nPress {} to {}\n",
    "ENTER".green(),
    press_enter_to.bold()
  );
  let buffer = &mut [0u8];
  match std::io::stdin().read_exact(buffer) {
    Ok(()) => Ok(()),
    // Eg. a secret was piped in, and stdin has nothing left.
    Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
      Err(anyhow!(
        "No confirmation: stdin is closed. Pass `-y` to {press_enter_to} without one"
      ))
    }
    Err(e) => Err(e).context("failed to read ENTER"),
  }
}

/// Prints the connection of a database command: ` - <label> URI`,
/// `Address`, `Username` and `Db Name`, never the password.
/// `label`: eg. "Source" / "Target", or empty.
pub(crate) fn print_database_config(
  label: &str,
  config: &DatabaseConfig,
) {
  let field = |field: &str| {
    if label.is_empty() {
      format!(" - {field}")
    } else {
      format!(" - {label} {field}")
    }
    .dimmed()
  };
  if let Some(uri) = optional_string(&config.uri) {
    println!(
      "{}: {}",
      field("URI"),
      mogh_logger::redact_url_credentials(&uri)
    );
  }
  if let Some(address) = optional_string(&config.address) {
    println!("{}: {address}", field("Address"));
  }
  if let Some(username) = optional_string(&config.username) {
    println!("{}: {username}", field("Username"));
  }
  println!("{}: {}", field("Db Name"), config.db_name);
}

fn print_items<T: PrintTable + Serialize>(
  items: Vec<T>,
  format: CliFormat,
  links: bool,
) -> anyhow::Result<()> {
  match format {
    CliFormat::Table => {
      let mut table = Table::new();
      let style = {
        use comfy_table::presets::*;
        match cli_config().table_borders {
          None | Some(CliTableBorders::Horizontal) => {
            UTF8_HORIZONTAL_ONLY
          }
          Some(CliTableBorders::Vertical) => UTF8_FULL_CONDENSED,
          Some(CliTableBorders::Inside) => UTF8_NO_BORDERS,
          Some(CliTableBorders::Outside) => UTF8_BORDERS_ONLY,
          Some(CliTableBorders::All) => UTF8_FULL,
        }
      };
      table.load_style(style).set_header(
        T::header(links)
          .iter()
          .map(|h| Cell::new(h).add_attribute(Attribute::Bold)),
      );
      for item in items {
        table.add_row(item.row(links));
      }
      println!("{table}");
    }
    CliFormat::Json => {
      println!(
        "{}",
        serde_json::to_string_pretty(&items)
          .context("Failed to serialize items to JSON")?
      );
    }
  }
  Ok(())
}

trait PrintTable {
  fn header(links: bool) -> &'static [&'static str];
  fn row(self, links: bool) -> Vec<Cell>;
}

/// One page of a list, which km gets whole from Core so that its own
/// filters apply to every item, not to one page of them.
struct Page<T> {
  /// The items of the page.
  items: Vec<T>,
  /// The page asked for, from 1.
  page: u64,
  page_size: usize,
  /// How many items there are in all.
  total: usize,
}

impl<T> Page<T> {
  /// The `page` (from 1, `0` taken as `1`) of `items`.
  fn of(items: Vec<T>, page: u64, page_size: usize) -> Page<T> {
    let page = page.max(1);
    let total = items.len();
    let skip = usize::try_from(page - 1)
      .unwrap_or(usize::MAX)
      .saturating_mul(page_size);
    Page {
      items: items.into_iter().skip(skip).take(page_size).collect(),
      page,
      page_size,
      total,
    }
  }

  /// What to tell when the page doesn't hold every item:
  /// which ones it holds, and how to get the others.
  fn hint(&self, what: &str) -> Option<String> {
    if self.page == 1 && self.total <= self.page_size {
      return None;
    }
    let pages = self.total.div_ceil(self.page_size);
    if self.items.is_empty() {
      return Some(format!(
        "{what}: page {} is empty, there are {} matches on {pages} page(s)",
        self.page, self.total
      ));
    }
    let first = (self.page as usize - 1) * self.page_size + 1;
    let last = first + self.items.len() - 1;
    let next = if (self.page as usize) < pages {
      format!(", next: --page {}", self.page + 1)
    } else {
      String::new()
    };
    Some(format!(
      "{what}: {first}-{last} of {} matches (page {} of {pages}){next}",
      self.total, self.page
    ))
  }
}

/// The name patterns as exact names for Core to filter on, when none
/// of them is a wildcard (`*`, `?`, `\`). Otherwise none: Core can't
/// match wildcards, so every name is fetched and matched here.
fn exact_names(patterns: &[String]) -> Vec<String> {
  if patterns
    .iter()
    .any(|pattern| pattern.contains(['*', '?', '\\']))
  {
    Vec::new()
  } else {
    patterns.to_vec()
  }
}

fn parse_wildcards(items: &[String]) -> Vec<Wildcard<'_>> {
  items
    .iter()
    .flat_map(|i| {
      Wildcard::new(i.as_bytes()).inspect_err(|e| {
        warn!("Failed to parse wildcard: {i} | {e:?}")
      })
    })
    .collect::<Vec<_>>()
}

fn matches_wildcards(
  wildcards: &[Wildcard<'_>],
  items: &[&str],
) -> bool {
  if wildcards.is_empty() {
    return true;
  }
  items.iter().any(|item| {
    wildcards.iter().any(|wc| wc.is_match(item.as_bytes()))
  })
}

fn format_timetamp(ts: i64) -> anyhow::Result<String> {
  let ts = jiff::Timestamp::from_millisecond(ts)
    .context("Invalid ts")?
    .to_zoned_datetime(crate::timezone::local_timezone().clone())
    .strftime("%m/%d %H:%M:%S")
    .to_string();
  Ok(ts)
}

fn clamp_sha(maybe_sha: &str) -> String {
  if maybe_sha.starts_with("sha256:") {
    maybe_sha[0..20].to_string() + "..."
  } else {
    maybe_sha.to_string()
  }
}

// fn text_link(link: &str, text: &str) -> String {
//   format!("\x1b]8;;{link}\x07{text}\x1b]8;;\x07")
// }

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn pages_hold_their_part_of_every_match() {
    let page = Page::of((1..=120).collect::<Vec<_>>(), 2, 50);
    assert_eq!(page.items.first(), Some(&51));
    assert_eq!(page.items.len(), 50);
    assert_eq!(
      page.hint("Stacks").unwrap(),
      "Stacks: 51-100 of 120 matches (page 2 of 3), next: --page 3"
    );
    let last = Page::of((1..=120).collect::<Vec<_>>(), 3, 50);
    assert_eq!(last.items, (101..=120).collect::<Vec<_>>());
    assert_eq!(
      last.hint("Stacks").unwrap(),
      "Stacks: 101-120 of 120 matches (page 3 of 3)"
    );
    // Everything on the first page: nothing to tell.
    let all = Page::of(vec![1, 2, 3], 1, 50);
    assert_eq!(all.items, [1, 2, 3]);
    assert!(all.hint("Stacks").is_none());
    let past = Page::of(vec![1, 2, 3], 4, 50);
    assert!(past.items.is_empty());
    assert!(past.hint("Stacks").unwrap().contains("page 4 is empty"));
    // Page 0 is the first.
    assert_eq!(Page::of(vec![1, 2], 0, 1).items, [1]);
  }

  #[test]
  /// The uri is printed with mogh_logger's redaction: the whole
  /// userinfo and the query go (the username is printed on its own
  /// line when configured apart).
  fn database_uris_are_printed_without_password() {
    let sanitize_uri = mogh_logger::redact_url_credentials;
    assert_eq!(
      sanitize_uri("mongodb://admin:hunter2@mongo:27017"),
      "mongodb://##############@mongo:27017"
    );
    assert_eq!(
      sanitize_uri("mongodb://admin:hun@ter2@mongo:27017/komodo"),
      "mongodb://##############@mongo:27017/komodo"
    );
    assert_eq!(
      sanitize_uri("mongodb://token@mongo"),
      "mongodb://##############@mongo"
    );
    assert_eq!(
      sanitize_uri("mongodb://u:hunter2@mongo/?authSource=admin"),
      "mongodb://##############@mongo/?##############"
    );
    assert_eq!(
      sanitize_uri("mongodb://mongo:27017"),
      "mongodb://mongo:27017"
    );
  }

  /// A host the client can't sign requests for is reported as a bad
  /// host, not as a bad signing key, and a missing one as missing.
  #[test]
  fn bad_hosts_are_not_blamed_on_the_key() {
    let private_key = || {
      CliCredentials::SigningKey(
        mogh_pki::EncodedKeyPair::generate(
          mogh_pki::PkiKind::Signature,
        )
        .unwrap()
        .private
        .into_inner(),
      )
    };
    let error = |host: &str, credentials| {
      format!("{:#}", new_client(host, credentials).err().unwrap())
    };
    for host in [
      "komodo.example.com",
      "ftp://komodo.example.com",
      "ftp://admin:hunter2@komodo.example.com",
    ] {
      let e = error(host, private_key());
      assert!(e.starts_with("Invalid host"), "{e}");
      assert!(!e.contains("signing key"), "{e}");
      assert!(!e.contains("hunter2"), "{e}");
    }
    // A proxy's credentials in the host are no error: they go
    // along as basic auth next to the signature.
    assert!(
      new_client(
        "https://admin:hunter2@komodo.example.com",
        private_key()
      )
      .is_ok()
    );
    for credentials in [
      private_key(),
      CliCredentials::ApiKey {
        key: String::from("K_k_K"),
        secret: String::from("S_s_S"),
      },
    ] {
      let e = error(" ", credentials);
      assert!(e.starts_with("No host configured"), "{e}");
    }
    // A good host and a bad key: the key is to blame.
    let e = error(
      "https://komodo.example.com",
      CliCredentials::SigningKey(String::from(
        "-----BEGIN PRIVATE KEY-----\nnot a key\n-----END PRIVATE KEY-----",
      )),
    );
    assert!(e.starts_with("Invalid signing key"), "{e}");
    assert!(
      new_client("https://komodo.example.com/", private_key())
        .unwrap()
        .uses_signing_key()
    );
  }

  #[test]
  fn only_exact_names_go_to_core() {
    let names = |names: &[&str]| {
      exact_names(
        &names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
      )
    };
    assert_eq!(names(&["web", "api"]), ["web", "api"]);
    assert!(names(&["web", "api-*"]).is_empty());
    assert!(names(&["we?"]).is_empty());
    assert!(names(&[]).is_empty());
  }
}
